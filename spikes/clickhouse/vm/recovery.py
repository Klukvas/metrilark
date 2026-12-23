"""Bounded binary reads whose exact query completion is verified before adjudication."""
from __future__ import annotations

import hashlib
import json
import uuid
from pathlib import Path, PurePosixPath
from typing import Any

from harness import ROOT, Client, TransportError
from vm.control import TABLES, Blocked, owned_path
from vm.fixture import Row
from vm.lifecycle import stop_safe_cleanup, raise_if_stopped, evidence_write_target, write_evidence_bytes, write_evidence_text

READ_SETTINGS: dict[str, Any] = {"wait_end_of_query": 1, "buffer_size": 2 * 1024**2,
                 "max_result_bytes": 1024**2, "result_overflow_mode": "throw",
                 "log_queries": 1, "log_queries_probability": 1, "log_queries_min_query_duration_ms": 0}


def verified_pair(table: str, identifier: int, paths: list[Path]) -> dict:
    if len(paths) != 2:
        raise Blocked("required recovery RowBinary/completion pair is missing")
    data_path, metadata_path = (owned_path(path, ROOT) for path in paths)
    if data_path.suffix != ".rowbinary" or metadata_path != data_path.with_suffix(".json"):
        raise Blocked("recovery proof pair does not identify one exact response")
    body = data_path.read_bytes()
    metadata_bytes=metadata_path.read_bytes()
    metadata = json.loads(metadata_bytes)
    query_id = metadata.get("query_id")
    if (not isinstance(query_id, str) or not query_id or metadata.get("status") != 200
            or metadata.get("classification") != "VERIFIED_QUERY_FINISH"
            or metadata.get("transport_complete") is not True or metadata.get("body_bytes") != len(body)
            or metadata.get("body_sha256") != hashlib.sha256(body).hexdigest()
            or metadata.get("response_path") != str(data_path.relative_to(ROOT))
            or metadata.get("completion") != [{"query_id":query_id,"type":"QueryFinish","exception_code":0}]):
        raise Blocked("required recovery completion proof is unverifiable")
    return {"table":table,"id":identifier,"query_id":query_id,
            "body_sha256":hashlib.sha256(body).hexdigest(),"completion_sha256":hashlib.sha256(metadata_bytes).hexdigest(),
            "response_path":str(data_path.relative_to(ROOT)),"metadata_path":str(metadata_path.relative_to(ROOT))}


def required_recovery_proofs(observed: dict, receipts: list[dict]) -> list[Path]:
    reads = observed.get("verified_reads")
    if (not isinstance(reads,list) or len(reads) != len(receipts)
            or {(item.get("table"),item.get("id")) for item in reads if isinstance(item,dict)}
            != {(item["table"],item["id"]) for item in receipts}):
        raise Blocked("required recovery membership does not cover every eligible ACK")
    proofs = []
    for item in reads:
        if not isinstance(item,dict) or not all(isinstance(item.get(key),str) for key in ("response_path","metadata_path")):
            raise Blocked("required recovery proof membership has malformed paths")
        if type(item.get("id")) is not int or item.get("table") not in TABLES:
            raise Blocked("required recovery proof membership has malformed worker identity")
        paths = [ROOT/item["response_path"],ROOT/item["metadata_path"]]
        if verified_pair(item["table"],item["id"],paths) != item:
            raise Blocked("required recovery membership identity differs from actual completion")
        proofs.extend(paths)
    if len(set(proofs)) != len(proofs):
        raise Blocked("different acknowledged rows cannot share one response/completion pair")
    return proofs


