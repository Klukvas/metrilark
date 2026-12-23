"""Stage-2 launcher. Execution requires a separate orchestrator GO and preparation seal."""
from __future__ import annotations

import argparse
from collections.abc import Callable
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import asdict
import json
import os
import signal
import sys
from pathlib import Path
import subprocess
import threading
import time
from typing import Any, Iterator

from classifier import Decision, counters
from stage2_classifier import (Profile, classify, experiment, next_action,
                               validate_budget, validate_warmup_overlap, invalidate,
                               validate_preparation_facts, validate_seed_rows, recompute)
import stage2_freeze as freeze

ROOT = freeze.ROOT
OUTPUT = freeze.OUTPUT
URL = 'postgres://ingest_writer@127.0.0.1:27432/journal'
GATE = {'JOURNAL_CAPACITY_STAGE2_GATE': 'VERIFIED_BY_STAGE2_RUN'}
CI_LOCK = Path('/tmp/metrilark-ci.lock')


def load(path: Path) -> dict[str, Any]:
    value = json.loads(path.read_text())
    if not isinstance(value, dict):
        raise ValueError('JSON object required: ' + str(path))
    return value


def require_go(path: Path, manifest: dict[str, Any], freeze_path: Path) -> None:
    value = load(path)
    if (value.get('schema') != freeze.SCHEMA or value.get('ticket') != '2-17'
            or value.get('authorization') != 'GO 2-17 PHASE 2'
            or not isinstance(value.get('orchestrator'), str) or not value['orchestrator'].strip()
            or value.get('freeze_sha256') != freeze.sha(freeze_path)):
        raise ValueError('separate phase-2 orchestrator GO absent/mismatched')


SIGNALS = {signal.SIGTERM, signal.SIGINT, signal.SIGHUP}


class LauncherInterrupted(BaseException):
    pass


