"""Status page builder (4-08 S17) against a fake Prometheus API: degradation
windows from the guard gauges (D-5), maintenance announcements, no other data."""
from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from datetime import datetime, timedelta, timezone
from io import StringIO
from pathlib import Path
from types import ModuleType

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from fake_prometheus import FakePrometheus  # noqa: E402

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, path: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


BUILD = load("status_page_build_under_test", "ops/status-page/build.py")
PROM = sys.modules["prometheus_api"]
DEGRADED_AT = datetime(2026, 11, 3, 2, 7, 11, tzinfo=timezone.utc).timestamp()
SCRAPE_DELAY = 15.0


def guard(degraded_from: float, degraded_until: float | None = None):
    """A primary guard whose durability_log row opens at degraded_from; the
    first scrape that sees it comes 15 s later."""
    def answer(query: str, at: float):
        if query == PROM.DEGRADED_SINCE_QUERY:
            visible = degraded_from + SCRAPE_DELAY <= at and (degraded_until is None or at < degraded_until)
            return [({}, degraded_from)] if visible else []
        if query.startswith("count(count_over_time(journal_guard_degraded["):
            return [({}, 2.0)]
        raise AssertionError(f"unexpected query {query}")
    return answer


def build(answer, now: float, maintenance: dict | None = None) -> tuple[dict, str, str]:
    with tempfile.TemporaryDirectory() as directory, FakePrometheus(answer) as fake:
        out = Path(directory) / "page"
        windows = Path(directory) / "maintenance.json"
        windows.write_text(json.dumps(maintenance or {"windows": []}), encoding="utf-8")
        warnings = StringIO()
        with redirect_stderr(warnings):
            BUILD.build(fake.url, out, windows, datetime.fromtimestamp(now, timezone.utc))
        state = json.loads((out / "status.json").read_text(encoding="utf-8"))
        return state, (out / "index.html").read_text(encoding="utf-8"), warnings.getvalue()


class StatusPageTest(unittest.TestCase):
    def test_status_page_records_degradation_within_15m(self) -> None:
        # The builder runs every 5 minutes: whichever run comes first after
        # the start, from 2 to 15 minutes later, already shows the window.
        for minutes in (2, 5, 10, 15):
            with self.subTest(minutes=minutes):
                state, page, _ = build(guard(DEGRADED_AT), DEGRADED_AT + minutes * 60)
                self.assertEqual(state["status"], "degraded")
                self.assertEqual(state["degradation_windows"], [{"start": "2026-11-03T02:07:11Z", "end": None}])
                self.assertIn("<td>2026-11-03 02:07:11 UTC</td><td>продолжается</td>", page)

    def test_closed_window_keeps_its_start_and_ends_within_a_step(self) -> None:
        until = DEGRADED_AT + 20 * 60
        state, page, _ = build(guard(DEGRADED_AT, until), DEGRADED_AT + 3600)
        self.assertEqual(state["status"], "operational")
        [window] = state["degradation_windows"]
        self.assertEqual(window["start"], "2026-11-03T02:07:11Z")
        end = datetime.fromisoformat(window["end"][:-1]).replace(tzinfo=timezone.utc).timestamp()
        self.assertTrue(until <= end <= until + BUILD.STEP_SECONDS, window)
        self.assertNotIn("продолжается", page)

    def test_without_guard_series_the_page_does_not_claim_normal_operation(self) -> None:
        state, page, _ = build(lambda query, at: [], DEGRADED_AT)
        self.assertEqual(state["status"], "unknown")
        self.assertIn(BUILD.STATUS_TEXT["unknown"], page)

    def test_maintenance_announcement_is_escaped_and_late_one_warns(self) -> None:
        now = DEGRADED_AT
        upcoming = {"start": "2026-11-07T01:00:00Z", "end": "2026-11-07T01:40:00Z",
                    "announced_at": "2026-11-02T12:00:00Z", "summary": "Смена <ключей> журнала"}
        late = {"start": "2026-11-04T01:00:00Z", "end": "2026-11-04T01:20:00Z",
                "announced_at": "2026-11-03T00:00:00Z", "summary": "Обновление PostgreSQL"}
        state, page, warnings = build(guard(now + 3600), now, {"windows": [upcoming, late]})
        self.assertEqual([w["start"] for w in state["maintenance"]], [late["start"], upcoming["start"]])
        self.assertIn("Смена &lt;ключей&gt; журнала", page)
        self.assertNotIn("<ключей>", page)
        self.assertIn("2026-11-04T01:00:00Z was announced less than 72 h ahead", warnings)
        self.assertNotIn("2026-11-07", warnings)

    def test_page_carries_only_status_windows_and_announcements(self) -> None:
        state, _, _ = build(guard(DEGRADED_AT), DEGRADED_AT + 600)
        self.assertEqual(set(state), {"generated_at", "status", "degradation_windows", "maintenance"})

    def test_maintenance_file_rejects_unknown_fields_and_local_times(self) -> None:
        bad_entries = (
            {"start": "2026-11-07T01:00:00Z", "end": "2026-11-07T01:40:00Z", "announced_at": "2026-11-02T12:00:00Z",
             "summary": "x", "organization": "acme"},
            {"start": "2026-11-07T01:00:00+03:00", "end": "2026-11-07T01:40:00Z",
             "announced_at": "2026-11-02T12:00:00Z", "summary": "x"},
            {"start": "2026-11-07T01:40:00Z", "end": "2026-11-07T01:00:00Z",
             "announced_at": "2026-11-02T12:00:00Z", "summary": "x"},
        )
        for entry in bad_entries:
            with self.subTest(entry=entry), self.assertRaises(ValueError):
                build(guard(DEGRADED_AT), DEGRADED_AT, {"windows": [entry]})

    def test_checked_in_maintenance_file_loads(self) -> None:
        self.assertIsInstance(sys.modules["maintenance"].load(), list)


if __name__ == "__main__":
    unittest.main()
