"""Synthetic-only attempt3 tests: no Docker, network, clock monitor or physical run."""
from __future__ import annotations

from copy import deepcopy
import hashlib
import io
import json
from pathlib import Path
import sys
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import c_clock_classifier as clocks
import c_clock_monitor as monitor
import c_clock_session
import c_phase_rules as phases
import c_physical_attempt3 as attempt

SECOND = clocks.SECOND
BASE = 1_700_000_000 * SECOND


@pytest.fixture(autouse=True)
def historical_adr(monkeypatch: pytest.MonkeyPatch) -> None:
    # 2-16 revised the live ADR; the closed spike retains its 9dadd538 contract.
    snapshot = Path(__file__).parent / "fixtures/adr-0001-3bis.md"
    assert hashlib.sha256(snapshot.read_bytes()).hexdigest() == (
        "f914c3ac43a37e5b299d811925b55fa1e5234172f05975a7dbb96c35fb7e96f8"
    ), "ADR-0001 snapshot must match the recorded 3-bis content (public-release text scrub; hash re-pinned)"
    monkeypatch.setattr(attempt, "ADR", snapshot)


def series(domain: str, duration: int = 3) -> list[dict]:
    samples = [{"type": "sample", "seq": n, "mono_ns": n * 50_000_000,
                "realtime_ns": BASE + n * 50_000_000, "read_span_ns": 1000}
               for n in range(duration * 20 + 1)]
    references = [{"type": "reference", "kind": kind, "mono_ns": tick,
                   "offset_ns": 0, "rtt_ns": 2_000_000, "peer": "192.0.2.1"}
                  for kind, tick in (("start", 10_000_000), ("end", duration * SECOND - 10_000_000))]
    middle = [{**references[0], "kind": "periodic", "mono_ns": tick * SECOND}
              for tick in range(60, duration, 60)]
    records = sorted(samples + references + middle, key=lambda r: r["mono_ns"])
    return [{"type": "meta", "domain": domain, "clock": "CLOCK_MONOTONIC_RAW",
             "period_ns": clocks.SAMPLE_PERIOD_NS, "source": clocks.NTP_SOURCE,
             "method": clocks.NTP_METHOD}, *records,
            {"type": "end", "samples": len(samples), "clean": True}]


@pytest.fixture
def evidence() -> dict:
    return {domain: series(domain) for domain in clocks.DOMAINS}


def classify(evidence: dict) -> dict:
    return clocks.classify_clocks(evidence, [BASE + SECOND], BASE + 2 * SECOND)


def test_clean_pass_is_pure_and_uses_both_domains(evidence) -> None:
    original = deepcopy(evidence)
    result = classify(evidence)
    assert result["status"] == "PASS" and evidence == original
    assert set(result["nodes"]) == set(clocks.DOMAINS)
    assert result["nodes"]["host"]["samples"] == 61
    assert result["nodes"]["host"]["max_offset_error_bound_ns"] == 1_000_000


@pytest.mark.parametrize("domain", list(clocks.DOMAINS))
@pytest.mark.parametrize("step_ns,expected", [(50_000_000, "PASS"), (51_000_000, "FAIL"), (-51_000_000, "FAIL")])
def test_step_threshold_in_either_domain(evidence, domain, step_ns, expected) -> None:
    for record in evidence[domain]:
        if record["type"] == "sample" and record["seq"] >= 30:
            record["realtime_ns"] += step_ns
    assert classify(evidence)["status"] == expected


@pytest.mark.parametrize("offset,rtt,expected", [
    (1_010_000_000, 0, "FAIL"), (-1_010_000_000, 0, "FAIL"),
    (999_000_000, 2_000_000, "PASS"), (999_000_000, 2_000_002, "FAIL"),
])
def test_offset_includes_rtt_uncertainty(evidence, offset, rtt, expected) -> None:
    ref = next(r for r in evidence["vm_primary"] if r["type"] == "reference")
    ref.update(offset_ns=offset, rtt_ns=rtt)
    # Isolate the exact RTT boundary from independent sample-read uncertainty.
    for row in evidence["vm_primary"]:
        if row["type"] == "sample":
            row["read_span_ns"] = 0
    assert clocks.classify_clocks(evidence, [BASE + 2 * SECOND], BASE + 2_500_000_000)["status"] == expected


