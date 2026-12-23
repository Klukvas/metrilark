"""Fail-closed stage-2 entry point. Stage 1 never supplies physical/performance GO."""

from __future__ import annotations

import argparse
from dataclasses import asdict
import json
import os
from pathlib import Path
import subprocess
import threading
import time
from typing import Any

from classifier import Decision, Profile, classify, counters, experiment
from freeze import RESOURCES, SEED, plan, source_hashes, validate_budget
from runtime import PROJECT, ROOT, RUN, command, digest, disk_guard, owned, sql

MANIFEST = ROOT / "results/2-10c-stage1/preparation-freeze-v3-r2.json"


def verify(path: Path = MANIFEST) -> tuple[dict[str, Any], list[str]]:
    if not path.is_file():
        return {}, ["candidate C v3 freeze is absent; stage2 refused"]
    manifest = json.loads(path.read_text())
    problems = []
    candidate_c = manifest.get("schema_version") == 3
    if path == MANIFEST and not candidate_c:
        problems.append("candidate C requires freeze schema_version3")
    if candidate_c and manifest.get("candidate") != "C":
        problems.append("only candidate C is allowed")
    if manifest["source_sha256"] != source_hashes():
        problems.append("source/config hashes changed after freeze")
    for item in manifest["file_hashes"]:
        if Path(item).is_absolute() or ".." in Path(item).parts:
            problems.append("frozen file path escapes owned spike")
            continue
        target = ROOT / item
        if not target.is_file() or digest(target) != manifest["file_hashes"][item]:
            problems.append(f"missing/changed frozen file: {item}")
    validate_budget(plan())
    if manifest["phase_plan"] != [asdict(phase) for phase in plan()]:
        problems.append("phase plan changed")
    if manifest["resources"] != RESOURCES or manifest["seed"] != SEED:
        problems.append("seed/resource contract changed")
    physical_path = ROOT / manifest["physical_evidence"] if candidate_c else RUN / "physical-summary.json"
    physical = json.loads(physical_path.read_text()) if physical_path.is_file() else {"status": "NOT_RUN"}
    if physical["status"] != "PASS" or not physical.get("timed_load_allowed"):
        problems.append("physical healthy-boundary proof is ADR_REVIEW_REQUIRED")
    if manifest["status"] != "FROZEN_BEFORE_PERFORMANCE":
        problems.append(
            "preparation snapshot is BLOCKED; not a performance authorization"
        )
    if candidate_c:
        required = ("equivalence", "diagnostics", "physical-summary", "physical-assessment-v2", "clock-coverage-assessment",
                    "writer-sessions", "full-seed-reverified", "closed-log-config")
        if any(manifest.get("evidence_status", {}).get(name) != "PASS" for name in required):
            problems.append("candidate C mandatory stage1 evidence is not all PASS")
        if not manifest.get("ready_for_stage2"):
            problems.append("candidate C stage1 did not declare readiness")
        if not physical.get("authoritative") or not physical.get("clock_continuity_proven"):
            problems.append("authoritative physical/continuous-clock acceptance missing")
        clock_path = ROOT / manifest.get("clock_evidence", "results/2-10c-stage1/clock-coverage-assessment.json")
        clock_evidence = json.loads(clock_path.read_text()) if clock_path.is_file() else {}
        if clock_evidence.get("status") != "PASS":
            problems.append("CLOCK_CONTINUITY_NOT_PROVEN")
        eligibility = manifest.get("seed_eligibility", {})
        if eligibility.get("status") != "PASS" or time.time_ns() // 1000 > eligibility.get("latest_permitted_received_utc_us", 0):
            problems.append("frozen eligible seed suffix expired/unproven")
        if manifest.get("name_groups_per_packet") != 1:
            problems.append("frozen generator name-group contract mismatch")
        required_fields = ("binary_sha256", "binary_path", "binary_build_inputs_sha256",
                           "full_seed_sha256", "effective_config", "docker_effective_cpu_mem",
                           "writer_roster_id", "writer_roster_evidence", "bind_contract",
                           "stats_before_data_sha256", "seed_inventory_sha256", "clock_evidence")
        if any(not manifest.get(name) for name in required_fields):
            problems.append("candidate C v3 mandatory freeze fields missing")
        if not {"sql/event_c.sql", "sql/business_c.sql", "src/main.rs", "src/timestamp.rs"}.issubset(manifest["source_sha256"]):
            problems.append("candidate C SQL/binary source hashes missing")
        binary_path = manifest.get("binary_path")
        if binary_path and manifest["file_hashes"].get(binary_path) != manifest.get("binary_sha256"):
            problems.append("release binary not bound by frozen file hash")
        bind_contract = manifest.get("bind_contract", {})
        if (bind_contract.get("event_group") != ["environment_id", "source_class"]
                or bind_contract.get("business_group") != ["environment_id", "name"]
                or bind_contract.get("all_live_kid_tags") is not True
                or bind_contract.get("stored_kid_predicate") is not False):
            problems.append("candidate C group/kid bind contract changed")
    if not candidate_c and not manifest.get("independent_physical_review_id"):
        problems.append("independent native physical review missing")
    if not candidate_c and not manifest.get("performance_go_id"):
        problems.append("stage2 performance GO missing")
    return manifest, problems


