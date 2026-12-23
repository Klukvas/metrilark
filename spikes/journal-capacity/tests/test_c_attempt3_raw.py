"""Synthetic-only raw classifier and lifecycle seam regressions; no services."""
from copy import deepcopy
import json
from pathlib import Path
import sys
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import c_attempt3_evidence as raw
import c_clock_classifier as clocks
import c_lifecycle as lifecycle
import c_physical_attempt3 as attempt
import c_readback as readback
from test_c_attempt3 import BASE, SECOND, gating_steps, series, timing


def objects() -> list[dict]:
    return [{"oid": str(n), "tablespace": "0", "filenode": str(n),
             "kind": "r" if n < 3 else "t" if n < 5 else "i",
             "path": f"base/1/{n}{suffix}", "main_path": f"base/1/{n}"}
            for n in range(1, 9) for suffix in ("", "_fsm", "_vm", "_init", ".1")]


def readbacks(inventory, observed: int, node: str) -> dict:
    identities = {item["oid"]: item for item in inventory}
    return {"native": [{"path": item["path"], "kind": item["kind"], "errno": "ENOENT",
                        "st_size": None, "st_blocks": None, "files": [], "node": node,
                        "observed_monotonic_us": observed + 1000} for item in inventory],
            "sql": {"observed_monotonic_us": observed + 2000,
                    "rows": [{"path": item["path"], "kind": item["kind"], "errno": "ENOENT",
                              "st_size": None, "st_blocks": None} for item in inventory]},
            "catalog": {"gone": True, "observed_monotonic_us": observed,
                        "objects_and_inherits": [["0", "0"]],
                        "filenode_relations": [{"oid": item["oid"], "tablespace": item["tablespace"],
                                                "filenode": item["filenode"], "rows": [[None]]}
                                               for item in identities.values()]}}