@pytest.mark.parametrize("gap", [150_000_000, 1_100_000_000])
def test_sample_gap_is_incomplete_without_backfill(evidence, gap) -> None:
    for record in evidence["host"]:
        if record["type"] in ("sample", "reference") and record["mono_ns"] >= SECOND:
            record["mono_ns"] += gap
            if record["type"] == "sample":
                record["realtime_ns"] += gap
    result = classify(evidence)
    assert result["status"] == "INCOMPLETE" and not result["failures"]


def test_received_at_outside_either_monitor_fails(evidence) -> None:
    assert clocks.classify_clocks(evidence, [BASE - 1], BASE + SECOND)["status"] == "FAIL"


@pytest.mark.parametrize("kind", ["start", "end"])
def test_missing_start_or_final_reference_is_incomplete(evidence, kind) -> None:
    evidence["vm_primary"] = [r for r in evidence["vm_primary"] if not (r["type"] == "reference" and r["kind"] == kind)]
    assert classify(evidence)["status"] == "INCOMPLETE"


def test_reference_gap_over90s_is_incomplete() -> None:
    evidence = {domain: series(domain, 100) for domain in clocks.DOMAINS}
    evidence["host"] = [r for r in evidence["host"] if r.get("kind") != "periodic"]
    assert classify(evidence)["status"] == "INCOMPLETE"


@pytest.mark.parametrize("alter", [
    lambda rows: rows[2].update(unknown=1),
    lambda rows: rows.pop(),
    lambda rows: rows.insert(-1, {"type": "error", "message": "SNTP unavailable"}),
    lambda rows: rows[2].update(seq=999),
    lambda rows: rows[2].update(mono_ns=float("nan")),
    lambda rows: rows[0].update(clock="UNKNOWN_CLOCK"),
    lambda rows: rows[-1].update(clean=1),
])
def test_unexpected_evidence_never_passes(evidence, alter) -> None:
    alter(evidence["host"])
    assert classify(evidence)["status"] == "INCOMPLETE"


def test_monitor_must_end_after_standby(evidence) -> None:
    assert clocks.classify_clocks(evidence, [BASE + SECOND], BASE + 4 * SECOND)["status"] == "INCOMPLETE"


@pytest.mark.parametrize("bad_domain", list(clocks.DOMAINS))
@pytest.mark.parametrize("malformed", ["type", "sample", "reference", "extra_domain"])
def test_malformed_data_does_not_erase_a_valid_threshold_failure(evidence, bad_domain, malformed) -> None:
    # Exercise the other domain and later records within the malformed domain.
    for domain in clocks.DOMAINS:
        refs = [r for r in evidence[domain] if r["type"] == "reference"]
        refs[-1]["offset_ns"] = 1_010_000_000
    if malformed == "type":
        evidence[bad_domain].insert(1, {"type": []})
    elif malformed == "sample":
        next(r for r in evidence[bad_domain] if r["type"] == "sample")["seq"] = None
    elif malformed == "reference":
        next(r for r in evidence[bad_domain] if r["type"] == "reference")["rtt_ns"] = None
    else:
        evidence["unexpected"] = []
    result = classify(evidence)
    assert result["status"] == "FAIL" and result["incomplete"]
    assert sum("abs(offset)+RTT/2" in reason for reason in result["failures"]) == 3


@pytest.mark.parametrize("bad", [None, [], {"host": []}, {"host": [], "vm": [], "unknown": []}])
def test_unknown_top_level_input(bad) -> None:
    assert clocks.classify_clocks(bad, [1], 2)["status"] == "INCOMPLETE"