class ProcessOwner:
    """Mutable lifecycle state; signals may unwind work, never final cleanup."""
    def __init__(self, stop_timeout: float = 30):
        self.child: subprocess.Popen | None = None
        self.signum: int | None = None
        self.cleaning = False
        self.confirmed = True
        self.stop_timeout = stop_timeout
        self.on_interrupt: Callable[[], None] | None = None
        self.lifecycle_path: Path | None = None
        self.lifecycle_error: str | None = None
        self.phase = 'preparation'

    def begin_attempt(self, folder: Path) -> None:
        path = folder / 'lifecycle.jsonl'
        with path.open('x'):
            pass
        self.lifecycle_path = path
        self.phase = 'started'
        self.record('attempt_started')

    def record(self, event: str, **facts: Any) -> None:
        if self.lifecycle_path is None:
            return
        row = dict(event=event, phase=self.phase, utc_us=time.time_ns() // 1000,
                   monotonic_us=time.monotonic_ns() // 1000, **facts)
        try:
            # One append per record; no buffered writer can hide a late signal.
            descriptor = os.open(self.lifecycle_path, os.O_WRONLY | os.O_APPEND)
            try:
                data = (json.dumps(row, sort_keys=True, allow_nan=False) + '\n').encode()
                if os.write(descriptor, data) != len(data):
                    raise OSError('short lifecycle append')
                os.fsync(descriptor)
            finally:
                os.close(descriptor)
        except OSError as error:
            # Latch the defect without unwinding signal cleanup. No completion
            # marker will be written, so independent recomputation stays INVALID.
            self.lifecycle_error = str(error)

    def handle(self, signum: int, frame: Any) -> None:
        self.record('signal_received', signum=signum)
        if self.signum is None:
            self.signum = signum
            if not self.cleaning:
                raise LauncherInterrupted(signal.Signals(signum).name)
            if self.on_interrupt is not None:
                self.on_interrupt()

    def require_running(self) -> None:
        if self.signum is not None:
            raise LauncherInterrupted('launcher interrupted by ' + signal.Signals(self.signum).name)

    def group_alive(self) -> bool:
        if self.child is None:
            return False
        try:
            os.killpg(self.child.pid, 0)
            return True
        except ProcessLookupError:
            return False
        except PermissionError:
            return True

    def stop(self) -> bool:
        previous = self.cleaning
        self.cleaning = True
        try:
            self.confirmed = self._stop()
            if self.child is not None:
                self.record('runner_stop', pid=self.child.pid, confirmed=self.confirmed,
                            returncode=self.child.poll())
            return self.confirmed
        finally:
            self.cleaning = previous

    def _stop(self) -> bool:
        if self.child is None or self.confirmed:
            return self.confirmed
        if self.child.poll() is not None and not self.group_alive():
            self.confirmed = True
            return True
        for sig in (signal.SIGTERM, signal.SIGKILL):
            self.record('group_signal_sent', pid=self.child.pid, signum=int(sig))
            try:
                os.killpg(self.child.pid, sig)
            except ProcessLookupError:
                pass
            except OSError:
                self.confirmed = False
            deadline = time.monotonic() + self.stop_timeout
            while True:
                exited = self.child.poll() is not None
                if exited and not self.group_alive():
                    self.confirmed = True
                    return True
                if time.monotonic() >= deadline:
                    break
                time.sleep(min(0.01, max(0, deadline - time.monotonic())))
        self.confirmed = False
        return False


def write_result(path: Path, value: dict[str, Any]) -> tuple[int, int]:
    """Return ownership of our exclusive descriptor, never of a later path lookup."""
    with path.open('x') as target:
        owned = os.fstat(target.fileno())
        json.dump(value, target, indent=2, sort_keys=True, ensure_ascii=False, allow_nan=False)
        target.write('\n')
        target.flush()
        os.fsync(target.fileno())
        return owned.st_dev, owned.st_ino


class FinalResult:
    """Own exclusive publication until the lock restores ordinary signal handlers.

    A late signal updates the return value synchronously. While a write is active,
    its finally performs publication repair; during lock release the callback does
    it immediately. Thus no final flag check is followed by an unprotected release.
    """
    def __init__(self, path: Path, value: dict[str, Any], statuses: list[str] | None, owner: ProcessOwner):
        self.path = path
        self.value = value
        self.statuses = statuses
        self.owner = owner
        self.writing = True
        self.identity: tuple[int, int] | None = None
        self.error: Exception | None = None
        owner.on_interrupt = self.interrupt
        self.interrupt()
        try:
            self.identity = write_result(path, self.value)
        finally:
            self.writing = False
            if self.identity is not None:
                try:
                    self.require_owned_path()
                except (OSError, ValueError) as error:
                    self.record_error(error)
            self.interrupt()

    def set_decision(self, decision: Decision) -> None:
        self.value['decision'] = asdict(decision)
        if self.statuses is not None:
            self.value['next_action'] = next_action([*self.statuses, decision.status])

    def require_owned_path(self) -> None:
        current = self.path.lstat()
        if (current.st_dev, current.st_ino) != self.identity:
            raise ValueError('result publication ownership changed; preserve foreign evidence')

    def record_error(self, error: Exception) -> None:
        # Never unwind shutdown/quarantine from a signal callback.
        if self.error is not None:
            return
        self.error = error
        decision = invalidate(Decision(**self.value['decision']), 'result publication error: ' + str(error))
        self.set_decision(decision)
        try:
            freeze.write(self.path.with_name(f'interrupted-finalization-{time.time_ns()}.json'),
                         dict(result=self.value, publication_error=str(error)))
        except (OSError, ValueError, TypeError):
            pass  # The original publication error is raised after cleanup.

    def interrupt(self) -> None:
        if self.owner.signum is None:
            return
        reason = 'launcher interrupted by ' + signal.Signals(self.owner.signum).name
        decision = Decision(**self.value['decision'])
        if reason not in decision.reasons:
            decision = invalidate(decision, reason)
            self.set_decision(decision)
        if self.writing or self.identity is None:
            return
        try:
            self.require_owned_path()
            if load(self.path) == json.loads(json.dumps(self.value)):
                return
            # Keep the exact bytes of our own provisional publication, never a
            # pre-existing result. Both the archive and corrected result are exclusive.
            archive = self.path.with_name(f'{self.path.stem}-before-interruption-{time.time_ns()}.json')
            os.link(self.path, archive, follow_symlinks=False)
            linked = archive.lstat()
            if (linked.st_dev, linked.st_ino) != self.identity:
                raise ValueError('result publication ownership changed while archiving; preserve foreign evidence')
            self.require_owned_path()
            self.path.unlink()
            self.identity = write_result(self.path, self.value)
            self.require_owned_path()
        except (OSError, ValueError, KeyError, TypeError) as error:
            self.record_error(error)

    def checked_value(self) -> dict[str, Any]:
        if self.error is not None:
            raise ValueError('interrupted result publication failed: ' + str(self.error))
        return self.value


ACTIVE: ContextVar[ProcessOwner | None] = ContextVar('stage2_process_owner', default=None)


@contextmanager
def ci_lock(path: Path | None = None) -> Iterator[ProcessOwner]:
    path = CI_LOCK if path is None else path
    state = ProcessOwner()
    originals = {sig: signal.getsignal(sig) for sig in SIGNALS}
    inode = None
    owner = str(os.getpid()) + '\n'
    token = ACTIVE.set(state)
    released = False
    try:
        for sig in SIGNALS:
            signal.signal(sig, state.handle)
        previous = signal.pthread_sigmask(signal.SIG_BLOCK, SIGNALS)
        try:
            path.mkdir()
            inode = (path.stat().st_dev, path.stat().st_ino)
            with (path / 'pid.tmp').open('x') as target:
                target.write(owner)
                target.flush()
                os.fsync(target.fileno())
            (path / 'pid.tmp').replace(path / 'pid')
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, previous)
        yield state
    finally:
        state.cleaning = True
        state.phase = 'lock_release'
        try:
            confirmed = state.stop()
            if inode is not None:
                current = path.stat()
                if ((current.st_dev, current.st_ino) != inode
                        or (path / 'pid').read_text() != owner):
                    raise RuntimeError('CI lock ownership changed; preserve for investigation')
                if confirmed:
                    (path / 'pid').unlink()
                    path.rmdir()
                    released = True
                else:
                    state.record('lock_quarantine', confirmed=False)
                    # lib.sh refuses nonnumeric owners; a dead launcher cannot be reclaimed.
                    try:
                        with (path / 'quarantine.tmp').open('x') as target:
                            target.write(f'quarantine-stage2-{time.time_ns()}\n')
                            target.flush()
                            os.fsync(target.fileno())
                        (path / 'quarantine.tmp').replace(path / 'pid')
                    except OSError:
                        (path / 'pid').unlink(missing_ok=True)
                        raise
        finally:
            ACTIVE.reset(token)
            for sig, handler in originals.items():
                signal.signal(sig, handler)
        # Every signal handled during publication/release is durable before this
        # marker. A fatal signal after handler restoration cannot publish it.
        if released and state.signum is None and state.lifecycle_error is None:
            state.phase = 'completed'
            state.record('normal_completed')
        if state.lifecycle_error is not None:
            raise ValueError('lifecycle evidence write failed: ' + state.lifecycle_error)


