"""Offline tests of the window arithmetic: SLO windows, the ceiling windows, offered requests, drain rate."""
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


windows = load("metrilark_load_windows", HERE / "windows.py")


def rows(segments: list[tuple[int, float, float]], lag: float | None = 5.0) -> list[dict]:
    """Snapshots every 5 s; each segment is (seconds, ACKs per second, share within 200 ms)."""
    result, at, total, fast = [], 0.0, 0.0, 0.0
    result.append({"at": at, "ingest_input_events": 0.0, "ingest_ack_count": 0.0, "ingest_ack_le_200ms": 0.0,
                   "freshness_lag_s": lag})
    for seconds, eps, share in segments:
        for _ in range(seconds // 5):
            at, total, fast = at + 5, total + eps * 5, fast + eps * share * 5
            result.append({"at": at, "ingest_input_events": total, "ingest_ack_count": total,
                           "ingest_ack_le_200ms": fast, "freshness_lag_s": lag})
    return result


class Split(unittest.TestCase):
    def test_full_windows_only(self) -> None:
        parts = windows.split(rows([(620, 10, 1)]), 300)
        self.assertEqual([(part.start, part.end) for part in parts], [(0, 300), (300, 600)])

    def test_skip_moves_the_origin(self) -> None:
        parts = windows.split(rows([(600, 10, 1)]), 60, skip=180)
        self.assertEqual(parts[0].start, 180)
        self.assertEqual(len(parts), 7)

    def test_a_final_window_counts_only_from_its_minimum(self) -> None:
        series = rows([(290, 10, 1)])
        self.assertEqual(windows.split(series, 300), [])
        self.assertEqual(len(windows.split(series, 300, min_tail=240)), 1)
        self.assertEqual(windows.split(rows([(235, 10, 1)]), 300, min_tail=240), [])

    def test_windows_start_at_the_first_traffic(self) -> None:
        idle = [{"at": float(at), "ingest_input_events": 0.0, "ingest_ack_count": 0.0, "ingest_ack_le_200ms": 0.0,
                 "freshness_lag_s": 5.0} for at in (-10.0, -5.0)]
        self.assertEqual(windows.traffic_start(idle + rows([(300, 10, 1)])), 10.0)

    def test_a_300_second_profile_gets_its_window(self) -> None:
        # worker_replay: 5 s of k6 start-up, 300 s of traffic sampled every 5 s up to 2 s before the end,
        # then the runner's final tick after k6 exits.
        series = [{"at": 0.0, "ingest_input_events": 0.0, "ingest_ack_count": 0.0, "ingest_ack_le_200ms": 0.0}]
        series += [{"at": 5.0 + at, "ingest_input_events": 500.0 * at, "ingest_ack_count": 500.0 * at,
                    "ingest_ack_le_200ms": 490.0 * at} for at in range(0, 296, 5)]
        result = windows.ack_slo(series, 0.005)
        self.assertTrue(result.passed, result.detail)
        self.assertIn("1/1 counted", result.detail)
        self.assertTrue(windows.ack_slo(series + [{**series[-1], "at": 307.0}], 0.005).passed)

    def test_a_window_without_readings_is_none(self) -> None:
        series = rows([(600, 10, 1)])
        for row in series[1:61]:
            row["ingest_ack_count"] = None
        parts = windows.split(series, 300, key="ingest_ack_count")
        self.assertIsNone(parts[0])
        self.assertIsNotNone(parts[1])

    def test_too_few_samples(self) -> None:
        self.assertEqual(windows.split([], 300), [])
        self.assertEqual(windows.split(rows([(5, 1, 1)]), 300), [])


class AckSlo(unittest.TestCase):
    def test_a_whole_run_average_can_hide_a_bad_window(self) -> None:
        # 95.3 % over 30 min passes as a whole, but one 5-minute window at 80 %: 5/6 good windows < 99 %.
        series = rows([(1500, 400, 0.984), (300, 400, 0.80)])
        self.assertFalse(windows.ack_slo(series, 0.0).passed)

    def test_every_window_good_passes(self) -> None:
        self.assertTrue(windows.ack_slo(rows([(1800, 500, 0.96)]), 0.005).passed)

    def test_windows_above_500_eps_are_excluded(self) -> None:
        series = rows([(300, 800, 0.10), (300, 400, 0.99)])
        result = windows.ack_slo(series, 0.0)
        self.assertTrue(result.passed, result.detail)
        self.assertIn("1 over 500 EPS", result.detail)

    def test_small_windows_are_pooled(self) -> None:
        # 0.2 ACK/s = 60 a window: both pooled, 90 % overall < 95 %.
        self.assertFalse(windows.ack_slo(rows([(300, 10, 0.99), (600, 0.2, 0.9)]), 0.0).passed)
        self.assertTrue(windows.ack_slo(rows([(300, 10, 0.99), (600, 0.2, 0.96)]), 0.0).passed)

    def test_no_counted_window_fails(self) -> None:
        self.assertFalse(windows.ack_slo(rows([(600, 0.2, 1.0)]), 0.0).passed)


class FreshnessSlo(unittest.TestCase):
    def test_good_and_bad(self) -> None:
        self.assertTrue(windows.freshness_slo(rows([(600, 10, 1)], lag=59.0)).passed)
        self.assertFalse(windows.freshness_slo(rows([(600, 10, 1)], lag=61.0)).passed)

    def test_a_window_without_samples_is_bad(self) -> None:
        self.assertFalse(windows.freshness_slo(rows([(600, 10, 1)], lag=None)).passed)

    def test_one_bad_window_in_twelve_fails(self) -> None:
        series = rows([(3600, 10, 1)], lag=5.0)
        for row in series:
            if 300 < row["at"] <= 600:
                row["freshness_lag_s"] = 120.0
        self.assertFalse(windows.freshness_slo(series).passed)


class Ceiling(unittest.TestCase):
    def test_rates_after_the_burst(self) -> None:
        series = [{"at": float(at), "ingest_accepted_events": 660.0 * at + (660 if at >= 120 else 0)}
                  for at in range(0, 721, 5)]
        rates = windows.ceiling_rates(series, 180, 60)
        self.assertEqual(len(rates), 9)
        self.assertTrue(all(abs(rate - 660.0) < 1e-9 for rate in rates))


class OfferedRequests(unittest.TestCase):
    def test_constant_rate(self) -> None:
        self.assertEqual(windows.scenario_requests({"rate": 500, "duration_s": 1800}), 900000)

    def test_stages_are_linear_ramps_from_zero(self) -> None:
        stages = {"stages": [[60, 500], [60, 800], [600, 800]]}
        self.assertEqual(windows.scenario_requests(stages), 15000 + 39000 + 480000)

    def test_k6_computes_the_same_figure(self) -> None:
        script = (HERE / "k6/lib.js").read_text()
        self.assertIn("total += ((previous + target) / 2) * seconds;", script)
        self.assertIn("count>=${Math.floor(0.99 * scenarioRequests(spec))}", script)


class Drain(unittest.TestCase):
    def test_rate_from_the_resume_point(self) -> None:
        self.assertEqual(windows.drain_rate(1000, 10.0, 151000, 85.0), 2000.0)
        self.assertIsNone(windows.drain_rate(1000, 10.0, 1000, 10.0))


if __name__ == "__main__":
    unittest.main()
