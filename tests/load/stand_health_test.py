"""Offline tests of the INVALID outcome: what counts as the environment gone, and what stays the product's FAIL."""
from __future__ import annotations

import http.server
import importlib.util
import io
import json
import socket
import subprocess
import sys
import tempfile
import threading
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


run = load("metrilark_load_run", HERE / "run.py")
health = sys.modules["metrilark_load_stand_health"]

SERVICES = {"STAND_INGEST_OPS_PORT": "18081", "STAND_JOURNAL_PORT": "15432", "STAND_CONTROL_PG_PORT": "15433",
            "STAND_PROJECT": "metrilark-stand-965c6cee246c"}
GONE = ("docker engine refused: `docker version` failed (connection refused)",)
DOWN = {"journal_db": "failed", "control_db": "degraded"}
CLEAN = {"status": "running", "oom_killed": False, "restart_count": 0}
BASELINE = {"journal-pg": 0, "control-pg": 0}
# The 2026-12-21 steady_500 attempt (docs/reviews/performance.md): the engine answered every API call with an
# Internal Server Error, ingest's /readyz failed both databases, neither answered the host.
DEC_21_DOCKER = ("refused", "`docker version` failed (request returned Internal Server Error for API route and "
                            "version http://docker.sock/v1.24/version, check if the server supports the requested "
                            "API version)")


def probes(docker=("answers", "24.0.6"), readyz=None, answering=(15432, 15433), inspect=None) -> object:
    def no_inspect(name: str):
        raise AssertionError(f"docker inspect {name} must not be asked")

    return health.Probes(docker=lambda: docker, database=lambda port: port in answering,
                         readyz=lambda port: readyz, inspect=inspect or no_inspect, clock=lambda: 100.0)


def sequence(*failures: tuple[str, ...]):
    queue = list(failures)
    clock = iter(range(1000, 2000, 5))
    return lambda: health.Probe(float(next(clock)), queue.pop(0) if queue else ())


class DockerAlone(unittest.TestCase):
    def test_a_refusing_engine_is_evidence(self) -> None:
        probe = health.probe_once(SERVICES, BASELINE, probes(docker=("refused", "connection refused")))
        self.assertEqual(probe.failures, ("docker engine refused: connection refused",))

    def test_a_lone_timeout_is_recorded_but_not_evidence(self) -> None:
        # A VM saturated by the load answers slowly while ingest still serves.
        probe = health.probe_once(SERVICES, BASELINE, probes(docker=("timeout", "no answer in 10 s")))
        self.assertEqual((probe.failures, probe.died), ((), ()))
        self.assertIn("not counted", probe.notes[0])

    def slow(self, inspect) -> object:
        return health.probe_once(SERVICES, BASELINE, probes(docker=("timeout", "no answer in 10 s"),
                                                            readyz={"journal_db": "failed"}, answering=(15433,),
                                                            inspect=inspect))

    def test_a_slow_docker_still_asks_the_container_and_a_dead_database_is_fail(self) -> None:
        # abuse_5000 starves the VM, its kernel OOM-kills journal-pg, docker version takes over 10 s.
        probe = self.slow(lambda name: {**CLEAN, "oom_killed": True})
        self.assertEqual(probe.failures, ())
        self.assertIn("docker timed out", probe.died[0])
        self.assertTrue(probe.containers["journal-pg"]["oom_killed"])

    def test_a_slow_docker_with_a_clean_container_is_the_network_path(self) -> None:
        probe = self.slow(lambda name: CLEAN)
        self.assertEqual(probe.died, ())
        self.assertIn("the network path is down", probe.failures[0])

    def test_a_slow_docker_with_no_container_state_is_invalid_and_says_so(self) -> None:
        probe = self.slow(lambda name: None)
        self.assertEqual(probe.died, ())
        self.assertTrue(probe.failures[0].startswith("Docker slow and the database silent, container state unknown"))
        self.assertIn("not obtainable", probe.containers["journal-pg"])