def snapshot() -> dict[str, Any]:
    return {
        "utc_us": time.time_ns() // 1000,
        "monotonic_us": time.monotonic_ns() // 1000,
        "wal_checkpoint_activity": sql(
            "SELECT json_build_object('wal',(SELECT row_to_json(w) FROM pg_stat_wal w),'io',(SELECT json_agg(row_to_json(io)) FROM pg_stat_io io),'checkpointer',(SELECT row_to_json(c) FROM pg_stat_checkpointer c),'background',(SELECT json_agg(row_to_json(a)) FROM (SELECT pid,backend_start,state,wait_event_type,wait_event,application_name,query FROM pg_stat_activity WHERE pid<>pg_backend_pid()) a))"
        ),
        "docker": command(
            [
                "docker",
                "stats",
                "--no-stream",
                "--format",
                "{{json .}}",
                owned("primary"),
                owned("standby"),
                owned("control"),
            ]
        ),
        "cgroup_cpu_io_counters": {
            node: command(["docker", "exec", owned(node), "cat", "/sys/fs/cgroup/cpu.stat", "/sys/fs/cgroup/io.stat"])
            for node in ("primary", "standby", "control")
        },
    }


def monitor(path: Path, stopped: threading.Event) -> None:
    with path.open("x") as target:
        while not stopped.is_set():
            try:
                value = snapshot()
            except (OSError, subprocess.SubprocessError, RuntimeError, ValueError) as error:
                value = {"monitor_error": str(error), "utc_us": time.time_ns() // 1000}
            target.write(json.dumps(value) + "\n")
            target.flush()
            stopped.wait(1)


def read_vectors(path: Path) -> tuple[list[dict[str, Any]], list[str]]:
    values: list[dict[str, Any]] = []
    failures = []
    for index, line in enumerate(path.read_text().splitlines(), 1):
        try:
            value = json.loads(line)
            if not isinstance(value, dict):
                raise ValueError("not an object")
            values.append(value)
        except (ValueError, TypeError) as error:
            failures.append(f"{path.name}:{index}: {error}: {line[:200]}")
    return values, failures


def profile(manifest: dict[str, Any], phase: Any, ordinal: int) -> tuple[Any, list[dict[str, Any]]]:
    # All failure paths retain raw bytes and an exclusive adjacent summary.
    _, problems = verify()
    if problems:
        raise RuntimeError("; ".join(problems))
    from c_runtime import gate
    gate("C-stage2-" + phase.run_id)
    disk_guard()
    folder = ROOT / "results" / phase.run_id
    folder.mkdir(parents=True, exist_ok=True)
    raw = folder / "raw"
    raw.mkdir(exist_ok=True)
    stop = threading.Event()
    watcher = threading.Thread(target=monitor, args=(raw / "monitor.jsonl", stop), daemon=True)
    watcher.start()
    launcher_errors: list[str] = []
    returncode = None
    try:
        with (raw / "requests.jsonl").open("x") as out, (raw / "drain-errors.jsonl").open("x") as err:
            try:
                completed = subprocess.run(
                    [str(ROOT / manifest["binary_path"]),
                     "postgres://ingest_writer@127.0.0.1:27432/journal",
                     str(phase.batch), str(phase.seconds), phase.run_id, manifest["freeze_id"],
                     manifest["writer_roster_id"], phase.phase, str(ordinal)],
                    env={**os.environ, "JOURNAL_CAPACITY_FROZEN_GATE": "VERIFIED_BY_RUN_FROZEN",
                         "JOURNAL_CAPACITY_MIN_EXISTING_SLOT": str(manifest["seed_eligibility"]["minimum_existing_slot"])},
                    stdout=out, stderr=err, timeout=phase.seconds + 35, check=False)
                returncode = completed.returncode
                if returncode:
                    launcher_errors.append(f"binary exited {returncode}")
            except (OSError, subprocess.SubprocessError) as error:
                launcher_errors.append(repr(error))
    finally:
        stop.set()
        watcher.join(timeout=35)
        if watcher.is_alive():
            launcher_errors.append("monitor failed to drain within35s")
    rows, parse_errors = read_vectors(raw / "requests.jsonl")
    controls, control_errors = read_vectors(raw / "drain-errors.jsonl")
    launcher_errors += parse_errors + control_errors
    sessions = [row for row in controls if row.get("type") == "writer_session"]
    expected_settings = ["0", "8s", "2s", "force_custom_plan", "on", "off", "UTC", "read committed"]
    if (len({row.get("pid") for row in sessions}) < 48
            or any(row.get("settings") != expected_settings for row in sessions)):
        launcher_errors.append("writer session settings/roster mismatch")
    drains = [row for row in controls if row.get("type") == "drain"]
    if len(drains) != 1:
        launcher_errors.append("missing/duplicate complete drain record")
    summary: dict[str, Any] = {"expected_scheduled_events": phase.seconds * 1000,
                               "expected_scheduled_requests": phase.seconds * 1000 // phase.batch,
                               "actual_request_vectors": len(rows), "offered_eps": 1000,
                               "launcher_returncode": returncode}
    decision = Decision("INCOMPLETE", tuple(launcher_errors))
    if not launcher_errors:
        drain = drains[0]
        try:
            summary = {**summary, **counters(rows), "scheduled_events": phase.seconds * 1000,
                       "scheduled_requests": phase.seconds * 1000 // phase.batch,
                       "offered_end_us": drain["offered_end_us"], "drain_end_us": drain["drain_end_us"]}
            decision = classify(rows, Profile(phase.run_id, manifest["freeze_id"], manifest["writer_roster_id"],
                                              phase.batch, phase.seconds, phase.phase), summary)
        except (KeyError, TypeError, ValueError) as error:
            launcher_errors.append("invalid request/drain evidence: " + str(error))
            decision = Decision("INCOMPLETE", tuple(launcher_errors))
    monitor_path = raw / "monitor.jsonl"
    if monitor_path.is_file():
        telemetry, telemetry_errors = read_vectors(monitor_path)
    else:
        telemetry, telemetry_errors = [], ["monitor file absent"]
    if not telemetry or telemetry_errors or any("monitor_error" in item for item in telemetry):
        decision = Decision("INCOMPLETE", decision.reasons + ("CPU/IO/WAL/checkpoint/background evidence incomplete",))
    elif not launcher_errors:
        drain = drains[0]
        if (telemetry[0]["utc_us"] > drain["utc_start_us"] + 5_000_000
                or telemetry[-1]["utc_us"] < drain["utc_end_us"] - 5_000_000
                or any(right["utc_us"] - left["utc_us"] > 5_000_000 for left, right in zip(telemetry, telemetry[1:]))):
            decision = Decision("INCOMPLETE", decision.reasons + ("telemetry coverage/gap exceeds5s",))
    with (folder / "summary.json").open("x") as target:
        json.dump({"summary": summary, "decision": asdict(decision), "launcher_errors": launcher_errors,
                   "telemetry_errors": telemetry_errors,
                   "raw_sha256": {file.name: digest(file) for file in raw.iterdir() if file.is_file()}}, target, indent=2)
        target.write("\n")
    return decision, rows


def require_container_memory(manifest: dict[str, Any]) -> None:
    """Read actual owned-container limits; global VM memory is a separate envelope."""
    required = {node: RESOURCES[node + "_memory_bytes"]
                for node in ("primary", "standby", "control")}
    frozen = manifest.get("effective_container_memory")
    if (not isinstance(frozen, dict) or set(frozen) != set(required)
            or any(type(frozen[node]) is not int or frozen[node] != limit
                   for node, limit in required.items())):
        raise RuntimeError("INCOMPLETE: frozen per-container memory evidence missing/mismatched")
    for node, limit in required.items():
        try:
            identifier = owned(node)
            inspected = json.loads(command(["docker", "inspect", identifier]))
            if not isinstance(inspected, list) or len(inspected) != 1:
                raise ValueError("expected exactly one container")
            info = inspected[0]
            labels = info["Config"]["Labels"]
            if (info["Id"] != identifier
                    or labels.get("com.docker.compose.project") != PROJECT
                    or labels.get("com.docker.compose.service") != node
                    or labels.get("metrilark.spike.owner") != "journal-210"):
                raise ValueError("owned container identity mismatch")
            actual = info["HostConfig"]["Memory"]
            if type(actual) is not int or actual != frozen[node] or actual != limit:
                raise ValueError("HostConfig.Memory differs from frozen/required limits")
        except (OSError, subprocess.SubprocessError, RuntimeError, KeyError, TypeError, ValueError) as error:
            raise RuntimeError(f"INCOMPLETE: {node} container memory/identity evidence: {error}") from error


def live_preflight(manifest: dict[str, Any]) -> None:
    """Revalidate live baseline/config before creating the sole performance marker."""
    from c_freeze import seed_metadata
    from c_runtime import gate
    from seed import full_hash
    gate("C-stage2-live-baseline-preflight")
    latest = manifest["seed_eligibility"]["latest_permitted_received_utc_us"]
    if time.time_ns() // 1000 + (3300 + 450) * 1_000_000 > latest:
        raise RuntimeError("INCOMPLETE: frozen duplicate suffix cannot cover entire experiment+drains")
    seed_metadata()
    saved = json.loads((ROOT / "results/2-10c-stage1/full-seed-reverified.json").read_text())
    for table, order in (("dedup_event_key", "accepted_at,environment_id,source_class,event_id"),
                         ("dedup_business_key", "accepted_at,environment_id,name,bk_tag,kid")):
        if full_hash(table, order)["sha256"] != saved["full_tables"][table]["sha256"]:
            raise RuntimeError("INCOMPLETE: live full seed changed")
    if command(["docker", "info", "--format", "{{.NCPU}} {{.MemTotal}}"]).strip() != manifest["docker_effective_cpu_mem"]:
        raise RuntimeError("INCOMPLETE: Docker resource envelope changed")
    for node, port in (("primary", 27432), ("standby", 27433)):
        from c_runtime import NamedPg
        with NamedPg(port=port) as connection:
            names = [row[0] for row in manifest["effective_config"][node]]
            from diagnose_c import array
            observed = connection.bound("SELECT name,setting,unit FROM pg_settings WHERE name=ANY($1::text[]) ORDER BY name", [array(names)])
        if observed != manifest["effective_config"][node]:
            raise RuntimeError("INCOMPLETE: PostgreSQL config changed")
    from c_config import inspect
    if inspect("control") != manifest["effective_config"]["control"]:
        raise RuntimeError("INCOMPLETE: control logging config changed")
    # Last resource read before the caller creates PERFORMANCE_STARTED; never mutate
    # container limits to make the current runtime match the frozen observation.
    require_container_memory(manifest)
    if time.time_ns() // 1000 + (3300 + 450) * 1_000_000 > latest:
        raise RuntimeError("INCOMPLETE: frozen seed launch window expired during live verification")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--execute-stage2", action="store_true")
    parser.add_argument("candidate", choices=("C",), nargs="?", default="C")
    arguments = parser.parse_args()
    try:
        manifest, problems = verify()
    except (OSError, KeyError, TypeError, ValueError) as error:
        manifest, problems = {}, ["invalid candidate C freeze: " + str(error)]
    print(
        json.dumps(
            {
                "status": "BLOCKED" if problems else "VERIFIED",
                "problems": problems,
                "target": "PRELIMINARY, O-7 unconfirmed in stage1",
                "total_offered_seconds_cap": 3300,
            },
            indent=2,
        )
    )
    if problems:
        return 2
    if not arguments.execute_stage2:
        return 0
    try:
        live_preflight(manifest)
    except (OSError, subprocess.SubprocessError, RuntimeError, KeyError, TypeError, ValueError) as error:
        print(json.dumps({"status": "INCOMPLETE", "reason": str(error), "performance_started": False}))
        return 2
    # Only an explicit later --execute-stage2 request may reach here. One exclusive marker prevents all baseline reruns.
    marker = ROOT / "results" / "PERFORMANCE_STARTED.json"
    with marker.open("x") as target:
        target.write(
            json.dumps(
                {"freeze_id": manifest["freeze_id"], "utc_us": time.time_ns() // 1000}
            )
        )
    decisions = {}
    ordinal = 100_000_000
    for batch in (1, 10, 100):
        phases = [phase for phase in plan() if phase.batch == batch]
        baseline = None
        repeats = []
        for phase in phases:
            if phase.phase.startswith("repeat") and (
                baseline is None
                or baseline.status != "PASS"
                or not baseline.repeat_required
            ):
                continue
            decision, rows = profile(manifest, phase, ordinal)
            ordinal += 1_000_000
            if phase.phase == "warmup" and decision.status != "PASS":
                print(
                    json.dumps(
                        {
                            "status": decision.status,
                            "reason": "warmup terminal failure; no retry",
                            "decision": asdict(decision),
                        }
                    )
                )
                return 1
            if phase.phase != "warmup" and decision.status != "PASS":
                print(
                    json.dumps(
                        {
                            "status": decision.status,
                            "reason": "terminal profile; no retry or further load",
                            "decision": asdict(decision),
                        }
                    )
                )
                return 1
            if phase.phase == "measured":
                baseline = decision
            elif phase.phase.startswith("repeat"):
                repeats.append(decision)
        decisions[batch] = (baseline, repeats)
    result = experiment(decisions)
    print(json.dumps(asdict(result)))
    return 0 if result.status == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
