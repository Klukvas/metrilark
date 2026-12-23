"""Synthetic controls exercise classifier decisions and fail-closed preparation."""

from __future__ import annotations

from dataclasses import replace
import json
from pathlib import Path
import sys

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from classifier import Decision, Profile, classify, counters, experiment, p95
from freeze import plan, source_hashes, validate_budget
from physical import parse_lsn, validate_evidence
from physical_native import MINUTE_US, RoundBudget
from sql_pair import validate_triples

PROFILE = Profile("test", "freeze", "roster", 10, 3, "measured")


def vectors(total_ms: float = 30, lookup_ms: float = 5) -> list[dict]:
    return [
        {
            "request_id": index,
            "run_id": "test",
            "freeze_id": "freeze",
            "roster_id": "roster",
            "batch": 10,
            "phase": "measured",
            "scheduled_us": index * 10000,
            "scheduled_utc_us": 100000000 + index * 10000,
            "received_us": index * 10000 + 1000,
            "received_utc_us": 100001000 + index * 10000,
            "begin_us": index * 10000 + 2000,
            "begin_utc_us": 100002000 + index * 10000,
            "commit_us": index * 10000 + 10000,
            "commit_utc_us": 100010000 + index * 10000,
            "result_us": index * 10000 + total_ms * 1000,
            "result_utc_us": 100000000 + index * 10000 + total_ms * 1000,
            "pid": 100 + index % 48,
            "outcome": "success",
            "discarded": False,
            "commit_started": True,
            "failure_stage": None,
            "error": None,
            "new_events": 9,
            "duplicate_events": 1,
            "business_tags": 2,
            "pool_ms": 1,
            "advisory_ms": 1,
            "lookup_ms": lookup_ms,
            "insert_ms": 1,
            "sync_commit_ms": 10,
        }
        for index in range(300)
    ]


def summary(rows: list[dict]) -> dict:
    return {
        **counters(rows),
        "scheduled_events": 3000,
        "scheduled_requests": 300,
        "offered_eps": 1000,
        "offered_end_us": 3000000,
        "drain_end_us": max(3000000, max(row["result_us"] for row in rows)),
    }


@pytest.mark.parametrize(
    "lookup,total,status,borderline",
    [
        (5, 30, "PASS", False),
        (16, 30, "PASS", True),
        (20, 200, "PASS", True),
        (20.001, 30, "FAIL", False),
        (5, 200.001, "FAIL", False),
    ],
)
def test_thresholds(lookup: float, total: float, status: str, borderline: bool) -> None:
    rows = vectors(total, lookup)
    decision = classify(rows, PROFILE, summary(rows))
    assert (decision.status, decision.repeat_required) == (status, borderline)


def test_every_error_drop_unresolved_and_partial_is_terminal() -> None:
    for outcome in ("error", "drop", "unresolved", "reject"):
        rows = vectors()
        rows[123] = {
            **rows[123],
            "outcome": outcome,
            "discarded": outcome in ("error", "unresolved"),
            "failure_stage": "sync_commit",
            "error": "synthetic-error",
        }
        assert classify(rows, PROFILE, summary(rows)).status == "FAIL"
    rows = vectors()
    rows[0] = {**rows[0], "new_events": 8}
    assert classify(rows, PROFILE, summary(rows)).status == "FAIL"


def test_missing_vector_or_counter_cannot_pass() -> None:
    rows = vectors()
    assert classify(rows[:-1], PROFILE, summary(rows)).status == "INCOMPLETE"
    wrong = {**summary(rows), "success_events": 2999}
    assert classify(rows, PROFILE, wrong).status == "INCOMPLETE"


def test_nearest_rank_uses_every_result() -> None:
    assert p95(list(range(1, 101))) == 95
    with pytest.raises(ValueError):
        p95([float("nan")])


def test_instability_is_terminal_even_below_absolute_threshold() -> None:
    rows = [
        {**row, "result_us": row["scheduled_us"] + (20000 if index < 200 else 40000)}
        for index, row in enumerate(vectors())
    ]
    decision = classify(rows, PROFILE, summary(rows))
    assert decision.status == "FAIL" and "terminal instability" in decision.reasons


def test_queue_growth_is_terminal() -> None:
    rows = vectors()
    delayed = [
        {**row, "result_us": row["scheduled_us"] + 3000000} if index >= 190 else row
        for index, row in enumerate(rows)
    ]
    decision = classify(delayed, PROFILE, summary(delayed))
    assert decision.status == "FAIL" and "queue growth >1000 events" in decision.reasons