class SilentDatabase(unittest.TestCase):
    def test_ingest_failing_its_check_while_the_database_answers_is_not_evidence(self) -> None:
        # A pool exhausted under load fails /readyz too, but the database answers: that stays FAIL.
        probe = health.probe_once(SERVICES, BASELINE, probes(readyz={"journal_db": "timed_out", "control_db": "failed"}))
        self.assertEqual((probe.failures, probe.died), ((), ()))

    def test_a_silent_port_with_a_clean_running_container_is_the_network_path(self) -> None:
        probe = health.probe_once(SERVICES, BASELINE, probes(readyz=DOWN, answering=(), inspect=lambda name: CLEAN))
        self.assertEqual(len(probe.failures), 2)
        self.assertIn("the network path is down", probe.failures[0])
        self.assertEqual(probe.died, ())
        self.assertEqual(probe.containers["journal-pg"], {**CLEAN, "restart_count_at_start": 0})

    def test_a_container_oom_killed_restarted_or_stopped_is_the_database_dying(self) -> None:
        for state in ({**CLEAN, "oom_killed": True}, {**CLEAN, "restart_count": 1},
                      {**CLEAN, "status": "exited"}):
            with self.subTest(state=state):
                asked: list[str] = []
                probe = health.probe_once(SERVICES, BASELINE, probes(
                    readyz={"journal_db": "failed"}, answering=(15433,),
                    inspect=lambda name, state=state: asked.append(name) or state))
                self.assertEqual(asked, ["metrilark-stand-965c6cee246c-journal-pg-1"])
                self.assertEqual(probe.failures, ())
                self.assertIn("container journal-pg", probe.died[0])

    def test_without_a_baseline_a_restart_count_is_not_evidence_but_state_and_oom_are(self) -> None:
        unknown = {"journal-pg": None, "control-pg": None}
        restarted = health.probe_once(SERVICES, unknown, probes(
            readyz={"journal_db": "failed"}, answering=(15433,), inspect=lambda name: {**CLEAN, "restart_count": 4}))
        self.assertEqual(restarted.died, ())
        self.assertIn("restart baseline unavailable", restarted.failures[0])
        self.assertEqual(restarted.containers["journal-pg"]["restart_count_at_start"], "unavailable")
        killed = health.probe_once(SERVICES, unknown, probes(
            readyz={"journal_db": "failed"}, answering=(15433,), inspect=lambda name: {**CLEAN, "oom_killed": True}))
        self.assertEqual(len(killed.died), 1)

    def test_a_restart_count_unchanged_since_the_start_is_clean(self) -> None:
        probe = health.probe_once(SERVICES, {"journal-pg": 2, "control-pg": 0}, probes(
            readyz={"journal_db": "failed"}, answering=(15433,), inspect=lambda name: {**CLEAN, "restart_count": 2}))
        self.assertEqual(probe.died, ())
        self.assertEqual(len(probe.failures), 1)

    def test_an_unknown_container_state_is_not_evidence(self) -> None:
        probe = health.probe_once(SERVICES, BASELINE, probes(readyz={"journal_db": "failed"}, answering=(15433,),
                                                             inspect=lambda name: None))
        self.assertEqual((probe.failures, probe.died), ((), ()))
        self.assertIn("not obtainable", probe.containers["journal-pg"])

    def test_no_readyz_report_leaves_only_docker_as_evidence(self) -> None:
        self.assertEqual(health.probe_once(SERVICES, BASELINE, probes(answering=())).failures, ())


class Outcome(unittest.TestCase):
    def three(self, probe) -> object:
        watch = health.Watch(probe)
        for _ in range(3):
            watch.observe()
        return watch.lost()

    def test_the_21_december_steady_500_case_stays_invalid(self) -> None:
        # The engine is gone, so docker inspect is never asked (no_inspect would fail): case 1 decides.
        clock = iter([1797842796.96, 1797842861.96, 1797842877.0])
        stopped = self.three(lambda: health.probe_once(SERVICES, BASELINE, health.Probes(
            docker=lambda: DEC_21_DOCKER, database=lambda port: False, readyz=lambda port: DOWN,
            inspect=probes().inspect, clock=lambda: next(clock))))
        self.assertIsInstance(stopped, health.EnvironmentLost)
        self.assertEqual((stopped.status, stopped.exit_code), ("INVALID", health.EXIT_INVALID))
        self.assertEqual(health.utc(stopped.first_failed_at), "2026-12-21T08:46:36Z")
        self.assertIn("Internal Server Error", stopped.reason)
        self.assertEqual(stopped.containers, {"journal-pg": health.ENGINE_GONE, "control-pg": health.ENGINE_GONE})

    def test_a_dead_database_under_load_ends_the_run_as_fail(self) -> None:
        stopped = self.three(lambda: health.probe_once(SERVICES, BASELINE, probes(
            readyz={"journal_db": "failed"}, answering=(15433,), inspect=lambda name: {**CLEAN, "oom_killed": True})))
        self.assertIsInstance(stopped, health.DatabaseDied)
        self.assertEqual((stopped.status, stopped.exit_code), ("FAIL", 1))
        self.assertTrue(stopped.reason.startswith("database died under load: journal_db"))
        self.assertTrue(stopped.containers["journal-pg"]["oom_killed"])

    def test_the_baseline_is_each_database_containers_restart_count(self) -> None:
        counts = {"metrilark-stand-965c6cee246c-journal-pg-1": 3}
        baseline = health.restart_baseline(SERVICES, probes(inspect=lambda name: (
            {**CLEAN, "restart_count": counts[name]} if name in counts else None)))
        self.assertEqual(baseline, {"journal-pg": 3, "control-pg": None})