def make_raw(folder: Path) -> tuple[list[dict], dict]:
    (folder / "raw").mkdir(exist_ok=True)
    t = timing()
    start = t["round_start_us"]
    inventory = objects()
    steps = {step["name"]: step for step in gating_steps(t)}
    steps["preflight"].update(start_us=start - 89_000_000, end_us=start - 79_000_000)
    steps["reader_drain"]["backends"] = []
    steps["reader_drain"]["start_us"] = start + 1000
    steps["final_inventory"].update(start_us=start + 4_500_000, objects=inventory, draft=deepcopy(inventory))
    steps["primary_log"].update(start_us=start + 6_300_000, end_us=start + 7_000_000)
    steps["standby_log"].update(start_us=start + 10_200_000, end_us=start + 10_300_000)
    steps["post_drop_canary_scans"].update(start_us=start + 11_100_000, end_us=start + 11_200_000)
    scan = steps["post_drop_canary_scans"]
    scan["results"] = [{"node": node, "observed_monotonic_us": scan["start_us"] + 70_000,
                        "results": [{"canary": value, "wal": wal, "paths": ["wal-only"] if wal else [],
                                     "observed_monotonic_us": scan["start_us"] + 1000 * (n + 1)}
                                    for n, (value, wal) in enumerate((value, wal) for value in ("C210_aaa", "C210_bbb") for wal in (False, True))]}
                       for node in ("primary", "standby")]
    for node in ("primary", "standby"):
        steps[node + "_log"]["evidence"] = {"raw_file": f"{node}-server-gate.log"}
        for label in ("gate", "archive"):
            (folder / "raw" / f"{node}-server-{label}.log").write_text("")
    events = [("expected_canaries", {"canaries": ["C210_aaa", "C210_bbb"], "recorded_us": start - 90_000_000}, start - 90_000_000),
              ("due_anchor", {"due_us": t["due_us"]}, start - 80_000_000),
              ("step", steps["preflight"], steps["preflight"]["end_us"]),
              ("reader_read", {**t["readers"][0], "writer": 1, "actual_received_utc_ns": BASE + SECOND}, start - 51_000_000),
              ("round_start", {"start_us": start, "deadline_us": t["round_deadline_us"],
                               "leaf_deadlines_us": t["leaf_deadlines_us"]}, start),
              ("step", steps["reader_drain"], steps["reader_drain"]["end_us"])]
    events += [("detach", {"leaf": str(n), "start_us": t["detach_starts_us"][n], "end_us": t["detach_ends_us"][n],
                            "wait_us": t["detach_waits_us"][n], "completed_us": t["detach_ends_us"][n]}, t["detach_ends_us"][n]) for n in range(2)]
    events += [("step", steps["final_inventory"], steps["final_inventory"]["end_us"]),
               ("drop_start", {"start_us": t["drop_us"]}, t["drop_us"]),
               ("drop_commit", {"leaf": "0", "committed_us": start + 6_100_000}, start + 6_100_000),
               ("drop_commit", {"leaf": "1", "committed_us": start + 6_200_000}, start + 6_200_000),
               ("step", steps["primary_log"], steps["primary_log"]["end_us"]),
               ("round_end", {"end_us": t["round_end_us"], **readbacks(inventory, start + 8_000_000, "primary")}, t["round_end_us"]),
               ("standby_replay", {"replay": [["0/123", "true"]], "fence_lsn": "0/123", "observed_us": start + 10_100_000}, start + 10_100_000),
               ("step", steps["standby_log"], steps["standby_log"]["end_us"]),
               ("standby_end", {"end_us": t["standby_end_us"], "actual_readback_utc_ns": BASE + 2 * SECOND,
                                **readbacks(inventory, start + 10_500_000, "standby")}, t["standby_end_us"]),
               ("canary_start", {"start_us": scan["start_us"]}, scan["start_us"]),
               ("step", scan, scan["end_us"]),
               # Deliberately nonsense final timing remains supplemental.
               ("native_result", {"status": "PASS", "round": {"persisted": {"start_us": -999}}}, start + 11_300_000)]
    reader_index = next(n for n, event in enumerate(events) if event[0] == "reader_read")
    reader_event = events[reader_index]
    events[reader_index:reader_index + 1] = [("reader_read", {**reader_event[1], "writer": n}, reader_event[2])
                                           for n in range(48)]
    round_index = next(n for n, event in enumerate(events) if event[0] == "round_start")
    events.insert(round_index, ("readers", {"admissions": [{"writer": n} for n in range(48)]}, start - 50_000_000))
    origin_us = start - 100_000_000
    # Envelopes are later than payload completions, without assuming equality or
    # granting any tolerance budget. Causal gaps leave space for actual writes.
    records = [{"seq": n, "kind": kind, "observed_us": observed + 1, "wall_utc_ns": BASE + (observed + 1 - origin_us) * 1000, "data": data}
               for n, (kind, data, observed) in enumerate(events)]
    for record in records:
        if record["kind"] == "reader_read":
            record["data"]["actual_received_utc_ns"] = BASE + (record["data"]["received_us"] - origin_us) * 1000
        elif record["kind"] == "standby_end":
            record["data"]["actual_readback_utc_ns"] = BASE + (record["data"]["end_us"] - origin_us) * 1000
    monitors = {node: series(node, 120) for node in clocks.DOMAINS}
    monitors["host"] = [{**row, "mono_ns": row["mono_ns"] + origin_us * 1000}
                        if "mono_ns" in row else {**row, "clock": "time.monotonic_ns"}
                        if row["type"] == "meta" else row for row in monitors["host"]]
    write_raw(folder, records)
    return records, monitors


def write_raw(folder, records):
    (folder / "raw" / "lifecycle.jsonl").write_text("\n".join(json.dumps(row) for row in records) + "\n")


def test_raw_marks_authoritative_over_native_snapshot(tmp_path) -> None:
    records, monitors = make_raw(tmp_path)
    result = attempt.classify_raw(tmp_path, monitors, [])
    assert result["status"] == "PASS", result
    mark = next(row for row in records if row["kind"] == "detach")
    mark["data"]["wait_us"] = 5_000_000
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "INCOMPLETE"


@pytest.mark.parametrize("kind", ["due_anchor", "round_start", "reader_read", "detach", "drop_start", "drop_commit", "round_end", "standby_end", "standby_replay"])
def test_missing_contemporaneous_mark_never_passes(tmp_path, kind) -> None:
    records, monitors = make_raw(tmp_path)
    records = [row for row in records if row["kind"] != kind]
    records = [{**row, "seq": n} for n, row in enumerate(records)]
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] != "PASS"


@pytest.mark.parametrize("label", ["gate", "archive"])
def test_raw_late_logs_override_even_forged_pass_summary(tmp_path, label) -> None:
    _, monitors = make_raw(tmp_path)
    (tmp_path / "raw" / f"primary-server-{label}.log").write_text("WARNING: could not truncate file\n")
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "FAIL"


