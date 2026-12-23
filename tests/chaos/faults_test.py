"""Offline tests of the drill faults: the exact commands, and the undo on every way out."""
from __future__ import annotations

import importlib.util
import json
import os
import signal
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


faults = load("metrilark_chaos_faults", HERE / "faults.py")
child = load("metrilark_load_process", ROOT / "tests/load/process.py")
CONTAINER = "metrilark-stand-0123456789ab-clickhouse-1"


class FakeOps:
    """Records every call; `fail` names a call that raises; `status` are the answers of
    `docker inspect` (an exception is raised), one per call, the last one repeating."""

    def __init__(self, fail: str | None = None, times: int = 1_000, on_call: dict | None = None,
                 status: tuple = ("paused\n",)) -> None:
        self.calls: list[tuple] = []
        self.fail, self.times = fail, times
        self.on_call = on_call or {}
        self.status = list(status)

    def _record(self, call: tuple) -> None:
        self.calls.append(call)
        name = call[1][0] if call[0] == "docker" else call[0]
        if name in self.on_call:
            self.on_call.pop(name)()
        if self.fail is not None and name == self.fail and self.times > 0:
            self.times -= 1
            raise RuntimeError(f"{call} failed")

    def start_role_unready(self, role: str) -> None:
        self._record(("start_role_unready", role))

    def docker(self, args: list[str]) -> str:
        self._record(("docker", list(args)))
        if args[0] == "inspect":
            answer = self.status.pop(0) if len(self.status) > 1 else self.status[0]
            if isinstance(answer, Exception):
                raise answer
            return answer
        return ""

    def signal_role(self, role: str, signum: int) -> None:
        self._record(("signal_role", role, signum))

    def restart_role(self, role: str) -> None:
        self._record(("restart_role", role))


class Base(unittest.TestCase):
    def setUp(self) -> None:
        self.folder = tempfile.TemporaryDirectory()
        self.state_dir = Path(self.folder.name)
        self.marker = faults.marker_path(self.state_dir)

    def tearDown(self) -> None:
        self.folder.cleanup()

    def session(self, fault, ops: FakeOps) -> object:
        return faults.FaultSession(fault, ops, self.state_dir, "drill")


class Commands(Base):
    def test_pause_is_paused_and_unpaused_by_exact_name(self) -> None:
        ops = FakeOps()
        with self.session(faults.PauseContainer(CONTAINER), ops):
            self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER])])
            self.assertTrue(self.marker.exists())
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), ("docker", ["unpause", CONTAINER])])
        self.assertFalse(self.marker.exists())

    def test_restart_container(self) -> None:
        ops, name = FakeOps(), "metrilark-stand-0123456789ab-caddy-1"
        with self.session(faults.RestartContainer(name), ops):
            pass
        self.assertEqual(ops.calls, [("docker", ["restart", "--time", "10", name]), ("docker", ["start", name])])

    def test_kill_signals_the_role_and_restarts_it(self) -> None:
        ops = FakeOps()
        with self.session(faults.KillProcess("WORKER", signal.SIGKILL), ops):
            pass
        self.assertEqual(ops.calls, [("signal_role", "WORKER", signal.SIGKILL), ("restart_role", "WORKER")])

    def test_timeline_is_ordered(self) -> None:
        ticks = iter(range(10))
        session = faults.FaultSession(faults.PauseContainer(CONTAINER), FakeOps(), self.state_dir, "drill",
                                      clock=lambda: float(next(ticks)))
        with session:
            pass
        self.assertEqual(session.timeline, {"fault_start": 0.0, "fault_applied": 1.0, "undo_start": 2.0,
                                            "undo_done": 3.0})

    def test_marker_names_the_restore_command_while_the_fault_holds(self) -> None:
        with self.session(faults.PauseContainer(CONTAINER), FakeOps()):
            recorded = json.loads(self.marker.read_text())
            self.assertEqual(recorded["restore"], f"docker unpause {CONTAINER}")
            self.assertEqual(self.marker.stat().st_mode & 0o777, 0o600)