class Consecutive(unittest.TestCase):
    def test_three_failed_probes_in_a_row_are_the_environment_gone(self) -> None:
        watch = health.Watch(sequence((), GONE, GONE, GONE))
        lost = []
        for _ in range(4):
            watch.observe()
            lost.append(watch.lost())
        self.assertEqual(lost[:3], [None, None, None])
        self.assertEqual(lost[3].first_failed_at, 1005.0, "the time of the first failed probe")
        self.assertEqual(len(lost[3].evidence), 3)

    def test_a_passing_probe_resets_the_count(self) -> None:
        watch = health.Watch(sequence(GONE, GONE, (), GONE, GONE))
        for _ in range(5):
            watch.observe()
            self.assertIsNone(watch.lost())


class DockerStep(unittest.TestCase):
    def failing_step(self):
        raise subprocess.CalledProcessError(1, ["docker", "compose"])

    def test_a_failed_step_with_docker_confirmed_gone_is_invalid(self) -> None:
        with self.assertRaises(health.EnvironmentLost) as caught:
            health.docker_step("journal rows", self.failing_step, sequence(GONE, GONE, GONE), sleep=lambda s: None)
        self.assertIn("journal rows failed (CalledProcessError", caught.exception.reason)

    def test_a_failed_step_with_docker_answering_is_raised_as_it_is(self) -> None:
        slept: list[float] = []
        with self.assertRaises(subprocess.CalledProcessError):
            health.docker_step("journal rows", self.failing_step, sequence(GONE, ()), sleep=slept.append)
        self.assertEqual(slept, [health.CONFIRM_EVERY_S], "stops probing at the first probe that passes")

    def test_a_step_that_works_returns_its_value(self) -> None:
        self.assertEqual(health.docker_step("x", lambda: 7, sequence(GONE, GONE, GONE)), 7)


class Machine(unittest.TestCase):
    def test_docker_version_outcomes(self) -> None:
        def timeout(*args, **kwargs):
            raise subprocess.TimeoutExpired(args[0], 10)

        def answered(code: int, out: str, err: str):
            return lambda *args, **kwargs: subprocess.CompletedProcess(args[0], code, out, err)

        self.assertEqual(health.docker_state(timeout)[0], health.DOCKER_TIMEOUT)
        kind, detail = health.docker_state(
            answered(1, "", "error during connect: request returned Internal Server Error for API route"))
        self.assertEqual(kind, health.DOCKER_REFUSED)
        self.assertIn("Internal Server Error", detail)
        self.assertEqual(health.docker_state(answered(1, "", "Cannot connect to the Docker daemon"))[0],
                         health.DOCKER_REFUSED)
        self.assertEqual(health.docker_state(answered(0, "24.0.6\n", "")), (health.DOCKER_OK, "24.0.6"))

    def test_docker_inspect_state(self) -> None:
        def answered(code: int, out: str):
            return lambda *args, **kwargs: subprocess.CompletedProcess(args[0], code, out, "")

        self.assertEqual(health.container_state("c", answered(0, "running true 2\n")),
                         {"status": "running", "oom_killed": True, "restart_count": 2})
        self.assertIsNone(health.container_state("c", answered(1, "")))

        def gone(*args, **kwargs):
            raise subprocess.TimeoutExpired(args[0], 10)

        self.assertIsNone(health.container_state("c", gone))

    def test_a_postgres_ssl_request_answer_and_a_closed_port(self) -> None:
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        port = listener.getsockname()[1]

        def serve() -> None:
            connection, _ = listener.accept()
            with connection:
                connection.recv(8)
                connection.sendall(b"N")

        thread = threading.Thread(target=serve)
        thread.start()
        self.assertTrue(health.database_answers(port, timeout=2))
        thread.join()
        listener.close()
        self.assertFalse(health.database_answers(port, timeout=1))

    def test_readyz_report_is_read_from_a_503(self) -> None:
        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                body = json.dumps({"ready": False, "checks": {"journal_db": "failed"}}).encode()
                self.send_response(503)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args) -> None:
                pass

        server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.handle_request)
        thread.start()
        self.assertEqual(health.readyz_checks(server.server_address[1]), {"journal_db": "failed"})
        thread.join()
        server.server_close()


