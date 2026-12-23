"""Candidate C v3 source/binary/live-seed freeze; readiness derives only from native evidence."""
from __future__ import annotations

from dataclasses import asdict
import hashlib
import json
import math
import os
import subprocess
import time
from typing import Any

from c_runtime import HOUR, MINUTE, OUTPUT, NamedPg, gate, now, save, seed_base, timestamp
from freeze import RESOURCES, SEED, plan, source_hashes, validate_budget
from runtime import ROOT, command, digest, owned
from seed import full_hash

REVISION = "v3-r2"


def seed_metadata() -> dict[str, Any]:
    with NamedPg(application="c210-full-seed-metadata") as admin:
        admin.sock.settimeout(120)
        definitions = admin.bound("SELECT c.oid::text,c.relname,c.relowner::regrole::text,c.relfilenode::text,c.relkind::text,pg_get_expr(c.relpartbound,c.oid) "
                                  "FROM pg_class c WHERE c.relnamespace='journal'::regnamespace ORDER BY c.oid", [])
        stats = admin.bound("SELECT c.oid::text,a.attnum::text,a.attname,a.attstattarget::text FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid WHERE c.relnamespace='journal'::regnamespace AND a.attnum>0 AND NOT a.attisdropped ORDER BY c.oid,a.attnum", [])
        forbidden = admin.bound("SELECT count(*)::text FROM pg_statistic s JOIN pg_attribute a ON (a.attrelid,a.attnum)=(s.starelid,s.staattnum) JOIN pg_class c ON c.oid=a.attrelid WHERE c.relnamespace='journal'::regnamespace AND a.atttypid IN ('text'::regtype,'bytea'::regtype)", [])
        counts = admin.bound("SELECT (SELECT count(*) FROM journal.dedup_event_key)::text,(SELECT count(*) FROM journal.dedup_business_key)::text,(SELECT count(*) FROM journal.bench_event)::text,(SELECT count(DISTINCT environment_id) FROM journal.dedup_event_key)::text,(SELECT count(DISTINCT organization_id) FROM journal.dedup_event_key)::text", [])
        assert counts == [["13824000", "4838400", "0", "400", "50"]]
        assert forbidden == [["0"]], forbidden
        assert sum(row[3] == "0" for row in stats) == 1358
    return {"definitions": definitions, "attributes_statistics_targets": stats,
            "sensitive_column_statistic_rows": forbidden, "counts": counts}


def full_seed(output_name: str = "full-seed-reverified") -> dict[str, Any]:
    previous = json.loads((ROOT / "results/stage1-20261113/seed-manifest.json").read_text())
    checks = {}
    for table, order in (("dedup_event_key", "accepted_at,environment_id,source_class,event_id"),
                         ("dedup_business_key", "accepted_at,environment_id,name,bk_tag,kid")):
        gate("C-full-seed-reverify-" + table)
        print("WIP | role=DEVELOPER | phase=verify | action=full streamed SHA256 " + table, flush=True)
        checks[table] = full_hash(table, order)
        assert checks[table]["sha256"] == previous["full_tables"][table]["sha256"]
    combined = hashlib.sha256("".join(checks[key]["sha256"] for key in sorted(checks)).encode()).hexdigest()
    assert combined == previous["combined_sha256"]
    result = {"status": "PASS", "full_tables": checks, "combined_sha256": combined,
              "historical_manifest": "results/stage1-20261113/seed-manifest.json"}
    save(output_name, result)
    return result


def sessions() -> dict[str, Any]:
    gate("C-Rust-48-session-read-only-check")
    binary = ROOT / "target/release/journal-spike"
    result = subprocess.run([str(binary), "check-sessions", "postgres://ingest_writer@127.0.0.1:27432/journal"],
                            capture_output=True, text=True, timeout=60, env={**os.environ, "JOURNAL_CAPACITY_SEED_BASE_US": str(seed_base())})
    rows = [json.loads(line) for line in result.stderr.splitlines() if line.startswith("{")]
    business_hits = [row for row in rows if row.get("type") == "real_business_hit_probe"]
    probes = [row for row in rows if row.get("type") == "binary_bind_probe"]
    rows = [row for row in rows if row.get("type") == "writer_session"]
    result_rows = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("{")]
    ok = (result.returncode == 0 and len(rows) == 48 and len(result_rows) == 1
          and len(set(result_rows[0]["unique_pids"])) == 48 and len(probes) == 6 and len(business_hits) == 1
          and all(row["settings"] == ["0", "8s", "2s", "force_custom_plan", "on", "off", "UTC", "read committed"] for row in rows))
    value = {"status": "PASS" if ok else "INCOMPLETE", "command": [str(binary), "check-sessions", "owned writer URL"],
             "returncode": result.returncode, "writer_sessions": rows, "binary_bind_probe": probes, "real_business_hit_probe": business_hits, "result": result_rows,
             "stderr_non_json": [line for line in result.stderr.splitlines() if not line.startswith("{")],
             "workload_executed": False}
    save("writer-sessions-v2", value)
    return value


