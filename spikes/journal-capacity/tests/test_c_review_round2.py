"""Exact final-review reproducers, with valid-data controls; synthetic only."""
from copy import deepcopy
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import pytest

import c_clock_classifier as clocks
import c_physical_attempt3 as attempt
import c_readback as readback
from test_c_attempt3 import BASE, SECOND, series
from test_c_attempt3_raw import make_raw, write_raw


def test_accumulated_40ms_clock_excursion_between_zero_references() -> None:
    monitors = {domain: series(domain, 4) for domain in clocks.DOMAINS}
    assert clocks.classify_clocks(monitors, [BASE + SECOND], BASE + 2 * SECOND)["status"] == "PASS"
    for row in monitors["vm_primary"]:
        if row["type"] == "sample":
            # 30 increments and 30 decrements of 40 ms, each 50 ms apart.
            row["realtime_ns"] += max(0, min(row["seq"] - 5, 65 - row["seq"], 30)) * 40_000_000
    result = clocks.classify_clocks(monitors, [BASE + SECOND], BASE + 2 * SECOND)
    assert result["status"] == "FAIL", result
    assert any("sample error bound" in reason for reason in result["failures"])


@pytest.mark.parametrize("case", ["files_none", "EACCES", "EIO", "duplicate_native", "duplicate_sql",
                                       "missing_native_field", "missing_sql_field", "wrong_kind", "wrong_file_path"])
def test_raw_readback_requires_explicit_errno_and_unique_complete_witnesses(tmp_path, case) -> None:
    records, monitors = make_raw(tmp_path)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "PASS"
    row = next(mark["data"] for mark in records if mark["kind"] == "round_end")
    if case == "files_none":
        row["native"][0]["files"] = None
    elif case in ("EACCES", "EIO"):
        row["native"][0].update(errno=case, files=[])
    elif case.startswith("duplicate"):
        target = row["native"] if case == "duplicate_native" else row["sql"]["rows"]
        target.append(deepcopy(target[0]))
    elif case == "missing_native_field":
        row["native"][0].pop("errno", None)
    elif case == "missing_sql_field":
        row["sql"]["rows"][0].pop("st_blocks", None)
    elif case == "wrong_kind":
        row["native"][0]["kind"] = "i"
    else:
        row["native"][0].update(errno=None, st_size=0, st_blocks=0,
                                 files=[{"path": "base/1/999", "st_size": 0, "st_blocks": 0}])
    write_raw(tmp_path, records)
    result = attempt.classify_raw(tmp_path, monitors, [])
    assert result["status"] == "INCOMPLETE", result
    # The shared classifier must reject the same raw schema independently.
    inventory = next(mark["data"]["objects"] for mark in records
                     if mark["kind"] == "step" and mark["data"]["name"] == "final_inventory")
    assert readback.classify(inventory, row["native"], row["sql"], True, standby=False)["status"] == "INCOMPLETE"


def test_journal_wall_shift_one_hour_with_preserved_payload_anchors(tmp_path) -> None:
    records, monitors = make_raw(tmp_path)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "PASS"
    shifted = [{**row, "wall_utc_ns": row["wall_utc_ns"] + 3600 * SECOND} for row in records]
    write_raw(tmp_path, shifted)
    result = attempt.classify_raw(tmp_path, monitors, [])
    assert result["status"] == "INCOMPLETE", result
    assert any("wall" in reason for reason in result["incomplete"])


def test_48_admissions_require_48_reader_marks(tmp_path) -> None:
    records, monitors = make_raw(tmp_path)
    # Admission evidence is separate from per-reader raw observations.
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "PASS"
    first = next(row for row in records if row["kind"] == "reader_read")
    records = [row for row in records if row["kind"] != "reader_read" or row is first]
    write_raw(tmp_path, [{**row, "seq": n} for n, row in enumerate(records)])
    result = attempt.classify_raw(tmp_path, monitors, [])
    assert result["status"] == "INCOMPLETE", result
    assert any("reader" in reason for reason in result["incomplete"])


@pytest.mark.parametrize("step_ns,duration", [(1_000_000, 121), (-1_000_000, 121)])
def test_slow_clock_drift_accumulates_below_step_limit(step_ns, duration) -> None:
    monitors = {domain: series(domain, duration) for domain in clocks.DOMAINS}
    assert clocks.classify_clocks(monitors, [BASE + SECOND], BASE + 2 * SECOND)["status"] == "PASS"
    # Small 1 ms steps every 50 ms grow to 1.2 s and recover; each
    # reference still reports zero offset, so samples must expose the drift.
    for row in monitors["vm_primary"]:
        if row["type"] == "sample":
            row["realtime_ns"] += max(0, min(row["seq"], 2400 - row["seq"], 1200)) * step_ns
    assert clocks.classify_clocks(monitors, [BASE + SECOND], BASE + 2 * SECOND)["status"] == "FAIL"


@pytest.mark.parametrize("field", ["errno", "st_size", "st_blocks", "kind", "path"])
def test_each_sql_readback_field_is_mandatory(tmp_path, field) -> None:
    records, monitors = make_raw(tmp_path)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "PASS"
    row = next(mark["data"] for mark in records if mark["kind"] == "standby_end")
    row["sql"]["rows"][0].pop(field)
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "INCOMPLETE"


@pytest.mark.parametrize("case", ["missing", "duplicate", "unknown", "extra", "not_admitted"])
def test_roster_identity_coverage_and_explicit_not_admitted(tmp_path, case) -> None:
    records, monitors = make_raw(tmp_path)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "PASS"
    readers = next(row["data"] for row in records if row["kind"] == "readers")
    reader = next(row for row in records if row["kind"] == "reader_read")
    if case == "missing":
        readers["admissions"].pop()
    elif case == "duplicate":
        readers["admissions"][0] = deepcopy(readers["admissions"][1])
    elif case == "unknown":
        reader["data"]["writer"] = 48
    elif case == "extra":
        records.insert(records.index(reader), deepcopy(reader))
    else:
        writer = reader["data"]["writer"]
        readers["admissions"] = [row for row in readers["admissions"] if row["writer"] != writer]
        reader["kind"] = "reader_not_admitted"
        reader["data"] = {"writer": writer}
    write_raw(tmp_path, [{**row, "seq": n} for n, row in enumerate(records)])
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == ("PASS" if case == "not_admitted" else "INCOMPLETE")


@pytest.mark.parametrize("case", ["payload", "all_wall", "host_raw", "outside_host"])
def test_wall_correlation_checks_payload_and_host_scale(tmp_path, case) -> None:
    records, monitors = make_raw(tmp_path)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "PASS"
    if case == "payload":
        next(row["data"] for row in records if row["kind"] == "reader_read")["actual_received_utc_ns"] += 3600 * SECOND
    elif case == "all_wall":
        for row in records:
            row["wall_utc_ns"] += 3600 * SECOND
            for field in ("actual_received_utc_ns", "actual_readback_utc_ns"):
                if field in row["data"]:
                    row["data"][field] += 3600 * SECOND
    elif case == "host_raw":
        monitors["host"][0]["clock"] = "CLOCK_MONOTONIC_RAW"
    else:
        monitors["host"] = [row for row in monitors["host"] if row.get("seq", 0) < 10]
    write_raw(tmp_path, records)
    assert attempt.classify_raw(tmp_path, monitors, [])["status"] == "INCOMPLETE"