class Verdict(unittest.TestCase):
    ROWS = [{"at": 10.0, "processes": {"INGEST": {"rss_mib": 50.0}}, "ingest_accepted_events": 100.0,
             "ingest_input_events": 100.0, "freshness_lag_s": 32.0, "missing": []},
            {"at": 17.0, "processes": {"INGEST": {"rss_mib": 60.0}}, "ingest_accepted_events": 3900.0,
             "ingest_input_events": 3910.0, "freshness_lag_s": 33.0, "missing": []},
            {"at": 24.0, "processes": {"INGEST": {"rss_mib": 70.0}}, "ingest_accepted_events": 4000.0,
             "ingest_input_events": 9000.0, "freshness_lag_s": 40.0, "missing": [],
             "environment_failures": list(GONE)}]

    def test_measured_before_keeps_only_what_was_read_while_the_environment_held(self) -> None:
        before = health.measured_before(self.ROWS, 24.0, {})
        self.assertEqual((before["samples"], before["seconds"], before["ingest_accepted_events"]), (2, 7.0, 3900.0))
        self.assertEqual(before["rss_peak_mib"], {"INGEST": 60.0})
        self.assertIn("none", before["k6_summary"])

    def test_the_invalid_verdict_names_reason_time_and_measurements(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            run_dir = Path(folder)
            (run_dir / "samples.jsonl").write_text("".join(json.dumps(row) + "\n" for row in self.ROWS))
            lost = health.EnvironmentLost("3 probes in a row failed: docker", 24.0, ["evidence"],
                                          {"journal-pg": health.ENGINE_GONE})
            health.write_stopped("steady_500", run_dir, {"profile": "steady_500", "rows": []}, lost)
            verdict = json.loads((run_dir / "verdict.json").read_text())
            facts = json.loads((run_dir / "facts.json").read_text())
            markdown = (run_dir / "verdict.md").read_text()
        self.assertEqual((verdict["status"], verdict["first_failed_probe_at"]), ("INVALID", "1970-01-01T00:00:24Z"))
        self.assertEqual(verdict["measured_before"]["samples"], 2)
        self.assertNotIn("rows", facts)
        self.assertEqual(verdict["database_containers"], {"journal-pg": health.ENGINE_GONE})
        self.assertTrue(markdown.startswith("# steady_500: INVALID"))


class Generator(unittest.TestCase):
    EXITED = {"status": "exited", "oom_killed": False, "restart_count": 0}

    def test_oom_killed_is_invalid_whatever_the_exit_code(self) -> None:
        for code in (137, 1, "deadline"):
            with self.subTest(code=code):
                died = health.generator_died(code, {**self.EXITED, "oom_killed": True}, False, 5.0)
                self.assertIsInstance(died, health.GeneratorDied)
                self.assertEqual((died.status, died.exit_code), ("INVALID", health.EXIT_INVALID))
                self.assertEqual(died.first_failed_at, 5.0)

    def test_sigkill_without_a_summary_is_invalid_even_when_inspect_saw_nothing(self) -> None:
        for container in (None, self.EXITED):
            with self.subTest(container=container):
                self.assertIsNotNone(health.generator_died(137, container, False, 1.0))

    def test_a_generator_that_finished_or_failed_thresholds_keeps_the_verdict(self) -> None:
        for code, summary in ((0, True), (99, True), (137, True), (1, False), ("deadline", False)):
            with self.subTest(code=code, summary=summary):
                self.assertIsNone(health.generator_died(code, self.EXITED, summary, 1.0))


class SamplerWatch(unittest.TestCase):
    def test_the_sampler_writes_each_failed_probe_and_stops_at_the_third(self) -> None:
        sink = io.StringIO()
        sampler = run.Sampler(sink, lambda: {"at": 1.0, "processes": {}, "missing": []}, lambda: 1,
                              health.Watch(sequence((), GONE, GONE, GONE)))
        for _ in range(3):
            sampler.tick()
        with self.assertRaises(health.EnvironmentLost):
            sampler.tick()
        rows = [json.loads(line) for line in sink.getvalue().splitlines()]
        self.assertEqual(len(rows), 4, "the row of the third failure is written before the run stops")
        self.assertEqual([bool(row.get("environment_failures")) for row in rows], [False, True, True, True])

    def test_docker_vm_facts_split_cpu_and_memory_and_say_what_is_not_visible(self) -> None:
        facts = health.docker_vm("5 cpus, 10697711616 bytes, server 24.0.6")
        self.assertEqual((facts["docker_vm_cpus"], facts["docker_vm_memory_bytes"]), (5, 10697711616))
        self.assertIn("not visible", facts["docker_vm_memory_note"])
        self.assertEqual((health.docker_vm("")["docker_vm_cpus"], health.docker_vm("")["docker_vm_memory_bytes"]),
                         (None, None))


if __name__ == "__main__":
    unittest.main()