def test_post_scan_only_downgrades_and_reads_raw_content(tmp_path) -> None:
    records, monitors = make_raw(tmp_path)
    canary = next(row["data"] for row in records if row["kind"] == "step" and row["data"]["name"] == "post_drop_canary_scans")
    canary["results"][0]["results"][0]["paths"] = ["retained-canary"]
    # ok stays True: raw scan output still exposes the incident.
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "FAIL"
    assert attempt.classify_raw(tmp_path, monitors, ["prior missing evidence"])["status"] == "FAIL"


def test_inventory_identity_fork_and_empty_mismatch_are_incidents(tmp_path) -> None:
    records, monitors = make_raw(tmp_path)
    final = next(row["data"] for row in records if row["kind"] == "step" and row["data"]["name"] == "final_inventory")
    final["draft"][0]["filenode"] = "different"
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "FAIL"
    assert not readback.same_inventory([], [])
    assert not readback.same_inventory(objects(), objects()[:-1])


def test_failed_step_survives_missing_native_and_other_marks(tmp_path) -> None:
    records, monitors = make_raw(tmp_path)
    records = [row for row in records if row["kind"] not in ("round_start", "native_result")]
    next(row["data"] for row in records if row["kind"] == "step")["ok"] = False
    write_raw(tmp_path, [{**row, "seq": n} for n, row in enumerate(records)])
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "FAIL"


def test_journal_is_append_only_and_write_failure_sticky(tmp_path, monkeypatch) -> None:
    (tmp_path / "raw").mkdir()
    journal = raw.Journal(tmp_path)
    journal.emit("first", {"a": 1})
    first = journal.path.read_bytes()
    journal.emit("second", {"b": 2})
    assert journal.path.read_bytes().startswith(first)
    monkeypatch.setattr(raw.os, "fsync", lambda _: (_ for _ in ()).throw(OSError("disk full")))
    with pytest.raises(OSError, match="disk full"):
        journal.emit("third", {})
    assert journal.failed
    journal.close()
    with pytest.raises(FileExistsError):
        raw.Journal(tmp_path)


@pytest.mark.parametrize("mode", ["clean", "crash", "write_failure", "monitor_start_delay"])
def test_execution_classifies_disk_only_and_restores_context(tmp_path, monkeypatch, mode) -> None:
    import c_runtime
    records, monitors = make_raw(tmp_path)
    # Fresh runner must create the journal itself; retain prebuilt fixture in memory.
    (tmp_path / "raw" / "lifecycle.jsonl").unlink()
    original = (c_runtime.OUTPUT, lifecycle.OUTPUT)
    events = []
    ticks = [records[0]["observed_us"] - 1000]
    if mode == "monitor_start_delay":
        ticks[0] = next(row["mono_ns"] for row in monitors["host"] if row["type"] == "sample") // 1000 - 100_000
    monkeypatch.setattr(raw.time, "monotonic_ns", lambda: ticks[0] * 1000)
    monkeypatch.setattr(raw.time, "time_ns", lambda: BASE + (ticks[0] - (timing()["round_start_us"] - 100_000_000)) * 1000)

    class Session:
        def __init__(self, *_):
            pass
        def start(self):
            events.append("start")
            if mode == "monitor_start_delay":
                # A real sampler begins after execute_physical's initial tick.
                first_sample = next(row["mono_ns"] for row in monitors["host"] if row["type"] == "sample")
                ticks[0] = first_sample // 1000 - 100_000
                # Time advances while monitors establish their references.
                ticks[0] = first_sample // 1000 + 100_000
        def finish(self):
            events.append("finish")
            return monitors

    def run(**kwargs):
        assert kwargs["continuous_clock"] is True
        assert c_runtime.OUTPUT == lifecycle.OUTPUT == tmp_path
        events.append("run")
        if mode == "crash":
            raise RuntimeError("synthetic crash")
        for row in records:
            ticks[0] = row["observed_us"]
            kwargs["emit"](row["kind"], row["data"])
        if mode == "write_failure":
            raise OSError("synthetic evidence failure")
        return {"status": "FAIL", "failures": ["FORGED RETURN MUST BE IGNORED"]}

    monkeypatch.setattr(attempt, "ClockSession", Session)
    monkeypatch.setattr(lifecycle, "run", run)
    monkeypatch.setattr(attempt, "collect_logs", lambda *_: [])
    result = attempt.execute_physical(tmp_path, "fake")
    assert result["status"] == ("PASS" if mode in ("clean", "monitor_start_delay") else "INCOMPLETE"), result
    assert events == ["start", "run", "finish"]
    assert (c_runtime.OUTPUT, lifecycle.OUTPUT) == original
    assert result["timed_load_allowed"] is False


