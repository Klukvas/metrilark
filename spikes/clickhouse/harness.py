"""Scoped ClickHouse HTTP client and fail-closed evidence recorder (stdlib only)."""

from __future__ import annotations

import base64
import hashlib
import gzip
import http.client
import json
import re
import subprocess
import shlex
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable

ROOT = Path(__file__).resolve().parent
PROJECT = "metrilark-spike-clickhouse-300"
COMPOSE = ["docker", "compose", "-p", PROJECT, "-f", str(ROOT / "compose.yaml")]
SEED = 300268
TRANSPORT_EVIDENCE_LIMIT = 64 * 1024
STATUSES = frozenset(
    {
        "PASS",
        "REFUTED",
        "MEASURED_UNQUANTIFIED",
        "ERROR",
        "BLOCKED",
        "NOT_RUN_PARENT_GATE",
    }
)
REQUIRED = {
    "map-update": "functional",
    "map-literal-key": "functional",
    "mutation-privacy": "functional",
    "replace-concurrent": "functional",
    "privacy-query-role": "functional",
    "replace-empty-candidate": "functional",
    "replace-empty": "functional",
    "final-byte-equivalence": "functional",
    "delete-physical": "functional",
    "mutation-thresholds": "functional",
    "readonly-http": "functional",
    "ttl-datetime64": "functional",
    "ttl-fallback": "functional",
    "kill-current-role": "functional",
    "kill-minimum-candidate": "functional",
    "kill-mutation": "functional",
    "data-error-codes": "functional",
    "temporary-errors": "functional",
    "tzdata": "functional",
    "backup-encrypted-roundtrip": "functional",
    "backup-masking-compatibility": "functional",
    "backup-negative-stream": "functional",
    "backup-delete-local": "functional",
    "full-distribution": "full",
    "storage-baseline": "full",
    "query-performance": "full",
    "builder-all-projects": "full",
    "mutation-full": "full",
    "fallback-full": "full",
    "parts-retention-peak": "full",
    "fsync-powercut": "powercut",
    "powercut-negative-control": "powercut",
    "fsync-throughput": "powercut",
}


def stamp() -> str:
    return datetime.now(timezone.utc).isoformat()


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def command(args: list[str], **kwargs: Any) -> subprocess.CompletedProcess:
    return subprocess.run(args, capture_output=True, check=False, **kwargs)


def container(service: str = "ch") -> str:
    result = command(COMPOSE + ["ps", "-q", service], text=True)
    result.check_returncode()
    identifier = result.stdout.strip()
    if not identifier or "\n" in identifier:
        raise RuntimeError(f"expected one owned {service} container")
    inspected = command(["docker", "inspect", identifier], text=True)
    inspected.check_returncode()
    labels = json.loads(inspected.stdout)[0]["Config"]["Labels"]
    if labels.get("com.docker.compose.project") != PROJECT:
        raise RuntimeError("container ownership mismatch")
    return identifier


@dataclass(frozen=True)
class Reply:
    status: int
    data: bytes
    query_id: str
    wall_seconds: float
    ack_monotonic_ns: int | None = None

    @property
    def text(self) -> str:
        return self.data.decode("utf-8", errors="replace").strip()

    @property
    def code(self) -> int | None:
        match = re.search(r"Code: (\d+)", self.text)
        return int(match.group(1)) if match else None


class TransportError(RuntimeError):
    """Incomplete transport, carrying evidence identity without claiming an ACK."""

    def __init__(
        self,
        query_id: str,
        partial_data: bytes,
        status: int | None,
        evidence_path: Path,
        partial_truncated: bool,
        evidence_write_error: str | None = None,
    ) -> None:
        super().__init__(f"{query_id}: PROTOCOL_INCONCLUSIVE; see {evidence_path}")
        self.query_id = query_id
        self.partial_data = partial_data
        self.status = status
        self.evidence_path = evidence_path
        self.partial_truncated = partial_truncated
        self.ack_monotonic_ns = None
        self.evidence_write_error = evidence_write_error