def timing() -> dict:
    start = 100 * phases.MINUTE_US
    return {"due_us": start, "round_start_us": start, "round_end_us": start + 10_000_000,
            "standby_end_us": start + 11_000_000, "round_deadline_us": start + 25 * phases.MINUTE_US,
            "leaf_deadlines_us": [start + 11 * phases.MINUTE_US, start + 22 * phases.MINUTE_US],
            "detach_waits_us": [1_000_000, 1_000_000],
            "detach_starts_us": [start + 1_000_000, start + 3_000_000],
            "detach_ends_us": [start + 2_000_000, start + 4_000_000],
            "first_detach_us": start + 1_000_000,
            "readers": [{"received_us": start - 61_000_000, "begin_us": start - 59_000_000,
                         "read_end_us": start - 51_000_000}],
            "drain_us": start + 500_000, "inventory_us": start + 5_000_000, "drop_us": start + 6_000_000,
            "short_us": 8_000_000}


def gating_steps(value=None) -> list[dict]:
    value = value or timing()
    start, end, standby = (value[k] for k in ("round_start_us", "round_end_us", "standby_end_us"))
    return [{"name": name, "start_us": begin, "end_us": finish, "ok": True, **extra}
            for name, begin, finish, extra in (
                ("preflight", value["due_us"] - 10, value["due_us"] - 1, {}),
                ("reader_drain", start, value["drain_us"], {}),
                ("final_inventory", value["detach_ends_us"][-1], value["inventory_us"], {}),
                ("primary_log", value["drop_us"], end, {}),
                ("standby_log", end, standby, {"replay_ge_commit": True}),
                ("post_drop_canary_scans", standby, standby + 1, {}))]


def test_citations_are_literal_adr_text_and_at_most15_words() -> None:
    lines = attempt.ADR.read_text().splitlines()
    for rule in phases.RULES:
        assert rule.quote in lines[rule.adr_line - 1], rule.name
        assert len(rule.quote.split()) <= 15, rule.name
    assert sum(minutes for _, minutes in phases.BOUND_TERMS) == 89
    assert len(phases.HARNESS_STEPS) == len(set(phases.HARNESS_STEPS))
    assert phases.__doc__ == attempt.__doc__
    assert "предложение v2 НЕ принято" in phases.__doc__


def test_resolved_plan_defaults_unlisted_to_short() -> None:
    assert phases.check_plan(phases.HARNESS_STEPS)["status"] == "PASS"
    assert phases.check_plan(("unforeseen_step",))["allocations"] == {"unforeseen_step": "short"}
    assert phases.check_plan(("duplicate", "duplicate"))["status"] == "INCOMPLETE"


def test_phase_clean_guard_regression_is_pure() -> None:
    value = timing()
    original = deepcopy(value)
    assert phases.check_phases(phases.HARNESS_STEPS, value)["status"] == "PASS"
    assert value == original  # READ at due−51s is valid; guard starts due−60s.


@pytest.mark.parametrize("field,value", [
    ("round_deadline_us", 10**15), ("leaf_deadlines_us", [10**15, 10**15]),
    ("standby_end_us", 200 * phases.MINUTE_US),
])
def test_phase_explicit_breaches_fail(field, value) -> None:
    assert phases.check_phases(phases.HARNESS_STEPS, {**timing(), field: value})["status"] == "FAIL"


@pytest.mark.parametrize("alter", [
    lambda t: t.update(unknown=1), lambda t: t.update(short_us=1),
    lambda t: t.update(detach_waits_us=[5_000_000, 1_000_000], short_us=4_000_000),
    lambda t: t.update(detach_starts_us=[t["round_start_us"] - 1, t["round_start_us"] + 3_000_000]),
    lambda t: t.update(detach_ends_us=[t["round_start_us"] + 4_000_000, t["round_start_us"] + 4_000_000]),
    lambda t: t.update(drain_us=1),
    lambda t: t.update(inventory_us=t["drop_us"] + 1),
])
def test_contradictory_intervals_are_incomplete(alter) -> None:
    value = timing()
    alter(value)
    assert phases.check_phases(phases.HARNESS_STEPS, value)["status"] == "INCOMPLETE"