def eligibility(frozen_utc: int) -> dict[str, Any]:
    # Original slot i maps to event ordinal 400*i+env and exact25ms spacing.
    # Reserve all3300 offered seconds + max15*30s drains +24h startup window (no offered-load budget increase).
    end = frozen_utc + (3300 + 450 + 86400) * 1_000_000
    minimum = max(0, math.ceil((end - seed_base()) / 10_000_000))
    assert minimum < 34560
    earliest = seed_base() - 96 * HOUR + minimum * 10_000_000
    latest_received = earliest + 96 * HOUR
    with NamedPg(application="c210-eligible-seed-proof") as admin:
        admin.sock.settimeout(120)
        rows = admin.bound("SELECT count(*)::text,count(DISTINCT environment_id)::text,min(accepted_at)::text,max(accepted_at)::text FROM journal.dedup_event_key WHERE accepted_at>=$1::timestamptz", [timestamp(earliest)])
    assert int(rows[0][0]) == (34560 - minimum) * 400 and rows[0][1] == "400"
    return {"status": "PASS", "minimum_existing_slot": minimum, "maximum_existing_slot_exclusive": 34560,
            "mapping": "ordinal=400*slot+env; accepted=seedbase-96h+ordinal*25000us",
            "eligible_inventory": rows, "earliest_accepted_utc_us": earliest,
            "latest_permitted_received_utc_us": latest_received,
            "latest_launch_utc_us": latest_received - (3300 + 450) * 1_000_000,
            "latest_launch_utc": timestamp(latest_received - (3300 + 450) * 1_000_000),
            "maximum_experiment_end_utc_us": end, "startup_reserve_us": 86_400_000_000,
            "scope": "deterministic eligible suffix only; original full corpus unchanged, 400env/50org,10% scheduled existing events; one name group; no capacity claim"}


