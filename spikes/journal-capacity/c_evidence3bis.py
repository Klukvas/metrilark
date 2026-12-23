"""Repeatable preparation and one original physical lifecycle, explicitly gated.

No volume management, seeding, preparation DDL, or timed workload lives here.
Containers must have been recreated externally, stopped, from this worktree.
"""
from __future__ import annotations

from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import sys
import time
from typing import Any

from c_attempt3bis import BASELINE, call, sha
from c_clock_classifier import DOMAINS, SAMPLE_PERIOD_NS, decision
from c_clock_session import ClockSession
from c_evidence3bis_checks import (ADR, BASELINE_SHA, COMPOSE, METADATA, PROJECT, RETRY,
                                  freeze_retry_diff, previous_retry_freeze,
                                  guard, identities, live_checks, preserved,
                                  runtime_snapshot, static_checks, wait_ready)
from c_monitor_sidecar import PYTHON_IMAGE, Sidecar
from freeze import source_hashes
from runtime import ROOT

OUTPUT = ROOT / "results/2-10-3bis"
FREEZE = OUTPUT / "freeze.json"
RESULT = "physical-result.json"
STARTED = "physical-started.json"
RESULT_COMPLETE = "physical-complete.json"
COMPLETE = "preparation-complete.json"
# решение консилиума 2026-11-15
PRESTART_MAX_SAMPLE_GAP_NS = 85_000_000
PRESTART_PROBE_SECONDS = 12.0
PREPARATION_FILES = {
    "freeze.json", "freeze.sha256", "preparation-started.json", "static.json",
    "containers-before.json", "live-checks.json", "preflight.json", "preflight",
    "preflight-sidecar-output", "physical-sidecar-output", "preparation-stop.json",
    "preparation-stop-recovery.json", "preparation-completion-candidate.json", COMPLETE,
}


def physical_started() -> bool:
    # Even a partially written marker fails closed after a crash/write error.
    return os.path.lexists(OUTPUT / STARTED)


def preparation_blocked(reasons: list[str]) -> dict[str, Any]:
    report = {**METADATA, "status": "PREPARED_BLOCKED", "execution": "NOT_RUN",
              "blockers": reasons, "final_stop": False, "attempt_spent": False,
              "completion_persisted": False}
    try:
        OUTPUT.mkdir(parents=True, exist_ok=True)
        durable_write(OUTPUT / f"preparation-blocked-{time.time_ns()}.json", report)
    except Exception as error:
        report = {**report, "blockers": [*reasons, f"blocked evidence write failure: {error}"]}
    return report


def archive_preparation() -> None:
    """Preserve the previous preparation before any exclusive active-file writes."""
    if any(os.path.lexists(OUTPUT / name) for name in (STARTED, RESULT, RESULT_COMPLETE, "STOP.json")):
        raise ValueError("physical marker/result or final STOP exists; preparation forbidden")
    previous = [path for path in OUTPUT.iterdir()
                if path.name in PREPARATION_FILES or path.name.startswith(("interrupted-", "preparation-blocked-", "preparation-warmup-", "physical-prestart-"))]
    if not previous:
        return
    numbers = [int(match[1]) for path in OUTPUT.iterdir()
               if (match := re.fullmatch(r"preparation-(\d+)-.*", path.name))]
    archive = OUTPUT / f"preparation-{max(numbers, default=0) + 1}-archive"
    archive.mkdir()
    for path in previous:
        path.rename(archive / path.name)
    sync_directory(archive)
    sync_directory(OUTPUT)


def lock_owner(path: Path) -> str:
    try:
        return (path / "pid").read_bytes().decode("ascii").rstrip("\n")
    except (OSError, UnicodeError):
        return ""