@pytest.mark.parametrize("field,delta", [("received_us", 2_000_000), ("begin_us", 1), ("read_end_us", 1)])
def test_guard_individual_limits_fail(field, delta) -> None:
    value = timing()
    value["readers"][0][field] += delta
    assert phases.check_phases(phases.HARNESS_STEPS, value)["status"] == "FAIL"


def test_impossible_reader_order_is_incomplete() -> None:
    value = timing()
    value["readers"][0]["received_us"] = value["standby_end_us"] + 1
    assert phases.check_phases(phases.HARNESS_STEPS, value)["status"] == "INCOMPLETE"


@pytest.mark.parametrize("dispatch,wait,short,standby,expected", [
    (60_000_000, 11 * phases.MINUTE_US, 3 * phases.MINUTE_US, phases.MINUTE_US, "PASS"),
    (60_000_001, 11 * phases.MINUTE_US, 3 * phases.MINUTE_US, phases.MINUTE_US, "FAIL"),
    (0, 11 * phases.MINUTE_US + 1, 1, 1, "FAIL"),
    (0, 1, 3 * phases.MINUTE_US + 1, 1, "FAIL"),
    (0, 1, 1, phases.MINUTE_US + 1, "FAIL"),
])
def test_each_subbudget_boundary_separately(dispatch, wait, short, standby, expected) -> None:
    value = timing()
    start = value["round_start_us"]
    value.update(due_us=start - dispatch, detach_starts_us=[start, start + wait],
                 detach_ends_us=[start + wait, start + 2 * wait], detach_waits_us=[wait, wait],
                 first_detach_us=start, drain_us=start, inventory_us=start + 2 * wait,
                 drop_us=start + 2 * wait, round_end_us=start + 2 * wait + short,
                 standby_end_us=start + 2 * wait + short + standby, short_us=short)
    value["readers"] = [{"received_us": value["due_us"] - 61_000_000,
                         "begin_us": value["due_us"] - 59_000_000,
                         "read_end_us": value["due_us"] - 51_000_000}]
    assert phases.check_phases(phases.HARNESS_STEPS, value)["status"] == expected


@pytest.mark.parametrize("name,begin,end,expected", [
    ("forward_create_attach", -10, -1, "PASS"),
    ("forward_create_attach", -1, 0, "FAIL"),
    ("forward_create_attach", 0, 1, "FAIL"),
    ("forward_create_attach", 11_000_000, 11_000_000, "FAIL"),
    ("forward_create_attach", 11_000_001, 11_000_002, "PASS"),
    ("unknown_action", 1, 2, "PASS"),
    ("unknown_action", 11_000_001, 11_000_002, "INCOMPLETE"),
    ("checkpoint", 12_000_000, 13_000_000, "FAIL"),
    ("reset_statistics", 1, 2, "FAIL"),
    ("telemetry_cleanup_slot", 1, 2, "FAIL"),
])
def test_step_windows_and_default_short(name, begin, end, expected) -> None:
    value = timing()
    start = value["round_start_us"]
    rows = gating_steps(value) + [{"name": name, "start_us": start + begin, "end_us": start + end, "ok": True}]
    assert phases.check_steps(rows, value)["status"] == expected


@pytest.mark.parametrize("name", ["primary_log", "standby_log", "final_inventory", "post_drop_canary_scans"])
def test_gating_incident_never_becomes_pass(name) -> None:
    rows = gating_steps()
    next(row for row in rows if row["name"] == name)["ok"] = False
    assert phases.check_steps(rows, timing())["status"] == "FAIL"


@pytest.mark.parametrize("name", ["primary_log", "standby_log", "final_inventory", "reader_drain", "post_drop_canary_scans"])
def test_missing_or_misplaced_gates_are_incomplete(name) -> None:
    rows = gating_steps()
    row = next(row for row in rows if row["name"] == name)
    row.update(start_us=0, end_us=0)
    assert phases.check_steps(rows, timing())["status"] == "INCOMPLETE"
    assert phases.check_steps([row for row in rows if row["name"] != name], timing())["status"] == "INCOMPLETE"