def test_lifecycle_real_seams_final_inventory_drain_logs_and_forward(monkeypatch) -> None:
    """Exercise the actual lifecycle body with fake SQL/stat/clock seams."""
    ticks = [1_000_000]
    marks, actions = [], []
    inventory = objects()

    def now():
        ticks[0] += 1000
        return ticks[0]

    class Pg:
        pid = 42
        def __init__(self, *_, **kwargs):
            self.port = kwargs.get("port", 27432)
        def __enter__(self):
            return self
        def __exit__(self, *_):
            return None
        def scalar(self, *_):
            return "0/123"
        def bound(self, sql, _):
            if "pg_last_wal_replay_lsn()" in sql:
                return [["0/123", "true"]] if "::text,(" in sql else [["true"]]
            if "pg_stat_activity" in sql:
                actions.append("final-drain")
                return []
            return [["telemetry"]]
        def send(self, _):
            pass
        def receive(self):
            return {"errors": []}

    def execute(_, sql):
        if "DROP TABLE" in sql:
            actions.append("drop")
        elif "DETACH PARTITION" in sql:
            actions.append("business-detach")
        return {"notices": [], "errors": []}

    def emit(kind, data):
        marks.append({"kind": kind, "data": data})

    def drain(context):
        assert context["emit"] is emit
        return {"writers": []}

    def interrupted(_, state, leaf):
        actions.append("event-detach")
        start = now()
        end = now()
        state["detach_wait_us"] += end - start
        return {"detach_start_us": start, "detach_end_us": end, "detach_wait_us": end - start, "ended_us": now()}

    def final_inventory(*_):
        actions.append("inventory")
        return deepcopy(inventory)

    def classify(*args, **kwargs):
        return {"status": "PASS" if args[0] and args[3] else "FAIL", "reasons": []}

    def forward(*_):
        assert any(row["kind"] == "standby_end" for row in marks)
        assert any(row["kind"] == "step" and row["data"]["name"] == "post_drop_canary_scans" for row in marks)
        actions.append("forward")
        return {}

    def log_gate(node, replay):
        assert replay is (node == "standby")
        if node == "primary":
            assert "drop" in actions and not any(row["kind"] == "round_end" for row in marks)
        else:
            assert any(row["kind"] == "round_end" for row in marks)
            assert any(row["kind"] == "standby_replay" for row in marks)
            assert not any(row["kind"] == "standby_end" for row in marks)
        actions.append(node + "-log")
        return {"ok": True}

    monkeypatch.setattr(lifecycle, "NamedPg", Pg)
    monkeypatch.setattr(lifecycle, "now", now)
    monkeypatch.setattr(lifecycle.time, "sleep", lambda seconds: ticks.__setitem__(0, ticks[0] + int(seconds * 1e6)))
    monkeypatch.setattr(lifecycle, "execute", execute)
    monkeypatch.setattr(lifecycle, "save", lambda *_: None)
    monkeypatch.setattr(lifecycle, "gate", lambda *_: [])
    monkeypatch.setattr(lifecycle, "retired_setup", lambda *_: None)
    monkeypatch.setattr(lifecycle, "physical_fixture", lambda *_: (["event_due", "business_due"], [b"C210_aaa", b"C210_bbb"], 0))
    monkeypatch.setattr(lifecycle, "precreate_forward", lambda *_: None)
    monkeypatch.setattr(lifecycle, "wait_sync", lambda: None)
    monkeypatch.setattr(lifecycle, "drain", drain)
    monkeypatch.setattr(lifecycle, "interrupted_detach", interrupted)
    monkeypatch.setattr(lifecycle, "forward", forward)
    monkeypatch.setattr(readback, "install", lambda *_: None)
    monkeypatch.setattr(readback, "permissions", lambda: {})
    monkeypatch.setattr(readback, "inventory", final_inventory)
    monkeypatch.setattr(readback, "catalog", lambda *_: {"gone": "drop" in actions})
    monkeypatch.setattr(readback, "native", lambda *_, **kwargs: [])
    monkeypatch.setattr(readback, "sql_witness", lambda *_: {"rows": []})
    monkeypatch.setattr(readback, "classify", classify)
    monkeypatch.setattr(readback, "canary", lambda node, _: {"node": node, "results": [{"wal": False, "canary": value, "paths": ["pre"] if "drop" not in actions else []} for value in ("C210_aaa", "C210_bbb")]})
    result = lifecycle.run(continuous_clock=True, emit=emit, log_gate=log_gate)
    final_inventory_index = actions.index("inventory", actions.index("business-detach"))
    assert actions.index("final-drain") < actions.index("event-detach") < actions.index("business-detach") < final_inventory_index < actions.index("drop")
    assert actions.index("primary-log") < actions.index("standby-log") < actions.index("forward")
    assert result["timed_load_allowed"] is False
    assert not result["failures"]


