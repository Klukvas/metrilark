"""Attempt 3-bis freeze preflight. Only an explicitly armed launcher calls live checks."""
from __future__ import annotations

import json
from pathlib import Path
import subprocess
import time
from typing import Any

from c_clock_classifier import DOMAINS, classify_clocks
from c_clock_session import ClockSession
from c_monitor_sidecar import Sidecar, namespace_errors, postgres_identity

MIN_SAMPLES = 50
MIN_DURATION_NS = 5_000_000_000
POSTGRES_IMAGE = "postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5"
TOOLS = ("psql", "stat", "find", "grep", "cat", "sh", "bash", "gosu", "pg_basebackup", "pg_isready", "id")


def command(arguments: list[str]) -> str:
    return subprocess.run(arguments, check=True, capture_output=True, text=True, timeout=20).stdout


def check_postgres(container: str) -> dict[str, Any]:
    info = json.loads(command(["docker", "inspect", container]))[0]
    image = json.loads(command(["docker", "image", "inspect", POSTGRES_IMAGE]))[0]
    if info["Image"] != image["Id"] or POSTGRES_IMAGE.split("@", 1)[1] not in [
            value.split("@", 1)[-1] for value in image.get("RepoDigests", [])]:
        raise ValueError("PostgreSQL image differs from frozen digest")
    tools = command(["docker", "exec", container, "sh", "-ec",
                     'for tool in "$@"; do command -v "$tool"; done', "preflight", *TOOLS])
    return {"image_id": info["Image"], "frozen_image": POSTGRES_IMAGE,
            "utilities": tools.splitlines(), **postgres_identity(container)}


def wrapper_rights(connection: Any) -> dict[str, Any]:
    """Probe equivalent SECURITY DEFINER rights in a transaction, leave no fixture."""
    from runtime import execute
    schema = "journal_c210_preflight_probe"
    execute(connection, "BEGIN")
    try:
        execute(connection, f"CREATE SCHEMA {schema} AUTHORIZATION journal_owner")
        execute(connection, "GRANT EXECUTE ON FUNCTION pg_catalog.pg_stat_file(text,boolean) TO journal_owner")
        execute(connection, f"GRANT USAGE ON SCHEMA {schema} TO journal_maint")
        execute(connection, f"CREATE FUNCTION {schema}.probe() RETURNS bigint LANGUAGE sql SECURITY DEFINER "
                "SET search_path=pg_catalog,pg_temp AS $$ SELECT size FROM pg_catalog.pg_stat_file('PG_VERSION',true) $$")
        execute(connection, f"ALTER FUNCTION {schema}.probe() OWNER TO journal_owner")
        execute(connection, f"REVOKE ALL ON FUNCTION {schema}.probe() FROM PUBLIC")
        execute(connection, f"GRANT EXECUTE ON FUNCTION {schema}.probe() TO journal_maint")
        acl = connection.bound("SELECT rolname,rolcanlogin::text,pg_has_role(rolname,'pg_read_server_files','member')::text,"
                               "has_function_privilege(rolname,$1,'EXECUTE')::text FROM pg_roles WHERE rolname IN "
                               "('journal_owner','journal_maint','ingest_writer','worker_reader','unrelated') ORDER BY rolname",
                               [schema + ".probe()"])
        if (len(acl) != 5 or any(row[2] != "false" or row[3] != (
                "true" if row[0] in ("journal_owner", "journal_maint") else "false") for row in acl)
                or next(row[1] for row in acl if row[0] == "journal_owner") != "false"):
            raise ValueError("SECURITY DEFINER probe role ACL mismatch")
        execute(connection, "SET LOCAL ROLE journal_maint")
        size = connection.scalar(f"SELECT {schema}.probe()")
        if size is None or int(size) <= 0:
            raise ValueError("SECURITY DEFINER pg_stat_file unreadable")
        execute(connection, "SAVEPOINT denied_stat")
        denied = connection.query("SELECT pg_catalog.pg_stat_file('PG_VERSION',true)")
        if not denied.get("errors") or denied["errors"][0].get("C") != "42501":
            raise ValueError("journal_maint direct pg_stat_file not denied")
        execute(connection, "ROLLBACK TO SAVEPOINT denied_stat")
        return {"status": "PASS", "role_acl": acl, "wrapper_stat_size": size,
                "direct_stat": "42501", "cleanup": "ROLLBACK"}
    finally:
        execute(connection, "ROLLBACK")