def test_allocation_intersects_windows_without_resetting_anchors() -> None:
    value = timing()
    allocation = phases.allocate_step("preflight", value["due_us"] - 10, value["round_end_us"] + 100, value)
    assert allocation["dispatch_us"] == 0
    assert allocation["short_us"] == 10_000_000
    assert allocation["standby_us"] == 100


def test_refusal_does_not_touch_docker_or_physical(monkeypatch, capsys) -> None:
    monkeypatch.setattr(attempt, "verify_freeze", lambda *_: [])
    monkeypatch.setattr(attempt, "docker_preflight", lambda: pytest.fail("Docker must not run"))
    monkeypatch.setattr(attempt, "execute_physical", lambda *_: pytest.fail("physical must not run"))
    assert attempt.main(["--freeze", "synthetic-only", "--freeze-sha256", "0" * 64]) == 2
    assert json.loads(capsys.readouterr().out)["status"] == "BLOCKED"


def test_changed_or_absent_freeze_blocks_before_execution(tmp_path, monkeypatch, capsys) -> None:
    monkeypatch.setattr(attempt, "docker_preflight", lambda: pytest.fail("Docker must not run"))
    assert attempt.main(["--freeze", str(tmp_path / "absent"), "--freeze-sha256", "0" * 64,
                         "--execute-physical-attempt3"]) == 2
    assert json.loads(capsys.readouterr().out)["status"] == "BLOCKED"


def test_freeze_requires_exact_source_set_and_adr_and_plan(monkeypatch) -> None:
    # A fake in-memory manifest is a verifier unit fixture, not a new run freeze.
    monkeypatch.setattr(attempt, "sha256", lambda _: "a" * 64)
    monkeypatch.setattr(attempt, "source_hashes", lambda: {"monitor.py": "sealed"})
    manifest = {"schema_version": 4, "status": "FROZEN_BEFORE_PHYSICAL_ATTEMPT3",
                "binary_path": "target/release/journal-spike", "binary_sha256": "a" * 64,
                "file_hashes": {"target/release/journal-spike": "a" * 64},
                "purpose": "C_PHYSICAL_ATTEMPT3", "source_sha256": {"monitor.py": "sealed"},
                "adr_sha256": "a" * 64, "harness_steps": list(phases.HARNESS_STEPS)}
    path = SimpleNamespace(read_text=lambda: json.dumps(manifest))
    assert attempt.verify_freeze(path, "a" * 64) == []
    assert attempt.verify_freeze(path, "b" * 64)
    for fields in (("binary_path", "binary_sha256"), ("binary_path",), ("binary_sha256",)):
        incomplete = {key: value for key, value in manifest.items() if key not in fields}
        assert attempt.verify_freeze(SimpleNamespace(read_text=lambda: json.dumps(incomplete)), "a" * 64)
    for field in manifest:
        saved = manifest[field]
        manifest[field] = "changed"
        assert attempt.verify_freeze(path, "a" * 64), field
        manifest[field] = saved


def test_valid_sealed_v4_without_flag_never_starts_docker(tmp_path, monkeypatch, capsys) -> None:
    monkeypatch.setattr(attempt, "sha256", lambda _: "a" * 64)
    monkeypatch.setattr(attempt, "source_hashes", lambda: {"monitor.py": "sealed"})
    monkeypatch.setattr(attempt, "docker_preflight", lambda: pytest.fail("Docker must not run"))
    monkeypatch.setattr(attempt, "execute_physical", lambda *_: pytest.fail("physical must not run"))
    manifest = {"schema_version": 4, "status": "FROZEN_BEFORE_PHYSICAL_ATTEMPT3",
                "purpose": "C_PHYSICAL_ATTEMPT3", "source_sha256": {"monitor.py": "sealed"},
                "adr_sha256": "a" * 64, "harness_steps": list(phases.HARNESS_STEPS),
                "binary_path": "target/release/journal-spike", "binary_sha256": "a" * 64,
                "file_hashes": {"target/release/journal-spike": "a" * 64}}
    path = tmp_path / "freeze.json"
    path.write_text(json.dumps(manifest))
    assert attempt.verify_freeze(path, "a" * 64) == []
    assert attempt.main(["--freeze", str(path), "--freeze-sha256", "a" * 64]) == 2
    assert json.loads(capsys.readouterr().out) == {
        "status": "BLOCKED", "problems": ["explicit --execute-physical-attempt3 required"]}


