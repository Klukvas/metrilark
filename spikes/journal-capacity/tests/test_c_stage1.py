"""Regression controls for C's physical classifier and refusal/durable failure paths."""
from __future__ import annotations

from dataclasses import asdict
import json
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import c_readback
import c_runtime
from freeze import RESOURCES, SEED, plan
import run_frozen


def witness(size: int | None, blocks: int = 0) -> tuple[list, list, dict]:
    objects = [{"path": "base/1/2", "main_path": "base/1/2", "kind": "r"}]
    observation = {"path": "base/1/2", "kind": "r", "errno": "ENOENT" if size is None else None,
                   "st_size": size, "st_blocks": None if size is None else blocks}
    observed = [{**observation, "files": [] if size is None else [
        {"path": "base/1/2", "st_size": size, "st_blocks": blocks}]}]
    # pg_stat_file exposes size only; allocated blocks come from native stat.
    sql = {"rows": [{**observation, "st_blocks": None}]}
    return objects, observed, sql


@pytest.mark.parametrize("size,blocks,standby,expected", [
    (None, 0, False, "PASS"), (None, 0, True, "PASS"), (0, 0, False, "PASS"),
    (0, 8, False, "FAIL"), (0, 0, True, "FAIL"), (8192, 16, False, "FAIL"),
])
def test_only_primary_zero_main_with_no_blocks_is_tombstone(size, blocks, standby, expected) -> None:
    objects, observed, sql = witness(size, blocks)
    assert c_readback.classify(objects, observed, sql, True, standby=standby)["status"] == expected


@pytest.mark.parametrize("sql_size,native_size,native_blocks,expected", [
    (0, 0, 0, "PASS"),
    (8192, 0, 0, "FAIL"), (0, 8192, 16, "FAIL"), (0, 0, 8, "FAIL"),
    (None, 0, 0, "INCOMPLETE"), (0, None, 0, "INCOMPLETE"),
    (None, 8192, 16, "FAIL"), (8192, None, 0, "FAIL"),
    (None, 0, 8, "FAIL"), (8192, 16384, 32, "FAIL"),
])
def test_tombstone_requires_agreeing_sql_size_and_native_stat(
        sql_size, native_size, native_blocks, expected) -> None:
    objects, observed, _ = witness(native_size, native_blocks)
    _, _, sql = witness(sql_size)
    result = c_readback.classify(objects, observed, sql, True, standby=False)
    assert result["status"] == expected, result
    if sql_size != native_size and expected == "INCOMPLETE":
        assert any("disagree" in reason for reason in result["incomplete"])


@pytest.mark.parametrize("blocks", [0, 8, -1, False, "0"])
def test_sql_blocks_must_be_null(blocks) -> None:
    objects, observed, sql = witness(0)
    sql = {"rows": [{**sql["rows"][0], "st_blocks": blocks}]}
    assert c_readback.classify(objects, observed, sql, True, standby=False)["status"] == "INCOMPLETE"


@pytest.mark.parametrize("blocks", [None, -1, False, "0"])
def test_native_blocks_must_be_nonnegative_integer(blocks) -> None:
    objects, observed, sql = witness(0, blocks)
    assert c_readback.classify(objects, observed, sql, True, standby=False)["status"] == "INCOMPLETE"


@pytest.mark.parametrize("size", [None, -1, False, "0"])
def test_existing_sql_file_requires_nonnegative_integer_size(size) -> None:
    objects, observed, sql = witness(0)
    sql = {"rows": [{**sql["rows"][0], "st_size": size}]}
    assert c_readback.classify(objects, observed, sql, True, standby=False)["status"] == "INCOMPLETE"


@pytest.mark.parametrize("suffix", ["_fsm", "_vm", "_init", ".1"])
def test_zero_fork_or_later_segment_is_not_a_tombstone(suffix) -> None:
    objects, observed, sql = witness(0)
    path = objects[0]["path"] + suffix
    objects = [{**objects[0], "path": path}]
    observed = [{**observed[0], "path": path,
                 "files": [{**observed[0]["files"][0], "path": path}]}]
    sql = {"rows": [{**sql["rows"][0], "path": path}]}
    assert c_readback.classify(objects, observed, sql, True, standby=False)["status"] == "FAIL"