def find_step(records, name):
    return next(row["data"] for row in records if row["kind"] == "step" and row["data"]["name"] == name)


@pytest.mark.parametrize("alter", [
    lambda rows: rows[0].update(observed_us=0),
    lambda rows: next(row for row in rows if row["kind"] == "detach").update(observed_us=0),
    lambda rows: next(row for row in rows if row["kind"] == "round_end")["data"].update(end_us=10**15),
])
def test_raw_completion_must_not_follow_record_envelope(tmp_path, alter) -> None:
    records, monitors = make_raw(tmp_path)
    alter(records)
    write_raw(tmp_path, records)
    result = attempt.classify_raw(tmp_path, monitors, [])
    assert result["status"] != "PASS"
    assert any("raw envelope" in reason for reason in result["incomplete"])


def test_raw_detach_cannot_be_journaled_after_completion_summary(tmp_path) -> None:
    records, monitors = make_raw(tmp_path)
    detached = next(row for row in records if row["kind"] == "detach")
    records.remove(detached)
    detached["observed_us"] = records[-1]["observed_us"] + 1
    records.append(detached)
    write_raw(tmp_path, [{**row, "seq": n} for n, row in enumerate(records)])
    result = attempt.classify_raw(tmp_path, monitors, [])
    assert result["status"] == "INCOMPLETE"
    assert any("causal order/envelope" in reason for reason in result["incomplete"])


@pytest.mark.parametrize("kind,nodefield", [("round_end", "native"), ("round_end", "sql"),
                                             ("round_end", "catalog"), ("standby_end", "native"),
                                             ("standby_end", "sql"), ("standby_end", "catalog")])
@pytest.mark.parametrize("direction", ["early", "late", "missing"])
def test_sql_native_catalog_witnesses_must_be_timestamped_in_their_window(tmp_path, kind, nodefield, direction) -> None:
    records, monitors = make_raw(tmp_path)
    row = next(row["data"] for row in records if row["kind"] == kind)
    witness = row[nodefield][0] if nodefield == "native" else row[nodefield]
    if direction == "missing":
        witness.pop("observed_monotonic_us")
    else:
        replay = next(mark["data"]["observed_us"] for mark in records if mark["kind"] == "standby_replay")
        lower = replay if kind == "standby_end" else timing()["drop_us"]
        witness["observed_monotonic_us"] = lower - 1 if direction == "early" else row["end_us"] + 1
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "INCOMPLETE"


@pytest.mark.parametrize("alter", [
    lambda rows: rows.clear(),
    lambda rows: rows.pop(),
    lambda rows: rows[0]["results"].clear(),
    lambda rows: rows[0]["results"].pop(),
    lambda rows: rows[0]["results"].__setitem__(1, deepcopy(rows[0]["results"][0])),
    lambda rows: rows[0]["results"][0].update(canary="C210_fff"),
    lambda rows: rows[0]["results"][0].update(wal=0),
    lambda rows: rows[0]["results"][0].update(paths="not-a-list"),
    lambda rows: rows[0]["results"][0].pop("observed_monotonic_us"),
    lambda rows: rows[0]["results"][0].update(observed_monotonic_us=0),
    lambda rows: rows[0].update(node="standby"),
    lambda rows: rows[0].update(observed_monotonic_us=0),
])
def test_complete_expected_canary_matrix_required_even_when_ok_true(tmp_path, alter) -> None:
    records, monitors = make_raw(tmp_path)
    scan = find_step(records, "post_drop_canary_scans")
    alter(scan["results"])
    assert scan["ok"] is True
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "INCOMPLETE"