def prepare() -> dict[str, Any]:
    validate_budget(plan())
    required = ("equivalence", "diagnostics", "physical-summary", "physical-assessment-v2", "clock-coverage-assessment",
                "writer-sessions", "full-seed-reverified", "closed-log-config")
    missing = [name for name in required if not (OUTPUT / ((name + "-v2" if name == "writer-sessions" else name) + ".json")).is_file()]
    if missing:
        return prepare_blocked("mandatory native evidence NOT_RUN: " + ", ".join(missing))
    evidence = {name: json.loads((OUTPUT / ((name + "-v2" if name == "writer-sessions" else name) + ".json")).read_text())
                for name in required}
    failures = [name + ":" + str(value.get("status")) for name, value in evidence.items() if value.get("status") != "PASS"]
    if failures:
        return prepare_blocked("; ".join(failures))
    frozen_utc = time.time_ns() // 1000
    eligible = eligibility(frozen_utc)
    binary = ROOT / "target/release/journal-spike"
    config = {}
    for node, port in (("primary", 27432), ("standby", 27433)):
        with NamedPg(port=port) as connection:
            config[node] = connection.bound("SELECT name,setting,unit FROM pg_settings WHERE name IN ('server_version_num','max_connections','max_locks_per_transaction','shared_buffers','work_mem','maintenance_work_mem','wal_level','wal_compression','max_wal_size','checkpoint_timeout','max_slot_wal_keep_size','archive_mode','max_prepared_transactions','hot_standby_feedback','synchronous_standby_names','fsync','jit','TimeZone','default_transaction_isolation','shared_preload_libraries','session_preload_libraries','local_preload_libraries') OR name LIKE 'log_%' OR name LIKE 'auto_explain.%' ORDER BY name", [])
    from c_config import inspect
    config["control"] = inspect("control")
    container_memory = {node: json.loads(command(["docker", "inspect", owned(node)]))[0]["HostConfig"]["Memory"] for node in ("primary", "standby", "control")}
    assert container_memory == {"primary": 3 * 1024**3, "standby": 1024**3, "control": 256 * 1024**2}
    files = {str(path.relative_to(ROOT)): digest(path) for path in OUTPUT.rglob("*") if path.is_file() and path.suffix in (".json", ".py") and "raw" not in path.parts and path.name != f"preparation-freeze-{REVISION}.json"}
    files[str(binary.relative_to(ROOT))] = digest(binary)
    manifest = {"schema_version": 3, "candidate": "C", "freeze_id": f"journal210-C-stage1-20261114-{REVISION}",
                "status": "PREPARED_BLOCKED" if failures else "FROZEN_BEFORE_PERFORMANCE",
                "ready_for_stage2": not failures, "stage2_executed": False,
                "target_notice": "PRELIMINARY offered1000EPS; O-7 unconfirmed; stage1 no timed workload",
                "frozen_utc_us": frozen_utc, "frozen_monotonic_us": now(),
                "source_sha256": source_hashes(), "file_hashes": files,
                "binary_path": str(binary.relative_to(ROOT)), "binary_sha256": digest(binary),
                "binary_build_command": "PATH=$HOME/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin:$PATH cargo build --release --locked --offline --manifest-path spikes/journal-capacity/Cargo.toml",
                "binary_build_inputs_sha256": {key: value for key, value in source_hashes().items() if key.startswith("src/") or key in ("Cargo.toml", "Cargo.lock")},
                "resources": RESOURCES, "seed": SEED, "full_seed_sha256": evidence["full-seed-reverified"]["combined_sha256"],
                "seed_eligibility": eligible, "effective_config": config,
                "stats_before_data_sha256": digest(ROOT / "results/stage1-20261113/stats-before-data.json"),
                "stats_before_data_evidence": "results/stage1-20261113/stats-before-data.json",
                "seed_inventory_sha256": digest(ROOT / "results/stage1-20261113/seed-manifest.json"), "effective_container_memory": container_memory,
                "docker_effective_cpu_mem": command(["docker", "info", "--format", "{{.NCPU}} {{.MemTotal}}"]).strip(),
                "phase_plan": [asdict(phase) for phase in plan()], "offered_seconds_max": 3300,
                "writer_roster_id": "C210-rust-48-session-check", "writer_roster_evidence": "results/2-10c-stage1/writer-sessions-v2.json",
                "physical_evidence": "results/2-10c-stage1/physical-assessment-v2.json",
                "clock_evidence": "results/2-10c-stage1/clock-coverage-assessment.json",
                "physical_inner_finite_facts": "results/2-10c-stage1/physical-summary.json",
                "historical_outer_validation": {"path": "results/2-10c-stage1/physical-final-validation.json", "status": "FAIL", "scope": "preserved obsolete log-phase classification; not a mandatory PASS gate"},
                "evidence_status": {name: value.get("status") for name, value in evidence.items()},
                "bind_contract": {"timestamps": "binary PostgreSQL timestamptz; signed integer UTC microseconds, inclusive received-W, strict received+1h", "event_group": ["environment_id", "source_class"], "business_group": ["environment_id", "name"], "all_live_kid_tags": True, "stored_kid_predicate": False},
                "name_groups_per_packet": 1, "name_group_limit": "generator uses purchase only; additional name-group cost not load-measured",
                "owner_o7_confirmed": False, "independent_classifier": "classifier.py, all requests, nearest-rank p95; no subsampling",
                "blockers": failures, "independent_physical_review_id": None,
                "performance_go_id": None, "launch_authorization": "stage2 requires explicit later user request; no timed load during stage1"}
    save("preparation-freeze-" + REVISION, manifest)
    return manifest


