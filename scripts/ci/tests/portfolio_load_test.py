"""Offline tests of the 4-10 portfolio load tool (no Docker, no stand)."""
from __future__ import annotations

import datetime as dt
import runpy
import tempfile
import unittest
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
MODULE = runpy.run_path(str(ROOT / "scripts/dev/portfolio_load.py"))
UTC = dt.timezone.utc


class RefusalTests(unittest.TestCase):
    def test_only_loopback_urls_are_accepted(self) -> None:
        for url in ("https://app.metrilark.localhost:8443", "http://127.0.0.1:8123", "http://[::1]:8123"):
            with self.subTest(url=url):
                MODULE["require_loopback"](url)
        for url in ("https://clickhouse.example", "http://192.168.1.10:8123", "http://user:pw@127.0.0.1:8123",
                    "http://127.0.0.1.example:8123", "127.0.0.1:8123"):
            with self.subTest(url=url), self.assertRaises(ValueError):
                MODULE["require_loopback"](url)

    def test_a_remote_stand_is_refused_before_any_request(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            live = Path(directory) / "live"
            live.mkdir()
            (live / "stack.env").write_text("METRILARK_LIVE_BASE_URL=https://metrilark.example\n")
            self.assertEqual(MODULE["main"](["setup", "--state-dir", directory]), 2)
            self.assertFalse((Path(directory) / "portfolio-load").exists())

    def test_there_is_no_default_volume_and_no_default_command(self) -> None:
        with self.assertRaises(SystemExit):
            MODULE["main"](["seed", "--state-dir", "/nonexistent"])
        with self.assertRaises(SystemExit):
            MODULE["main"]([])

    def test_volume_bounds(self) -> None:
        for bad in (0, -1, MODULE["MAX_ADD_EVENTS"] + 1):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                MODULE["chunks"](bad)
        self.assertEqual(MODULE["chunks"](2_500_000), [(0, 1_000_000), (1_000_000, 1_000_000), (2_000_000, 500_000)])

    def test_samples_are_bounded(self) -> None:
        self.assertEqual(MODULE["main"](["measure", "--state-dir", "/nonexistent", "--samples", "0"]), 2)

    def test_goal_path_and_compare_are_validated(self) -> None:
        with self.assertRaises(ValueError):
            MODULE["goal_input"]("checkout")
        self.assertEqual(MODULE["goal_input"]("/checkout")["match"], {"type": "pageview", "path": "/checkout"})
        with self.assertRaises(ValueError):
            MODULE["portfolio_query"](dt.date(2026, 12, 19), "yesterday")


class PureTests(unittest.TestCase):
    def test_typeid_round_trips_to_the_uuid(self) -> None:
        value = uuid.UUID("01936f6c-21b3-7c4c-9c4c-7e1b5f3a9d2e")
        alphabet = MODULE["CROCKFORD"]
        number, encoded = value.int, ""
        for _ in range(26):
            encoded = alphabet[number % 32] + encoded
            number //= 32
        self.assertEqual(MODULE["typeid_uuid"]("org_" + encoded), value)
        for bad in ("org_8" + "0" * 25, "usr_" + "0" * 26, "org_short", "org_" + "i" * 26):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                MODULE["typeid_uuid"](bad)

    def test_the_seed_window_is_inside_today(self) -> None:
        start, span = MODULE["seed_window"](dt.datetime(2026, 12, 19, 22, 0, tzinfo=UTC))
        self.assertEqual(start, dt.datetime(2026, 12, 19, tzinfo=UTC))
        self.assertEqual(span, (21 * 60 + 50) * 60 * 1_000_000)
        with self.assertRaisesRegex(ValueError, "midnight"):
            MODULE["seed_window"](dt.datetime(2026, 12, 19, 0, 5, tzinfo=UTC))

    def test_percentiles_and_summary(self) -> None:
        samples = [float(value) for value in range(1, 21)]
        self.assertEqual(MODULE["percentile"](samples, 0.95), 19.0)
        self.assertEqual(MODULE["percentile"](samples, 0.5), 10.0)
        result = MODULE["summarize"]([1.0, 2.0, 5.0], [(200, None), (200, None), (503, "temporarily_unavailable")])
        self.assertEqual(result["ok"], 2)
        self.assertEqual(result["refusals"], {"503 temporarily_unavailable": 1})
        self.assertEqual(result["max_s"], 2.0)
        self.assertNotIn("p95_s", MODULE["summarize"]([1.0], [(503, None)]))

    def test_total_pageviews(self) -> None:
        payload = {"totals": {"metrics": [{"key": "visitors", "value": 3}, {"key": "pageviews", "value": 7}]}}
        self.assertEqual(MODULE["total_pageviews"](payload), 7)
        self.assertIsNone(MODULE["total_pageviews"]({"code": "x"}))

    def test_state_round_trip_validates_ids(self) -> None:
        state = MODULE["LoadState"]("0a1b2c3d", "org_" + "0" * 26, ("prj_" + "0" * 26,), "/checkout")
        self.assertEqual(MODULE["LoadState"].from_json(state.to_json()), state)
        broken = state.to_json().replace("0a1b2c3d", "x; rm")
        with self.assertRaises(ValueError):
            MODULE["LoadState"].from_json(broken)

    def test_env_files_keep_only_their_prefix(self) -> None:
        text = "# header\nMETRILARK_OPERATOR_CLICKHOUSE_URL='http://127.0.0.1:1'\nOTHER=1\n"
        self.assertEqual(MODULE["read_env_file"](text, "METRILARK_OPERATOR_"),
                         {"METRILARK_OPERATOR_CLICKHOUSE_URL": "http://127.0.0.1:1"})

    def test_insert_uses_parameters_only(self) -> None:
        sql = MODULE["INSERT_SQL"]
        self.assertIn("INSERT INTO events_raw", sql)
        self.assertNotIn("events_raw_staging", sql)
        # Every value comes in as a typed ClickHouse parameter, never formatted into the text.
        for name in ("org", "projects", "environments", "generations", "run", "goal_path", "offset", "count"):
            self.assertIn("{" + name + ":", sql)


if __name__ == "__main__":
    unittest.main()
