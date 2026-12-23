"""Read-only prerequisites for the single owner-authorized 210 evidence attempt."""
from __future__ import annotations

import ast
import hashlib
import io
import json
from pathlib import Path
import re
import subprocess
import tarfile
import time
from typing import Any

from c_attempt3bis import BASELINE, PACKAGE, call, reconciliation, sha
from freeze import source_hashes
from runtime import ROOT

PROJECT = "metrilark-spike-journal-210"
SERVICES = ("primary", "standby", "control")
COMPOSE = ["docker", "compose", "--project-name", PROJECT, "-f", str(ROOT / "compose.yml")]
ADR = ROOT.parents[1] / "docs/adr/0001-durable-ingestion-log.md"
BASELINE_SHA = "1313b138bf1567f8b5ee1809f128d556b7fcdfdc062564ea30a9446328e5b70c"
PACKAGE_RECONCILIATION_SHA = "a45e70ba56bdfc3aff70e22ee9510564263bf0e348de90a860f49ac80acaa56a"
TRANSPORT = {
    "c_clock_session.py": "38ce77a371ae6204b3352c053182c6f0083fdaa9b4e88f4b52cad545746256da",
    "c_physical_attempt3.py": "e9af2fd194f2ff96d173266957d4f249a28871c6b15c52a19af1f9728f6c2f71",
}
# Orchestrator B′ decision: test fix after final 3-bis STOP (6bdaf023).
# Historical adr_sha256 is pinned to
# 35ead7ac23ebd3675f333f0732e9d693c7b4c9f3ab3e522c772e6477c7ae7914;
# the live ADR is excluded because 2-14 changed ADR-0001.
POST_3BIS_TEST_FIX = {
    "tests/test_c_attempt2_cleanup.py": "7301655d082b675d780ad664ea3faced1aab2d3bc0b57710307614afc2fefab1",
    # 2-16 changed the live ADR; the closed spike test reads the 9dadd538 snapshot.
    "tests/test_c_attempt3.py": "ad9a321b8ae1ff22f47f2fc3eb9017892205bdc4cd83bfc3cb7e84e7992f7177",
}
# Owner 2026-11-15 (2), decision 126cceaf: sidecar quota 0.15 -> 1.0.
# diagnostic-cfs-20261115T103141Z / diagnostic-cfs-aprime-20261115T110147Z
# are diagnostics, NOT evidence; accept only the exact approved sidecar source.
SIDECAR_CPU_QUOTA = {
    "c_monitor_sidecar.py": "190e897ea6501c604ecf1d31699192e8d7eb6342e1061a997d3be3639c1690fc",
}
METADATA = {"evidence": True, "owner_decision": "3-bis: да", "o7_target_eps": 500,
            "stage2_allowed": False, "timed_load_allowed": False}
PREVIOUS_FREEZE_SHA = "65223065825f2904f626fec3ce9ce8112b6a8b51833aced45e6ab77266e2effb"
RETRY_1 = {"attempt": "3-bis", "retry": 1, "retries_allowed": 1,
         "previous_freeze_sha256": "e6bd249bc7761ffea7db889d0a61a4f91ceff3689ec10fd8d0720a47c46b85bc",
         "retry_reason": "physical-1 INCOMPLETE before execute: SQLSTATE 57P03 during readiness (launcher defect)",
         "retry_owner_decision": "2026-11-15: Ну давай повтор",
         "retry_decision_commit": "c191563e",
         "previous_physical_evidence": "results/2-10-3bis/physical-1-incomplete-57p03"}
RETRY = {"attempt": "3-bis", "retry": 2, "retries_allowed": 2,
         "previous_freeze_sha256": PREVIOUS_FREEZE_SHA,
         "retry_reason": "sidecar startup pause caused by --cpus=0.15: pre-mark probe BLOCKED twice; no attempt spent",
         "retry_owner_decision": "2026-11-15 (2): Да — поднять лимит до 1.0 и опечатать заново",
         "retry_decision_commit": "126cceaf",
         "previous_physical_evidence": "results/2-10-3bis/preparation-4-archive",
         "retry_history": [RETRY_1]}