def start_runner(command: list[str], out: Any, err: Any, env: dict[str, str],
                 owner: ProcessOwner) -> subprocess.Popen:
    # Block delivery until Popen ownership is published. The tiny exec adapter
    # restores the original mask in the child (preexec_fn is unsafe with telemetry threads).
    previous = signal.pthread_sigmask(signal.SIG_BLOCK, SIGNALS)
    adapter = ('import os,signal,sys; signal.pthread_sigmask(signal.SIG_SETMASK, '
               + repr(set(int(sig) for sig in previous)) + '); os.execvpe(sys.argv[1],sys.argv[1:],os.environ)')
    try:
        owner.require_running()
        if owner.child is not None and not owner.confirmed:
            raise ValueError('previous runner stop unconfirmed; new runner forbidden')
        owner.on_interrupt = None
        owner.child = subprocess.Popen([sys.executable, '-B', '-c', adapter, *command],
                                       env={**env, 'JOURNAL_CAPACITY_PARENT_PID': str(os.getpid())},
                                       stdout=out, stderr=err, stdin=subprocess.PIPE,
                                       start_new_session=True)
        owner.confirmed = False
        owner.record('runner_started', pid=owner.child.pid)
        return owner.child
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, previous)


def checked_artifact(folder: Path, item: dict[str, Any]) -> dict[str, Any]:
    relative = Path(item['path'])
    if relative.is_absolute() or '..' in relative.parts:
        raise ValueError('foreign preparation artifact')
    path = folder / relative
    if path.is_symlink() or not path.resolve().is_relative_to(folder.resolve()):
        raise ValueError('foreign preparation artifact')
    if freeze.sha(path) != item['sha256']:
        raise ValueError('stale preparation evidence')
    value = load(path)
    if value.get('status') != 'PASS':
        raise ValueError('non-PASS preparation evidence')
    return value