class Client:
    def __init__(
        self, evidence: Path, port: int = 18300, user: str = "spike_admin"
    ) -> None:
        self.evidence = evidence
        self.port = port
        self.user = user
        self.evidence.mkdir(parents=True, exist_ok=True)

    def _transport_error(
        self,
        identifier: str,
        sql: str,
        params: dict[str, Any] | None,
        settings: dict[str, Any] | None,
        method: str,
        payload: bytes | None,
        status: int | None,
        started: float,
        error: Exception,
    ) -> TransportError:
        available = getattr(error, "partial", b"")
        if not isinstance(available, (bytes, bytearray, memoryview)):
            available = b""
        view = memoryview(available)
        available_bytes = view.nbytes
        partial = (
            bytes(view.cast("B")[:TRANSPORT_EVIDENCE_LIMIT])
            if view.c_contiguous
            else b""
        )
        truncated = available_bytes > len(partial)
        path = self.evidence / f"{identifier}.json"
        record = {
            "at": stamp(),
            "query_id": identifier,
            "user": self.user,
            "port": self.port,
            "sql": sql,
            "sql_sha256": digest(sql.encode()),
            "params": params,
            "settings": settings,
            "method": method,
            "status": status,
            "wall_seconds": time.monotonic() - started,
            "transport_complete": False,
            "classification": "PROTOCOL_INCONCLUSIVE",
            "transport_error_type": type(error).__name__,
            "transport_failure_monotonic_ns": time.monotonic_ns(),
            "ack_monotonic_ns": None,
            "partial_data_base64": base64.b64encode(partial).decode(),
            "partial_data_sha256": digest(partial),
            "partial_captured_bytes": len(partial),
            "partial_available_bytes": available_bytes,
            "partial_truncated": truncated,
            "partial_limit_bytes": TRANSPORT_EVIDENCE_LIMIT,
            "payload_sha256": digest(payload) if payload is not None else None,
        }
        write_error = None
        try:
            path.write_text(json.dumps(record, indent=2) + "\n")
        except OSError as failure:
            # Even an evidence-disk failure must preserve the request identity.
            write_error = type(failure).__name__
        return TransportError(identifier, partial, status, path, truncated, write_error)

    def query(
        self,
        sql: str,
        params: dict[str, Any] | None = None,
        *,
        settings: dict[str, Any] | None = None,
        method: str = "POST",
        payload: bytes | None = None,
        check: bool = True,
        query_id: str | None = None,
        timeout: float = 120,
    ) -> Reply:
        identifier = query_id or f"spike300-{uuid.uuid4()}"
        values = {
            "query_id": identifier,
            **(settings or {}),
            **{f"param_{key}": value for key, value in (params or {}).items()},
        }
        body: bytes | None = sql.encode() if payload is None else payload
        if method == "GET" or payload is not None:
            values = {**values, "query": sql}
            body = None if method == "GET" else payload
        request = urllib.request.Request(
            f"http://127.0.0.1:{self.port}/?{urllib.parse.urlencode(values)}",
            data=body,
            method=method,
            headers={"X-ClickHouse-User": self.user},
        )
        started = time.monotonic()
        status = None
        try:
            try:
                with urllib.request.urlopen(request, timeout=timeout) as response:
                    status = response.status
                    data = response.read()
                    received_ns = time.monotonic_ns()
            except urllib.error.HTTPError as error:
                status = error.code
                try:
                    data = error.read()
                    received_ns = time.monotonic_ns()
                finally:
                    error.close()
        except (urllib.error.URLError, http.client.HTTPException, OSError) as failure:
            raise self._transport_error(
                identifier,
                sql,
                params,
                settings,
                method,
                payload,
                status,
                started,
                failure,
            ) from failure
        assert status is not None
        reply = Reply(status, data, identifier, time.monotonic() - started, received_ns)
        response_evidence = {"response_base64": base64.b64encode(data).decode()}
        if len(data) > 4096:
            response_path = self.evidence / f"{identifier}.response.gz"
            response_path.write_bytes(gzip.compress(data, mtime=0))
            response_evidence = {"response_path": str(response_path.relative_to(ROOT))}
        record = {
            "at": stamp(),
            "query_id": identifier,
            "user": self.user,
            "sql": sql,
            "sql_sha256": digest(sql.encode()),
            "params": params,
            "settings": settings,
            "method": method,
            "status": status,
            "wall_seconds": reply.wall_seconds,
            "ack_monotonic_ns": received_ns,
            **response_evidence,
            "response_sha256": digest(data),
            "payload_sha256": digest(payload) if payload else None,
        }
        (self.evidence / f"{identifier}.json").write_text(
            json.dumps(record, indent=2) + "\n"
        )
        if check and status != 200:
            raise RuntimeError(f"{identifier}: HTTP {status}: {reply.text[:800]}")
        return reply

    def scalar(self, sql: str, **kwargs: Any) -> str:
        return self.query(sql, **kwargs).text

    def rows(self, sql: str, **kwargs: Any) -> list[dict[str, Any]]:
        reply = self.query(sql + " FORMAT JSONEachRow", **kwargs)
        return [json.loads(line) for line in reply.text.splitlines() if line]

    def wait_mutation(
        self, table: str, identifier: str, timeout: float = 60
    ) -> dict[str, Any]:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            rows = self.rows(
                "SELECT mutation_id,is_done,latest_fail_reason,parts_to_do FROM system.mutations "
                "WHERE database='spike' AND table={t:String} AND mutation_id={m:String}",
                params={"t": table, "m": identifier},
            )
            if len(rows) != 1:
                raise RuntimeError("exact mutation ID disappeared before completion")
            if rows[0]["latest_fail_reason"]:
                raise RuntimeError(str(rows[0]))
            if rows[0]["is_done"]:
                return rows[0]
            time.sleep(0.1)
        raise TimeoutError(f"mutation {table}/{identifier} unfinished")

    def mutate(
        self, table: str, sql: str, params: dict[str, Any] | None = None
    ) -> dict[str, Any]:
        before = {
            row["mutation_id"]
            for row in self.rows(
                "SELECT mutation_id FROM system.mutations WHERE database='spike' AND table={t:String}",
                params={"t": table},
            )
        }
        reply = self.query(sql, params=params)
        after = self.rows(
            "SELECT mutation_id FROM system.mutations WHERE database='spike' "
            "AND table={t:String}",
            params={"t": table},
        )
        created = [
            row["mutation_id"] for row in after if row["mutation_id"] not in before
        ]
        if len(created) != 1:
            raise RuntimeError(f"expected one new mutation: {created}")
        return {"query_id": reply.query_id, **self.wait_mutation(table, created[0])}