def test_borderline_all_three_repeats_and_no_baseline_rescue() -> None:
    clean = Decision("PASS", ())
    border = Decision("PASS", (), repeat_required=True)
    failed = Decision("FAIL", ("lookup p95 >20ms",))
    assert (
        experiment({1: (clean, ()), 10: (clean, ()), 100: (clean, ())}).status == "PASS"
    )
    assert (
        experiment(
            {1: (border, (clean, clean)), 10: (clean, ()), 100: (clean, ())}
        ).status
        == "INCOMPLETE"
    )
    assert (
        experiment(
            {1: (border, (clean, clean, clean)), 10: (clean, ()), 100: (clean, ())}
        ).status
        == "PASS"
    )
    assert (
        experiment(
            {1: (failed, (clean, clean, clean)), 10: (clean, ()), 100: (clean, ())}
        ).status
        == "FAIL"
    )
    assert experiment({1: (clean, ())}).status == "INCOMPLETE"


def test_exact_total_budget_and_nonrenewable_restart() -> None:
    validate_budget(plan())
    assert sum(phase.seconds for phase in plan()) == 3300
    with pytest.raises(ValueError):
        validate_budget((*plan()[:-1], replace(plan()[-1], seconds=301)))
    budget = RoundBudget(100, 100 + 25 * MINUTE_US, 100 + 11 * MINUTE_US)
    restored = RoundBudget(**json.loads(json.dumps(budget.__dict__)))
    assert restored == budget and sum(restored.bound().values()) == 89
    with pytest.raises(ValueError):
        restored.check(restored.deadline_us + 1, 0)
    with pytest.raises(ValueError):
        restored.check(101, 3 * MINUTE_US + 1)
    with pytest.raises(ValueError):
        replace(restored, deadline_us=restored.deadline_us + 1).check(101, 0)


def test_native_lsn_format_and_missing_evidence_fail_closed() -> None:
    assert parse_lsn("2/4DDC8B0") == 0x204DDC8B0
    assert parse_lsn("A/FFFFFFFF") == 0xAFFFFFFFF
    with pytest.raises(ValueError):
        parse_lsn("bad")
    assert validate_evidence({})[0] == "ADR_REVIEW_REQUIRED"


@pytest.mark.parametrize(
    "envs,dimensions,keys,business",
    [
        (["00000000-0000-0000-0000-000000000000"], [], [], False),
        ([None], [2], ["x"], False),
        (["bad-uuid"], [2], ["x"], False),
        (["00000000-0000-0000-0000-000000000000"], [True], ["x"], False),
        (["00000000-0000-0000-0000-000000000000"], ["purchase"], ["string"], True),
    ],
)
def test_untyped_null_or_ragged_arrays_rejected(
    envs: list, dimensions: list, keys: list, business: bool
) -> None:
    with pytest.raises((ValueError, TypeError)):
        validate_triples(envs, dimensions, keys, business=business)


def test_source_freeze_includes_runtime_config() -> None:
    hashes = source_hashes()
    assert {
        "compose.yml",
        "sql/replication.sh",
        ".gitignore",
        "run_frozen.py",
    } <= hashes.keys()
    assert not any("target/" in name or "results/" in name for name in hashes)


def test_o7_provisional_target_is_metadata_not_an_execution_gate(
    tmp_path, monkeypatch
) -> None:
    import run_frozen
    from dataclasses import asdict
    from freeze import RESOURCES, SEED

    monkeypatch.setattr(run_frozen, "ROOT", tmp_path)
    monkeypatch.setattr(run_frozen, "RUN", tmp_path)
    monkeypatch.setattr(run_frozen, "source_hashes", lambda: {"source": "unchanged"})
    physical = tmp_path / "physical-summary.json"
    physical.write_text(json.dumps({"status": "PASS", "timed_load_allowed": True}))
    manifest = {
        "source_sha256": {"source": "unchanged"},
        "file_hashes": {},
        "phase_plan": [asdict(phase) for phase in plan()],
        "resources": RESOURCES,
        "seed": SEED,
        "status": "FROZEN_BEFORE_PERFORMANCE",
        "owner_o7_confirmed": False,
        "target_notice": "PRELIMINARY 1000 EPS under 0-01",
        "independent_physical_review_id": "native-reviewed",
        "performance_go_id": "window-go",
    }
    path = tmp_path / "manifest.json"
    path.write_text(json.dumps(manifest))
    observed, problems = run_frozen.verify(path)
    assert observed["owner_o7_confirmed"] is False
    assert problems == []

    # Every actual gate remains terminal; the O-7 metadata creates no new gate.
    physical.write_text(
        json.dumps({"status": "ADR_REVIEW_REQUIRED", "timed_load_allowed": False})
    )
    path.write_text(
        json.dumps(
            {
                **manifest,
                "status": "PREPARED_BLOCKED_ADR_REVIEW_REQUIRED",
                "independent_physical_review_id": None,
                "performance_go_id": None,
            }
        )
    )
    _, problems = run_frozen.verify(path)
    assert problems == [
        "physical healthy-boundary proof is ADR_REVIEW_REQUIRED",
        "preparation snapshot is BLOCKED; not a performance authorization",
        "independent native physical review missing",
        "stage2 performance GO missing",
    ]
