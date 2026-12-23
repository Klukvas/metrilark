"""Offline tests of the drill verdict: each invariant on a good and a bad fixture, and missing readings."""
from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


verdict = load("metrilark_chaos_verdict", HERE / "verdict.py")
SOURCE = {"basis": "из документа", "ref": "docs/x.md:1", "why": "test"}
T0 = 1_800_000_000.0  # fault_start, on a whole minute
START, UNDO, END = T0, T0 + 30, T0 + 120


def spec(kind: str, **params) -> dict:
    return {"kind": kind, "source": SOURCE, **params}


def row(sent: float, outcome: str = "202", path: str = "direct", accepted: bool | None = None,
        took: float = 0.05, retry_after: bool | str = False, event_id: str | None = None) -> dict:
    return {"path": path, "sent": sent, "done": sent + took, "outcome": outcome,
            "accepted": outcome == "202" if accepted is None else accepted, "retry_after": retry_after,
            "event_id": event_id or f"id-{path}-{sent}"}


def traffic(errors_from: float, errors_to: float, outcome: str = "503", path: str = "direct",
            begin: float = T0 - 20, end: float = END, step: float = 0.2, **extra) -> list[dict]:
    rows, at = [], begin
    while at < end:
        rows.append(row(at, outcome if errors_from <= at < errors_to else "202", path, **extra))
        at = round(at + step, 3)
    return rows


def facts(requests: list[dict], **extra) -> dict:
    base = {"requests": requests, "timeline": {"fault_start": START, "undo_done": UNDO, "end": END},
            "probes": [], "stores": {}, "catch_up_s": None}
    base.update(extra)
    return base


def check(kind: str, data: dict, **params) -> list:
    return verdict.evaluate_one(spec(kind, **params), data)


class Classes(unittest.TestCase):
    def test_classes_follow_the_availability_method(self) -> None:
        self.assertEqual(verdict.outcome_class("202"), "good")
        self.assertEqual(verdict.outcome_class("409"), "good")
        self.assertEqual(verdict.outcome_class("429"), "excluded")
        for bad in ("500", "502", "503", "504", "timeout", "connection_error"):
            self.assertEqual(verdict.outcome_class(bad), "bad", bad)

    def test_stable_recovery_needs_every_later_request_accepted(self) -> None:
        rows = [row(START + 31), row(START + 32, "503"), row(START + 33), row(START + 34)]
        self.assertEqual(verdict.stable_recovery(rows, UNDO), START + 33)
        self.assertIsNone(verdict.stable_recovery([row(START + 31), row(START + 40, "503")], UNDO))

    def test_bad_minutes_ignore_thin_minutes(self) -> None:
        self.assertEqual(verdict.bad_minutes([row(T0 + i, "503") for i in range(10)]), 0)
        self.assertEqual(verdict.bad_minutes([row(T0 + i, "503") for i in range(30)]), 1)


class Acceptance(unittest.TestCase):
    def test_all_accepted_good_and_bad(self) -> None:
        self.assertTrue(check("all_accepted", facts(traffic(0, 0)), path="direct", min_share=1.0)[0].passed)
        result = check("all_accepted", facts(traffic(START, START + 1)), path="direct", min_share=1.0)[0]
        self.assertFalse(result.passed)
        self.assertIn("503", result.detail)

    def test_no_requests_is_not_a_pass(self) -> None:
        self.assertFalse(check("all_accepted", facts([]), path="direct", min_share=1.0)[0].passed)