@pytest.mark.parametrize("mono_clock,expected_mono", [(1, 123), (None, 456)])
def test_sntp_validates_originate_without_network(monkeypatch, mono_clock, expected_mono) -> None:
    t1 = BASE
    ticks = iter([t1, t1 + 20_000_000])
    monkeypatch.setattr(monitor.time, "time_ns", lambda: next(ticks))
    monkeypatch.setattr(monitor.time, "clock_gettime_ns", lambda _: 123)
    monkeypatch.setattr(monitor.time, "monotonic_ns", lambda: 456)
    monkeypatch.setattr(monitor.socket, "gethostbyname", lambda _: "192.0.2.1")

    class Socket:
        def __enter__(self):
            return self

        def __exit__(self, *_):
            return None

        def settimeout(self, value):
            assert value == 3

        def connect(self, peer):
            assert peer == ("192.0.2.1", 123)

        def send(self, packet):
            self.originate = packet[40:48]

        def recv(self, _):
            return (bytes([0x24, 2]) + bytes(22) + self.originate
                    + monitor.ntp_stamp(t1 + 10_000_000) + monitor.ntp_stamp(t1 + 10_000_000))

    monkeypatch.setattr(monitor.socket, "socket", lambda *_: Socket())
    value = monitor.sntp(mono_clock)
    assert value["mono_ns"] == expected_mono
    assert abs(value["offset_ns"]) <= 1 and value["rtt_ns"] == 20_000_000
    assert monitor.SOURCE == clocks.NTP_SOURCE and monitor.METHOD == clocks.NTP_METHOD
    assert monitor.PERIOD_NS == clocks.SAMPLE_PERIOD_NS <= 100_000_000


def test_raw_clock_falls_back_when_kernel_does_not_support_it(monkeypatch) -> None:
    monkeypatch.setattr(monitor.time, "CLOCK_MONOTONIC_RAW", 999, raising=False)
    monkeypatch.setattr(monitor.time, "CLOCK_MONOTONIC", 1)

    def read(identifier):
        if identifier == 999:
            raise OSError("unsupported clock")
        return 123

    monkeypatch.setattr(monitor.time, "clock_gettime_ns", read)
    assert monitor.select_clock() == ("CLOCK_MONOTONIC", 1)


def test_ci_container_even_stopped_is_not_allowed(monkeypatch) -> None:
    def command(arguments, **_):
        assert arguments[:3] == ["docker", "ps", "-a"]
        return SimpleNamespace(stdout=json.dumps({"Names": "metrilark-ci-stopped", "State": "exited"}) + "\n")

    monkeypatch.setattr(attempt.subprocess, "run", command)
    with pytest.raises(RuntimeError, match="metrilark-ci"):
        attempt.docker_preflight()


def test_malformed_raw_line_preserves_subsequent_valid_failure(tmp_path, evidence) -> None:
    raw = tmp_path / "raw"
    raw.mkdir()
    next(r for r in evidence["host"] if r["type"] == "reference")["offset_ns"] = 1_010_000_000
    for domain, rows in evidence.items():
        body = "\n".join(json.dumps(r) for r in rows)
        if domain == "host":
            first, rest = body.split("\n", 1)
            body = first + "\ninvalid JSON\n" + rest
        (raw / f"clock-{domain}.jsonl").write_text(body)
    session = c_clock_session.ClockSession(tmp_path, "fake-primary")
    parsed = session.finish()
    result = classify(parsed)
    assert result["status"] == "FAIL" and result["incomplete"]
    assert any("abs(offset)" in reason for reason in result["failures"])
    assert parsed["host"][-1]["type"] == "end"