RETRY_SOURCES = frozenset({"c_evidence3bis.py", "c_evidence3bis_checks.py", "tests/test_c_evidence3bis.py",
                           "c_monitor_sidecar.py", "tests/test_c_attempt3bis.py"})
RETRY_EVIDENCE = frozenset("results/2-10-3bis/" + name for name in (
    "containers-before.json", "live-checks.json", "preflight.json", "preparation-started.json",
    "preparation-stop.json", "static.json",
    "preflight-sidecar-output/vm_primary-namespace.json", "preflight-sidecar-output/vm_primary.jsonl",
    "preflight-sidecar-output/vm_standby-namespace.json", "preflight-sidecar-output/vm_standby.jsonl",
    "preflight/raw/clock-host.jsonl", "preflight/raw/clock-host.stderr",
    "preflight/raw/clock-vm_primary.jsonl", "preflight/raw/clock-vm_primary.stderr",
    "preflight/raw/clock-vm_standby.jsonl", "preflight/raw/clock-vm_standby.stderr"))
PGDATA = "/var/lib/postgresql/18/docker"


def strict_json(value: Any) -> str:
    """Canonical JSON retains bool/int/float distinctions; reject non-JSON values."""
    if type(value) is dict:
        if any(type(key) is not str for key in value):
            raise ValueError("non-string JSON key")
        for item in value.values():
            strict_json(item)
    elif type(value) is list:
        for item in value:
            strict_json(item)
    elif value is not None and type(value) not in (str, int, float, bool):
        raise ValueError("non-JSON value")
    return json.dumps(value, sort_keys=True, allow_nan=False)


def hash_manifest(value: Any) -> bool:
    return type(value) is dict and bool(value) and all(
        type(name) is str and bool(name) and not Path(name).is_absolute()
        and ".." not in Path(name).parts and type(digest) is str
        and re.fullmatch(r"[a-f0-9]{64}", digest) is not None
        for name, digest in value.items())


def freeze_retry_diff(old: Any, new: Any) -> list[str]:
    """Permit only the owner-approved retry delta from the authenticated old freeze."""
    try:
        strict_json(old)
        strict_json(new)
        if type(old) is not dict or type(new) is not dict:
            return ["retry freeze must be a JSON object"]
        blockers = []
        if set(new) != set(old) | set(RETRY):
            blockers.append("retry freeze top-level keys differ")
        if any(key not in old or strict_json(old[key]) != strict_json(value) for key, value in RETRY_1.items()):
            blockers.append("previous retry metadata mismatch")
        if any(key not in new or strict_json(new[key]) != strict_json(value) for key, value in RETRY.items()):
            blockers.append("retry metadata mismatch")
        for key in ("source_sha256", "file_hashes"):
            previous, current = old.get(key), new.get(key)
            if not hash_manifest(previous) or not hash_manifest(current):
                blockers.append("retry invalid hash manifest: " + key)
                continue
            warmup_paths = {name for name in set(previous) | set(current)
                            if key == "file_hashes" and re.fullmatch(
                                r"results/2-10-3bis/preparation-warmup-[0-9]+/.+", name)}
            if (set(previous) ^ set(current)) - warmup_paths:
                blockers.append("retry hash keys differ: " + key)
            allowed = RETRY_SOURCES if key == "source_sha256" else RETRY_EVIDENCE
            if key == "source_sha256" and not RETRY_SOURCES <= set(previous):
                blockers.append("retry owned sources missing")
            for name in set(previous) & set(current) - allowed - warmup_paths:
                if previous[name] != current[name]:
                    blockers.append("retry protected hash changed: " + name)
        for manifest in (old, new):
            if type(manifest.get("frozen_utc_ns")) is not int or manifest["frozen_utc_ns"] <= 0:
                blockers.append("retry invalid frozen_utc_ns")
        for key in set(old) - set(RETRY_1) - {"source_sha256", "file_hashes", "frozen_utc_ns"}:
            if key not in new or strict_json(old[key]) != strict_json(new[key]):
                blockers.append("retry protected field changed: " + key)
        return blockers
    except (TypeError, ValueError, RecursionError) as error:
        return [f"retry malformed freeze: {type(error).__name__}: {error}"]