class Stores(unittest.TestCase):
    def setUp(self) -> None:
        self.rows = [row(T0 + i) for i in range(10)] + [row(T0 + 11, "503")]
        self.ids = [r["event_id"] for r in self.rows if r["accepted"]]

    def found(self, ids: list[str], rows: int | None = None) -> dict:
        return {"found_ids": ids, "rows": len(ids) if rows is None else rows}

    def test_no_loss_when_every_accepted_id_is_found(self) -> None:
        data = facts(self.rows, stores={"journal": self.found(self.ids), "clickhouse": self.found(self.ids)},
                     drain_s=3.0)
        results = check("no_loss", data, stores=["journal", "clickhouse"])
        self.assertTrue(all(c.passed for c in results))
        self.assertIn("3.0 с", results[1].detail)

    def test_loss_fails_and_names_the_missing_id(self) -> None:
        data = facts(self.rows, stores={"journal": self.found(self.ids), "clickhouse": self.found(self.ids[1:])})
        results = check("no_loss", data, stores=["journal", "clickhouse"])
        self.assertEqual([c.passed for c in results], [True, False])
        self.assertIn(self.ids[0], results[1].detail)
        self.assertIn("не дождался", results[1].detail)

    def test_same_count_with_another_id_is_a_loss(self) -> None:
        """A count would match here: one id is missing and an unrelated one is there."""
        other = self.ids[1:] + ["id-not-sent"]
        data = facts(self.rows, stores={"journal": self.found(other)})
        self.assertFalse(check("no_loss", data, stores=["journal"])[0].passed)

    def test_duplicate_fails(self) -> None:
        data = facts(self.rows, stores={"journal": self.found(self.ids), "clickhouse": self.found(self.ids, 11)})
        self.assertEqual([c.passed for c in check("no_duplicates", data, stores=["journal", "clickhouse"])],
                         [True, False])

    def test_missing_store_reading_is_a_failure(self) -> None:
        data = facts(self.rows, stores={"journal": None})
        results = check("no_loss", data, stores=["journal", "clickhouse"])
        self.assertFalse(any(c.passed for c in results))
        self.assertTrue(all("не измерено" in c.detail for c in results))

    def test_nothing_accepted_proves_nothing(self) -> None:
        data = facts([row(T0, "503")], stores={"journal": {"found": 0, "rows": 0}})
        self.assertFalse(check("no_loss", data, stores=["journal"])[0].passed)


class Recovery(unittest.TestCase):
    def test_catch_up_in_and_over_budget_and_missing(self) -> None:
        self.assertTrue(check("catch_up_within", facts([], catch_up_s=12.0), budget_s=240)[0].passed)
        self.assertFalse(check("catch_up_within", facts([], catch_up_s=300.0), budget_s=240)[0].passed)
        self.assertFalse(check("catch_up_within", facts([], catch_up_s=None), budget_s=240)[0].passed)

    def test_errors_inside_the_window_pass(self) -> None:
        data = facts(traffic(START, UNDO + 3, "connection_error"))
        self.assertTrue(check("errors_only_during_fault", data, path="direct", anchor="undo", grace_s=5)[0].passed)

    def test_errors_after_the_window_fail(self) -> None:
        data = facts(traffic(START, UNDO + 20, "connection_error"))
        self.assertFalse(check("errors_only_during_fault", data, path="direct", anchor="undo", grace_s=5)[0].passed)

    def test_errors_before_the_fault_fail(self) -> None:
        data = facts(traffic(START - 10, UNDO, "503"))
        self.assertFalse(check("errors_only_during_fault", data, path="direct", anchor="undo", grace_s=5)[0].passed)

    def test_anchor_at_fault_start(self) -> None:
        good = facts(traffic(START, START + 12, "503"))
        bad = facts(traffic(START, START + 25, "503"))
        params = {"path": "direct", "anchor": "fault_start", "grace_s": 20}
        self.assertTrue(check("errors_only_during_fault", good, **params)[0].passed)
        self.assertFalse(check("errors_only_during_fault", bad, **params)[0].passed)

    def test_no_traffic_after_the_window_is_unmeasured(self) -> None:
        data = facts(traffic(START, UNDO, "503", end=UNDO + 1))
        result = check("errors_only_during_fault", data, path="direct", anchor="undo", grace_s=5)[0]
        self.assertFalse(result.passed)
        self.assertIn("не измерено", result.detail)

    def test_recovers_within(self) -> None:
        self.assertTrue(check("recovers_within", facts(traffic(START, UNDO + 10)), path="direct", budget_s=60)[0].passed)
        self.assertFalse(check("recovers_within", facts(traffic(START, UNDO + 80)), path="direct", budget_s=60)[0].passed)

    def test_bad_minutes_match_the_outage(self) -> None:
        data = facts(traffic(START, START + 25, "503"))
        self.assertTrue(check("bad_minutes_match", data, path="direct", tolerance_min=1)[0].passed)

    def test_bad_minutes_far_from_the_outage_fail(self) -> None:
        rows = traffic(START, START + 25, "503") + traffic(START + 300, START + 330, "503", begin=START + 290,
                                                           end=START + 400)
        self.assertFalse(check("bad_minutes_match", facts(rows), path="direct", tolerance_min=1)[0].passed)


