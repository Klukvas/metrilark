"""Offline tests of the tie between a 503's Retry-After class and its reason in ingest_responses_total."""
from __future__ import annotations

import copy
import importlib.util
import re
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
UNAVAILABLE_RS = ROOT / "crates/ingestion/src/journal/unavailable.rs"
RETRY_RS = ROOT / "crates/ingestion/src/retry.rs"


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


verdict = load("metrilark_chaos_verdict", HERE / "verdict.py")
scenarios = load("metrilark_chaos_scenarios", HERE / "scenarios.py")
SOURCE = {"basis": "из кода", "ref": "crates/x.rs:1", "why": "test"}
T0 = 1_800_000_000.0


def between(text: str, start: str, end: str) -> str:
    return text[text.index(start):text.index(end, text.index(start))]


def code_table() -> dict[str, int]:
    """reason label → base seconds, read from class() and code() of unavailable.rs and base_seconds() of retry.rs."""
    source = UNAVAILABLE_RS.read_text()
    bases = {name: int(seconds) for name, seconds in re.findall(
        r"Self::(\w+) => (\d+),", between(RETRY_RS.read_text(), "fn base_seconds", "pub const fn bounds"))}
    classes: dict[str, int] = {}
    arms = between(source, "pub const fn class", "pub const fn code")
    for variants, retry_class in re.findall(r"((?:\|?\s*Self::\w+\s*)+)=> RetryClass::(\w+)", arms):
        classes.update(dict.fromkeys(re.findall(r"Self::(\w+)", variants), bases[retry_class]))
    codes = dict(re.findall(r'Self::(\w+) => "(\w+)"', between(source, "pub const fn code", "#[cfg(test)]")))
    return {codes[variant]: base for variant, base in classes.items()}


def answer(retry_after: str | None, path: str = "direct", outcome: str = "503") -> dict:
    return {"path": path, "sent": T0, "done": T0 + 0.1, "outcome": outcome, "accepted": outcome == "202",
            "retry_after": retry_after, "event_id": "id"}


def judge(requests: list[dict], before: object, after: object, replicas: object = ("INGEST",)):
    data = {"requests": requests, "refusals_before": before, "refusals_after": after,
            "refusal_replicas": list(replicas) if replicas is not None else None}
    return verdict.evaluate_one({"kind": "retry_after_matches_reasons", "source": SOURCE}, data)[0]


class Table(unittest.TestCase):
    def test_the_table_is_crates_ingestion_src_journal_unavailable_rs(self) -> None:
        table = code_table()
        self.assertGreater(len(table), 50)
        self.assertEqual(verdict.REASON_CLASSES, table)

    def test_answer_classes_do_not_overlap(self) -> None:
        self.assertEqual([verdict.answer_class(value) for value in ("1", "4", "6", "12", "18", "9", None)],
                         [1, 5, 5, 15, 15, None, None])


class Tie(unittest.TestCase):
    def test_the_class_of_the_reason_passes(self) -> None:
        result = judge([answer("5"), answer("13"), answer("4", path="backend"), answer(None, outcome="202")],
                       {"INGEST": {"pool_exhausted": 7.0}},
                       {"INGEST": {"pool_exhausted": 9.0, "backend_key_ttl_expired": 1.0,
                                   "budget_snapshot_stale": 1.0}})
        self.assertTrue(result.passed, result.detail)

    def test_a_class_15_answer_for_a_class_5_reason_fails(self) -> None:
        result = judge([answer("5"), answer("15")], {"INGEST": {}}, {"INGEST": {"ack_deadline": 2.0}})
        self.assertFalse(result.passed)
        self.assertNotIn("не измерено", result.detail)
        self.assertIn("{5: 1, 15: 1}", result.detail)

    def test_a_class_5_answer_for_a_class_15_reason_fails(self) -> None:
        result = judge([answer("6")], {"INGEST": {}}, {"INGEST": {"budget_snapshot_stale": 1.0}})
        self.assertFalse(result.passed)

    def test_other_traffic_only_adds_room(self) -> None:
        result = judge([answer("15")], {"INGEST": {"journal_full": 3.0}},
                       {"INGEST": {"journal_full": 40.0, "pool_exhausted": 9.0}})
        self.assertTrue(result.passed, result.detail)

    def test_missing_counters_are_not_evaluated(self) -> None:
        for before, after in ((None, {"INGEST": {}}), ({"INGEST": {}}, None), ({}, {"INGEST": {}})):
            with self.subTest(before=before, after=after):
                result = judge([answer("5")], before, after)
                self.assertFalse(result.passed)
                self.assertIn("не измерено", result.detail)

    def test_a_replica_whose_counter_fell_restarted_and_is_not_counted(self) -> None:
        result = judge([answer("5")], {"INGEST": {"ack_deadline": 9.0}}, {"INGEST": {"ack_deadline": 2.0}})
        self.assertFalse(result.passed)
        self.assertIn("не измерено", result.detail)

    def test_a_reason_without_a_class_is_not_evaluated(self) -> None:
        result = judge([answer("5")], {"INGEST": {}}, {"INGEST": {"temporarily_unavailable": 1.0}})
        self.assertFalse(result.passed)
        self.assertIn("temporarily_unavailable", result.detail)

    def test_growth_counts_only_replicas_read_both_times(self) -> None:
        before = {"INGEST": {}}
        after = {"INGEST": {"ack_deadline": 1.0}, "INGEST_B": {"ack_deadline": 50.0}}
        passing = judge([answer("5")], before, after, replicas=("INGEST", "INGEST_B"))
        self.assertTrue(passing.passed, passing.detail)
        unproven = judge([answer("5"), answer("5")], before, after, replicas=("INGEST", "INGEST_B"))
        self.assertFalse(unproven.passed)
        self.assertIn("не измерено", unproven.detail)
        proven = judge([answer("5"), answer("5")], before, {"INGEST": {"ack_deadline": 1.0}})
        self.assertFalse(proven.passed)
        self.assertNotIn("не измерено", proven.detail)


class Declared(unittest.TestCase):
    def setUp(self) -> None:
        self.document = scenarios.load(HERE / "scenarios.json")

    def test_every_drill_judging_retry_after_ties_it_to_the_reason(self) -> None:
        tied = sorted(name for name, scenario in self.document["scenarios"].items()
                      if any(item["kind"] == "retry_after_matches_reasons" for item in scenario["invariants"]))
        self.assertEqual(tied, ["control_pg_pause", "journal_pause"])

    def test_a_range_without_the_tie_is_refused(self) -> None:
        scenario = copy.deepcopy(self.document["scenarios"]["journal_pause"])
        scenario["invariants"] = [item for item in scenario["invariants"]
                                  if item["kind"] != "retry_after_matches_reasons"]
        with self.assertRaisesRegex(ValueError, "needs retry_after_matches_reasons"):
            scenarios.validate_scenario("journal_pause", scenario)

    def test_the_tie_is_refused_when_ingest_restarts(self) -> None:
        scenario = copy.deepcopy(self.document["scenarios"]["control_pg_pause_cold"])
        scenario["invariants"].append({"kind": "retry_after_matches_reasons", "source": SOURCE})
        with self.assertRaisesRegex(ValueError, "restarts ingest"):
            scenarios.validate_scenario("control_pg_pause_cold", scenario)


if __name__ == "__main__":
    unittest.main()