def previous_retry_freeze(output: Path) -> dict[str, Any]:
    matches = []
    for path in output.glob("preparation-*-archive/freeze.json"):
        payload = path.read_bytes()
        if hashlib.sha256(payload).hexdigest() == PREVIOUS_FREEZE_SHA:
            matches.append((path, payload))
    if len(matches) != 1 or matches[0][0].is_symlink() or matches[0][0].parent.is_symlink():
        raise ValueError("retry requires exactly one archived previous freeze with pinned SHA-256")
    manifest = json.loads(matches[0][1])
    if type(manifest) is not dict:
        raise ValueError("archived previous freeze must be a JSON object")
    return manifest


def environment(values: list[str]) -> dict[str, str]:
    result = {}
    for value in values:
        key, separator, content = value.partition("=")
        if not key or not separator or key in result:
            raise ValueError("invalid/duplicate container environment key")
        result[key] = content
    return result


def pg_version(container: str, pgdata: str) -> None:
    """Read a stopped container's actual PGDATA file without extracting to disk."""
    archive = subprocess.run(["docker", "cp", container + ":" + pgdata + "/PG_VERSION", "-"],
                             check=True, capture_output=True, timeout=20).stdout
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:*") as source:
        members = source.getmembers()
        if (len(members) != 1 or members[0].name != "PG_VERSION"
                or not members[0].isreg() or members[0].size <= 0):
            raise ValueError("actual PGDATA PG_VERSION must be a nonempty regular file")
        stream = source.extractfile(members[0])
        if stream is None or stream.read() != b"18\n":
            raise ValueError("actual PGDATA PG_VERSION does not identify PostgreSQL 18")


def guard(*, timeout: float | None = None) -> list[dict[str, Any]]:
    """Reject even stopped CI/disposable containers; no foreign inspect or exec."""
    rows = [json.loads(line) for line in call(
        ["docker", "ps", "-a", "--no-trunc", "--format", "{{json .}}"],
        **({"timeout": timeout} if timeout is not None else {})
    ).splitlines()]
    if any("metrilark-ci" in json.dumps(row) or "-dryrun" in json.dumps(row) for row in rows):
        raise ValueError("STOP: metrilark-ci or -dryrun container exists")
    return rows


class Quiet:
    def wait(self) -> None:
        guard()

    def busy(self) -> bool:
        guard()
        return False


def static_checks(*, require_binary: bool = True) -> dict[str, Any]:
    if sha(BASELINE) != BASELINE_SHA:
        raise ValueError("historical v4-r4 manifest changed")
    package_reconciliation = PACKAGE / "hash-reconciliation.json"
    if sha(package_reconciliation) != PACKAGE_RECONCILIATION_SHA:
        raise ValueError("historical package reconciliation changed")
    package = json.loads(package_reconciliation.read_text())
    for row in package["new_files"]:
        if row["file"] not in ("c_attempt3bis.py", "c_preflight.py", "tests/test_c_attempt3bis.py"):
            expected = SIDECAR_CPU_QUOTA.get(row["file"], row["current_sha256"])
            if sha(ROOT / row["file"]) != expected:
                raise ValueError("historical launcher package changed: " + row["file"])
    report = reconciliation()
    for row in report["files"]:
        name, current = row["file"], row["current_sha256"]
        if current == row["old_sha256"]:
            continue
        if name in TRANSPORT and current == TRANSPORT[name]:
            continue
        if name in POST_3BIS_TEST_FIX and current == POST_3BIS_TEST_FIX[name]:
            continue
        if name == ".pytest_cache/.gitignore" and current is None:
            continue
        if not require_binary and name == "target/release/journal-spike" and current is None:
            continue
        raise ValueError("protected/historical file differs or missing: " + name)
    # Pin the successful original physical path in addition to v4-r4 protection.
    dryrun = json.loads((PACKAGE / "dry-run-2/attempt3bis-result.json").read_text())
    frozen = json.loads((PACKAGE / "dry-run-2/freeze.json").read_text())
    if dryrun.get("status") != "PASS" or dryrun.get("evidence") is not False:
        raise ValueError("successful NOT_EVIDENCE dry-run-2 result absent")
    for name in ("c_lifecycle.py", "c_readback.py", "c_clock_session.py", "c_physical_attempt3.py"):
        if sha(ROOT / name) != frozen["source_sha256"][name]:
            raise ValueError("original successful dry-run physical path changed: " + name)
    return {**report, "status": "PASS", "binary_required": require_binary,
            "source_sha256": source_hashes(), "adr_sha256": sha(ADR)}


