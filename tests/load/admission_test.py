"""Offline tests of the shared admission wait: its bound, the poll, the refusal reasons and the
resumable target file."""
from __future__ import annotations

import calendar
import importlib.util
import json
import re
import sys
import tempfile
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


admission = load("metrilark_load_admission", HERE / "admission.py")


class Refused(RuntimeError):
    pass


def at(text: str) -> float:
    date, clock = text.split("T")
    return float(calendar.timegm(tuple(int(part) for part in date.split("-") + clock.split(":")) + (0, 0, 0)))


class Bound(unittest.TestCase):
    def test_the_bound_is_cache_plus_window_read_plus_margin(self) -> None:
        self.assertEqual(admission.ADMISSION_BOUND_S, 60 + 73 + 47)
        self.assertEqual(admission.ADMISSION_BOUND_S, 180)

    def test_deadline_counts_from_the_payment_or_from_a_later_continuation(self) -> None:
        paid = at("2026-12-21T07:02:34")
        self.assertEqual(admission.admission_deadline(paid, paid), at("2026-12-21T07:05:34"))
        later = at("2026-12-21T07:30:00")
        self.assertEqual(admission.admission_deadline(paid, later), later + 180)


class Clock:
    def __init__(self, now: float = 0.0) -> None:
        self.now = now

    def __call__(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.now += seconds


class WaitAdmitted(unittest.TestCase):
    def test_503_until_the_window_then_202(self) -> None:
        answers, clock = iter([(503, b"x")] * 3 + [(202, b"ok")]), Clock()
        done = admission.wait_admitted(lambda: next(answers), "pub_1", 100, clock, clock.sleep)
        self.assertEqual(done, 3 * admission.ADMISSION_POLL_S)

    def test_another_status_fails_at_once(self) -> None:
        clock = Clock()
        with self.assertRaisesRegex(RuntimeError, "answered 400"):
            admission.wait_admitted(lambda: (400, b"bad"), "pub_1", 100, clock, clock.sleep)
        self.assertEqual(clock.now, 0.0)

    def test_past_the_deadline_it_says_to_run_setup_again(self) -> None:
        clock = Clock()
        with self.assertRaisesRegex(RuntimeError, "still 503 .*run setup again"):
            admission.wait_admitted(lambda: (503, b"x"), "pub_1", 12, clock, clock.sleep)
        self.assertEqual(clock.now, 15.0)

    def test_every_site_under_one_deadline_and_the_expected_time_is_printed(self) -> None:
        paid = at("2026-12-21T07:02:34")
        clock, said, asked = Clock(paid), [], []
        answers = {"pub_1": iter([(503, b"x"), (202, b"ok")]), "pub_2": iter([(202, b"ok")])}

        def post(public_id: str) -> tuple[int, bytes]:
            asked.append(public_id)
            return next(answers[public_id])

        admission.wait_all(post, ["pub_1", "pub_2"], paid, said.append, clock, clock.sleep)
        self.assertEqual(asked, ["pub_1", "pub_1", "pub_2"])
        self.assertIn("until 2026-12-21T07:05:34Z", said[0])
        self.assertIn("within 180 s", said[0])
        self.assertNotIn("defect", said[0])


LATE = (503, b'{"code":"temporarily_unavailable","message":"x"}')


class Ingest:
    """Answers in turn; each 503 bumps ingest_responses_total for its reason, as the real handler does."""

    def __init__(self, clock: Clock, answers: list[tuple[int, bytes, str | None]], readable: bool = True) -> None:
        self.clock, self.answers, self.readable, self.totals = clock, iter(answers), readable, {}

    def post(self) -> tuple[int, bytes]:
        status, body, reason = next(self.answers)
        if reason:
            self.totals[reason] = self.totals.get(reason, 0.0) + 1
        return status, body

    def counts(self) -> dict[str, dict[str, float]]:
        return {"INGEST": dict(self.totals)} if self.readable else {}


class WatchedRefusals(unittest.TestCase):
    PAID = at("2026-12-21T07:02:34")

    def wait(self, ingest: Ingest, said: list[str]) -> float:
        return admission.wait_all(lambda _: ingest.post(), ["pub_1"], self.PAID, said.append, ingest.clock,
                                  ingest.clock.sleep, counts=ingest.counts)

    def test_the_live_sequence_of_the_fixed_build_is_admitted_in_ten_seconds(self) -> None:
        clock, said = Clock(self.PAID + 1), []
        ingest = Ingest(clock, [(*LATE, "budget_snapshot_missing")] * 2 + [(202, b"ok", None)])
        self.assertEqual(self.wait(ingest, said), self.PAID + 11)
        self.assertEqual(len(said), 2)
        self.assertIn("2026-12-21T07:02:35Z pub_1: still 503, code temporarily_unavailable, "
                      "reason budget_snapshot_missing; 180 s left", said[1])

    def test_a_change_of_refusal_is_printed(self) -> None:
        clock, said = Clock(self.PAID), []
        self.wait(Ingest(clock, [(*LATE, "budget_snapshot_missing"), (429, b'{"code":"rate_limited"}', None),
                                 (202, b"ok", None)]), said)
        self.assertIn("still 429, code rate_limited, reason not seen", said[2])

    def test_an_unchanged_refusal_is_printed_again_every_minute(self) -> None:
        clock, said = Clock(self.PAID), []
        polls = int(admission.PROGRESS_EVERY_S / admission.ADMISSION_POLL_S)
        self.wait(Ingest(clock, [(*LATE, "budget_snapshot_missing")] * (polls + 1) + [(202, b"ok", None)]), said)
        self.assertEqual(len(said[1:]), 2)
        self.assertIn("07:03:34Z", said[2])

    def test_a_missing_snapshot_past_the_bound_says_to_run_setup_again(self) -> None:
        clock = Clock(self.PAID)
        with self.assertRaisesRegex(RuntimeError, "still 503 at 2026-12-21T07:05:34Z.*run setup again"):
            self.wait(Ingest(clock, [(*LATE, "budget_snapshot_missing")] * 100), [])
        self.assertEqual(clock.now, self.PAID + 180)

    def test_the_late_window_of_an_old_build_stops_and_names_it(self) -> None:
        clock = Clock(self.PAID)
        with self.assertRaisesRegex(RuntimeError, "cp_snapshot_inconsistent.*older commit"):
            self.wait(Ingest(clock, [(*LATE, "cp_snapshot_inconsistent")]), [])
        self.assertEqual(clock.now, self.PAID)

    def test_another_503_reason_stops_at_once(self) -> None:
        clock = Clock(self.PAID)
        with self.assertRaisesRegex(RuntimeError, "pub_1: ingest answered 503 for journal_unavailable"):
            self.wait(Ingest(clock, [(*LATE, "journal_unavailable")]), [])
        self.assertEqual(clock.now, self.PAID)

    def test_unreadable_metrics_keep_waiting_and_say_so(self) -> None:
        clock, said = Clock(self.PAID), []
        self.wait(Ingest(clock, [(503, b"not json", "journal_unavailable"), (202, b"ok", None)], readable=False), said)
        self.assertIn("still 503, code -, reason metrics unreadable", said[1])

    def test_growth_counts_only_on_replicas_read_both_times(self) -> None:
        before = {"INGEST": {"budget_snapshot_missing": 3.0}}
        after = {"INGEST": {"budget_snapshot_missing": 4.0}, "INGEST_B": {"journal_unavailable": 9.0}}
        self.assertEqual(admission.grown_reasons(before, after), {"budget_snapshot_missing"})
        self.assertEqual(admission.grown_reasons(after, before), frozenset())
        self.assertIsNone(admission.grown_reasons({"INGEST": {}}, {"INGEST_B": {"x": 1.0}}))

    def test_without_metrics_every_503_waits(self) -> None:
        clock, said = Clock(self.PAID), []
        admission.wait_all(lambda _: (LATE[0], LATE[1]) if clock.now == self.PAID else (202, b"ok"), ["pub_1"],
                           self.PAID, said.append, clock, clock.sleep)
        self.assertIn("reason not read", said[1])


class TargetFile(unittest.TestCase):
    PENDING = {"run": "abc", "organizations": ["org_1"], "paid_at": 1.0, "admitted": False}

    def setUp(self) -> None:
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.path = Path(self.folder.name) / "targets.json"

    def test_save_is_private_and_replaces_the_file(self) -> None:
        admission.save_private(self.path, self.PENDING)
        admission.save_private(self.path, {**self.PENDING, "admitted": True})
        self.assertTrue(json.loads(self.path.read_text())["admitted"])
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o600)
        self.assertFalse(self.path.with_suffix(".tmp").exists())

    def test_an_unfinished_target_is_continued(self) -> None:
        admission.save_private(self.path, self.PENDING)
        self.assertEqual(admission.pending(self.path, ("run", "organizations"), Refused), self.PENDING)

    def test_an_unfinished_target_without_organizations_refuses(self) -> None:
        admission.save_private(self.path, {**self.PENDING, "organizations": []})
        with self.assertRaisesRegex(Refused, "without \\['organizations'\\]"):
            admission.pending(self.path, ("run", "organizations"), Refused)

    def test_a_damaged_file_refuses_with_its_path(self) -> None:
        self.path.write_text('{"run": "abc", ')
        with self.assertRaisesRegex(Refused, f"{re.escape(str(self.path))} is not valid JSON") as caught:
            admission.pending(self.path, ("run",), Refused)
        self.assertIsNone(caught.exception.__cause__)

    def test_a_json_non_object_refuses_with_its_path(self) -> None:
        self.path.write_text("[1, 2]\n")
        with self.assertRaisesRegex(Refused, f"{re.escape(str(self.path))} holds a JSON list, not an object"):
            admission.pending(self.path, ("run",), Refused)

    def test_an_unadmitted_target_refuses_a_run(self) -> None:
        with self.assertRaisesRegex(Refused, "run SETUP again"):
            admission.check_admitted(self.PENDING, self.path, "SETUP", Refused)
        admission.check_admitted({"run": "abc"}, self.path, "SETUP", Refused)


if __name__ == "__main__":
    unittest.main()
