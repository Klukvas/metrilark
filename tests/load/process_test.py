"""Offline tests of the k6 child: output to a file, the deadline, signals, and the worker resume on every exit."""
from __future__ import annotations

import importlib.util
import os
import signal
import sys
import tempfile
import time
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


child = load("metrilark_load_process", HERE / "process.py")
run = load("metrilark_load_run", HERE / "run.py")
peak = load("metrilark_load_peak", HERE / "peak.py")

FLOOD = "import sys\nfor _ in range(80000): sys.stderr.write('WARN request failed ' * 4 + '\\n')\n"
HANG = "import time\ntime.sleep(60)\n"
STUBBORN = "import signal, time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\nprint('up', flush=True)\ntime.sleep(60)\n"


def fake_k6(code: str) -> list[str]:
    return [sys.executable, "-I", "-c", code]


class Child(unittest.TestCase):
    def setUp(self) -> None:
        self.folder = tempfile.TemporaryDirectory()
        self.log = Path(self.folder.name) / "k6.log"
        self.ticks = 0

    def tearDown(self) -> None:
        self.folder.cleanup()

    def tick(self) -> None:
        self.ticks += 1

    def test_flooding_output_does_not_block(self) -> None:
        started = time.monotonic()
        code = child.run_with_deadline(fake_k6(FLOOD), self.log, 60, self.tick, 0.2)
        self.assertEqual(code, 0)
        self.assertGreater(self.log.stat().st_size, 6 * 1024 * 1024)
        self.assertLess(time.monotonic() - started, 30)

    def test_a_hanging_k6_is_killed_at_the_deadline(self) -> None:
        started = time.monotonic()
        self.assertEqual(child.run_with_deadline(fake_k6(HANG), self.log, 1.0, self.tick, 0.2), child.DEADLINE)
        self.assertLess(time.monotonic() - started, 10)
        self.assertGreater(self.ticks, 0)

    def test_a_k6_that_ignores_sigterm_is_killed(self) -> None:
        previous, child.KILL_GRACE_S = child.KILL_GRACE_S, 0.5
        try:
            started = time.monotonic()
            self.assertEqual(child.run_with_deadline(fake_k6(STUBBORN), self.log, 1.5, self.tick, 0.2), child.DEADLINE)
            self.assertLess(time.monotonic() - started, 10)
        finally:
            child.KILL_GRACE_S = previous

    def test_an_exit_during_the_run_stops_k6(self) -> None:
        spawned = []
        original = child.subprocess.Popen

        def recording(*args, **kwargs):
            process = original(*args, **kwargs)
            spawned.append(process)
            return process

        def interrupted() -> None:
            raise SystemExit(143)

        child.subprocess.Popen = recording
        try:
            with self.assertRaises(SystemExit):
                child.run_with_deadline(fake_k6(HANG), self.log, 60, interrupted, 0.2)
        finally:
            child.subprocess.Popen = original
        self.assertIsNotNone(spawned[0].poll())

    def test_existing_log_is_never_overwritten(self) -> None:
        self.log.write_text("earlier run\n")
        with self.assertRaises(FileExistsError):
            child.run_with_deadline(fake_k6("pass"), self.log, 5, self.tick, 0.2)


class Signals(unittest.TestCase):
    def test_sigterm_and_sighup_become_system_exit(self) -> None:
        for signum in (signal.SIGTERM, signal.SIGHUP):
            previous = child.install_exit_signals()
            try:
                with self.assertRaises(SystemExit) as raised:
                    os.kill(os.getpid(), signum)
                    time.sleep(1)
                self.assertEqual(raised.exception.code, 128 + signum)
            finally:
                child.restore_signals(previous)
        self.assertIs(signal.getsignal(signal.SIGTERM), previous[signal.SIGTERM])


class WorkerResume(unittest.TestCase):
    """worker_replay: the worker is resumed whatever ends the k6 run."""

    def setUp(self) -> None:
        self.calls: list[tuple] = []
        self.saved = {name: getattr(run, name) for name in ("hold_worker", "remove_container", "run_k6",
                                                            "resume_worker", "k6_command", "k6_container")}
        run.k6_container = lambda name: None
        run.hold_worker = lambda state, stop: self.calls.append(("hold", stop))
        run.remove_container = lambda name: self.calls.append(("remove", name))
        run.resume_worker = lambda state, state_dir, organizations: (self.calls.append(("resume",)), (5, 1.0))[1]
        run.k6_command = lambda *args: ["k6"]
        self.args = type("Args", (), {"profile": "worker_replay", "state_dir": Path("/nonexistent")})()
        self.profile = {"runner": {"hold_worker_s": 300}, "k6_cpus": 1, "script": "ingest", "duration_s": 300,
                        "scenarios": {"events": {"kind": "events", "rate": 500, "duration_s": 300}}}
        self.context = {"services": {"STAND_APP_HOST": "app.metrilark.localhost"}, "state": {}, "container": "c",
                        "image": "i", "run_dir": Path("/nonexistent"), "urls": [], "login_url": "http://127.0.0.1:1",
                        "login_origin": "https://app.metrilark.localhost:1", "targets": {"organizations": []},
                        "probe": lambda: None}

    def tearDown(self) -> None:
        for name, value in self.saved.items():
            setattr(run, name, value)

    def test_normal_exit_resumes_at_the_measured_point(self) -> None:
        run.run_k6 = lambda *args: 0
        facts: dict = {}
        self.assertEqual(run.drive_k6(self.args, self.profile, self.context, facts), (5, 1.0))
        self.assertEqual(self.calls, [("hold", True), ("resume",), ("remove", "c")])
        self.assertEqual(facts["k6_exit"], 0)

    def test_signal_or_crash_still_resumes(self) -> None:
        for error in (SystemExit(143), KeyboardInterrupt(), RuntimeError("docker")):
            self.calls.clear()

            def failing(*args, error=error):
                raise error

            run.run_k6 = failing
            with self.assertRaises(type(error)):
                run.drive_k6(self.args, self.profile, self.context, {})
            self.assertEqual(self.calls, [("hold", True), ("hold", False), ("remove", "c")], error)

    def test_profiles_without_a_hold_never_signal_the_worker(self) -> None:
        run.run_k6 = lambda *args: 0
        profile = {**self.profile, "runner": {}}
        self.assertIsNone(run.drive_k6(self.args, profile, self.context, {}))
        self.assertEqual(self.calls, [("remove", "c")])


class LifetimePeak(unittest.TestCase):
    def test_reads_this_process_and_sees_an_allocation(self) -> None:
        before = peak.lifetime_peak_mib(os.getpid())
        if before is None:
            self.skipTest("this OS reports no lifetime peak")
        block = bytearray(256 * 1024 * 1024)
        block[::4096] = b"x" * len(block[::4096])
        after = peak.lifetime_peak_mib(os.getpid())
        del block
        self.assertGreater(before, 1.0)
        self.assertGreaterEqual(after - before, 200.0)


if __name__ == "__main__":
    unittest.main()