class Manifest:
    def __init__(self, directory: Path) -> None:
        directory = directory.resolve()
        if not directory.is_relative_to(ROOT):
            raise ValueError("manifest output must stay inside this spike")
        # Refuse before mkdir/save/record: old counterexamples are immutable evidence.
        if directory.exists() and any(directory.iterdir()):
            raise FileExistsError(f"refusing nonempty evidence output: {directory}")
        self.directory = directory
        self.directory.mkdir(parents=True, exist_ok=True)
        # Exclusive reservation also rejects concurrent writers after the empty check.
        with (self.directory / ".manifest-claim").open("x") as reservation:
            reservation.write(stamp() + "\n")
        self.path = directory / "manifest.json"
        self.started = stamp()
        self.results: dict[str, dict[str, Any]] = {}
        self.metadata: dict[str, Any] = {"seed": SEED, "started_at": self.started}

    def record(
        self,
        identifier: str,
        status: str,
        expected: str,
        observed: Any,
        *,
        blocker: str | None = None,
        evidence: list[str] | None = None,
    ) -> None:
        if identifier not in REQUIRED or status not in STATUSES:
            raise ValueError("unregistered ID/status")
        if status in {"PASS", "REFUTED", "MEASURED_UNQUANTIFIED"} and (
            not observed or not evidence
        ):
            raise ValueError("PASS/REFUTED requires nonempty observation and evidence")
        if status == "MEASURED_UNQUANTIFIED" and (
            not isinstance(observed, dict)
            or observed.get("claim_not_validated") is not True
        ):
            raise ValueError(
                "unquantified measurement requires claim_not_validated=true"
            )
        for reference in evidence or []:
            path = Path(reference)
            path = path.resolve() if path.is_absolute() else (ROOT / path).resolve()
            if not path.is_relative_to(ROOT) or not path.is_file():
                raise ValueError(f"missing or out-of-scope evidence: {reference}")
        self.results[identifier] = {
            "id": identifier,
            "profile": REQUIRED[identifier],
            "source": "docs/backlog/stage-3.md#3-00; ADR-0006 Проверка; ADR-0007 §5/8/12; ADR-0008 §6",
            "expected": expected,
            "observed": observed,
            "status": status,
            "blocker": blocker,
            "started_at": self.started,
            "finished_at": stamp(),
            "exit_code": 0
            if status in {"PASS", "REFUTED", "MEASURED_UNQUANTIFIED"}
            else None,
            "command": shlex.join([sys.executable, *sys.argv]),
            "role": "developer",
            "seed": SEED,
            "evidence": evidence or [],
        }
        self.save()

    def save(self) -> None:
        complete = set(self.results) == set(REQUIRED) and all(
            item["status"] in {"PASS", "REFUTED", "MEASURED_UNQUANTIFIED"}
            for item in self.results.values()
        )
        passed = complete and all(
            item["status"] == "PASS" for item in self.results.values()
        )
        refuted = any(item["status"] == "REFUTED" for item in self.results.values())
        document = {
            **self.metadata,
            "finished_at": stamp(),
            "experiments_complete": complete,
            "overall": "PASS"
            if passed
            else "FAIL"
            if complete and refuted
            else "MEASURED_WITH_DOCUMENTATION_GAP"
            if complete
            else "PARTIAL",
            "required": REQUIRED,
            "results": self.results,
        }
        temporary = self.directory / f".manifest-{uuid.uuid4().hex}.tmp"
        temporary.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n")
        temporary.replace(self.path)

    def attempt(
        self, identifier: str, expected: str, action: Callable[[], Any]
    ) -> None:
        before = set(self.directory.glob("queries/*.json"))
        try:
            observed = action()
            status = "PASS"
            if isinstance(observed, dict) and "verdict" in observed:
                status = observed["verdict"]
            evidence = [
                str(path.relative_to(ROOT))
                for path in sorted(set(self.directory.glob("queries/*.json")) - before)
            ]
            if isinstance(observed, dict):
                evidence.extend(observed.get("raw_evidence", []))
            self.record(identifier, status, expected, observed, evidence=evidence)
        except Exception as error:
            self.record(
                identifier,
                "ERROR",
                expected,
                {"error": str(error)},
                blocker=str(error),
                evidence=[
                    str(path.relative_to(ROOT))
                    for path in sorted(
                        set(self.directory.glob("queries/*.json")) - before
                    )
                ],
            )
        print(f"{identifier}: {self.results[identifier]['status']}", flush=True)