def verified_rowbinary(client: Client, row: Row, directory: Path, *, proofs_out: list[Path] | None = None) -> bytes:
    raise_if_stopped()
    directory = evidence_write_target(directory)
    directory.mkdir(parents=True, exist_ok=True)
    response_path = directory / f"{uuid.uuid4().hex}.rowbinary"
    write_evidence_bytes(response_path,b"")
    identifier = f"spike300-recovery-{uuid.uuid4()}"
    record: dict[str, Any] = {"query_id": identifier, "status": None, "transport_complete": False,
              "response_path": str(response_path.relative_to(ROOT)), "settings": READ_SETTINGS,
              "classification": "PROTOCOL_INCONCLUSIVE"}
    try:
        try:
            reply = client.query(row.select, params=row.params, settings=READ_SETTINGS, timeout=15,
                                 check=False, query_id=identifier)
        except TransportError as error:
            write_evidence_bytes(response_path,error.partial_data)
            record = {**record, "query_id": error.query_id, "status": error.status,
                      "partial_bytes": len(error.partial_data), "partial_truncated": error.partial_truncated,
                      "transport_evidence_path": str(error.evidence_path.relative_to(ROOT)),
                      "transport_evidence_write_error": error.evidence_write_error}
            raise
        write_evidence_bytes(response_path,reply.data)
        record = {**record, "query_id": reply.query_id, "status": reply.status,
                  "body_bytes": len(reply.data), "body_sha256": hashlib.sha256(reply.data).hexdigest(),
                  "transport_complete": True}
        if reply.status != 200 or len(reply.data) > READ_SETTINGS["max_result_bytes"]:
            raise Blocked("bounded recovery response was not successful HTTP200")
        flushed = client.query("SYSTEM FLUSH LOGS", settings={"wait_end_of_query": 1}, timeout=15, check=False)
        if flushed.status != 200 or flushed.data != b"":
            raise Blocked("query completion log could not be synchronously flushed")
        finished = client.rows("SELECT query_id,type,exception_code FROM system.query_log "
                               "WHERE query_id={id:String} AND type IN ('QueryFinish','ExceptionBeforeStart','ExceptionWhileProcessing')",
                               params={"id": reply.query_id}, settings={"wait_end_of_query": 1}, timeout=15)
        if finished != [{"query_id": reply.query_id, "type": "QueryFinish", "exception_code": 0}]:
            raise Blocked("recovery SELECT lacks exact successful QueryFinish completion proof")
        record = {**record, "classification": "VERIFIED_QUERY_FINISH", "completion": finished}
    except Exception as error:
        record = {**record, "error": str(error)}
        raise Blocked(f"recovery protocol inconclusive; preserved {response_path.name}: {error}") from error
    finally:
        with stop_safe_cleanup():
            write_evidence_text(response_path.with_suffix(".json"),json.dumps(record, indent=2) + "\n")
    if proofs_out is not None:
        proofs_out.extend([response_path, response_path.with_suffix(".json")])
    return reply.data


def worker_data_paths(client: Client) -> list[str]:
    tables = client.rows("SELECT name,toString(uuid) AS uuid,data_paths FROM system.tables WHERE database='powercut'")
    if {table["name"] for table in tables} != set(TABLES):
        raise Blocked("cannot identify actual data paths for all five worker tables")
    paths = []
    for table in tables:
        identifier = str(uuid.UUID(table["uuid"]))
        expected = PurePosixPath("/var/lib/clickhouse/store") / identifier[:3] / identifier
        if not table["data_paths"]:
            raise Blocked("worker table has no actual data path")
        for path in table["data_paths"]:
            if PurePosixPath(path) != expected:
                raise Blocked("worker table data path is outside its actual private Atomic database UUID store")
            paths.append(str(expected))
    return paths


def worker_broken_script(paths: list[str]) -> str:
    # Paths have already been validated as UUID-only private table paths, and JSON
    # is data for Python, never interpolated shell commands.
    return "python3 - <<'PY'\nimport json\nfrom pathlib import Path\npaths=" + repr(paths) + "\n" + (
        "verified=[]\nbroken=[]\nerrors=[]\nfor path in paths:\n"
        " try:\n  base=Path(path)\n  if not base.is_dir(): raise RuntimeError('worker data directory is missing')\n"
        "  list(base.iterdir())\n  verified.append(path)\n  detached=base/'detached'\n"
        "  if detached.exists():\n   if not detached.is_dir(): raise RuntimeError('worker detached path is not a directory')\n"
        "   broken.extend(str(item) for item in detached.iterdir() if item.name.startswith('broken'))\n"
        " except OSError as error: errors.append({'path':path,'error':str(error)})\n"
        " except RuntimeError as error: errors.append({'path':path,'error':str(error)})\n"
        "print(json.dumps({'verified_base_paths':verified,'broken_paths':broken,'errors':errors}))\nPY")


def validate_table_check(table: str, rows: list[dict], *, baseline_uncertain: bool) -> None:
    if table not in TABLES or not isinstance(rows, list) or not rows:
        raise Blocked(f"CHECK TABLE {table} returned no explicit proof")
    for row in rows:
        if not isinstance(row, dict):
            raise Blocked(f"CHECK TABLE {table} proof has malformed shape")
        value = row.get("result", row.get("is_passed"))
        if type(value) not in (int, str) or str(value) not in {"0", "1"}:
            raise Blocked(f"CHECK TABLE {table} lacks a known explicit result")
        if str(value) == "0":
            message = f"CHECK TABLE {table} explicitly failed: {rows}"
            if baseline_uncertain:
                raise Blocked("invalid-fault baseline health is uncertain; " + message)
            from vm.control import Refuted
            raise Refuted(message)