class Responses(unittest.TestCase):
    def test_allowed_outcomes(self) -> None:
        good = facts(traffic(START, UNDO, "503"))
        bad = facts(traffic(START, UNDO, "503") + [row(START + 5, "500")])
        params = {"path": "direct", "outcomes": ["202", "503"]}
        self.assertTrue(check("allowed_outcomes", good, **params)[0].passed)
        self.assertFalse(check("allowed_outcomes", bad, **params)[0].passed)

    def test_retry_after_on_every_503(self) -> None:
        good = facts(traffic(START, UNDO, "503", retry_after="5"))
        bad = facts(traffic(START, UNDO, "503"))
        self.assertTrue(check("retry_after_on_503", good, path="direct", classes=[5])[0].passed)
        self.assertFalse(check("retry_after_on_503", bad, path="direct", classes=[5])[0].passed)

    def test_retry_after_without_any_503_is_unmeasured(self) -> None:
        self.assertFalse(check("retry_after_on_503", facts(traffic(0, 0)), path="direct", classes=[5])[0].passed)

    def test_slow_or_timed_out_responses_fail(self) -> None:
        self.assertTrue(check("response_time_max", facts(traffic(0, 0)), path="direct", max_s=30)[0].passed)
        slow = facts(traffic(0, 0) + [row(START + 1, "503", took=31)])
        timeout = facts(traffic(0, 0) + [row(START + 1, "timeout", took=29)])
        self.assertFalse(check("response_time_max", slow, path="direct", max_s=30)[0].passed)
        self.assertFalse(check("response_time_max", timeout, path="direct", max_s=30)[0].passed)


class Readiness(unittest.TestCase):
    def probes(self, inside: int | str, last: int | str = 200) -> list[dict]:
        return [{"at": START - 5, "probe": "ingest", "status": 200}, {"at": START + 5, "probe": "ingest", "status": inside},
                {"at": END, "probe": "ingest", "status": last}]

    def test_expected_not_ready(self) -> None:
        params = {"probe": "ingest", "during_fault": "not_ready"}
        self.assertTrue(check("readiness", facts([], probes=self.probes(503)), **params)[0].passed)
        self.assertFalse(check("readiness", facts([], probes=self.probes(200)), **params)[0].passed)

    def test_expected_ready(self) -> None:
        params = {"probe": "ingest", "during_fault": "ready"}
        self.assertTrue(check("readiness", facts([], probes=self.probes(200)), **params)[0].passed)
        self.assertFalse(check("readiness", facts([], probes=self.probes("error")), **params)[0].passed)

    def test_not_ready_at_the_end_fails_even_when_observing(self) -> None:
        params = {"probe": "ingest", "during_fault": "observe"}
        self.assertFalse(check("readiness", facts([], probes=self.probes(503, last=503)), **params)[0].passed)

    def test_no_probe_in_the_window_is_unmeasured(self) -> None:
        params = {"probe": "worker", "during_fault": "observe"}
        self.assertFalse(check("readiness", facts([], probes=self.probes(503)), **params)[0].passed)


