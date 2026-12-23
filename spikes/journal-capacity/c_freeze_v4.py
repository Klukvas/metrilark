"""Read-only preparation for attempt 3; never performs the physical experiment."""
from __future__ import annotations

import ast
from contextlib import ExitStack
from dataclasses import asdict
import hashlib
import json
import os
from pathlib import Path
import selectors
import subprocess
import time
from typing import Any

import c_clock_classifier as classifier
import c_clock_monitor as monitor
import c_phase_rules as phases
from c_freeze import seed_metadata
from c_runtime import NamedPg, seed_base
from diagnose_c import COMPOSE, validate_saved_runtime
from freeze import RESOURCES, SEED, source_hashes
from runtime import ROOT, command, digest, owned

OUTPUT = ROOT / "results/2-10c-stage1"
MANIFEST = OUTPUT / "preparation-freeze-v4.json"
BUILD = "PATH=$HOME/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin:$PATH cargo build --release --locked --offline --manifest-path spikes/journal-capacity/Cargo.toml"


def save(name: str, value: Any) -> Path:
    path = OUTPUT / (name + ".json")
    with path.open("x") as target:
        json.dump(value, target, indent=2, sort_keys=True, ensure_ascii=False)
        target.write("\n")
    return path


class QuietWindow:
    def __init__(self) -> None:
        initial = OUTPUT / "freeze-v4-static-initial.json"
        started = json.loads(initial.read_text())["utc_ns"] / 1e9 if initial.exists() else time.time()
        self.deadline = time.monotonic() + max(0, 4 * 3600 - (time.time() - started))
        self.samples: list[dict[str, Any]] = []

    def busy(self) -> bool:
        names = command(["docker", "ps", "--format", "{{.Names}}"], timeout=10).splitlines()
        matches = [name for name in names if "metrilark-ci" in name]
        self.samples.append({"utc_ns": time.time_ns(), "ci": matches})
        return bool(matches)

    def wait(self) -> None:
        while self.busy():
            if time.monotonic() >= self.deadline:
                raise TimeoutError("BLOCKED_WAIT_CI: four-hour quiet-window deadline")
            for _ in range(3):
                print("WIP | role=executor | phase=verify | action=waiting for CI; polling every150s", flush=True)
                time.sleep(min(50, max(0, self.deadline - time.monotonic())))


def show_writers() -> dict[str, Any]:
    keys = ("jit", "plan_cache_mode", "TimeZone", "default_transaction_isolation")
    with ExitStack() as stack:
        sessions = [stack.enter_context(NamedPg("ingest_writer", application=f"c210-v4-show-{i:02}"))
                    for i in range(48)]
        rows = [{"writer": i, "pid": session.pid,
                 "show": {key: session.scalar("SHOW " + key) for key in keys}}
                for i, session in enumerate(sessions)]
    expected = dict(zip(keys, ("off", "force_custom_plan", "UTC", "read committed")))
    return {"status": "PASS" if len({row["pid"] for row in rows}) == 48
            and all(row["show"] == expected for row in rows) else "FAIL",
            "writer_sessions": rows, "workload_executed": False,
            "scope": "48 simultaneous ingest_writer connections; SHOW only, no SET"}


def binary_sessions() -> dict[str, Any]:
    result = subprocess.run([str(ROOT / "target/release/journal-spike"), "check-sessions",
                             "postgres://ingest_writer@127.0.0.1:27432/journal"],
                            env={**os.environ, "JOURNAL_CAPACITY_SEED_BASE_US": str(seed_base())},
                            capture_output=True, text=True, timeout=60)
    rows = [json.loads(line) for line in result.stderr.splitlines() if line.startswith("{")]
    writers = [row for row in rows if row.get("type") == "writer_session"]
    expected = ["0", "8s", "2s", "force_custom_plan", "on", "off", "UTC", "read committed"]
    passed = (result.returncode == 0 and len(writers) == 48
              and len({row["pid"] for row in writers}) == 48
              and all(row["settings"] == expected for row in writers)
              and len([row for row in rows if row.get("type") == "binary_bind_probe"]) == 6)
    return {"status": "PASS" if passed else "FAIL", "returncode": result.returncode,
            "stderr": result.stderr, "stdout": result.stdout, "workload_executed": False}