def runtime_snapshot(*, stopped: bool) -> list[dict[str, Any]]:
    guard()
    identifiers = call(COMPOSE + ["ps", "-aq"]).split()
    if len(identifiers) != 3 or len(set(identifiers)) != 3:
        raise ValueError("exactly three pre-created 210 containers required")
    rows = json.loads(call(["docker", "inspect", *identifiers]))
    resolved = json.loads(call(COMPOSE + ["config", "--format", "json"]))["services"]
    image = json.loads(call(["docker", "image", "inspect", resolved["primary"]["image"]]))[0]
    from diagnose_c import validate_saved_runtime
    # Original validator includes historical image, resources, exact existing
    # PG volumes, and worktree SQL bind paths. Normalize only running state.
    validate_saved_runtime([{**row, "State": {**row["State"], "Running": False}} for row in rows])
    if ({row["Config"]["Labels"].get("com.docker.compose.service") for row in rows} != set(SERVICES)
            or any(row["State"]["Running"] == stopped for row in rows)):
        raise ValueError("210 container service roster/state mismatch")
    for row in rows:
        labels = row["Config"]["Labels"]
        service = labels["com.docker.compose.service"]
        # Compose serializes an inherited entrypoint as null, not just omission.
        entrypoint = resolved[service].get("entrypoint")
        if entrypoint is None:
            entrypoint = image["Config"]["Entrypoint"]
        expected_ports = {"5432/tcp": [{"HostIp": "127.0.0.1", "HostPort": str(27432 + SERVICES.index(service))}]}
        if (row["HostConfig"].get("PortBindings") != expected_ports
                or row["Config"].get("Cmd") != resolved[service]["command"]
                or row["Config"].get("Entrypoint") != entrypoint):
            raise ValueError("210 command/entrypoint/loopback port bindings mismatch")
        if (Path(labels.get("com.docker.compose.project.working_dir", "")).resolve() != ROOT
                or labels.get("com.docker.compose.project.config_files") != str(ROOT / "compose.yml")):
            raise ValueError("210 containers must be pre-created from this worktree")
        expected_environment = {**environment(image["Config"].get("Env", [])),
                                **resolved[service].get("environment", {})}
        actual_environment = environment(row["Config"].get("Env", []))
        if (actual_environment != expected_environment or actual_environment.get("PGDATA") != PGDATA):
            raise ValueError("210 effective environment/PGDATA differs from pinned image and frozen compose")
        # All existing PGDATA must be initialized: start may never seed or basebackup.
        pg_version(row["Id"], actual_environment["PGDATA"])
    return rows


def identities(rows: list[dict[str, Any]]) -> dict[str, str]:
    return {row["Config"]["Labels"]["com.docker.compose.service"]: row["Id"] for row in rows}


def preserved(before: list[dict[str, Any]], after: list[dict[str, Any]]) -> bool:
    from c_freeze_v4_r4 import preserved_stopped_runtime
    return preserved_stopped_runtime(before, after)


def startup_pending(error: RuntimeError) -> bool:
    """Only PostgreSQL's structured cannot_connect_now code permits retry."""
    def codes(value: Any) -> list[str | None]:
        if isinstance(value, dict):
            if "C" in value:
                return [value["C"]]
            return codes(value["errors"]) if value.get("errors") else [None]
        if isinstance(value, (list, tuple)):
            return [code for item in value for code in codes(item)]
        if isinstance(value, str):
            try:
                parsed = ast.literal_eval(value)
            except (ValueError, SyntaxError):
                return [None]
            if isinstance(parsed, (dict, list, tuple)):
                return codes(parsed)
        return [None]
    observed = codes(error.args)
    return bool(observed) and all(code == "57P03" for code in observed)