class UndoOnEveryExit(Base):
    UNDO = ("docker", ["unpause", CONTAINER])

    def test_exception_in_the_block(self) -> None:
        ops = FakeOps()
        with self.assertRaises(ValueError):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                raise ValueError("boom")
        self.assertEqual(ops.calls[-1], self.UNDO)
        self.assertFalse(self.marker.exists())

    def test_keyboard_interrupt(self) -> None:
        ops = FakeOps()
        with self.assertRaises(KeyboardInterrupt):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                raise KeyboardInterrupt
        self.assertEqual(ops.calls[-1], self.UNDO)

    def test_sigterm_and_sighup(self) -> None:
        for signum in (signal.SIGTERM, signal.SIGHUP):
            with self.subTest(signal=signum):
                ops = FakeOps()
                previous = child.install_exit_signals()
                try:
                    with self.assertRaises(SystemExit):
                        with self.session(faults.PauseContainer(CONTAINER), ops):
                            os.kill(os.getpid(), signum)
                            self.fail("the signal handler must leave the block")
                finally:
                    child.restore_signals(previous)
                self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO])
                self.assertFalse(self.marker.exists())

    def test_failure_while_applying_still_undoes(self) -> None:
        ops = FakeOps(fail="pause")
        with self.assertRaises(RuntimeError):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                self.fail("the block must not run when the fault was not applied")
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO])
        self.assertFalse(self.marker.exists())

    def test_failed_undo_keeps_the_marker_and_names_the_command(self) -> None:
        ops = FakeOps(fail="unpause")
        with self.assertRaisesRegex(faults.UndoFailed, f"docker unpause {CONTAINER}"):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                pass
        self.assertTrue(self.marker.exists())

    def test_failed_process_restart_names_the_stand_restart(self) -> None:
        ops = FakeOps(fail="restart_role")
        with self.assertRaisesRegex(faults.UndoFailed, "staging-up.sh stop --state-dir .* && .*staging-up.sh start"):
            with self.session(faults.KillProcess("INGEST", signal.SIGKILL), ops):
                pass


class UndoUnderPressure(Base):
    UNDO = ("docker", ["unpause", CONTAINER])
    INSPECT = ("docker", ["inspect", "-f", "{{.State.Status}}", CONTAINER])

    def test_a_second_sigterm_during_the_undo_waits_until_the_container_is_unpaused(self) -> None:
        for signum in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            with self.subTest(signal=signum):
                ops = FakeOps(on_call={"unpause": lambda number=signum: os.kill(os.getpid(), number)})
                previous = child.install_exit_signals()
                previous_int = signal.signal(signal.SIGINT, signal.default_int_handler)
                try:
                    with self.assertRaises((SystemExit, KeyboardInterrupt)):
                        with self.session(faults.PauseContainer(CONTAINER), ops):
                            pass
                finally:
                    signal.signal(signal.SIGINT, previous_int)
                    child.restore_signals(previous)
                self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO])
                self.assertFalse(self.marker.exists())

    def test_handlers_are_restored_after_the_undo(self) -> None:
        before = {signum: signal.getsignal(signum) for signum in faults.DEFERRED_SIGNALS}
        with self.session(faults.PauseContainer(CONTAINER), FakeOps()):
            pass
        self.assertEqual({signum: signal.getsignal(signum) for signum in faults.DEFERRED_SIGNALS}, before)

    def test_one_failed_unpause_is_retried(self) -> None:
        ops = FakeOps(fail="unpause", times=1)
        session = self.session(faults.PauseContainer(CONTAINER), ops)
        with session:
            pass
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO, self.INSPECT, self.UNDO])
        self.assertIn("undo_retry", session.timeline)
        self.assertFalse(self.marker.exists())

    def test_two_failed_unpauses_give_up_with_the_command(self) -> None:
        ops = FakeOps(fail="unpause", times=2)
        with self.assertRaisesRegex(faults.UndoFailed, f"docker unpause {CONTAINER}"):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                pass
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO, self.INSPECT, self.UNDO,
                                     self.INSPECT])
        self.assertTrue(self.marker.exists())

    def test_an_unpause_that_failed_but_worked_is_not_retried(self) -> None:
        ops = FakeOps(fail="unpause", times=1, status=("running\n",))
        session = self.session(faults.PauseContainer(CONTAINER), ops)
        with session:
            pass
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO, self.INSPECT])
        self.assertFalse(self.marker.exists())

    def test_a_retry_refused_as_not_paused_counts_as_undone(self) -> None:
        ops = FakeOps(fail="unpause", times=2, status=("paused\n", "running\n"))
        with self.session(faults.PauseContainer(CONTAINER), ops):
            pass
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO, self.INSPECT, self.UNDO,
                                     self.INSPECT])
        self.assertFalse(self.marker.exists())

    def test_a_still_paused_container_is_unpaused_again(self) -> None:
        ops = FakeOps(fail="unpause", times=1, status=("paused\n",))
        with self.session(faults.PauseContainer(CONTAINER), ops):
            pass
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO, self.INSPECT, self.UNDO])
        self.assertFalse(self.marker.exists())

    def assert_not_running_is_never_undone(self, status: str) -> None:
        ops = FakeOps(fail="unpause", times=1, status=(f"{status}\n",))
        with self.assertRaisesRegex(faults.UndoFailed, f"is .*not running.*docker unpause {CONTAINER}"):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                pass
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO, self.INSPECT])
        self.assertTrue(self.marker.exists())

    def test_an_exited_store_is_never_undone(self) -> None:
        self.assert_not_running_is_never_undone("exited")

    def test_a_dead_store_is_never_undone(self) -> None:
        self.assert_not_running_is_never_undone("dead")

    def test_a_created_store_is_never_undone(self) -> None:
        self.assert_not_running_is_never_undone("created")

    def test_a_restarting_store_is_never_undone(self) -> None:
        self.assert_not_running_is_never_undone("restarting")

    def test_an_empty_status_is_never_undone(self) -> None:
        self.assert_not_running_is_never_undone("")

    def test_an_exited_store_after_the_retry_is_not_undone(self) -> None:
        ops = FakeOps(fail="unpause", times=2, status=("paused\n", "exited\n"))
        with self.assertRaisesRegex(faults.UndoFailed, f"is exited, not running.*docker unpause {CONTAINER}"):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                pass
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO, self.INSPECT, self.UNDO,
                                     self.INSPECT])
        self.assertTrue(self.marker.exists())

    def test_a_missing_container_is_not_an_undo(self) -> None:
        missing = RuntimeError("docker inspect failed: No such object")
        ops = FakeOps(fail="unpause", times=2, status=(missing,))
        with self.assertRaisesRegex(faults.UndoFailed, f"docker unpause {CONTAINER}"):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                pass
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO, self.INSPECT, self.UNDO,
                                     self.INSPECT])
        self.assertTrue(self.marker.exists())