def full_hash(table: str, order: str, quiet: QuietWindow) -> dict[str, Any]:
    """Pause a streaming SELECT on CI arrival; discard its incomplete digest."""
    while True:
        quiet.wait()
        started = time.monotonic()
        process = subprocess.Popen(["docker", "exec", "-e", "PGAPPNAME=c210-v4-fullhash",
                                    owned("primary"), "psql", "-X", "-v", "ON_ERROR_STOP=1",
                                    "-U", "postgres", "-d", "journal", "-c",
                                    f"COPY (SELECT * FROM journal.{table} ORDER BY {order}) TO STDOUT WITH (FORMAT csv)"],
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        hasher, size, interrupted = hashlib.sha256(), 0, False
        checked = heartbeat = started
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(process.stdout, selectors.EVENT_READ)
                while True:
                    if time.monotonic() - checked >= 5:
                        checked = time.monotonic()
                        if quiet.busy():
                            with NamedPg(application="c210-v4-cancel") as admin:
                                admin.bound("SELECT pg_cancel_backend(pid)::text FROM pg_stat_activity WHERE application_name='c210-v4-fullhash'", [])
                            interrupted = True
                            break
                    if time.monotonic() - heartbeat >= 50:
                        heartbeat = time.monotonic()
                        print(f"WIP | role=executor | phase=verify | action=full hash {table} bytes={size}", flush=True)
                    if selector.select(timeout=1):
                        block = os.read(process.stdout.fileno(), 1024 * 1024)
                        if not block:
                            break
                        hasher.update(block)
                        size += len(block)
        finally:
            if process.poll() is None and interrupted:
                process.terminate()
            _, errors = process.communicate(timeout=30)
        if interrupted:
            continue
        if process.returncode:
            raise RuntimeError(errors.decode())
        return {"sha256": hasher.hexdigest(), "bytes": size, "seconds": time.monotonic() - started,
                "order": order, "format": "PostgreSQL COPY CSV, UTC", "coverage": "every row, every column; no sample"}


def fixtures() -> dict[str, Any]:
    # The unchanged launcher uses resume_prepared=False: CREATE targets must be absent.
    with NamedPg(application="c210-v4-fixture-readiness") as admin:
        targets = admin.bound("SELECT n.nspname,c.relname,c.relkind::text FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE (n.nspname='journal_c210' AND (c.relname IN ('writer_generation','retired_rows') OR c.relname LIKE 'physical_%')) OR n.nspname='journal_c210_witness' ORDER BY 1,2", [])
        schemas = admin.bound("SELECT nspname,nspowner::regrole::text FROM pg_namespace WHERE nspname IN ('journal','journal_c210','journal_c210_witness') ORDER BY 1", [])
        roles = admin.bound("SELECT rolname,rolcanlogin::text FROM pg_roles WHERE rolname IN ('journal_owner','journal_maint','ingest_writer','worker_reader','unrelated') ORDER BY 1", [])
        functions = admin.bound("SELECT to_regprocedure('journal.lock_keys(bigint[])')::text", [])
    reasons = (["unchanged launcher creates existing fixture/ACL objects; fresh setup would fail"]
               if targets or any(row[0] == "journal_c210_witness" for row in schemas) else [])
    if not any(row[0] == "journal_c210" for row in schemas) or len(roles) != 5 or not functions[0][0]:
        reasons.append("required schema/roles/lock helper absent")
    return {"status": "FAIL" if reasons else "PASS", "blockers": reasons,
            "existing_create_targets": targets, "schemas": schemas, "roles": roles, "lock_keys": functions,
            "setup_mode": "c_lifecycle.run(resume_prepared=False)", "ddl_executed": False}


def collect(quiet: QuietWindow) -> dict[str, Any]:
    quiet.wait()
    ids = command(COMPOSE + ["ps", "-aq"]).split()
    before = json.loads(command(["docker", "inspect", *ids]))
    validate_saved_runtime(before)
    # Starting a partially initialized standby could invoke pg_basebackup --checkpoint.
    standby = next(row for row in before if row["Config"]["Labels"]["com.docker.compose.service"] == "standby")
    volume = next(row["Name"] for row in standby["Mounts"] if row["Type"] == "volume")
    if not volume:
        raise RuntimeError("saved standby volume missing")
    command(["docker", "cp", standby["Id"] + ":/var/lib/postgresql/18/docker/PG_VERSION", "-"])
    quiet.wait()
    started = False
    evidence: dict[str, Any] = {"before": before}
    try:
        started = True
        evidence["start_stdout"] = command(COMPOSE + ["start"], timeout=60)
        deadline = time.monotonic() + 60
        while True:
            try:
                with NamedPg() as admin:
                    admin.scalar("SELECT 1")
                break
            except (OSError, EOFError):
                if time.monotonic() >= deadline:
                    raise
                time.sleep(1)
        for name, check in (("show", show_writers), ("binary_sessions", binary_sessions),
                            ("seed_metadata", seed_metadata), ("fixtures", fixtures)):
            quiet.wait()
            evidence[name] = check()
            save("freeze-v4-" + name, evidence[name])
        previous = json.loads((ROOT / "results/stage1-20261113/seed-manifest.json").read_text())
        tables = {table: full_hash(table, order, quiet) for table, order in (
            ("dedup_event_key", "accepted_at,environment_id,source_class,event_id"),
            ("dedup_business_key", "accepted_at,environment_id,name,bk_tag,kid"))}
        combined = hashlib.sha256("".join(tables[key]["sha256"] for key in sorted(tables)).encode()).hexdigest()
        evidence["full_seed"] = {"status": "PASS" if combined == previous["combined_sha256"] else "FAIL",
                                 "full_tables": tables, "combined_sha256": combined}
        save("freeze-v4-full-seed", evidence["full_seed"])
    except Exception as error:
        evidence["error"] = f"{type(error).__name__}: {error}"
    finally:
        if started:
            evidence["stop_stdout"] = command(COMPOSE + ["stop"], timeout=90)
        after = json.loads(command(["docker", "inspect", *ids]))
        evidence["after"] = after
        evidence["stopped_volumes_preserved"] = all(not row["State"]["Running"] for row in after) and {
            row["Id"]: row["Mounts"] for row in before} == {row["Id"]: row["Mounts"] for row in after}
    return evidence


def seal(live: dict[str, Any], quiet: QuietWindow) -> dict[str, Any]:
    binary = ROOT / "target/release/journal-spike"
    sources = source_hashes()
    decision = ast.get_docstring(ast.parse((ROOT / "c_physical_attempt3.py").read_text()), clean=False)
    blockers = [live["error"]] if live.get("error") else []
    for name in ("show", "binary_sessions", "fixtures", "full_seed"):
        if live.get(name, {}).get("status") != "PASS":
            blockers.append(name + ": " + json.dumps(live.get(name, {}).get("blockers", ["NOT_PASS"])))
    if not live.get("seed_metadata") or not live.get("stopped_volumes_preserved"):
        blockers.append("seed metadata or stopped/preserved-volume proof missing")
    evidence = {str(path.relative_to(ROOT)): digest(path) for path in OUTPUT.glob("freeze-v4-*.json")}
    evidence[str(binary.relative_to(ROOT))] = digest(binary)
    manifest = {"schema_version": 4, "candidate": "C", "purpose": "C_PHYSICAL_ATTEMPT3",
                "freeze_id": "journal210-C-stage1-20261114-v4", "frozen_utc_ns": time.time_ns(),
                "status": "PREPARED_BLOCKED" if blockers else "FROZEN_BEFORE_PHYSICAL_ATTEMPT3",
                "blockers": blockers, "ready_for_stage2": False, "stage2_executed": False,
                "physical_attempt3_executed": False, "source_sha256": sources, "file_hashes": evidence,
                "adr_sha256": digest(ROOT.parents[1] / "docs/adr/0001-durable-ingestion-log.md"),
                "harness_steps": list(phases.HARNESS_STEPS), "phase_rules": [asdict(rule) for rule in phases.RULES],
                "step_rules": phases.STEP_RULES, "bound_terms": phases.BOUND_TERMS,
                "orchestrator_decision_verbatim": decision,
                "orchestrator_decision_sha256": hashlib.sha256(decision.encode()).hexdigest(),
                "constants": json.loads(json.dumps({module.__name__: {key: value for key, value in vars(module).items()
                               if key.isupper() and isinstance(value, (str, int, tuple, dict))}
                              for module in (monitor, classifier)}, default=sorted)),
                "ntp": {"source": monitor.SOURCE, "method": monitor.METHOD, "live_probe": "NOT_RUN; monitor starts only in explicitly authorized physical run"},
                "deduplication_commit": "bb03047fcb8df256eb2f29d2801df9d3288f0194",
                "binary_path": str(binary.relative_to(ROOT)), "binary_sha256": digest(binary),
                "binary_build_command": BUILD,
                "binary_build_inputs_sha256": {key: value for key, value in sources.items() if key.startswith("src/") or key in ("Cargo.toml", "Cargo.lock")},
                "resources": RESOURCES, "seed": SEED, "name_groups_per_packet": 1,
                "name_group_evidence": "src/batch.rs uses purchase; src/main.rs bind_contract names1; no extra groups measured",
                "full_seed_sha256": live.get("full_seed", {}).get("combined_sha256"),
                "launch_authorization": "physical requires explicit --execute-physical-attempt3, exact sealed SHA, no metrilark-ci; stage2 not authorized"}
    save("preparation-freeze-v4", manifest)
    sha = digest(MANIFEST)
    with MANIFEST.with_suffix(".sha256").open("x") as target:
        target.write(sha + "  " + MANIFEST.name + "\n")
    return {"status": manifest["status"], "sealed_sha256": sha, "blockers": blockers}


if __name__ == "__main__":
    quiet = QuietWindow()
    save("freeze-v4-static", {"source_sha256": source_hashes(),
                             "binary_sha256": digest(ROOT / "target/release/journal-spike"),
                             "binary_build_command": BUILD, "utc_ns": time.time_ns()})
    try:
        live = collect(quiet)
    except Exception as error:
        live = {"error": f"{type(error).__name__}: {error}"}
    save("freeze-v4-runtime", live)
    save("freeze-v4-ci-gates", quiet.samples)
    print(json.dumps(seal(live, quiet)), flush=True)