def wait_ready() -> None:
    from c_runtime import NamedPg

    class ReadinessPg(NamedPg):
        # BoundPg only refreshes read timeouts when a workload budget exists.
        # Readiness instead shares one wall-clock deadline across all nodes.
        def read(self, count: int) -> bytes:
            chunks = bytearray()
            while len(chunks) < count:
                self.sock.settimeout(self.io_timeout())
                chunk = self.sock.recv(count - len(chunks))
                self.io_timeout()
                if not chunk:
                    raise EOFError("PostgreSQL closed connection")
                chunks.extend(chunk)
            return bytes(chunks)

        def send(self, sql: str) -> None:
            self.sock.settimeout(self.io_timeout())
            super().send(sql)
            self.io_timeout()

    deadline = time.monotonic() + 60

    def remaining(node: str) -> float:
        seconds = deadline - time.monotonic()
        if seconds <= 0:
            raise TimeoutError(f"210 {node} readiness timeout")
        return seconds

    unready = "primary"
    while True:
        try:
            guard(timeout=min(30, remaining(unready)))
        except subprocess.TimeoutExpired as error:
            raise TimeoutError(f"210 {unready} readiness timeout") from error
        remaining(unready)
        pending = []
        for node in SERVICES:
            remaining(unready)
            unready = node
            try:
                probe = subprocess.run(
                    ["docker", "exec", PROJECT + "-" + node + "-1", "pg_isready",
                     "-U", "postgres", "-d", "control" if node == "control" else "journal"],
                    check=False, capture_output=True, text=True, timeout=remaining(node))
            except subprocess.TimeoutExpired as error:
                raise TimeoutError(f"210 {node} readiness timeout") from error
            remaining(node)
            status = re.fullmatch(
                r"[^\r\n]+:[0-9]+ - (accepting connections|rejecting connections|no response)\n?",
                probe.stdout)
            expected = {0: "accepting connections", 1: "rejecting connections", 2: "no response"}
            if status is None or expected.get(probe.returncode) != status.group(1):
                raise RuntimeError(f"210 {node} pg_isready exited with code {probe.returncode}; "
                                   f"stderr={probe.stderr[:1000]!r}")
            if probe.returncode in (1, 2):
                pending.append(node)
        if not pending:
            try:
                unready = "primary"
                with ReadinessPg(deadline=deadline) as admin:
                    if admin.scalar("SELECT 1") != "1":
                        pending.append(unready)
                remaining(unready)
                if not pending:
                    unready = "standby"
                    with ReadinessPg(port=27433, deadline=deadline) as replica:
                        replay = replica.scalar("SELECT pg_last_wal_replay_lsn()::text WHERE pg_is_in_recovery()")
                        if not replay:
                            pending.append(unready)
                    remaining(unready)
            except (ConnectionError, EOFError):
                pending.append(unready)
            except TimeoutError:
                # Preserve the shared-deadline node diagnostic without
                # turning unrelated socket timeouts into retryable failures.
                remaining(unready)
                raise
            except RuntimeError as error:
                if not startup_pending(error):
                    raise
                pending.append(unready)
        if not pending:
            unready = "control"
            try:
                # Reuse c_config.sql's owned control connection parameters.
                # The wire client fixes its database to journal; psql failures
                # fail closed because stderr is not structured SQLSTATE data.
                value = call(["docker", "exec", PROJECT + "-control-1", "psql", "-X", "-At",
                              "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", "control",
                              "-c", "SELECT 1"], timeout=remaining(unready))
            except subprocess.TimeoutExpired as error:
                raise TimeoutError("210 control readiness timeout") from error
            except RuntimeError as error:
                raise RuntimeError("210 control SELECT 1 readiness failed") from error
            remaining(unready)
            if value.strip() != "1":
                raise RuntimeError("210 control SELECT 1 readiness returned unexpected result")
        if not pending:
            remaining(unready)
            return
        unready = pending[0]
        time.sleep(min(0.5, remaining(unready)))