def common_window(nodes: dict[str, Any]) -> dict[str, Any]:
    """Use the immutable parser's conservative coverage; never trim raw streams.

    Host anchors are local wall timestamps. Their entire offset/RTT envelope
    must fit strictly inside every node's reference UTC coverage interval.
    """
    if (set(nodes) != set(DOMAINS)
            or any(node.get("status") != "PASS" for node in nodes.values())):
        return {"status": "INCOMPLETE", "blockers": ["common preflight window unavailable: invalid monitor/reference evidence"]}
    coverage = [nodes[domain]["reference_coverage_utc_ns"] for domain in DOMAINS]
    host_refs = nodes["host"]["reference_points"]
    utc_start = max(interval[0] for interval in coverage)
    utc_end = min(interval[1] for interval in coverage)
    lower = min(ref["offset_ns"] - (ref["rtt_ns"] + 1) // 2 for ref in host_refs)
    upper = max(ref["offset_ns"] + (ref["rtt_ns"] + 1) // 2 for ref in host_refs)
    start, end = utc_start - lower, utc_end - upper
    details = {"common_reference_utc_ns": [utc_start, utc_end],
               "host_offset_envelope_ns": [lower, upper],
               "host_anchor_open_interval_ns": [start, end]}
    # Two distinct integer nanosecond anchors, both strictly inside the interval.
    # No assumed startup delay or fixed margin substitutes for measured uncertainty.
    if end - start < 3:
        return {**details, "status": "INCOMPLETE",
                "blockers": ["common preflight window unavailable: no conservative overlap after host offset uncertainty"]}
    return {**details, "status": "PASS", "blockers": [],
            "received_at_ns": start + (end - start) // 3,
            "standby_readback_ns": start + 2 * (end - start) // 3}


def evaluate(monitors: dict[str, Any], proofs: dict[str, Any],
             postgres: dict[str, Any]) -> dict[str, Any]:
    reasons = []
    for node in DOMAINS:
        samples = [row for row in monitors.get(node, []) if row.get("type") == "sample"]
        if (len(samples) < MIN_SAMPLES or not samples
                or samples[-1]["mono_ns"] - samples[0]["mono_ns"] < MIN_DURATION_NS):
            reasons.append(node + ": INCOMPLETE insufficient preflight samples/duration")
        if node != "host":
            reasons.extend(node + ": " + value for value in namespace_errors(
                proofs.get(node, {}), postgres.get(node, {})))
    # Empty anchors obtain monitor-local diagnostics without inventing an
    # out-of-coverage event. Every intrinsic failure remains authoritative.
    diagnostics = classify_clocks(monitors, [], 0)
    window = common_window(diagnostics.get("nodes", {}))
    classification = (classify_clocks(monitors, [window["received_at_ns"]], window["standby_readback_ns"])
                      if window["status"] == "PASS" else diagnostics)
    reasons.extend(window["blockers"])
    if classification["status"] != "PASS":
        reasons.extend(classification["failures"] + classification["incomplete"])
    return {"status": "PREPARED_BLOCKED" if reasons else "PASS", "blockers": reasons,
            "clock_classification": classification, "common_window": window, "namespace_proofs": proofs,
            "postgres": postgres, "minimum_samples": MIN_SAMPLES,
            "minimum_duration_ns": MIN_DURATION_NS}


def run(folder: Path, primary: str, standby: str, sidecar: Sidecar, *,
        read_only: bool = False) -> dict[str, Any]:
    session = None
    checks: dict[str, Any] = {}
    try:
        sidecar.validate()
        for node, identifier in (("vm_primary", primary), ("vm_standby", standby)):
            checks[node] = check_postgres(identifier)
        from c_runtime import NamedPg
        with NamedPg() as admin:
            if read_only:
                from c_evidence3bis_checks import wrapper_prerequisites
                rights = wrapper_prerequisites(admin)
            else:
                rights = wrapper_rights(admin)
        with NamedPg(port=27433) as replica:
            replay = replica.scalar("SELECT pg_last_wal_replay_lsn()::text WHERE pg_is_in_recovery()")
            if not replay:
                raise ValueError("standby replay LSN unreadable/null or node not recovery")
        session = ClockSession(folder, primary, standby, sidecar_config=sidecar)
        session.start()
        time.sleep(MIN_DURATION_NS / 1e9 + 0.2)
        monitors = session.finish()
        result = evaluate(monitors, session.namespace_proofs, checks)
        return {**result, "wrapper_rights": rights, "standby_replay_lsn": replay,
                "output_write": "host exclusive raw files and sidecar volume successful"}
    except Exception as error:
        return {"status": "PREPARED_BLOCKED", "blockers": [f"{type(error).__name__}: {error}"],
                "postgres": checks}
    finally:
        if session is not None and any(process.poll() is None for process in session.processes.values()):
            session.finish()