def preparation(folder: Path, manifest: dict[str, Any], run_id: str, after_utc_us: int = 0) -> dict[str, Any]:
    seal = load(folder / f'preparation-{run_id}.json')
    if (seal.get('schema') != freeze.SCHEMA or seal.get('freeze_id') != manifest['freeze_id']
            or seal.get('run_id') != run_id or seal.get('status') != 'PASS'
            or set(seal.get('checks', {})) != set(manifest['pending_preparation'])):
        raise ValueError('mandatory phase-2 preparation seal absent/mismatched')
    prepared_at = seal['prepared_utc_us']
    earliest = max(after_utc_us, manifest['frozen_utc_us'])
    if type(prepared_at) is not int or not earliest <= prepared_at <= time.time_ns() // 1000:
        raise ValueError('stale preparation seal; repeat requires fresh preparation')
    facts = {name: checked_artifact(folder, item) for name, item in seal['checks'].items()}
    if any(type(v.get('observed_utc_us')) is not int
           or not earliest <= v['observed_utc_us'] <= prepared_at for v in facts.values()):
        raise ValueError('preparation facts predate freeze/previous attempt')
    original = load(ROOT / 'results/stage1-20261113/seed-manifest.json')
    validate_preparation_facts(facts, manifest, original)
    return {'facts': facts, 'seal_sha256': freeze.sha(folder / f'preparation-{run_id}.json')}


def read_vectors(path: Path) -> list[dict[str, Any]]:
    rows = [json.loads(line) for line in path.read_text().splitlines()]
    if any(not isinstance(row, dict) for row in rows):
        raise ValueError('nonobject raw vector')
    return rows


def monitor(path: Path, stop: threading.Event) -> None:
    # Purely a runtime adapter: imports do not start old launchers or use old freeze.
    from run_frozen import monitor as collect
    collect(path, stop)


def telemetry_valid(path: Path, drain: dict[str, Any]) -> None:
    rows = read_vectors(path)
    if (not rows or any('monitor_error' in row for row in rows)
            or rows[0]['utc_us'] > drain['utc_start_us'] + 5_000_000
            or rows[-1]['utc_us'] < drain['utc_end_us'] - 5_000_000
            or any(not 0 <= b['utc_us'] - a['utc_us'] <= 5_000_000
                   for a, b in zip(rows, rows[1:]))
            or any(not all(k in row for k in ('monotonic_us', 'wal_checkpoint_activity',
                                             'docker', 'cgroup_cpu_io_counters')) for row in rows)):
        raise ValueError('CPU/IO/WAL/checkpoint/background telemetry missing/gapped')