def wrapper_prerequisites(admin: Any) -> dict[str, Any]:
    """Read-only prerequisites, never claim an absent future wrapper was called.

    The unchanged physical path installs the witness and checks its actual ACL
    and SECURITY DEFINER call. Preparation must leave that schema absent.
    """
    roles = admin.bound("SELECT rolname,rolcanlogin::text,rolsuper::text,"
                        "pg_has_role(rolname,'pg_read_server_files','member')::text,"
                        "has_function_privilege(rolname,'pg_catalog.pg_stat_file(text,boolean)','EXECUTE')::text "
                        "FROM pg_roles WHERE rolname IN "
                        "('journal_owner','journal_maint','ingest_writer','worker_reader','unrelated') ORDER BY 1", [])
    if (len(roles) != 5 or any(row[2:4] != ["false", "false"] for row in roles)
            or any(row[4] != "false" for row in roles if row[0] != "journal_owner")
            or next(row[1] for row in roles if row[0] == "journal_owner") != "false"):
        raise ValueError("read-only witness role/direct-stat isolation mismatch")
    size = admin.scalar("SELECT size::text FROM pg_catalog.pg_stat_file('PG_VERSION',true)")
    if not size or int(size) <= 0:
        raise ValueError("admin PG_VERSION stat unreadable")
    from c_runtime import NamedPg
    with NamedPg("journal_maint") as maint:
        denial = maint.query("SELECT pg_catalog.pg_stat_file('PG_VERSION',true)")
    if not denial.get("errors") or denial["errors"][0].get("C") != "42501":
        raise ValueError("journal_maint direct pg_stat_file not denied")
    return {"status": "PASS", "mode": "read-only prerequisites; no DDL", "roles": roles,
            "admin_stat_size": size, "direct_stat": "42501", "wrapper_executed": False,
            "wrapper_check": "deferred to unchanged c_readback.install/permissions during physical",
            "wrapper_source_sha256": sha(ROOT / "c_readback.py")}


def live_checks(*, full: bool) -> dict[str, Any]:
    from c_freeze_v4 import show_writers, binary_sessions, seed_metadata, fixtures, full_hash
    from runtime import wait_sync
    from c_config import inspect, LOG_SETTINGS
    checks: dict[str, Any] = {}
    for name, check in (("show", show_writers), ("binary_sessions", binary_sessions),
                        ("seed_metadata", seed_metadata), ("fixtures", fixtures)):
        guard()
        checks[name] = check()
        if checks[name].get("status", "PASS" if name == "seed_metadata" else "MISSING") != "PASS":
            raise ValueError(name + ": non-PASS prerequisite")
    checks["replication"] = wait_sync()
    # fixtures() above owns the original journal_c210/witness target predicates.
    checks["logs"] = {node: inspect(node) for node in SERVICES}
    for node, settings in checks["logs"].items():
        actual = {name: value for name, value, _ in settings}
        if (any(actual.get(name) != value for name, value in LOG_SETTINGS.items())
                or any(value for name, value in actual.items() if name.endswith("preload_libraries"))
                or any(name.startswith("auto_explain.") for name in actual)):
            raise ValueError("closed-log prerequisite mismatch: " + node)
    if full:
        tables = {table: full_hash(table, order, Quiet()) for table, order in (
            ("dedup_event_key", "accepted_at,environment_id,source_class,event_id"),
            ("dedup_business_key", "accepted_at,environment_id,name,bk_tag,kid"))}
        combined = hashlib.sha256("".join(tables[key]["sha256"] for key in sorted(tables)).encode()).hexdigest()
        original = json.loads((ROOT / "results/stage1-20261113/seed-manifest.json").read_text())
        if combined != original["combined_sha256"]:
            raise ValueError("full seed hash differs")
        checks["full_seed"] = {"status": "PASS", "full_tables": tables, "combined_sha256": combined}
    return {"status": "PASS", "ddl_executed": False, **checks}