def test_raw_copy_keeps_streaming_past_a_bad_json_line(tmp_path, evidence) -> None:
    rows = evidence["host"]
    stream = io.StringIO("malformed\n" + "\n".join(json.dumps(r) for r in rows) + "\n")
    target = io.StringIO()
    session = c_clock_session.ClockSession(tmp_path, "fake-primary")
    session._copy("host", SimpleNamespace(stdout=stream), target)
    assert target.getvalue().startswith("malformed\n")
    assert json.loads(target.getvalue().splitlines()[-1])["type"] == "end"
    assert session.ready["host"].is_set()


def test_vm_late_start_requires_conservative_common_utc(evidence) -> None:
    # VM local start=host received+0.11s, reference−local=+0.9s:
    # corrected VM start is another 0.9s later, never earlier.
    for record in evidence["vm_primary"]:
        if record["type"] == "sample":
            record["realtime_ns"] += 1_100_000_000
        if record["type"] == "reference":
            record["offset_ns"] = 900_000_000
    result = classify(evidence)
    assert result["status"] == "FAIL"
    assert any("conservative UTC coverage" in reason for reason in result["failures"])


def test_received_after_standby_is_incomplete(evidence) -> None:
    result = clocks.classify_clocks(evidence, [BASE + 2 * SECOND], BASE + SECOND)
    assert result["status"] == "INCOMPLETE"
    assert any("impossible received_at" in reason for reason in result["incomplete"])


def test_host_anchor_offsets_and_uncertainty_are_also_applied(evidence) -> None:
    for record in evidence["host"]:
        if record["type"] == "sample":
            record["realtime_ns"] -= 900_000_000
        if record["type"] == "reference":
            record["offset_ns"] = 900_000_000
    assert clocks.classify_clocks(evidence, [BASE + 100_000_000], BASE + 1_100_000_000)["status"] == "PASS"


def test_ntp_stamp_positive_reference_offset_sign_without_network(monkeypatch) -> None:
    t1 = BASE
    ticks = iter([t1, t1 + 20_000_000])
    monkeypatch.setattr(monitor.time, "time_ns", lambda: next(ticks))
    monkeypatch.setattr(monitor.time, "clock_gettime_ns", lambda _: 123)
    monkeypatch.setattr(monitor.time, "monotonic_ns", lambda: 456)
    monkeypatch.setattr(monitor.socket, "gethostbyname", lambda _: "192.0.2.1")
    class Socket:
        def __enter__(self):
            return self
        def __exit__(self, *_):
            pass
        def settimeout(self, _):
            pass
        def connect(self, _):
            pass
        def send(self, packet):
            self.originate = packet[40:48]
        def recv(self, _):
            # True reference time runs 0.9s ahead of local time.
            stamp = monitor.ntp_stamp(t1 + 910_000_000)
            return bytes([0x24, 2]) + bytes(22) + self.originate + stamp + stamp
    monkeypatch.setattr(monitor.socket, "socket", lambda *_: Socket())
    assert abs(monitor.sntp(1)["offset_ns"] - 900_000_000) <= 1


def test_host_sampler_uses_exact_journal_monotonic_api(monkeypatch, capsys) -> None:
    # Mocked synchronous threads and SNTP; no real monitor or network starts.
    class Thread:
        def __init__(self, *, target, daemon):
            self.target = target
        def start(self):
            self.target()

    def reference(clock):
        assert clock is None
        return {"mono_ns": 12345, "offset_ns": 0, "rtt_ns": 0, "peer": "192.0.2.1"}

    monkeypatch.setattr(monitor.threading, "Thread", Thread)
    monkeypatch.setattr(monitor.sys, "stdin", io.StringIO("STOP\n"))
    monkeypatch.setattr(monitor, "sntp", reference)
    monkeypatch.setattr(monitor.time, "monotonic_ns", lambda: 12345)
    monkeypatch.setattr(monitor.time, "clock_gettime_ns", lambda _: (_ for _ in ()).throw(
        AssertionError("host must use the journal API, not clock_gettime")))
    monitor.monitor("host")
    records = [json.loads(line) for line in capsys.readouterr().out.splitlines()]
    assert records[0]["clock"] == "time.monotonic_ns"
    assert next(row["mono_ns"] for row in records if row["type"] == "sample") == 12345
    assert records[-1]["clean"] is True