class RoundTwo(unittest.TestCase):
    def test_a_request_sent_before_the_fault_and_cut_by_it_is_inside(self) -> None:
        rows = traffic(0, 0) + [row(START - 0.5, "connection_error", took=1.0)]
        params = {"path": "direct", "anchor": "undo", "grace_s": 5}
        self.assertTrue(check("errors_only_during_fault", facts(rows), **params)[0].passed)

    def test_a_request_finished_before_the_fault_is_still_outside(self) -> None:
        rows = traffic(0, 0) + [row(START - 2, "503", took=1.0)]
        params = {"path": "direct", "anchor": "undo", "grace_s": 5}
        self.assertFalse(check("errors_only_during_fault", facts(rows), **params)[0].passed)

    def test_class_bounds_round_inwards_like_the_server(self) -> None:
        self.assertEqual([verdict.retry_after_bounds(base) for base in (1, 5, 15)], [(1, 1), (4, 6), (12, 18)])

    def jittered(self, *values: str | None) -> dict:
        return facts(traffic(0, 0) + [row(START + 1 + index, "503", retry_after=value)
                                      for index, value in enumerate(values)])

    def test_the_live_jitter_of_the_5_s_class_passes(self) -> None:
        passed, = check("retry_after_on_503", self.jittered("4", "5", "6", " 6"), path="direct", classes=[5])
        self.assertTrue(passed.passed, passed.detail)
        self.assertIn("4..6", passed.name)

    def test_outside_the_class_range_or_missing_fails(self) -> None:
        for value in ("3", "7", "15", "5.0", "soon", None, ""):
            with self.subTest(value=value):
                self.assertFalse(check("retry_after_on_503", self.jittered("5", value), path="direct",
                                       classes=[5])[0].passed)

    def test_two_classes_accept_either_range_only(self) -> None:
        params = {"path": "direct", "classes": [5, 15]}
        self.assertTrue(check("retry_after_on_503", self.jittered("4", "12", "18"), **params)[0].passed)
        self.assertFalse(check("retry_after_on_503", self.jittered("9"), **params)[0].passed)
        self.assertFalse(check("retry_after_on_503", self.jittered("1"), **params)[0].passed)

    def test_backend_key_turns_to_503_after_its_ttl(self) -> None:
        timeline = {"fault_start": START, "undo_start": UNDO + 60, "undo_done": UNDO + 61, "end": END + 60}
        params = {"path": "backend", "outcomes": ["503"], "from_s": 65}
        good = facts(traffic(START + 40, UNDO + 60, "503", path="backend", end=END + 60), timeline=timeline)
        late = facts(traffic(START + 80, UNDO + 60, "503", path="backend", end=END + 60), timeline=timeline)
        self.assertTrue(check("outcomes_in_window", good, **params)[0].passed)
        result = check("outcomes_in_window", late, **params)[0]
        self.assertFalse(result.passed)
        self.assertIn("202", result.detail)

    def test_window_without_requests_is_unmeasured(self) -> None:
        result = check("outcomes_in_window", facts([row(START - 5)]), path="direct", outcomes=["503"], from_s=0)[0]
        self.assertFalse(result.passed)
        self.assertIn("не измерено", result.detail)

    def test_a_request_answered_after_the_undo_began_is_not_judged_in_the_window(self) -> None:
        rows = [row(START + 1, "503"), row(UNDO - 1, "202", took=3)]
        self.assertTrue(check("outcomes_in_window", facts(rows, timeline={"fault_start": START, "undo_start": UNDO}),
                              path="direct", outcomes=["503"], from_s=0)[0].passed)

    def probes(self, statuses: list) -> list[dict]:
        return [{"at": START + 20 + i, "probe": "ingest", "status": status} for i, status in enumerate(statuses)]

    def test_readiness_window_after_the_cold_restart(self) -> None:
        timeline = {"fault_start": START, "midway_done": START + 20, "undo_start": START + 30, "undo_done": START + 31}
        params = {"probe": "ingest", "expect": "not_ready", "start": "midway_done", "skip_s": 2}
        good = self.probes(["error", "error", 503, 503, 503, 503, 503, 503, 503, 503, 503, 200])
        ready = self.probes(["error", "error", 503, 503, 200, 503, 503, 503, 503, 503, 503, 200])
        never_back = self.probes(["error", "error"] + [503] * 10)
        self.assertTrue(check("readiness_window", facts([], probes=good, timeline=timeline), **params)[0].passed)
        self.assertFalse(check("readiness_window", facts([], probes=ready, timeline=timeline), **params)[0].passed)
        self.assertFalse(check("readiness_window", facts([], probes=never_back, timeline=timeline), **params)[0].passed)
        self.assertFalse(check("readiness_window", facts([], probes=good, timeline={}), **params)[0].passed)


class Whole(unittest.TestCase):
    SCENARIO = {"promise": "p", "does_not_prove": "d",
                "fault": {"action": "pause_container", "target": "clickhouse", "duration_s": 30},
                "invariants": [spec("degraded_entered")]}

    def test_degraded_rows(self) -> None:
        self.assertTrue(verdict.evaluate(self.SCENARIO, facts([], degraded_rows=1))[-1].passed)
        self.assertFalse(verdict.evaluate(self.SCENARIO, facts([], degraded_rows=0))[-1].passed)
        self.assertFalse(verdict.evaluate(self.SCENARIO, facts([], degraded_rows=None))[-1].passed)

    def test_a_fault_never_undone_fails_the_run(self) -> None:
        data = facts([], degraded_rows=1, timeline={"fault_start": START})
        checks = verdict.evaluate(self.SCENARIO, data)
        self.assertFalse(verdict.passed(checks))
        self.assertIn("FAIL", verdict.render("x", self.SCENARIO, checks, data["timeline"]))

    def test_per_second_table(self) -> None:
        table = verdict.per_second(facts([row(T0 + 0.1), row(T0 + 0.5, "503"), row(T0 + 1.2)]))
        self.assertEqual(table["direct"][str(int(T0))], {"202": 1, "503": 1})


if __name__ == "__main__":
    unittest.main()
