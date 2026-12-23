"""Offline lifecycle coverage for the private SDK/fixture handshake."""
import importlib.util
import json
import sys
import tempfile
import unittest
from contextlib import contextmanager, nullcontext
from pathlib import Path
from threading import Event
from types import SimpleNamespace
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location("sdk_live_control", Path(__file__).resolve().parents[1] / "sdk_live.py")
live = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = live
SPEC.loader.exec_module(live)

FIXTURE_SPEC = importlib.util.spec_from_file_location("control_ingest_fixture", Path(__file__).resolve().parents[1] / "ingest_fixture.py")
fixture_module = importlib.util.module_from_spec(FIXTURE_SPEC)
sys.modules[FIXTURE_SPEC.name] = fixture_module
FIXTURE_SPEC.loader.exec_module(fixture_module)


class BrowserControlTests(unittest.TestCase):
    def arm(self, prefix):
        temporary = Path(f"{prefix}.arm.tmp")
        live.private_write(temporary, json.dumps({"event_id": "tracker-generated-id"}))
        temporary.rename(Path(f"{prefix}.arm"))

    def control(self, phase, *, release=True, browser_failure=False, fixture_failure=False,
                race_delta=1, extra_after_release=False, transient_timeout=False):
        actions = []
        entered = Event()
        released = Event()
        writer_completed = Event()

        @contextmanager
        def held(event_id=None, *, timeout_seconds=None):
            if fixture_failure:
                raise RuntimeError("fixture unavailable")
            actions.append(("held", event_id))
            if phase == "event-race":
                self.assertGreater(timeout_seconds, 140)
            entered.set()
            try:
                yield
            finally:
                actions.append(("released", event_id))
                released.set()

        scrapes = 0
        def race_count(port):
            nonlocal scrapes
            scrapes += 1
            if transient_timeout and scrapes == 3:
                raise TimeoutError("slow scrape")
            if port == 12:
                return 7
            return (5 + (race_delta if writer_completed.is_set() else 0)
                    + (1 if extra_after_release and released.is_set() else 0))

        fixture = SimpleNamespace(browser_event_lock=held, browser_key_share=held,
                                  browser_event_race_count=race_count,
                                  ports=SimpleNamespace(ingest_ops=11, ingest_ops_b=12))
        with tempfile.TemporaryDirectory() as directory:
            try:
                with live.browser_control(fixture, Path(directory), phase) as prefix:
                    ready = Path(f"{prefix}.ready")
                    if phase == "event-race":
                        self.assertFalse(ready.exists())
                        self.arm(prefix)
                    if not fixture_failure:
                        self.assertTrue(entered.wait(2))
                        if release:
                            if phase == "event-race":
                                writer_completed.set()
                            else:
                                live.private_write(Path(f"{prefix}.release"), "release")
                            self.assertTrue(released.wait(2))
                            self.assertEqual(ready.read_text(), "ready\n")
                        if browser_failure:
                            raise RuntimeError("browser failed")
            finally:
                if not fixture_failure:
                    self.assertTrue(released.is_set())
        return actions

    def test_event_race_releases_before_other_instance_scrape_finishes(self):
        for slow_port in (11, 12):
            for outcome in ("success", "timeout", "invalid"):
                with self.subTest(slow_port=slow_port, outcome=outcome):
                    entered, released, slow_started, finish_slow, confirmed = (Event() for _ in range(5))
                    release_before_slow = []

                    @contextmanager
                    def held(_event_id, *, timeout_seconds):
                        entered.set()
                        try:
                            yield
                        finally:
                            released.set()

                    def metrics(port, *_args, **kwargs):
                        self.assertEqual(kwargs["timeout"], 0.25)
                        value = {11: 5, 12: 7}[port]
                        if entered.is_set():
                            if port == slow_port and not released.is_set():
                                slow_started.set()
                                finish_slow.wait(2)
                                release_before_slow.append(released.is_set())
                                if outcome == "timeout":
                                    raise TimeoutError("slow other instance")
                                if outcome == "invalid":
                                    return SimpleNamespace(status=200, body=b"")
                            elif port != slow_port:
                                slow_started.wait(0.25)
                                value += 1
                                confirmed.set()
                        return SimpleNamespace(status=200, body=(
                            '# TYPE ingest_responses_total counter\n'
                            f'ingest_responses_total{{reason="event_id_race",status="503"}} {value}\n').encode())

                    instance = fixture_module.IngestFixture(SimpleNamespace(ingest_ops=11, ingest_ops_b=12),
                                                            {}, (), object(), object(), {})
                    with tempfile.TemporaryDirectory() as directory, \
                            patch.object(fixture_module, "request", side_effect=metrics), \
                            patch.object(fixture_module.IngestFixture, "browser_event_lock", side_effect=held):
                        expected = self.assertRaisesRegex(RuntimeError, "missing real ingest") if outcome == "invalid" else nullcontext()
                        with expected, live.browser_control(instance, Path(directory), "event-race") as prefix:
                            self.arm(prefix)
                            try:
                                self.assertTrue(slow_started.wait(1))
                                self.assertTrue(confirmed.wait(0.5), "other instance was never sampled independently")
                                self.assertTrue(released.wait(0.5), "lock waited for the other instance's scrape")
                            finally:
                                finish_slow.set()
                    self.assertEqual(release_before_slow, [True])

    def test_browser_failure_releases_before_pending_scrape_finishes(self):
        entered, released, scraping = Event(), Event(), Event()

        @contextmanager
        def held(_event_id, *, timeout_seconds):
            entered.set()
            try:
                yield
            finally:
                released.set()

        def race_count(_port):
            if entered.is_set():
                scraping.set()
                self.assertTrue(released.wait(1), "cancellation waited for the pending scrape")
            return 5

        fixture = SimpleNamespace(ports=SimpleNamespace(ingest_ops=11, ingest_ops_b=12),
                                  browser_event_lock=held, browser_event_race_count=race_count)
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(RuntimeError, "browser failed"):
                with live.browser_control(fixture, Path(directory), "event-race") as prefix:
                    self.arm(prefix)
                    self.assertTrue(scraping.wait(1))
                    raise RuntimeError("browser failed")
        self.assertTrue(released.is_set())

    def test_event_id_precedes_lock_and_release(self):
        self.assertEqual(self.control("event-race"), [("held", "tracker-generated-id"), ("released", "tracker-generated-id")])

    def test_event_race_normal_completion_requires_server_observation(self):
        with self.assertRaisesRegex(RuntimeError, "event_id_race"):
            self.control("event-race", release=False)

    def test_event_race_rejects_multiple_failures(self):
        with self.assertRaisesRegex(RuntimeError, "event_id_race"):
            self.control("event-race", race_delta=2)

    def test_event_race_rechecks_exact_count_after_browser_completes(self):
        with self.assertRaisesRegex(RuntimeError, "event_id_race"):
            self.control("event-race", extra_after_release=True)

    def test_event_race_retries_transient_scrape_timeout_before_release(self):
        self.assertEqual(self.control("event-race", transient_timeout=True),
                         [("held", "tracker-generated-id"), ("released", "tracker-generated-id")])

    def test_rate_snapshot_is_held_until_browser_release(self):
        self.assertEqual(self.control("rate-limited"), [("held", None), ("released", None)])

    def test_failed_browser_releases_lock_without_release_marker(self):
        with self.assertRaisesRegex(RuntimeError, "browser failed"):
            self.control("event-race", release=False, browser_failure=True)

    def test_failed_browser_restores_key_share_without_release_marker(self):
        with self.assertRaisesRegex(RuntimeError, "browser failed"):
            self.control("rate-limited", release=False, browser_failure=True)

    def test_fixture_failure_is_not_swallowed(self):
        with self.assertRaisesRegex(RuntimeError, "fixture unavailable"):
            self.control("rate-limited", fixture_failure=True)


if __name__ == "__main__":
    unittest.main()
