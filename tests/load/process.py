"""k6 as a child process: output to a file, a hard deadline, and exits that always clean up.

A k6 run prints a line per failed request; a pipe read only after exit would
fill (64 KiB), block k6 and hang the runner with the CI lock held and, in
worker_replay, the stand worker stopped. So output goes straight to a file,
the child is killed past its deadline, and SIGTERM/SIGHUP become SystemExit
so that every `finally` of the runner runs.
"""
from __future__ import annotations

import signal
import subprocess
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

EXIT_SIGNALS = (signal.SIGTERM, signal.SIGHUP)
KILL_GRACE_S = 10.0
DEADLINE = "deadline"


def _exit(signum: int, _frame: Any) -> None:
    raise SystemExit(128 + signum)


def install_exit_signals() -> dict[int, Any]:
    """SIGTERM and SIGHUP raise SystemExit in the main thread; returns the previous handlers."""
    previous = {signum: signal.getsignal(signum) for signum in EXIT_SIGNALS}
    for signum in EXIT_SIGNALS:
        signal.signal(signum, _exit)
    return previous


def restore_signals(previous: dict[int, Any]) -> None:
    for signum, handler in previous.items():
        signal.signal(signum, handler)


def stop(process: subprocess.Popen[bytes]) -> None:
    if process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(KILL_GRACE_S)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(KILL_GRACE_S)


def run_with_deadline(argv: list[str], log: Path, deadline_s: float, tick: Callable[[], None],
                      tick_s: float) -> int | str:
    """Runs argv with stdout+stderr into `log`, calling `tick` every `tick_s`.

    Returns the exit code, or DEADLINE when the child had to be killed. The
    child never outlives this call, whatever ends it."""
    with log.open("xb") as sink:
        process = subprocess.Popen(argv, stdout=sink, stderr=subprocess.STDOUT)
        ends = time.monotonic() + deadline_s
        try:
            while process.poll() is None:
                if time.monotonic() >= ends:
                    stop(process)
                    return DEADLINE
                tick()
                remaining = ends - time.monotonic()
                if remaining > 0 and process.poll() is None:
                    try:
                        process.wait(min(tick_s, remaining))
                    except subprocess.TimeoutExpired:
                        pass
            return process.returncode
        finally:
            stop(process)