@dataclass(frozen=True)
class CILock:
    path: Path
    pid: int
    device: int
    inode: int

    def release(self) -> None:
        # A fork or a replacement directory is not ours, even with the same PID.
        try:
            current = self.path.stat()
        except FileNotFoundError:
            return
        if (os.getpid() == self.pid and lock_owner(self.path) == str(self.pid)
                and (current.st_dev, current.st_ino) == (self.device, self.inode)):
            (self.path / "pid").unlink()
            self.path.rmdir()

    def quarantine(self) -> None:
        """An invalid owner cannot be reclaimed by lib.sh after this PID exits."""
        directory = os.open(self.path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            current = os.fstat(directory)
            with os.fdopen(os.open("pid", os.O_RDONLY | os.O_NOFOLLOW, dir_fd=directory)) as owner:
                holder = owner.read().rstrip("\n")
            if (os.getpid() != self.pid or holder != str(self.pid)
                    or (current.st_dev, current.st_ino) != (self.device, self.inode)):
                raise RuntimeError(f"cannot quarantine foreign CI lock at {self.path}")
            try:
                descriptor = os.open("quarantine.tmp", os.O_WRONLY | os.O_CREAT | os.O_EXCL,
                                     0o600, dir_fd=directory)
                with os.fdopen(descriptor, "w") as target:
                    target.write(f"quarantine-3bis-{time.time_ns()}\n")
                    target.flush()
                    os.fsync(target.fileno())
                os.replace("quarantine.tmp", "pid", src_dir_fd=directory, dst_dir_fd=directory)
                os.fsync(directory)
            except OSError:
                # Missing PID is also busy. Work only in the verified directory.
                os.unlink("pid", dir_fd=directory)
                raise
            finally:
                print(f"CI lock QUARANTINED at {self.path}; confirm all three 210 containers "
                      "and evidence sidecars are stopped, then remove this lock directory manually.",
                      file=sys.stderr)
        finally:
            os.close(directory)


class LauncherInterrupted(BaseException):
    def __init__(self, signum: int):
        self.signum = signum
        super().__init__(signal.Signals(signum).name)


class LauncherSignals:
    """Resource state: a first signal unwinds; cleanup and later signals cannot unwind."""
    def __init__(self) -> None:
        self.cleaning = False
        self.signum: int | None = None

    def handle(self, signum: int, frame: Any) -> None:
        if self.signum is None:
            self.signum = signum
            if not self.cleaning:
                raise LauncherInterrupted(signum)

    @contextmanager
    def installed(self) -> Iterator[None]:
        originals = {sig: signal.getsignal(sig) for sig in
                     (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)}
        try:
            for sig in originals:
                signal.signal(sig, self.handle)
            yield
        finally:
            self.cleaning = True
            for sig, handler in originals.items():
                signal.signal(sig, handler)

    @contextmanager
    def cleanup(self) -> Iterator[None]:
        previous = self.cleaning
        self.cleaning = True
        try:
            yield
        finally:
            self.cleaning = previous


@dataclass
class LockedRun:
    # Mutable lifecycle state is shared by the protected body and its finalizer.
    lock: CILock
    signals: LauncherSignals
    stopped: bool = True
    before: list[dict[str, Any]] | None = None
    shutdown_finished: bool = False
    shutdown_result: dict[str, Any] | None = None
    shutdown_evidence: Path | None = None
    completion: tuple[Path, Path] | None = None
    report: dict[str, Any] | None = None
    cleanup_errors: tuple[str, ...] = ()
    clock_session: ClockSession | None = None
    prestart_verdict: tuple[Path, dict[str, Any]] | None = None

    def save_prestart_verdict(self) -> None:
        if self.prestart_verdict is None:
            return
        path, report = self.prestart_verdict
        if self.signals.signum is not None:
            report = {**report, "status": "BLOCKED", "blockers": [*report["blockers"],
                      f"launcher interrupted by {signal.Signals(self.signals.signum).name}"]}
        durable_write(path, report)
        self.prestart_verdict = None

    def shutdown(self, before: list[dict[str, Any]]) -> dict[str, Any]:
        with self.signals.cleanup():
            self.stopped = False
            monitor_stopped = True
            session_errors = []
            if self.clock_session is not None:
                session = self.clock_session
                try:
                    session.finish()
                except Exception as error:
                    session_errors.append(f"pre-start session finish failure: {error}")
                finally:
                    # A failed client finish must never leave the host sampler
                    # alive. Owned Docker sidecars are stopped below as well.
                    for process in session.processes.values():
                        try:
                            if process.poll() is None:
                                process.kill()
                                process.wait(timeout=5)
                            if process.poll() is None:
                                raise RuntimeError("owned monitor still running")
                        except Exception as error:
                            monitor_stopped = False
                            session_errors.append(f"pre-start monitor cleanup failure: {error}")
                    self.clock_session = None
            if self.prestart_verdict is not None:
                try:
                    self.save_prestart_verdict()
                except Exception as error:
                    session_errors.append(f"pre-start verdict write failure: {error}")
            try:
                shutdown = stop(before)
            except Exception as error:
                self.cleanup_errors += (f"shutdown failure: {type(error).__name__}: {error}",)
                self.shutdown_result = {"status": "INCOMPLETE", "stopped": False,
                                        "errors": [self.cleanup_errors[-1]]}
                self.shutdown_finished = True
                raise
            shutdown = {**shutdown, "errors": [*session_errors, *shutdown["errors"]]}
            if shutdown["errors"]:
                shutdown = {**shutdown, "status": "INCOMPLETE"}
            self.stopped = shutdown.get("stopped") is True and monitor_stopped
            shutdown = {**shutdown, "stopped": self.stopped}
            if self.signals.signum is not None:
                shutdown = {**shutdown, "status": "INCOMPLETE", "errors": [*shutdown["errors"],
                            f"launcher interrupted by {signal.Signals(self.signals.signum).name}"]}
            if not self.stopped:
                shutdown = {**shutdown, "status": "INCOMPLETE",
                            "errors": [*shutdown["errors"], "shutdown not confirmed; CI lock requires quarantine"]}
            self.cleanup_errors += tuple(shutdown["errors"])
            self.shutdown_result = shutdown
            self.shutdown_finished = True
            return shutdown


def interrupted_evidence(phase: str, error: LauncherInterrupted, cleanup_errors: tuple[str, ...] = ()) -> int:
    spent = physical_started()
    reason = "; ".join((f"launcher interrupted by {error}", *cleanup_errors))
    try:
        OUTPUT.mkdir(parents=True, exist_ok=True)
        durable_write(OUTPUT / f"interrupted-{time.time_ns()}.json", {
            **METADATA, "status": "STOP" if spent else "PREPARED_BLOCKED" if phase == "preparation" else "BLOCKED", "phase": phase,
            "signal": str(error), "attempt_spent": spent, "cleanup_errors": cleanup_errors, "utc_ns": time.time_ns()})
    except Exception as evidence_error:
        reason += f"; interruption evidence write failure: {evidence_error}"
    try:
        if spent and not (OUTPUT / "STOP.json").exists():
            record_stop(phase, [reason])
    except Exception as stop_error:
        reason += f"; STOP evidence write failure: {stop_error}"
    if not spent and phase == "preparation":
        preparation_blocked([reason])
    print(json.dumps({**METADATA, "status": "INCOMPLETE" if spent else "PREPARED_BLOCKED" if phase == "preparation" else "BLOCKED",
                      "final_stop": spent, "attempt_spent": spent,
                      "execution": "INTERRUPTED" if spent else "NOT_RUN", "reason": reason}))
    return 2


def run_locked(phase: str, action: Callable[[LockedRun], int]) -> int:
    signals = LauncherSignals()
    run = None
    lock = None
    result = 2
    interruption_reported = False
    def finish() -> None:
        # The enclosing signal catch retries if the first signal arrives before
        # this latch. Once latched, neither recovery nor disposition can unwind.
        signals.cleaning = True
        try:
            if run is not None and run.before:
                shutdown = None
                if not run.shutdown_finished:
                    try:
                        shutdown = run.shutdown(run.before)
                    except Exception as error:
                        shutdown = {"status": "INCOMPLETE", "stopped": False,
                                    "errors": [f"shutdown failure: {type(error).__name__}: {error}"]}
                elif (phase == "physical" and not physical_started()
                      and (run.shutdown_evidence is None or not run.shutdown_evidence.exists())):
                    # A signal can unwind the local finally after shutdown
                    # returns but before its evidence is published. Keep the
                    # exact result; stopping twice would replace that evidence.
                    shutdown = run.shutdown_result
                if shutdown is None:
                    return
                try:
                    name = (f"physical-prestart-stop-{time.time_ns()}.json"
                            if phase == "physical" and not physical_started() else f"{phase}-stop-recovery.json")
                    durable_write(OUTPUT / name, shutdown)
                except Exception as error:
                    run.cleanup_errors += (f"recovery stop evidence write failure: {error}",)
                    print(f"recovery stop evidence write failure: {error}", file=sys.stderr)
        finally:
            if lock is not None:
                if run is None or run.stopped:
                    lock.release()
                else:
                    lock.quarantine()

    with signals.installed():
        try:
            try:
                try:
                    # Defer handlers until the published owner is visible to
                    # finish(), including the return/assignment boundary.
                    previous_mask = signal.pthread_sigmask(
                        signal.SIG_BLOCK, {signal.SIGTERM, signal.SIGINT, signal.SIGHUP})
                    try:
                        lock = acquire_ci_lock()
                    finally:
                        signal.pthread_sigmask(signal.SIG_SETMASK, previous_mask)
                except Exception as error:
                    result = lock_refusal(error, phase)
                else:
                    run = LockedRun(lock, signals)
                    result = action(run)
            except LauncherInterrupted:
                pass
            finally:
                finish()
        except LauncherInterrupted:
            # A first signal at the call/entry of finish must not skip cleanup.
            # The handler has latched it, so retrying finish cannot be interrupted.
            finish()
        except Exception as error:
            reasons = [f"{type(error).__name__}: {error}", *(run.cleanup_errors if run else ())]
            if phase == "preparation":
                report = preparation_blocked(reasons)
            else:
                spent = physical_started()
                report = {**METADATA, "status": "INCOMPLETE" if spent else "BLOCKED",
                          "execution": "INTERRUPTED" if spent else "NOT_RUN",
                          "final_stop": spent, "attempt_spent": spent, "reason": "; ".join(reasons)}
                if spent:
                    try:
                        record_stop(phase, reasons)
                    except Exception as stop_error:
                        report = {**report, "reason": report["reason"] + f"; STOP evidence write failure: {stop_error}"}
            if run is None:
                print(json.dumps(report))
            else:
                run.report = report
            result = 2
        finally:
            if signals.signum is not None:
                result = interrupted_evidence(phase, LauncherInterrupted(signals.signum), run.cleanup_errors if run else ())
                interruption_reported = True
    if signals.signum is not None and not interruption_reported:
        result = interrupted_evidence(phase, LauncherInterrupted(signals.signum), run.cleanup_errors if run else ())
    if run is not None and signals.signum is None:
        if result == 0 and run.completion is not None:
            try:
                # The managed signal window and lock cleanup are over. A signal
                # before this atomic publication leaves completion absent.
                os.link(*run.completion)
                if run.report is not None and phase == "preparation":
                    run.report = {**run.report, "completion_persisted": True}
            except Exception as error:
                result = 2
                reason = f"completion publication failure: {error}"
                if run.report is not None:
                    run.report = {**run.report, "status": "INCOMPLETE" if phase == "physical" else "PREPARED_BLOCKED",
                                  "final_stop": physical_started(), "reason": reason}
                try:
                    if physical_started():
                        record_stop(phase, [reason])
                    else:
                        preparation_blocked([reason])
                except Exception as stop_error:
                    print(f"STOP evidence write failure: {stop_error}", file=sys.stderr)
        if run.report is not None:
            print(json.dumps(run.report))
    return result


def publish_marker(candidate: Path, target: Path, run: LockedRun | None) -> None:
    if run is None:
        os.link(candidate, target)
    else:
        run.completion = (candidate, target)


def acquire_ci_lock() -> CILock:
    """Use scripts/ci/lib.sh's mkdir/pid.tmp/reap protocol, failing closed."""
    path = Path(os.environ.get("METRILARK_CI_LOCK") or "/tmp/metrilark-ci.lock")
    while True:
        try:
            path.mkdir()
        except FileExistsError:
            holder = lock_owner(path)
            if re.fullmatch(r"[1-9][0-9]*", holder) is None:
                raise ValueError(f"CI lock at {path}: owner PID missing/invalid (possibly being published)")
            try:
                os.kill(int(holder), 0)
            except OSError as error:
                if error.errno != errno.ESRCH:
                    raise ValueError(f"CI lock at {path}: cannot prove owner {holder} is dead: {error}") from error
            else:
                raise ValueError(f"CI lock at {path}: owner {holder} is alive")
            # Serialize reaping and re-read the owner before deleting anything.
            (path / "reap").mkdir()
            try:
                if lock_owner(path) != holder:
                    raise ValueError(f"CI lock at {path}: owner changed while checking the lock")
                (path / "pid").unlink()
            finally:
                (path / "reap").rmdir()
            path.rmdir()
        else:
            owner = path.stat()
            (path / "pid.tmp").write_text(f"{os.getpid()}\n")
            os.replace(path / "pid.tmp", path / "pid")
            return CILock(path, os.getpid(), owner.st_dev, owner.st_ino)


def lock_refusal(error: Exception, phase: str = "physical") -> int:
    report = preparation_blocked([str(error)]) if phase == "preparation" else {
        "status": "BLOCKED", "execution": "NOT_RUN", "reason": str(error), **METADATA}
    print(json.dumps(report))
    return 2


def durable_write(path: Path, value: Any) -> None:
    """Exclusive creation plus file and directory fsync; never overwrite evidence."""
    with path.open("x") as target:
        json.dump(value, target, indent=2, sort_keys=True, ensure_ascii=False)
        target.write("\n")
        target.flush()
        os.fsync(target.fileno())
    sync_directory(path.parent)


def sync_directory(path: Path) -> None:
    descriptor = os.open(path, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def seal(path: Path) -> str:
    captured_sha = sha(path)
    durable_write(path.with_suffix(".sha256"), {"sha256": captured_sha, "file": path.name})
    return captured_sha


@dataclass(frozen=True)
class BindSidecar(Sidecar):
    """Change only the output transport, never create or modify Docker volumes."""
    output_directory: Path = OUTPUT

    def arguments(self, node: str, postgres: str) -> list[str]:
        arguments = super().arguments(node, postgres)
        old = f"type=volume,src={self.output_volume},dst=/monitor-output"
        new = f"type=bind,src={self.output_directory},dst=/monitor-output"
        return [new if argument == old else argument for argument in arguments]


def monitor(phase: str, *, create: bool = False) -> BindSidecar:
    if phase not in ("preflight", "physical"):
        raise ValueError("foreign monitor phase")
    directory = OUTPUT / (phase + "-sidecar-output")
    if create:
        directory.mkdir()
        # Sticky output directory permits the isolated UID 65534 to create its
        # files without changing ownership or touching a Docker volume.
        directory.chmod(0o1777)
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError("missing/unsafe monitor output directory")
    return BindSidecar(PYTHON_IMAGE, PROJECT, "unused-bind-output", PROJECT + "-3bis-" + phase,
                       output_directory=directory)


def sidecar_names() -> list[str]:
    return [PROJECT + "-3bis-" + phase + "-" + domain
            for phase in ("preflight", "physical")
            for domain in ("vm_primary", "vm_standby")]


def prestart_session(folder: Path, before: list[dict[str, Any]], run: LockedRun,
                     duration: float) -> tuple[dict[str, Any], ClockSession]:
    """Use the protected launcher with isolated output and existing owned names."""
    (folder / "raw").mkdir()
    directory = folder / "sidecar-output"
    directory.mkdir()
    directory.chmod(0o1777)
    sidecar = BindSidecar(PYTHON_IMAGE, PROJECT, "unused-bind-output", PROJECT + "-3bis-physical",
                          output_directory=directory)
    sidecar.validate()
    ids = identities(before)
    session = ClockSession(folder, ids["primary"], ids["standby"], sidecar_config=sidecar)
    run.clock_session = session
    try:
        # Popen and registration belong to the same protected startup interval.
        with run.signals.cleanup():
            session.start()  # All three starting references must arrive before the hold.
        if run.signals.signum is not None:
            raise LauncherInterrupted(run.signals.signum)
        if duration:
            time.sleep(duration)
    finally:
        # Also finish partially started sessions; later signals cannot cut cleanup short.
        with run.signals.cleanup():
            monitors = session.finish()
            run.clock_session = None
    if run.signals.signum is not None:
        raise LauncherInterrupted(run.signals.signum)
    return monitors, session


def clock_warmup(folder: Path, before: list[dict[str, Any]], run: LockedRun) -> dict[str, Any]:
    """Absorb cold cadence while requiring clean transport and starting/ending references."""
    warmup, _ = prestart_session(folder, before, run, 0)
    errors: list[str] = []
    for node in DOMAINS:
        rows = warmup.get(node, [])
        node_errors = [row.get("message", "monitor error") for row in rows if row.get("type") == "error"]
        references = [row.get("kind") for row in rows if row.get("type") == "reference"]
        if (not rows or rows[-1].get("type") != "end" or rows[-1].get("clean") is not True
                or not references or references[0] != "start" or references[-1] != "end"):
            node_errors.append("missing clean finish or start/end reference")
        errors.extend(node + ": " + error for error in node_errors)
    return {"status": "BLOCKED" if errors else "PASS", "blockers": errors}


def prestart_clock_probe(before: list[dict[str, Any]], run: LockedRun) -> None:
    """Warm the launch path, then measure a fresh complete pre-marker interval."""
    import c_preflight
    identifier = time.time_ns()
    warmup_folder = OUTPUT / f"physical-prestart-warmup-{identifier}"
    probe_folder = OUTPUT / f"physical-prestart-probe-{identifier}"
    warmup_folder.mkdir()
    probe_folder.mkdir()
    duration = max(PRESTART_PROBE_SECONDS, c_preflight.MIN_DURATION_NS / 1e9 + 0.2,
                   c_preflight.MIN_SAMPLES * SAMPLE_PERIOD_NS / 1e9 + 0.2)
    report: dict[str, Any] = {"status": "BLOCKED", "execution": "NOT_RUN", "attempt_spent": False,
                              "maximum_sample_gap_ns": PRESTART_MAX_SAMPLE_GAP_NS,
                              "probe_seconds": duration, "warmup_directory": warmup_folder.name,
                              "blockers": []}
    run.prestart_verdict = (probe_folder / "probe.json", report)
    try:
        warmup = clock_warmup(warmup_folder, before, run)
        report = {**report, "warmup": warmup}
        if warmup["blockers"]:
            raise ValueError("warmup: " + "; ".join(warmup["blockers"]))
        require_no_sidecars()
        monitors, session = prestart_session(probe_folder, before, run, duration)
        probe = c_preflight.evaluate(monitors, session.namespace_proofs, session.postgres_identities)
        report = {**report, "probe": probe}
        blockers = list(probe.get("blockers", []))
        classification = probe.get("clock_classification", {})
        nodes = classification.get("nodes", {})
        if probe.get("status") != "PASS" or classification.get("status") != "PASS":
            blockers.append("pre-start clock classification unavailable/non-PASS")
        for node in DOMAINS:
            gap = nodes.get(node, {}).get("max_sample_gap_ns")
            if type(gap) is not int or gap > PRESTART_MAX_SAMPLE_GAP_NS:
                blockers.append(f"{node}: probe max_sample_gap_ns {gap} unavailable or exceeds {PRESTART_MAX_SAMPLE_GAP_NS}")
        report = {**report, "status": "BLOCKED" if blockers else "PASS", "blockers": blockers}
        if blockers:
            raise ValueError("pre-start clock probe: " + "; ".join(blockers))
        require_no_sidecars()
    except (Exception, LauncherInterrupted) as error:
        report = {**report, "status": "BLOCKED", "blockers": [*report["blockers"], f"{type(error).__name__}: {error}"]}
        raise
    finally:
        run.prestart_verdict = (probe_folder / "probe.json", report)
        with run.signals.cleanup():
            run.save_prestart_verdict()
    if run.signals.signum is not None:
        raise LauncherInterrupted(run.signals.signum)


def require_no_sidecars() -> None:
    if any(row.get("Names") in sidecar_names() for row in guard()):
        raise ValueError("existing evidence sidecar collision")


def stop(before: list[dict[str, Any]]) -> dict[str, Any]:
    """Attempt every owned stop even after a sidecar/compose failure; never remove."""
    errors = []
    # Only exact launcher names and verified owner labels are eligible.
    try:
        rows = [json.loads(line) for line in call(
            ["docker", "ps", "-a", "--no-trunc", "--format", "{{json .}}"]
        ).splitlines()]
        for row in rows:
            if row.get("Names") in sidecar_names():
                try:
                    info = json.loads(call(["docker", "inspect", row["ID"]]))[0]
                    if info["Config"]["Labels"].get("metrilark.attempt3bis") != PROJECT:
                        raise ValueError("sidecar ownership mismatch")
                    call(["docker", "stop", "--time", "10", info["Id"]])
                except Exception as error:
                    errors.append("sidecar stop: " + str(error))
    except Exception as error:
        errors.append("sidecar listing: " + str(error))
    try:
        call(COMPOSE + ["stop", "primary", "standby", "control"], timeout=90)
    except Exception as error:
        errors.append("compose stop: " + str(error))
        for row in before:
            try:
                call(["docker", "stop", "--time", "10", row["Id"]], timeout=30)
            except Exception as fallback_error:
                errors.append("container fallback stop: " + str(fallback_error))
    stopped = False
    try:
        after = json.loads(call(["docker", "inspect", *identities(before).values()]))
        stopped = preserved(before, after)
        if not stopped:
            errors.append("containers not stopped with identical preserved mounts")
    except Exception as error:
        after = []
        errors.append("stop verification: " + str(error))
    try:
        running = [json.loads(line) for line in call(
            ["docker", "ps", "--no-trunc", "--format", "{{json .}}"]
        ).splitlines()]
        if any(row["Names"] in sidecar_names() for row in running):
            raise ValueError("evidence sidecars still running")
    except Exception as error:
        stopped = False
        errors.append("sidecar stop verification: " + str(error))
    return {"status": "INCOMPLETE" if errors else "PASS", "errors": errors,
            "after": after, "stopped": stopped}


def prepare() -> int:
    return run_locked("preparation", _prepare_locked)


def _prepare_locked(run: LockedRun) -> int:
    OUTPUT.mkdir(parents=True, exist_ok=True)
    try:
        archive_preparation()
        durable_write(OUTPUT / "preparation-started.json", {**METADATA, "utc_ns": time.time_ns()})
    except (OSError, ValueError) as error:
        run.report = preparation_blocked([str(error)])
        return 2
    before: list[dict[str, Any]] = []
    live: dict[str, Any] = {}
    blockers: list[str] = []
    sources: dict[str, str] = {}
    try:
        sources = source_hashes()
        from runtime import disk_guard
        disk_guard()
        static = static_checks()
        durable_write(OUTPUT / "static.json", static)
        require_no_sidecars()
        before = runtime_snapshot(stopped=True)
        run.before = before
        durable_write(OUTPUT / "containers-before.json", before)
        for phase in ("preflight", "physical"):
            monitor(phase, create=True).validate()
        # start only: no up/recreate/down/volume action is permitted in this path.
        guard()
        run.stopped = False
        call(COMPOSE + ["start", "primary", "standby", "control"], timeout=90)
        wait_ready()
        live = live_checks(full=True)
        durable_write(OUTPUT / "live-checks.json", live)
        probe = OUTPUT / "preflight"
        probe.mkdir()
        (probe / "raw").mkdir()
        import c_preflight
        ids = identities(before)
        warmup_folder = OUTPUT / f"preparation-warmup-{time.time_ns()}"
        warmup_folder.mkdir()
        warmup = clock_warmup(warmup_folder, before, run)
        if warmup["blockers"]:
            raise ValueError("warmup: " + "; ".join(warmup["blockers"]))
        require_no_sidecars()
        preflight = c_preflight.run(probe, ids["primary"], ids["standby"], monitor("preflight"), read_only=True)
        durable_write(OUTPUT / "preflight.json", {**preflight, **METADATA})
        if preflight.get("status") != "PASS":
            blockers.extend(preflight.get("blockers") or ["three-domain preflight non-PASS"])
        guard()
        static_checks()
        if sources != source_hashes():
            blockers.append("source package changed during preparation")
    except Exception as error:
        blockers.append(f"{type(error).__name__}: {error}")
    finally:
        if before:
            shutdown = run.shutdown(before)
            blockers.extend(shutdown["errors"])
            try:
                durable_write(OUTPUT / "preparation-stop.json", shutdown)
            except OSError as error:
                blockers.append("stop evidence write: " + str(error))
    return finalize_preparation(before, live, blockers, sources, run)


def publish_completion(captured_sha: str, run: LockedRun | None = None) -> None:
    # Publish only after the candidate's contents AND directory were fsynced.
    # If that write fails even after creating a valid candidate, no completion
    # link exists. A crash losing the final link fails closed on execution.
    candidate = OUTPUT / "preparation-completion-candidate.json"
    durable_write(candidate, {"status": "PREPARATION_COMPLETE", "freeze_sha256": captured_sha})
    publish_marker(candidate, OUTPUT / COMPLETE, run)


def finalize_preparation(before: list[dict[str, Any]], live: dict[str, Any],
                         blockers: list[str], sources: dict[str, str], run: LockedRun | None = None) -> int:
    captured_sha = None
    persisted = {"freeze_persisted": False, "seal_persisted": False, "completion_persisted": False}
    try:
        baseline = json.loads(BASELINE.read_text())
        files = {str(path.relative_to(ROOT)): sha(path) for path in OUTPUT.rglob("*")
                 if path.is_file() and path.name != "hash-reconciliation.json"
                 and not path.name.startswith("preparation-blocked-")
                 and not path.relative_to(OUTPUT).parts[0].startswith("physical-prestart-")
                 # This post-freeze failed run was never in the old evidence key set.
                 and path.relative_to(OUTPUT).parts[0] != "physical-1-incomplete-57p03"
                 and not re.fullmatch(r"preparation-\d+-.*", path.relative_to(OUTPUT).parts[0])}
        binary = ROOT / baseline["binary_path"]
        if binary.is_file():
            files[baseline["binary_path"]] = sha(binary)
        manifest = {**baseline, **METADATA, **RETRY, "purpose": "C_PHYSICAL_3BIS", "freeze_id": "journal210-C-3bis",
                    "status": "PREPARED_BLOCKED" if blockers else "FROZEN_BEFORE_PHYSICAL_3BIS",
                    "blockers": blockers, "source_sha256": sources, "file_hashes": files,
                    "baseline_freeze_sha256": BASELINE_SHA, "frozen_utc_ns": time.time_ns(),
                    "adr_sha256": sha(ADR), "containers": identities(before),
                    "full_seed_sha256": live.get("full_seed", {}).get("combined_sha256"),
                    "final_stop": False, "physical_attempt3_executed": False,
                    "launch_authorization": "one explicit --execute-evidence-physical only; any non-PASS final STOP"}
        retry_blockers = freeze_retry_diff(previous_retry_freeze(OUTPUT), manifest)
        if retry_blockers:
            raise ValueError("; ".join(retry_blockers))
        durable_write(FREEZE, manifest)
        persisted = {**persisted, "freeze_persisted": True}
        # Capture once even if the subsequent exclusive seal write fails.
        captured_sha = sha(FREEZE)
        durable_write(FREEZE.with_suffix(".sha256"), {"sha256": captured_sha, "file": FREEZE.name})
        persisted = {**persisted, "seal_persisted": True}
        if not blockers:
            publish_completion(captured_sha, run)
            persisted = {**persisted, "completion_persisted": run is None}
    except Exception as error:
        blockers = [*blockers, f"preparation finalization failure: {type(error).__name__}: {error}"]
    if blockers:
        blocked = preparation_blocked(blockers)
        blockers = blocked["blockers"]
    report = {"status": "PREPARED_BLOCKED" if blockers else "FROZEN_BEFORE_PHYSICAL_3BIS",
              "freeze_sha256": captured_sha, "blockers": blockers,
              "final_stop": False, "attempt_spent": False, **persisted, **METADATA}
    if run is None:
        print(json.dumps(report))
    else:
        run.report = report
    return 2 if blockers else 0


def record_stop(phase: str, reasons: list[str]) -> None:
    if not physical_started():
        raise ValueError("final STOP requires physical-started.json")
    durable_write(OUTPUT / "STOP.json", {**METADATA, "status": "STOP", "phase": phase,
                  "reasons": reasons, "next_attempt_allowed": False, "utc_ns": time.time_ns()})


def verify(path: Path, expected_sha: str) -> dict[str, Any]:
    if path.resolve() != FREEZE or path.is_symlink() or re.fullmatch(r"[a-f0-9]{64}", expected_sha) is None:
        raise ValueError("only exact new 3-bis freeze and sealed SHA allowed")
    payload = path.read_bytes()
    if hashlib.sha256(payload).hexdigest() != expected_sha:
        raise ValueError("freeze SHA-256 mismatch")
    sealed = json.loads(path.with_suffix(".sha256").read_text())
    if sealed != {"sha256": expected_sha, "file": path.name}:
        raise ValueError("exclusive seal differs from supplied SHA")
    completion = OUTPUT / COMPLETE
    if (completion.is_symlink() or json.loads(completion.read_text()) != {
            "status": "PREPARATION_COMPLETE", "freeze_sha256": expected_sha}):
        raise ValueError("successful preparation completion missing/invalid")
    manifest = json.loads(payload)
    retry_blockers = freeze_retry_diff(previous_retry_freeze(OUTPUT), manifest)
    if retry_blockers:
        raise ValueError("3-bis retry freeze mismatch: " + "; ".join(retry_blockers))
    baseline = json.loads(BASELINE.read_text())
    if (manifest.get("status") != "FROZEN_BEFORE_PHYSICAL_3BIS"
            or manifest.get("purpose") != "C_PHYSICAL_3BIS"
            or manifest.get("source_sha256") != source_hashes()
            or manifest.get("baseline_freeze_sha256") != BASELINE_SHA
            or manifest.get("adr_sha256") != sha(ADR)
            or manifest.get("blockers") != []
            or any(manifest.get(key) != value for key, value in METADATA.items())
            or any(manifest.get(key) != baseline[key] for key in (
                "schema_version", "harness_steps", "phase_rules", "step_rules", "bound_terms",
                "constants", "binary_sha256", "binary_path", "resources", "seed"))
            or manifest.get("full_seed_sha256") != baseline["full_seed_sha256"]):
        raise ValueError("3-bis freeze purpose/metadata/protected descriptors/source mismatch")
    files = manifest.get("file_hashes", {})
    if not files or files.get(baseline["binary_path"]) != baseline["binary_sha256"]:
        raise ValueError("frozen binary/evidence hashes absent")
    for relative, expected in files.items():
        if Path(relative).is_absolute() or ".." in Path(relative).parts or sha(ROOT / relative) != expected:
            raise ValueError("sealed file changed: " + relative)
    static_checks()
    return manifest


def publish_result(result: dict[str, Any], run: LockedRun | None = None) -> None:
    """Commit result bytes durably before publishing their completion marker."""
    path = OUTPUT / RESULT
    candidate = OUTPUT / (RESULT + ".tmp")
    if path.exists():
        raise FileExistsError("physical result already exists")
    durable_write(candidate, result)
    os.rename(candidate, path)
    sync_directory(OUTPUT)
    marker = OUTPUT / "physical-completion-candidate.json"
    durable_write(marker, {"status": "PHYSICAL_COMPLETE", "result_sha256": sha(path)})
    # No fallible evidence writes follow this publication. Losing the link on
    # a crash rejects PASS; the result bytes and marker candidate are durable.
    publish_marker(marker, OUTPUT / RESULT_COMPLETE, run)


def read_result() -> dict[str, Any]:
    """An uncommitted or hash-mismatched PASS is incomplete evidence."""
    path = OUTPUT / RESULT
    payload = path.read_bytes()
    result = json.loads(payload)
    if result.get("status") == "PASS":
        try:
            if (OUTPUT / "STOP.json").exists():
                raise ValueError("final STOP exists")
            if any(json.loads(event.read_text()).get("attempt_spent")
                   for event in OUTPUT.glob("interrupted-*.json")):
                raise ValueError("launcher interrupted")
            import hashlib
            marker = OUTPUT / RESULT_COMPLETE
            if marker.is_symlink() or json.loads(marker.read_text()) != {
                    "status": "PHYSICAL_COMPLETE", "result_sha256": hashlib.sha256(payload).hexdigest()}:
                raise ValueError("physical completion marker/hash mismatch")
        except (OSError, ValueError) as error:
            return {**result, **decision(result["failures"], [*result["incomplete"],
                    f"physical completion missing/invalid: {error}"]), "final_stop": True}
    return result


def finalize_result(result: dict[str, Any], expected_sha: str, run: LockedRun | None = None) -> int:
    """Evidence I/O can only downgrade; preserve the original failure priority."""
    if not physical_started():
        return lock_refusal(ValueError("physical result requires physical-started.json"))
    try:
        raw_hashes = {str(p.relative_to(OUTPUT)): sha(p)
                      for p in (OUTPUT / "raw").glob("*") if p.is_file()}
    except Exception as error:
        raw_hashes = {}
        result = {**result, **decision(result["failures"], [*result["incomplete"],
                  f"raw evidence hashing failure: {type(error).__name__}: {error}"])}
    result = {**result, **METADATA, "freeze_sha256": expected_sha,
              "final_stop": result["status"] != "PASS", "next_attempt_allowed": False,
              "raw_sha256": raw_hashes}
    try:
        publish_result(result, run)
    except Exception as error:
        result = {**result, **decision(result["failures"], [*result["incomplete"],
                  f"result evidence write failure: {type(error).__name__}: {error}"]),
                  "final_stop": True, "result_persisted": False}
    if result["status"] != "PASS":
        try:
            record_stop("physical", result["failures"] + result["incomplete"])
        except Exception as error:
            result = {**result, **decision(result["failures"], [*result["incomplete"],
                      f"STOP evidence write failure: {type(error).__name__}: {error}"]),
                      "final_stop": True, "stop_persisted": False}
    if run is None:
        print(json.dumps(result))
    else:
        run.report = result
    return 0 if result["status"] == "PASS" else 2


def execute(path: Path, expected_sha: str) -> int:
    return run_locked("physical", lambda run: _execute_locked(path, expected_sha, run))


def _execute_locked(path: Path, expected_sha: str, run: LockedRun) -> int:
    try:
        if any(os.path.lexists(OUTPUT / name) for name in (STARTED, RESULT, RESULT_COMPLETE, "STOP.json")):
            raise ValueError("one-shot marker/result exists: final STOP, no retry")
        manifest = verify(path, expected_sha)
    except Exception as error:
        print(json.dumps({"status": "BLOCKED", "execution": "NOT_RUN", "reason": str(error),
                          "attempt_spent": physical_started(), "final_stop": physical_started(), **METADATA}))
        return 2
    before: list[dict[str, Any]] = []
    result: dict[str, Any] = decision([], ["physical execution did not complete"])
    try:
        from runtime import disk_guard
        disk_guard()
        require_no_sidecars()
        before = runtime_snapshot(stopped=True)
        if identities(before) != manifest["containers"]:
            raise ValueError("210 containers changed after preparation")
        guard()
        run.before = before
        run.stopped = False
        call(COMPOSE + ["start", "primary", "standby", "control"], timeout=90)
        wait_ready()
        guard()
        prestart_clock_probe(before, run)
        # Readiness failures do not spend the attempt. This durable marker is
        # the sole irreversible boundary, including partial writes/signals.
        durable_write(OUTPUT / STARTED, {**METADATA, "freeze_sha256": expected_sha, "utc_ns": time.time_ns()})
        verify(path, expected_sha)
        (OUTPUT / "raw").mkdir()
        import c_physical_attempt3
        # Keep the successful disposable dry-run's original physical lifecycle.
        result = c_physical_attempt3.execute_physical(
            OUTPUT, identities(before)["primary"], sidecar_config=monitor("physical"))
        try:
            verify(path, expected_sha)
        except Exception as error:
            result = {**result, **decision(result["failures"], [*result["incomplete"], str(error)])}
    except Exception as error:
        result = {**result, **decision(result["failures"], [*result["incomplete"], f"{type(error).__name__}: {error}"])}
    finally:
        if run.before:
            try:
                shutdown = run.shutdown(before)
            except Exception as error:
                shutdown = {"status": "INCOMPLETE", "stopped": False, "errors": [f"shutdown failure: {type(error).__name__}: {error}"]}
            result = {**result, **decision(result["failures"], [*result["incomplete"], *shutdown["errors"]])}
            try:
                name = "physical-stop.json" if physical_started() else f"physical-prestart-stop-{time.time_ns()}.json"
                stop_path = OUTPUT / name
                durable_write(stop_path, shutdown)
                run.shutdown_evidence = stop_path
            except Exception as error:
                reason = "stop evidence write: " + str(error)
                run.cleanup_errors += (reason,)
                result = {**result, **decision(result["failures"], [*result["incomplete"], reason])}
    if not physical_started():
        run.report = {**METADATA, "status": "BLOCKED", "execution": "NOT_RUN", "final_stop": False,
                      "attempt_spent": False, "reason": "; ".join(result["failures"] + result["incomplete"])}
        return 2
    # Shutdown remains inside the sealed interval; never refresh the SHA.
    try:
        verify(path, expected_sha)
    except Exception as error:
        result = {**result, **decision(result["failures"], [*result["incomplete"],
                  f"post-shutdown freeze verification: {type(error).__name__}: {error}"])}
    return finalize_result(result, expected_sha, run)
