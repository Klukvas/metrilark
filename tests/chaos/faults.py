"""Faults and their guaranteed undo. Pure except through `ops`, tested offline with a fake.

A fault is applied only after a marker file names it and the exact command
that undoes it. `FaultSession` undoes the fault on every way out of its
block: a normal end, an exception, Ctrl-C, and SIGTERM/SIGHUP (the runner
turns those into SystemExit, tests/load/process.py). Only a SIGKILL of the
runner skips the undo; the marker then stays, and the next run refuses and
prints the restore command.
"""
from __future__ import annotations

import json
import os
import signal
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Protocol

MARKER_NAME = "fault.json"
STAGING_UP = "scripts/dev/staging-up.sh"
DEFERRED_SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)


class Refused(RuntimeError):
    """Raised before any fault: the message says why and what to do (exit 3)."""


class UndoFailed(RuntimeError):
    """The fault could not be undone: the stand needs the printed command (exit 2)."""


class Ops(Protocol):
    """What a fault may do to the stand; the real one is stand.StandOps."""

    def docker(self, args: list[str]) -> str: ...
    def signal_role(self, role: str, signum: int) -> None: ...
    def restart_role(self, role: str) -> None: ...
    def start_role_unready(self, role: str) -> None: ...


def stand_restart(state_dir: Path) -> str:
    """The stand's own way back to a known state: its processes and containers again, data kept."""
    return f"{STAGING_UP} stop --state-dir {state_dir} && {STAGING_UP} start --state-dir {state_dir}"


@dataclass(frozen=True)
class UndoStep:
    """One undo action; `is_done`, when given, reads whether the stand is already back
    (an action that timed out may still have worked)."""

    run: Callable[[], object]
    is_done: Callable[[], bool] | None = None


class NotRunning(RuntimeError):
    """The container is neither running nor paused: another unpause cannot bring it back."""


def running_again(ops: Ops, name: str) -> Callable[[], bool]:
    """True only for a running container; paused is worth another unpause. `State.Paused` alone
    would also be false for an exited or dead store, which must never count as undone."""
    def check() -> bool:
        status = ops.docker(["inspect", "-f", "{{.State.Status}}", name]).strip()
        if status == "running":
            return True
        if status == "paused":
            return False
        raise NotRunning(f"container {name} is {status or 'in an unknown state'}, not running")
    return check


def unpause_step(ops: Ops, name: str) -> UndoStep:
    return UndoStep(lambda: ops.docker(["unpause", name]), running_again(ops, name))


@dataclass(frozen=True)
class PauseContainer:
    """docker pause keeps the container and its published port (a stop would not, staging-up.sh:39)."""

    name: str

    def apply(self, ops: Ops) -> None:
        ops.docker(["pause", self.name])

    def midway(self, ops: Ops) -> None:
        return None

    def undo_steps(self, ops: Ops) -> list[UndoStep]:
        return [unpause_step(ops, self.name)]

    def restore_command(self, state_dir: Path) -> str:
        return f"docker unpause {self.name}"


@dataclass(frozen=True)
class RestartContainer:
    """Only for a container with a fixed host port (Caddy): a restart keeps it."""

    name: str

    def apply(self, ops: Ops) -> None:
        ops.docker(["restart", "--time", "10", self.name])

    def midway(self, ops: Ops) -> None:
        return None

    def undo_steps(self, ops: Ops) -> list[UndoStep]:
        # `docker start` on a running container is a no-op that succeeds.
        return [UndoStep(lambda: ops.docker(["start", self.name]))]

    def restore_command(self, state_dir: Path) -> str:
        return f"docker start {self.name}"


@dataclass(frozen=True)
class KillProcess:
    """A host process of the stand, signalled by its verified PID and started again as the stand starts it."""

    role: str
    signum: int

    def apply(self, ops: Ops) -> None:
        ops.signal_role(self.role, self.signum)

    def midway(self, ops: Ops) -> None:
        return None

    def undo_steps(self, ops: Ops) -> list[UndoStep]:
        return [UndoStep(lambda: ops.restart_role(self.role))]

    def restore_command(self, state_dir: Path) -> str:
        return stand_restart(state_dir)