def test_missing_inventory_and_detach_without_drop_cannot_pass() -> None:
    objects, observed, sql = witness(None)
    assert c_readback.classify([], [], {"rows": []}, True, standby=False)["status"] == "FAIL"
    assert c_readback.classify(objects, observed, sql, False, standby=False)["status"] == "FAIL"
    assert c_readback.classify(objects, [], sql, True, standby=False)["status"] == "INCOMPLETE"


@pytest.mark.parametrize("stderr,returncode", [
    ('{"type":"writer_session","pid":100,"settings":["wrong"]}\nINCOMPLETE writer settings mismatch\n', 1),
    ("unexpected process failure\n", 7),
    ('{"type":"writer_session","pid":100,"settings":[]}\n', 0),
])
def test_startup_mismatch_nonzero_or_missing_drain_retains_incomplete_summary(tmp_path, monkeypatch, stderr, returncode) -> None:
    monkeypatch.setattr(run_frozen, "ROOT", tmp_path)
    monkeypatch.setattr(run_frozen, "verify", lambda: ({}, []))
    monkeypatch.setattr(c_runtime, "gate", lambda label: [])
    monkeypatch.setattr(run_frozen, "disk_guard", lambda: 10**12)

    def monitor(path: Path, stopped) -> None:
        path.write_text('{"utc_us":1,"monotonic_us":1}\n')

    def launch(arguments, **kwargs):
        kwargs["stderr"].write(stderr)
        return subprocess.CompletedProcess(arguments, returncode)

    monkeypatch.setattr(run_frozen, "monitor", monitor)
    monkeypatch.setattr(run_frozen.subprocess, "run", launch)
    phase = SimpleNamespace(run_id="fake-only-no-stage2", batch=1, seconds=60, phase="measured")
    manifest = {"binary_path": "does-not-execute", "freeze_id": "test", "writer_roster_id": "test",
                "seed_eligibility": {"minimum_existing_slot": 1}}
    decision, rows = run_frozen.profile(manifest, phase, 0)
    assert decision.status == "INCOMPLETE" and rows == []
    folder = tmp_path / "results" / phase.run_id
    summary = json.loads((folder / "summary.json").read_text())
    assert summary["decision"]["status"] == "INCOMPLETE"
    assert summary["summary"]["actual_request_vectors"] == 0
    assert (folder / "raw/drain-errors.jsonl").read_text() == stderr
    assert set(summary["raw_sha256"]) == {"requests.jsonl", "drain-errors.jsonl", "monitor.jsonl"}


@pytest.mark.parametrize("current_source", ["frozen", "changed-after-freeze"])
def test_v3_blocked_missing_native_evidence_refuses_without_database(tmp_path, monkeypatch, current_source) -> None:
    monkeypatch.setattr(run_frozen, "ROOT", tmp_path)
    monkeypatch.setattr(run_frozen, "source_hashes", lambda: {"source": current_source})
    manifest = {"schema_version": 3, "candidate": "C", "source_sha256": {"source": "frozen"},
                "file_hashes": {}, "phase_plan": [asdict(phase) for phase in plan()],
                "resources": RESOURCES, "seed": SEED, "status": "PREPARED_BLOCKED",
                "ready_for_stage2": False, "physical_evidence": "missing-physical.json",
                "evidence_status": {}, "seed_eligibility": {"status": "NOT_RUN"},
                "name_groups_per_packet": 1, "owner_o7_confirmed": False}
    path = tmp_path / "freeze.json"
    path.write_text(json.dumps(manifest))
    observed, problems = run_frozen.verify(path)
    assert observed["candidate"] == "C"
    assert "candidate C mandatory stage1 evidence is not all PASS" in problems
    assert "preparation snapshot is BLOCKED; not a performance authorization" in problems
    assert ("source/config hashes changed after freeze" in problems) == (current_source != "frozen")
    assert not any("O-7" in problem for problem in problems)