def profile(manifest: dict[str, Any], run_id: str, batch: int, phase: str, seconds: int,
            ordinal: int, slot: int, folder: Path,
            eligibility: dict[str, Any] | None = None) -> tuple[Decision, float, dict[str, Any]]:
    # Validate rate/profile before any child process or evidence directory.
    from stage2_classifier import schedule
    schedule(Profile(run_id, manifest['freeze_id'], run_id + '-writers', batch, seconds,
                     phase, manifest['offered_eps']))
    folder.mkdir()
    start_monotonic_us = time.monotonic_ns() // 1000
    stop = threading.Event()
    watcher = threading.Thread(target=monitor, args=(folder / 'monitor.jsonl', stop), daemon=True)
    decision = Decision('INVALID', ('runner did not complete',))
    drain_seconds = 0.0
    controls: dict[str, Any] = {}
    owner = ACTIVE.get() or ProcessOwner()
    try:
        owner.require_running()
        owner.on_interrupt = None
        # Telemetry inherits the blocked set, leaving signal delivery on the main
        # thread; otherwise it could interrupt Popen despite the main thread mask.
        previous = signal.pthread_sigmask(signal.SIG_BLOCK, SIGNALS)
        try:
            watcher.start()
        finally:
            signal.pthread_sigmask(signal.SIG_SETMASK, previous)
        with (folder / 'requests.jsonl').open('x') as out, (folder / 'controls.jsonl').open('x') as err:
            result = start_runner(
                [str(ROOT / manifest['binary_path']), URL, str(batch), str(seconds), run_id,
                 manifest['freeze_id'], run_id + '-writers', phase, str(ordinal),
                 str(manifest['offered_eps'])],
                env={**{k: v for k, v in os.environ.items() if k != 'JOURNAL_CAPACITY_FROZEN_GATE'},
                     **GATE, 'JOURNAL_CAPACITY_MIN_EXISTING_SLOT': str(slot)},
                # The runner enforces seconds + 30 from its offered baseline.
                # A process-start timeout would incorrectly charge setup to drain.
                out=out, err=err, owner=owner)
            result.wait()
        records = read_vectors(folder / 'controls.jsonl')
        sessions = [r for r in records if r.get('type') == 'writer_session']
        rows = read_vectors(folder / 'requests.jsonl')
        drains = [r for r in records if r.get('type') == 'drain']
        frozen_profile = Profile(run_id, manifest['freeze_id'], run_id + '-writers',
                                 batch, seconds, phase, manifest['offered_eps'])
        decision = classify(rows, frozen_profile, None)
        if len(drains) != 1:
            raise ValueError('missing/duplicate drain')
        controls = drains[0]
        if controls['requests'] != len(rows):
            raise ValueError('drain request count mismatch')
        drain_seconds = (controls['drain_end_us'] - controls['offered_end_us']) / 1e6
        summary = {**counters(rows), 'offered_eps': controls['offered_eps'],
                   'scheduled_events': seconds * manifest['offered_eps'],
                   'scheduled_requests': seconds * manifest['offered_eps'] // batch,
                   'offered_end_us': controls['offered_end_us'], 'drain_end_us': controls['drain_end_us']}
        frozen_profile = Profile(run_id, manifest['freeze_id'], run_id + '-writers',
                                 batch, seconds, phase, manifest['offered_eps'])
        decision = classify(rows, frozen_profile, summary)
        if (len({r['pid'] for r in sessions}) != 48
                or any(r['settings'] != manifest['config']['writer_settings'] for r in sessions)):
            raise ValueError('48 writer sessions/settings mismatch')
        if result.returncode:
            raise ValueError(f'runner exited {result.returncode}')
        overlaps = [r for r in records if r.get('type') == 'overlap']
        if len(overlaps) != (1 if phase == 'warmup' else 0):
            raise ValueError('one overlap required inside each warmup drain only')
        if phase == 'warmup':
            validate_warmup_overlap(overlaps[0], frozen_profile, controls)
        if eligibility is not None:
            validate_seed_rows(rows, eligibility)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, LauncherInterrupted) as error:
        decision = invalidate(decision, str(error))
    finally:
        previous_cleaning = owner.cleaning
        owner.cleaning = True
        if not owner.stop():
            decision = invalidate(decision, 'runner stop unconfirmed; CI lock quarantine required')
        if owner.child is not None and owner.child.stdin is not None:
            owner.child.stdin.close()
        if owner.signum is not None:
            decision = invalidate(decision, 'launcher interrupted by ' + signal.Signals(owner.signum).name)
        stop.set()
        if watcher.ident is not None:
            watcher.join(timeout=30)
        if watcher.is_alive():
            decision = invalidate(decision, 'telemetry failed to stop')
    try:
        rows = []
        defects = []
        for line in (folder / 'requests.jsonl').read_text().splitlines():
            try:
                rows.append(json.loads(line))
            except ValueError as error:
                defects.append(str(error))
        known = classify([row for row in rows if isinstance(row, dict)],
                         Profile(run_id, manifest['freeze_id'], run_id + '-writers',
                                 batch, seconds, phase, manifest['offered_eps']), None)
        if known.status == 'FAIL':
            decision = Decision('FAIL', tuple(dict.fromkeys([*known.reasons, *decision.reasons, *defects])))
    except OSError as error:
        decision = invalidate(decision, str(error))
    try:
        telemetry_valid(folder / 'monitor.jsonl', controls)
    except (OSError, ValueError, KeyError, TypeError) as error:
        decision = invalidate(decision, str(error))
    freeze.write(folder / 'timing.json', dict(
        run_id=run_id, batch=batch, phase=phase, seconds=seconds,
        start_monotonic_us=start_monotonic_us, end_monotonic_us=time.monotonic_ns() // 1000))
    if owner.signum is not None:
        decision = invalidate(decision, 'launcher interrupted by ' + signal.Signals(owner.signum).name)
    try:
        publication = FinalResult(folder / 'summary.json',
                                  dict(decision=asdict(decision), drain_seconds=drain_seconds,
                                       raw_sha256={p.name: freeze.sha(p) for p in folder.iterdir() if p.is_file()}),
                                  None, owner)
    finally:
        owner.cleaning = previous_cleaning
    return Decision(**publication.checked_value()['decision']), drain_seconds, controls


def run_experiment(manifest: dict[str, Any], run_id: str, prepared: dict[str, Any],
                   folder: Path) -> Decision:
    folder.mkdir()
    owner = ACTIVE.get()
    if owner is not None:
        owner.begin_attempt(folder)
    started_us = time.monotonic_ns() // 1000
    freeze.write(folder / 'STARTED.json', dict(run_id=run_id, freeze_id=manifest['freeze_id'],
                 preparation_sha256=prepared['seal_sha256'], utc_us=time.time_ns() // 1000,
                 monotonic_us=started_us))
    drains: list[float] = []
    profiles: dict[int, tuple[Decision, list[Decision]]] = {}
    ordinal = 100_000_000
    planned_seconds = 0.0
    last_end_us = started_us
    pauses: list[dict[str, int]] = []
    slot = prepared['facts']['seed_eligibility']['minimum_existing_slot']
    last_decision = Decision('INVALID', ('experiment interrupted before first phase',))

    def with_signal(decision: Decision) -> Decision:
        if owner is not None and owner.signum is not None:
            return invalidate(decision, 'launcher interrupted by ' + signal.Signals(owner.signum).name)
        return decision

    def finish(decision: Decision) -> Decision:
        end_us = time.monotonic_ns() // 1000
        freeze.write(folder / 'budget.json', dict(
            charged_seconds=planned_seconds, planned_seconds=planned_seconds, drains=drains,
            end_monotonic_us=end_us,
            pauses=[*pauses, dict(start_monotonic_us=last_end_us, end_monotonic_us=end_us)]))
        return with_signal(decision)

    for batch in (1, 10, 100):
        repeats: list[Decision] = []
        base = None
        phases = [(p['phase'], p['seconds']) for p in manifest['phase_plan'] if p['batch'] == batch]
        for phase, seconds in phases:
            if owner is not None and owner.signum is not None:
                return finish(with_signal(last_decision))
            if phase.startswith('repeat') and (base is None or not base.repeat_required):
                continue
            if planned_seconds + seconds > 3300:
                return finish(Decision('INVALID', ('insufficient remaining 3300s budget',)))
            freeze.verify(manifest)
            if owner is not None and owner.signum is not None:
                return finish(with_signal(last_decision))
            phase_folder = folder / f'b{batch}-{phase}'
            if owner is not None:
                owner.phase = f'b{batch}-{phase}'
            decision, drain, _ = profile(manifest, run_id, batch, phase, seconds,
                                         ordinal, slot, phase_folder,
                                         eligibility=prepared['facts']['seed_eligibility'])
            decision = with_signal(decision)
            last_decision = decision
            timing = load(phase_folder / 'timing.json')
            pauses = [*pauses, dict(start_monotonic_us=last_end_us,
                                    end_monotonic_us=timing['start_monotonic_us'])]
            last_end_us = timing['end_monotonic_us']
            planned_seconds += seconds
            ordinal += 1_000_000
            drains = [*drains, drain]
            try:
                validate_budget(planned_seconds, drains)
            except ValueError as error:
                return finish(invalidate(decision, str(error)))
            # Explicit FAIL never gets a repeat, even if another B is missing.
            if decision.status != 'PASS':
                return finish(decision)
            if phase == 'measured':
                base = decision
            elif phase.startswith('repeat'):
                repeats = [*repeats, decision]
        if base is None:
            return finish(Decision('INVALID', ('missing measured profile',)))
        profiles = {**profiles, batch: (base, repeats)}
    return finish(experiment(profiles))


def attempt_history(folder: Path, manifest: dict[str, Any]) -> list[str]:
    statuses = []
    for run_id in manifest['run_ids']:
        path = folder / run_id
        if not path.exists():
            break
        decision = recompute(path, manifest, ROOT)
        # Preserve the audit separately; never replace raw or recorded evidence.
        freeze.write(path / f'audit-{time.time_ns()}.json', dict(decision=asdict(decision)))
        statuses.append(decision.status)
    next_action(statuses)
    return statuses


def execute(manifest: dict[str, Any], freeze_path: Path, folder: Path = OUTPUT) -> dict[str, Any]:
    freeze.verify(manifest)
    require_go(folder / 'go.json', manifest, freeze_path)
    with ci_lock() as owner:
        statuses = attempt_history(folder, manifest)
        if next_action(statuses) not in ('START', 'RETRY'):
            raise ValueError('experiment closed: ' + next_action(statuses))
        run_id = manifest['run_ids'][len(statuses)]
        after = 0
        if statuses:
            previous = folder / manifest['run_ids'][len(statuses)-1]
            after = (load(previous / 'result.json')['finished_utc_us'] if (previous / 'result.json').is_file()
                     else load(previous / 'STARTED.json')['utc_us'])
        prepared = preparation(folder, manifest, run_id, after)
        decision = Decision('INVALID', ('experiment did not complete',))
        try:
            try:
                decision = run_experiment(manifest, run_id, prepared, folder / run_id)
            finally:
                # The transition itself belongs to the outer recovery boundary.
                if owner is not None:
                    owner.cleaning = True
                    owner.phase = 'publication'
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, LauncherInterrupted) as error:
            if owner is not None:
                owner.cleaning = True
                owner.phase = 'publication'
            calculated = recompute(folder / run_id, manifest, ROOT)
            if decision.status == 'FAIL':
                calculated = Decision('FAIL', tuple(dict.fromkeys([*decision.reasons, *calculated.reasons])))
            decision = invalidate(calculated, str(error))
        if owner is not None and not owner.stop():
            decision = invalidate(decision, 'runner stop unconfirmed; CI lock quarantine required')
        try:
            freeze.verify(manifest)
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            decision = invalidate(decision, 'freeze changed: ' + str(error))
        if owner is not None and owner.signum is not None:
            decision = invalidate(decision, 'launcher interrupted by ' + signal.Signals(owner.signum).name)
        value = dict(finished_utc_us=time.time_ns() // 1000, run_id=run_id, freeze_id=manifest['freeze_id'], decision=asdict(decision),
                     next_action=next_action([*statuses, decision.status]))
        publication = FinalResult(folder / run_id / 'result.json', value, statuses, owner)
    # Restoring the original handlers after stop/release ends this operation. The
    # callback remains active through that boundary, including inside lock release.
    return publication.checked_value()


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--freeze', type=Path, default=OUTPUT / 'freeze.json')
    parser.add_argument('--execute', action='store_true')
    args = parser.parse_args(argv)
    try:
        manifest = load(args.freeze)
        freeze.verify(manifest)
        if args.execute:
            value = execute(manifest, args.freeze)
            print(json.dumps(value))
            return 0 if value['decision']['status'] == 'PASS' else 1 if value['decision']['status'] == 'FAIL' else 2
        print(json.dumps(dict(status='VERIFIED', plan=manifest['phase_plan'], capacity='NOT_TESTED')))
        return 0
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, LauncherInterrupted) as error:
        print(json.dumps(dict(status='BLOCKED', reason=str(error), execution='NOT_STARTED')))
        return 2


if __name__ == '__main__':
    raise SystemExit(main())