@dataclass(frozen=True)
class PauseWithColdRestart:
    """A paused container, and inside the pause a stand process killed and started without
    waiting for readiness: it comes up without ever reading the paused store."""

    name: str
    role: str
    signum: int
    restart_after_s: int

    def apply(self, ops: Ops) -> None:
        ops.docker(["pause", self.name])

    def midway(self, ops: Ops) -> None:
        ops.signal_role(self.role, self.signum)
        ops.start_role_unready(self.role)

    def undo_steps(self, ops: Ops) -> list[UndoStep]:
        # Unpause first: the process can only become ready once the store answers again.
        return [unpause_step(ops, self.name), UndoStep(lambda: ops.restart_role(self.role))]

    def restore_command(self, state_dir: Path) -> str:
        return f"docker unpause {self.name} && {stand_restart(state_dir)}"


Fault = PauseContainer | RestartContainer | KillProcess | PauseWithColdRestart


def describe(fault: Fault) -> dict[str, Any]:
    return {"type": type(fault).__name__, **{key: value for key, value in fault.__dict__.items()}}


# --- the marker ---------------------------------------------------------------------------

def marker_path(state_dir: Path) -> Path:
    return state_dir / "chaos" / MARKER_NAME


def check_no_marker(state_dir: Path) -> None:
    """A marker left behind means a run died with its fault applied."""
    path = marker_path(state_dir)
    if not path.exists():
        return
    try:
        recorded = json.loads(path.read_text())
        command = recorded["restore"]
    except (OSError, ValueError, KeyError, TypeError):
        command = stand_restart(state_dir)
    raise Refused(f"an earlier drill left a fault applied ({path}); restore the stand first: {command} "
                  f"— then remove {path}")


def write_marker(state_dir: Path, scenario: str, fault: Fault) -> Path:
    path = marker_path(state_dir)
    path.parent.mkdir(mode=0o700, exist_ok=True)
    body = json.dumps({"scenario": scenario, "fault": describe(fault), "pid": os.getpid(),
                       "restore": fault.restore_command(state_dir), "at": time.time()}, indent=1)
    temporary = path.with_suffix(".tmp")
    with open(temporary, "x", opener=lambda name, flags: os.open(name, flags, 0o600)) as sink:
        sink.write(body + "\n")
        sink.flush()
        os.fsync(sink.fileno())
    temporary.replace(path)
    return path


# --- the session ----------------------------------------------------------------------------

class SignalGuard:
    """SIGINT, SIGTERM and SIGHUP handling for the whole life of a fault.

    Installed once, before the fault is applied, and kept until the undo has
    finished, so no signal ever finds the caller's raising handler in a window
    where it would skip the undo. While `deferring` (applying, and undoing) a
    signal is only recorded and delivered afterwards. While the fault holds, the
    first signal goes to the caller's handler (the runner's raises SystemExit,
    which starts the undo) and switches to deferring, so a second Ctrl-C cannot
    cut `docker unpause` short either.

    This is a recording handler, not pthread_sigmask: a blocked mask is
    inherited across exec, and the undo may start the stand's ingest or worker,
    which would then never see the SIGTERM that `staging-up.sh stop` sends. A
    Python handler is reset to the default in the exec'd child."""

    def __init__(self) -> None:
        self.pending: list[int] = []
        self.previous: dict[int, Any] = {}
        self.deferring = False

    def install(self) -> None:
        if threading.current_thread() is threading.main_thread():
            for signum in DEFERRED_SIGNALS:
                self.previous[signum] = signal.signal(signum, self._handle)

    def _handle(self, signum: int, frame: Any) -> None:
        if self.deferring:
            self.pending.append(signum)
            return
        self.deferring = True
        handler = self.previous.get(signum)
        if handler == signal.SIG_IGN:
            self.deferring = False
        elif callable(handler):
            handler(signum, frame)
            # A handler that returned did not end the block: the fault keeps holding.
            self.deferring = False
        else:
            raise SystemExit(128 + signum)

    def restore(self, deliver: bool) -> None:
        previous, self.previous = self.previous, {}
        for signum, handler in previous.items():
            signal.signal(signum, signal.SIG_DFL if handler is None else handler)
        if deliver and self.pending:
            # The caller's own handler now decides (the runner's turns it into SystemExit).
            signal.raise_signal(self.pending[0])