def test_inner_pass_cannot_override_unproven_clock(tmp_path, monkeypatch) -> None:
    monkeypatch.setattr(run_frozen, "ROOT", tmp_path)
    monkeypatch.setattr(run_frozen, "source_hashes", lambda: {"source": "frozen"})
    (tmp_path / "inner.json").write_text(json.dumps({"status": "PASS", "timed_load_allowed": True}))
    (tmp_path / "clock.json").write_text(json.dumps({"status": "ADR_REVIEW_REQUIRED", "code": "CLOCK_CONTINUITY_NOT_PROVEN"}))
    evidence = {name: "PASS" for name in ("equivalence", "diagnostics", "physical-summary", "physical-final-validation", "physical-assessment-v2", "clock-coverage-assessment", "writer-sessions", "full-seed-reverified", "full-seed-postphysical", "closed-log-config")}
    manifest = {"schema_version": 3, "candidate": "C", "source_sha256": {"source": "frozen"},
                "file_hashes": {}, "phase_plan": [asdict(phase) for phase in plan()],
                "resources": RESOURCES, "seed": SEED, "status": "FROZEN_BEFORE_PERFORMANCE",
                "ready_for_stage2": True, "physical_evidence": "inner.json", "clock_evidence": "clock.json",
                "evidence_status": evidence, "seed_eligibility": {"status": "PASS", "latest_permitted_received_utc_us": 10**18},
                "name_groups_per_packet": 1}
    path = tmp_path / "freeze.json"
    path.write_text(json.dumps(manifest))
    _, problems = run_frozen.verify(path)
    assert "CLOCK_CONTINUITY_NOT_PROVEN" in problems
    assert "authoritative physical/continuous-clock acceptance missing" in problems


def test_current_native_aggregate_never_admits_endpoint_only_clock(monkeypatch) -> None:
    import c_lifecycle
    monkeypatch.setattr(c_lifecycle, "gate", lambda label: [])
    monkeypatch.setattr(c_lifecycle, "clock_probe", lambda: {"status": "OBSERVED", "offset_interval_us": [-100, 100]})
    monkeypatch.setattr(c_lifecycle, "node_clocks", lambda: [{"node": "primary", "host_before_us": 1000, "host_after_us": 1001, "node_utc_us": 1000}])
    captured = []
    monkeypatch.setattr(c_lifecycle, "save", lambda name, value: captured.append((name, value)))
    result = c_lifecycle.run()
    assert result["status"] == "ADR_REVIEW_REQUIRED" and result["timed_load_allowed"] is False
    assert any("CLOCK_CONTINUITY_NOT_PROVEN" in reason for reason in result["failures"])
    assert len(captured) == 1