class SignalsAroundTheFault(Base):
    """The deferring handlers are in place from before the fault is applied until the undo is over."""

    UNDO = ("docker", ["unpause", CONTAINER])

    def setUp(self) -> None:
        super().setUp()
        self.previous = child.install_exit_signals()
        self.addCleanup(child.restore_signals, self.previous)

    def test_handlers_are_installed_before_the_fault_is_applied(self) -> None:
        runner_handler = signal.getsignal(signal.SIGTERM)
        seen = []
        ops = FakeOps(on_call={"pause": lambda: seen.append(signal.getsignal(signal.SIGTERM))})
        with self.session(faults.PauseContainer(CONTAINER), ops):
            pass
        self.assertNotEqual(seen, [runner_handler])
        self.assertEqual(signal.getsignal(signal.SIGTERM), runner_handler)

    def test_a_signal_while_applying_waits_for_the_pause_and_then_undoes_it(self) -> None:
        ops = FakeOps(on_call={"pause": lambda: os.kill(os.getpid(), signal.SIGTERM)})
        with self.assertRaises(SystemExit):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                self.fail("the block must not run after a signal while applying")
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO])
        self.assertFalse(self.marker.exists())

    def test_a_second_signal_right_after_the_first_does_not_skip_the_undo(self) -> None:
        ops = FakeOps(on_call={"unpause": lambda: os.kill(os.getpid(), signal.SIGTERM)})
        with self.assertRaises(SystemExit):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                os.kill(os.getpid(), signal.SIGTERM)
        self.assertEqual(ops.calls, [("docker", ["pause", CONTAINER]), self.UNDO])
        self.assertFalse(self.marker.exists())


class ColdRestart(Base):
    NAME = "metrilark-stand-0123456789ab-control-pg-1"

    def fault(self):
        return faults.PauseWithColdRestart(self.NAME, "INGEST", signal.SIGKILL, 20)

    def test_pause_kill_start_unready_then_unpause_and_restart(self) -> None:
        ops, ticks = FakeOps(), iter(range(10))
        session = faults.FaultSession(self.fault(), ops, self.state_dir, "drill", clock=lambda: float(next(ticks)))
        with session:
            session.midway()
        self.assertEqual(ops.calls, [("docker", ["pause", self.NAME]), ("signal_role", "INGEST", signal.SIGKILL),
                                     ("start_role_unready", "INGEST"), ("docker", ["unpause", self.NAME]),
                                     ("restart_role", "INGEST")])
        self.assertLess(session.timeline["midway_done"], session.timeline["undo_start"])

    def test_a_failed_cold_start_still_unpauses(self) -> None:
        ops = FakeOps(fail="start_role_unready")
        with self.assertRaises(RuntimeError):
            with self.session(self.fault(), ops) as session:
                session.midway()
        self.assertEqual(ops.calls[-2:], [("docker", ["unpause", self.NAME]), ("restart_role", "INGEST")])

    def test_restore_command_unpauses_and_restarts_the_stand(self) -> None:
        command = self.fault().restore_command(self.state_dir)
        self.assertTrue(command.startswith(f"docker unpause {self.NAME} && scripts/dev/staging-up.sh stop"))


class LeftoverMarker(Base):
    def test_a_leftover_marker_refuses_and_prints_its_restore_command(self) -> None:
        ops = FakeOps(fail="unpause")
        with self.assertRaises(faults.UndoFailed):
            with self.session(faults.PauseContainer(CONTAINER), ops):
                pass
        second = FakeOps()
        with self.assertRaisesRegex(faults.Refused, f"docker unpause {CONTAINER}"):
            with self.session(faults.PauseContainer(CONTAINER), second):
                self.fail("must refuse")
        self.assertEqual(second.calls, [])

    def test_an_unreadable_marker_falls_back_to_the_stand_restart(self) -> None:
        self.marker.parent.mkdir()
        self.marker.write_text("{broken")
        with self.assertRaisesRegex(faults.Refused, "staging-up.sh stop"):
            faults.check_no_marker(self.state_dir)


if __name__ == "__main__":
    unittest.main()