def prepare_blocked(reason: str, *, pending_postphysical: bool = False) -> dict[str, Any]:
    """No live DB assumed: preserve a reviewable v3 preparation after a genuine runtime block."""
    validate_budget(plan())
    binary = ROOT / "target/release/journal-spike"
    historical = json.loads((ROOT / "results/stage1-20261113/seed-manifest.json").read_text())
    evidence_status = {}
    for name in ("equivalence", "diagnostics", "physical-summary", "physical-assessment-v2", "clock-coverage-assessment", "writer-sessions", "full-seed-reverified", "closed-log-config"):
        path = OUTPUT / ((name + "-v2" if name == "writer-sessions" else name) + ".json")
        evidence_status[name] = json.loads(path.read_text()).get("status", "INCOMPLETE") if path.is_file() else "NOT_RUN"
    postphysical_path = OUTPUT / "full-seed-postphysical.json"
    waiter_path = OUTPUT / "postphysical-waiter-status.json"
    evidence_status["full-seed-postphysical"] = (json.loads(postphysical_path.read_text()).get("status", "INCOMPLETE")
                                                if postphysical_path.is_file() else "NOT_RUN")
    if waiter_path.is_file() and not postphysical_path.is_file():
        evidence_status["full-seed-postphysical"] = json.loads(waiter_path.read_text())["status"]
    if pending_postphysical and evidence_status["full-seed-postphysical"] == "NOT_RUN":
        evidence_status["full-seed-postphysical"] = "PENDING_CI"
    config_path = OUTPUT / "effective-config.json"
    observed = json.loads(config_path.read_text()) if config_path.is_file() else {}
    seed_file = next((OUTPUT / (name + ".json") for name in ("full-seed-postphysical", "full-seed-reverified") if (OUTPUT / (name + ".json")).is_file()), None)
    current_seed = json.loads(seed_file.read_text()) if seed_file else {}
    roster = OUTPUT / "writer-sessions-v2.json"
    files = {str(path.relative_to(ROOT)): digest(path) for path in OUTPUT.rglob("*") if path.is_file() and path.suffix in (".json", ".py") and "raw" not in path.parts and path.name != f"preparation-freeze-{REVISION}.json"}
    if binary.is_file():
        files[str(binary.relative_to(ROOT))] = digest(binary)
    for relative in ("results/stage1-20261113/seed-manifest.json", "results/stage1-20261113/stats-before-data.json"):
        files[relative] = digest(ROOT / relative)
    manifest = {"schema_version": 3, "candidate": "C", "freeze_id": f"journal210-C-stage1-20261114-{REVISION}",
                "status": "PREPARED_BLOCKED", "ready_for_stage2": False, "stage2_executed": False,
                "target_notice": "PRELIMINARY offered1000EPS; O-7 unconfirmed; no timed workload",
                "frozen_utc_us": time.time_ns() // 1000, "frozen_monotonic_us": now(),
                "source_sha256": source_hashes(), "file_hashes": files,
                "binary_path": str(binary.relative_to(ROOT)), "binary_sha256": digest(binary) if binary.is_file() else None,
                "binary_build_command": "PATH=$HOME/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin:$PATH cargo build --release --locked --offline --manifest-path spikes/journal-capacity/Cargo.toml",
                "binary_build_inputs_sha256": {key: value for key, value in source_hashes().items() if key.startswith("src/") or key in ("Cargo.toml", "Cargo.lock")},
                "resources": RESOURCES, "seed": SEED, "full_seed_sha256": current_seed.get("combined_sha256"),
                "fresh_seed_evidence": str(seed_file.relative_to(ROOT)) if seed_file else None,
                "postphysical_seed_at_snapshot": evidence_status["full-seed-postphysical"],
                "postphysical_seed_scope": "optional root strengthening; required fullseed reverify passed before physical; lost channel is neither PASS nor90min timeout",
                "stats_before_data_sha256": digest(ROOT / "results/stage1-20261113/stats-before-data.json"),
                "seed_inventory_sha256": digest(ROOT / "results/stage1-20261113/seed-manifest.json"),
                "historical_full_seed_sha256": historical["combined_sha256"],
                "historical_seed_provenance": "results/stage1-20261113/seed-manifest.json; historical only, not fresh C revalidation",
                "seed_eligibility": {"status": "NOT_RUN", "reason": "no performance-ready freeze while clock continuity unproven; eligible-suffix generator code unit-tested only"},
                "effective_config": observed.get("nodes"), "effective_container_memory": observed.get("container_memory"),
                "docker_effective_cpu_mem": observed.get("docker_effective_cpu_mem"),
                "configuration_source_hashes": {key: value for key, value in source_hashes().items() if key == "compose.yml" or key.startswith("sql/")},
                "phase_plan": [asdict(phase) for phase in plan()], "offered_seconds_max": 3300,
                "writer_roster_id": "C210-rust48-settings8" if roster.is_file() else None,
                "writer_roster_evidence": str(roster.relative_to(ROOT)) if roster.is_file() else None,
                "historical_outer_validation": {"path": "results/2-10c-stage1/physical-final-validation.json", "status": "FAIL", "scope": "immutable historical overconservative log-phase check; not a mandatory PASS gate"},
                "physical_evidence": "results/2-10c-stage1/physical-assessment-v2.json",
                "clock_evidence": "results/2-10c-stage1/clock-coverage-assessment.json",
                "evidence_status": evidence_status, "name_groups_per_packet": 1,
                "name_group_limit": "one purchase name group, additional groups not load-measured",
                "bind_contract": {"timestamps": "binary integer microseconds UTC timestamptz, lower inclusive/upper strict", "event_group": ["environment_id", "source_class"], "business_group": ["environment_id", "name"], "all_live_kid_tags": True, "stored_kid_predicate": False},
                "owner_o7_confirmed": False, "blockers": [reason],
                "independent_classifier": "classifier.py full vectors/nearest-rank; synthetic checks only",
                "independent_physical_review_id": None, "performance_go_id": None}
    save("preparation-freeze-" + REVISION, manifest)
    return manifest