@pytest.fixture
def matching_live_preflight(tmp_path, monkeypatch):
    """Only memory/identity evidence varies; every other live check matches freeze."""
    import c_config
    import c_freeze
    import seed
    monkeypatch.setattr(run_frozen, "ROOT", tmp_path)
    monkeypatch.setattr(c_runtime, "gate", lambda label: [])
    monkeypatch.setattr(c_freeze, "seed_metadata", lambda: {})
    monkeypatch.setattr(seed, "full_hash", lambda table, order: {"sha256": table})
    saved = tmp_path / "results/2-10c-stage1/full-seed-reverified.json"
    saved.parent.mkdir(parents=True)
    saved.write_text(json.dumps({"full_tables": {table: {"sha256": table}
                                                for table in ("dedup_event_key", "dedup_business_key")}}))
    limits = {node: RESOURCES[node + "_memory_bytes"] for node in ("primary", "standby", "control")}
    manifest = {"seed_eligibility": {"latest_permitted_received_utc_us": 10**18},
                "docker_effective_cpu_mem": "5 unchanged-VM-memory",
                "effective_config": {node: [["server_version_num", "180006", None]] for node in limits},
                "effective_container_memory": dict(limits)}
    runtime = {"limits": dict(limits), "missing": None, "foreign": None, "inspected": []}

    class Connection:
        def __init__(self, *, port):
            self.node = "primary" if port == 27432 else "standby"

        def __enter__(self):
            return self

        def __exit__(self, *_):
            return None

        def bound(self, *_):
            return manifest["effective_config"][self.node]

    def command(arguments):
        if arguments[:2] == ["docker", "info"]:
            return manifest["docker_effective_cpu_mem"]
        assert arguments[:2] == ["docker", "inspect"]
        node = arguments[2].removeprefix("owned-")
        runtime["inspected"].append(node)
        info = {"Id": "owned-" + node, "HostConfig": {"Memory": runtime["limits"][node]},
                "Config": {"Labels": {"com.docker.compose.project": run_frozen.PROJECT,
                                      "com.docker.compose.service": node,
                                      "metrilark.spike.owner": "journal-210"}}}
        if runtime["missing"] == node:
            del info["HostConfig"]["Memory"]
        if runtime["foreign"] == node:
            info["Config"]["Labels"]["com.docker.compose.service"] = "foreign"
        return json.dumps([info])

    monkeypatch.setattr(c_runtime, "NamedPg", Connection)
    monkeypatch.setattr(c_config, "inspect", lambda node: manifest["effective_config"][node])
    monkeypatch.setattr(run_frozen, "owned", lambda node: "owned-" + node)
    monkeypatch.setattr(run_frozen, "command", command)
    return manifest, runtime


def test_live_preflight_accepts_exact_all_three_frozen_limits(matching_live_preflight) -> None:
    manifest, runtime = matching_live_preflight
    run_frozen.live_preflight(manifest)
    assert runtime["inspected"] == ["primary", "standby", "control"]


@pytest.mark.parametrize("node", ["primary", "standby", "control"])
def test_live_preflight_rejects_changed_actual_container_limit(matching_live_preflight, node) -> None:
    manifest, runtime = matching_live_preflight
    runtime["limits"][node] = 8 * 1024**3
    with pytest.raises(RuntimeError, match="INCOMPLETE.*" + node):
        run_frozen.live_preflight(manifest)


@pytest.mark.parametrize("node", ["primary", "standby", "control"])
def test_live_preflight_rejects_frozen_limit_outside_resource_contract(matching_live_preflight, node) -> None:
    manifest, _ = matching_live_preflight
    manifest["effective_container_memory"][node] = 8 * 1024**3
    with pytest.raises(RuntimeError, match="INCOMPLETE.*frozen per-container"):
        run_frozen.live_preflight(manifest)


@pytest.mark.parametrize("node", ["primary", "standby", "control"])
def test_live_preflight_rejects_missing_frozen_container_observation(matching_live_preflight, node) -> None:
    manifest, _ = matching_live_preflight
    del manifest["effective_container_memory"][node]
    with pytest.raises(RuntimeError, match="INCOMPLETE.*frozen per-container"):
        run_frozen.live_preflight(manifest)


def test_live_preflight_rejects_absent_frozen_memory_evidence(matching_live_preflight) -> None:
    manifest, _ = matching_live_preflight
    del manifest["effective_container_memory"]
    with pytest.raises(RuntimeError, match="INCOMPLETE.*frozen per-container"):
        run_frozen.live_preflight(manifest)


@pytest.mark.parametrize("node", ["primary", "standby", "control"])
def test_live_preflight_rejects_missing_actual_memory_or_foreign_identity(matching_live_preflight, node) -> None:
    manifest, runtime = matching_live_preflight
    runtime["missing"] = node
    with pytest.raises(RuntimeError, match="INCOMPLETE.*" + node):
        run_frozen.live_preflight(manifest)
    runtime["missing"] = None
    runtime["foreign"] = node
    with pytest.raises(RuntimeError, match="INCOMPLETE.*" + node):
        run_frozen.live_preflight(manifest)