@pytest.mark.parametrize("alter", [
    lambda mark: mark.update(canaries=[]),
    lambda mark: mark.update(canaries=["C210_aaa", "C210_aaa"]),
    lambda mark: mark.pop("canaries"),
])
def test_raw_expected_canary_identities_are_required(tmp_path, alter) -> None:
    records, monitors = make_raw(tmp_path)
    alter(next(row["data"] for row in records if row["kind"] == "expected_canaries"))
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "INCOMPLETE"


@pytest.mark.parametrize("kind", ["round_end", "standby_end"])
@pytest.mark.parametrize("retained", ["objects", "inherits", "filenode"])
def test_forged_gone_cannot_override_retained_raw_catalog_objects(tmp_path, kind, retained) -> None:
    records, monitors = make_raw(tmp_path)
    catalog = next(row["data"]["catalog"] for row in records if row["kind"] == kind)
    if retained == "filenode":
        catalog["filenode_relations"][0]["rows"] = [["still-present"]]
    else:
        catalog["objects_and_inherits"][0][0 if retained == "objects" else 1] = "8"
    assert catalog["gone"] is True
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "FAIL"


@pytest.mark.parametrize("alter", [
    lambda cat: cat.pop("objects_and_inherits"),
    lambda cat: cat.update(objects_and_inherits=[]),
    lambda cat: cat.update(objects_and_inherits=[[0, 0]]),
    lambda cat: cat.pop("filenode_relations"),
    lambda cat: cat["filenode_relations"].clear(),
    lambda cat: cat["filenode_relations"].pop(),
    lambda cat: cat["filenode_relations"][0].pop("oid"),
    lambda cat: cat["filenode_relations"][0].update(rows=[]),
    lambda cat: cat["filenode_relations"].__setitem__(1, deepcopy(cat["filenode_relations"][0])),
    lambda cat: cat.update(gone=False),
])
def test_catalog_requires_complete_identity_keyed_counts_and_rows(tmp_path, alter) -> None:
    records, monitors = make_raw(tmp_path)
    catalog = next(row["data"]["catalog"] for row in records if row["kind"] == "round_end")
    alter(catalog)
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "INCOMPLETE"


def test_catalog_gone_summary_can_be_absent_when_raw_observations_prove_gone(tmp_path) -> None:
    records, monitors = make_raw(tmp_path)
    for row in records:
        if row["kind"] in ("round_end", "standby_end"):
            row["data"]["catalog"].pop("gone")
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "PASS"


@pytest.mark.parametrize("rows,expected", [([], "PASS"), ([["123"]], "FAIL"), (None, "INCOMPLETE")])
def test_drain_requires_actual_raw_pg_stat_activity_rows(tmp_path, rows, expected) -> None:
    records, monitors = make_raw(tmp_path)
    drain = find_step(records, "reader_drain")
    drain["backends"] = rows
    assert drain["ok"] is True
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == expected


def test_retained_reader_is_not_erased_by_missing_other_raw_evidence(tmp_path) -> None:
    records, monitors = make_raw(tmp_path)
    find_step(records, "reader_drain")["backends"] = [["123"]]
    next(row["data"] for row in records if row["kind"] == "round_end").pop("catalog")
    find_step(records, "post_drop_canary_scans")["results"] = []
    write_raw(tmp_path, records)
    result = attempt.classify_raw(tmp_path, monitors, [])
    assert result["status"] == "FAIL"
    assert result["incomplete"]


@pytest.mark.parametrize("matrix", ["single", "extra"])
def test_found_canary_survives_incomplete_node_matrix(tmp_path, matrix) -> None:
    records, monitors = make_raw(tmp_path)
    scan = find_step(records, "post_drop_canary_scans")
    scan["results"][0]["results"][0]["paths"] = ["retained-canary"]
    if matrix == "single":
        scan["results"].pop()
    else:
        scan["results"].append(deepcopy(scan["results"][1]))
    write_raw(tmp_path, records)
    result = attempt.classify_raw(tmp_path, monitors, [])
    assert result["status"] == "FAIL"
    assert result["incomplete"]
