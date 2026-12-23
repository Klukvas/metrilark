"""Offline tests of the restore drill's wait for Caddy to route to a restarted ingest (no Docker, no clock)."""
from __future__ import annotations

import http.client
import re
import runpy
import types
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]
PROXY = runpy.run_path(str(ROOT / "scripts/ci/restore_drill_proxy.py"))
SESSION = runpy.run_path(str(ROOT / "scripts/ci/restore_drill_session.py"))
wait = PROXY["wait_for_proxy_route"]
PROBE_CAP = 1000


class FakeClock:
    def __init__(self) -> None:
        self.now = 0.0
        self.sleeps: list[float] = []

    def clock(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.sleeps.append(seconds)
        self.now += seconds


def scripted(*answers: object):
    """A probe that returns or raises the answers in turn, then repeats the last one."""
    remaining = list(answers)
    calls = 0

    def probe() -> int:
        nonlocal calls
        calls += 1
        if calls > PROBE_CAP:  # a deadline that is ignored fails the test here instead of hanging it
            raise AssertionError(f"probe called more than {PROBE_CAP} times: the deadline did not stop the wait")
        answer = remaining.pop(0) if len(remaining) > 1 else remaining[0]
        if isinstance(answer, Exception):
            raise answer
        return answer  # type: ignore[return-value]
    return probe


class WaitForProxyRouteTest(unittest.TestCase):
    def run_wait(self, probe: object, timeout: float = 20) -> tuple[float, FakeClock]:
        fake = FakeClock()
        waited = wait(probe, timeout=timeout, poll=1, clock=fake.clock, sleep=fake.sleep)
        return waited, fake

    def test_it_returns_as_soon_as_the_answer_is_not_a_5xx(self) -> None:
        waited, fake = self.run_wait(scripted(202))
        self.assertEqual((waited, fake.sleeps), (0, []))

    def test_it_keeps_polling_through_503s_and_refused_connections(self) -> None:
        waited, fake = self.run_wait(scripted(503, ConnectionRefusedError("no route"), 503, 415))
        self.assertEqual((waited, fake.sleeps), (3, [1, 1, 1]), "a 4xx is an answer from ingest, so it routes")

    def test_a_malformed_answer_counts_as_not_yet_instead_of_aborting_the_wait(self) -> None:
        # A Caddy that closes the connection before the status line raises RemoteDisconnected (an OSError too);
        # a garbled status line raises BadStatusLine, a plain http.client.HTTPException.
        for failure in (http.client.RemoteDisconnected("closed"), http.client.BadStatusLine("garbage"),
                        http.client.IncompleteRead(b"x"), http.client.HTTPException("other")):
            with self.subTest(failure=type(failure).__name__):
                waited, fake = self.run_wait(scripted(failure, 503, 415))
                self.assertEqual((waited, fake.sleeps), (2, [1, 1]))

    def test_a_deadline_after_only_malformed_answers_names_the_last_one(self) -> None:
        with self.assertRaises(RuntimeError) as caught:
            self.run_wait(scripted(http.client.BadStatusLine("garbage")), timeout=3)
        self.assertIn("last answer: BadStatusLine", str(caught.exception))

    def test_at_the_deadline_it_fails_naming_the_caddy_health_re_mark(self) -> None:
        with self.assertRaises(RuntimeError) as caught:
            self.run_wait(scripted(503), timeout=5)
        message = str(caught.exception)
        for part in ("Caddy did not re-mark the restarted ingest healthy", "within 5 s", "last answer: HTTP 503"):
            self.assertIn(part, message)

    def test_a_probe_that_is_never_ready_ends_at_the_deadline_within_the_call_cap(self) -> None:
        calls: list[int] = []

        def counting() -> int:
            calls.append(1)
            if len(calls) > PROBE_CAP:
                raise AssertionError("the deadline was ignored")
            return 503
        with self.assertRaises(RuntimeError):
            self.run_wait(counting, timeout=20)
        self.assertEqual(len(calls), 21, "one probe per second until the 20 s deadline, then it gives up")

    def test_the_deadline_covers_one_health_tick_plus_one_try_window_of_the_caddyfile(self) -> None:
        caddyfile = (ROOT / "config/caddy/Caddyfile").read_text()
        interval = int(re.search(r"health_interval (\d+)s", caddyfile[caddyfile.index("lb_try_duration"):])[1])
        window = int(re.search(r"lb_try_duration (\d+)s", caddyfile)[1])
        self.assertEqual((interval, window), (PROXY["CADDY_HEALTH_INTERVAL_SECONDS"],
                                               PROXY["CADDY_TRY_DURATION_SECONDS"]))
        self.assertGreaterEqual(PROXY["PROXY_ROUTE_SECONDS"], 2 * (interval + window))


class DrillOrderTest(unittest.TestCase):
    def test_the_wait_comes_after_the_ingest_start_and_before_the_first_send(self) -> None:
        calls: list[str] = []

        def record(name: str):
            return lambda *args, **kwargs: calls.append(name) or None
        session = types.SimpleNamespace(
            start=lambda role, *rest: calls.append(f"start {role}"), wait_for_proxy_route=record("wait proxy"),
            send_events=lambda count, prefix: calls.append(f"send {count}"), wait_clickhouse=record("wait ch"),
            wait_overlap_checkpoint=record("overlap"), stop=record("stop"), writer="w",
            ch=types.SimpleNamespace(backup_stand=record("backup")))
        SESSION["copy_with_history"](session, "p", "copy", object())
        self.assertEqual(calls[:4], ["start INGEST", "start WORKER", "wait proxy", "send 20"])
        self.assertEqual(calls.count("wait proxy"), 1)

    def test_the_session_method_probes_the_demo_project_through_caddy_before_the_first_send(self) -> None:
        # The real Session.wait_for_proxy_route inside copy_with_history: it hands the proxy wait a probe that
        # is stand_bootstrap.probe_ingest(services, processes, <the stack's demo PublicId>).
        calls: list[object] = []
        services, processes = {"STAND_HTTPS_PORT": "1"}, object()

        def probe_ingest(*args: object) -> int:
            calls.append(("probe", *args))
            return 202

        def wait(probe: object) -> float:
            calls.append("wait")
            self.assertEqual(probe(), 202)
            return 0.5

        def record(name: str):
            return lambda *args, **kwargs: calls.append(name) or None
        session = types.SimpleNamespace(
            services=services, processes=processes, stack={"METRILARK_LIVE_DEMO_PUBLIC_ID": "demo-id"},
            start=lambda role, *rest: calls.append(f"start {role}"),
            send_events=lambda count, prefix: calls.append(f"send {count}"), wait_clickhouse=record("wait ch"),
            wait_overlap_checkpoint=record("overlap"), stop=record("stop"), writer="w",
            ch=types.SimpleNamespace(backup_stand=record("backup")))
        session.wait_for_proxy_route = types.MethodType(SESSION["Session"].wait_for_proxy_route, session)
        with mock.patch.object(SESSION["BOOTSTRAP"], "probe_ingest", probe_ingest), \
                mock.patch.object(SESSION["PROXY"], "wait_for_proxy_route", wait):
            SESSION["copy_with_history"](session, "p", "copy", object())
        self.assertEqual(calls[:5], ["start INGEST", "start WORKER", "wait", ("probe", services, processes, "demo-id"),
                                     "send 20"])
        self.assertEqual(calls.count("wait"), 1)

    def test_a_503_after_the_wait_still_fails_the_measured_sends(self) -> None:
        sent: list[int] = []

        def post_event(services: object, public_id: str, body: bytes) -> tuple[int, bytes]:
            sent.append(1)
            return 503, b'{"code":"temporarily_unavailable"}'
        session = types.SimpleNamespace(smoke=types.SimpleNamespace(post_event=post_event), services={},
                                        stack={"METRILARK_LIVE_DEMO_PUBLIC_ID": "x"})
        with self.assertRaisesRegex(RuntimeError, "ingest answered 503"):
            SESSION["Session"].send_events(session, 5, "p")
        self.assertEqual(len(sent), 1, "no retry inside send_events")


if __name__ == "__main__":
    unittest.main()