@dataclass
class FaultSession:
    """with FaultSession(...) as session: hold the fault; leaving the block undoes it.

    Timestamps (host epoch) go to `timeline`: fault_start before the action,
    fault_applied after it, midway_start and midway_done around a fault's
    middle step, undo_start and undo_done around the undo. Each undo step is
    tried twice before the undo counts as failed."""

    fault: Fault
    ops: Ops
    state_dir: Path
    scenario: str
    clock: Callable[[], float] = time.time
    timeline: dict[str, float] = field(default_factory=dict)
    applying: bool = False
    signals: SignalGuard = field(default_factory=SignalGuard)

    def __enter__(self) -> "FaultSession":
        check_no_marker(self.state_dir)
        self.signals.install()
        self.signals.deferring = True
        try:
            write_marker(self.state_dir, self.scenario, self.fault)
            # Set before the action: a half-applied fault must still be undone.
            self.applying = True
            self.timeline["fault_start"] = self.clock()
            self.fault.apply(self.ops)
        except BaseException as error:
            # `with` does not call __exit__ when __enter__ raises: a half-applied fault is undone here.
            self.__exit__(type(error), error, error.__traceback__)
            raise
        self.timeline["fault_applied"] = self.clock()
        if self.signals.pending:
            # Interrupted while applying: undo, then the signal reaches the caller's handler.
            self.__exit__()
            raise RuntimeError("interrupted while the fault was applied; it is undone")
        self.signals.deferring = False
        return self

    def midway(self) -> None:
        """The middle step of a fault that has one (the cold restart inside a pause)."""
        self.timeline["midway_start"] = self.clock()
        self.fault.midway(self.ops)
        self.timeline["midway_done"] = self.clock()

    def __exit__(self, kind: object = None, *_: object) -> None:
        self.signals.deferring = True
        undone = False
        try:
            if self.applying:
                self.timeline["undo_start"] = self.clock()
                for step in self.fault.undo_steps(self.ops):
                    self._twice(step)
                self.applying = False
                self.timeline["undo_done"] = self.clock()
                marker_path(self.state_dir).unlink(missing_ok=True)
            undone = True
        finally:
            # A failed undo already ends the run with its restore command; a signal must not hide it.
            self.signals.restore(deliver=undone and kind is None)

    def _twice(self, step: UndoStep) -> None:
        try:
            step.run()
            return
        except Exception:
            # Retried once below; only the second failure is reported.
            self.timeline["undo_retry"] = self.clock()
        if self._already_done(step):
            return
        try:
            step.run()
        except Exception as error:
            if self._already_done(step):
                return
            raise self._failed(error) from error

    def _failed(self, error: Exception) -> UndoFailed:
        return UndoFailed(f"could not undo {describe(self.fault)}: {error}; restore the stand: "
                          f"{self.fault.restore_command(self.state_dir)}")

    def _already_done(self, step: UndoStep) -> bool:
        """A first `docker unpause` that timed out may have worked; the retry would then fail with «not paused»."""
        if step.is_done is None:
            return False
        try:
            return step.is_done()
        except NotRunning as error:
            # Exited, dead, created or restarting: the marker stays and the restore command is printed.
            raise self._failed(error) from error
        except Exception:
            # An unreadable state (a missing container among them) is not proof that the stand is back.
            return False
