"""Pure fail-closed checks for otherwise-green profiles, instability and repeat files."""

from __future__ import annotations
import copy
import json
import tempfile
import unittest
from pathlib import Path
from benchmark_acceptance import evaluate_profile, classify
from runtime import ROOT


class BenchmarkAcceptanceTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch = ROOT / ".scratch"
        scratch.mkdir(exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=scratch)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        for name in ("strict-freeze.json", "benchmark-strict-4h-b1-warmup.json"):
            (self.root / name).write_bytes((ROOT / "evidence" / name).read_bytes())
        self.data = json.loads(
            (ROOT / "evidence/benchmark-strict-4h-b1-measured.json").read_text()
        )

    def repeat(self, number: int, failed: bool = False) -> None:
        value = copy.deepcopy(self.data)
        value.update(
            {
                "run_id": 900000 + number,
                "phase": f"repeat{number}",
                "seconds": 300,
                "scheduled_events": 300000,
                "completed_events": 300000,
                "successful_events": 300000,
                "rejected_events": 0,
                "unresolved_events": 0,
                "start_utc": f"2026-11-12T19:{number * 6:02d}:00+00:00",
                "end_utc": f"2026-11-12T19:{number * 6 + 5:02d}:00+00:00",
            }
        )
        for metric in value["stages"].values():
            metric["count"] *= 5
        value["successful_ack_ms"]["count"] *= 5
        value["begin_age_ms"]["count"] *= 5
        for window in value["third_window_total_ms"]:
            window["count"] *= 5
        value["backlog_samples"] = [
            {
                "offered_events": (second + 1) * 1000,
                "result_events": (second + 1) * 1000,
                "pending_events": 0,
            }
            for second in range(300)
        ]
        if failed:
            value["stages"]["lookup_ms"]["p95"] = 21
        (self.root / f"benchmark-strict-4h-b1-repeat{number}.json").write_text(
            json.dumps(value)
        )

    def test_recorded_green_profile_passes(self) -> None:
        self.assertTrue(evaluate_profile("BENCH_4H_BATCH1", self.data, self.root))

    def test_exact_topology_and_phase_required(self) -> None:
        for change in ({"topology": "hourly"}, {"phase": "warmup"}):
            data = copy.deepcopy(self.data)
            data.update(change)
            with self.subTest(change=change), self.assertRaises(AssertionError):
                evaluate_profile("BENCH_4H_BATCH1", data, self.root)

    def test_wrong_warmup_phase_cannot_supply_coverage(self) -> None:
        path = self.root / "benchmark-strict-4h-b1-warmup.json"
        value = json.loads(path.read_text())
        value["phase"] = "measured"
        path.write_text(json.dumps(value))
        with self.assertRaises(AssertionError):
            evaluate_profile("BENCH_4H_BATCH1", self.data, self.root)

    def test_borderline_requires_all_three_repeat_files(self) -> None:
        self.data["stages"]["lookup_ms"]["p95"] = 18
        self.assertTrue(classify(self.data)["repeat_required"])
        with self.assertRaises(FileNotFoundError):
            evaluate_profile("BENCH_4H_BATCH1", self.data, self.root)

    def test_failed_repeat_prevents_otherwise_green_pass(self) -> None:
        self.data["stages"]["lookup_ms"]["p95"] = 18
        for number in (1, 2, 3):
            self.repeat(number, number == 2)
        self.assertFalse(evaluate_profile("BENCH_4H_BATCH1", self.data, self.root))

    def test_instability_is_not_ignored_by_green_percentiles(self) -> None:
        self.data["third_window_total_ms"][-1]["p95"] = (
            self.data["third_window_total_ms"][0]["p95"] * 1.5 + 6
        )
        self.assertFalse(classify(self.data)["pass"])
        with self.assertRaises(FileNotFoundError):
            evaluate_profile("BENCH_4H_BATCH1", self.data, self.root)

    def test_same_binary_wrong_exact_freeze_is_invalid(self) -> None:
        self.data["freeze_run_id"] = 123
        self.data["freeze_sha256"] = "incorrect"
        with self.assertRaises(AssertionError):
            evaluate_profile("BENCH_4H_BATCH1", self.data, self.root)
