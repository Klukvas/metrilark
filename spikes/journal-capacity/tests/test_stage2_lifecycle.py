"""Signals and process ownership: temporary fake binaries, never the shared CI lock."""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

import pytest

import stage2_run as launcher
import stage2_classifier as classifier
from test_stage2 import complete_evidence


def wait_file(path: Path, process: subprocess.Popen) -> None:
    deadline = time.monotonic() + 5
    while not path.exists():
        assert process.poll() is None
        assert time.monotonic() < deadline, str(path)
        time.sleep(0.01)


@pytest.mark.parametrize('signum', [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
@pytest.mark.parametrize('ignore_term', [False, True])
def test_signal_stops_owned_group_and_saves_second_phase(tmp_path, signum, ignore_term):
    binary = tmp_path/'fake'
    binary.write_text('''#!/usr/bin/env python3
import os,signal,sys,time
from pathlib import Path
if sys.argv[7] == 'warmup': sys.exit(0)
if os.environ['IGNORE_TERM'] == '1': signal.signal(signal.SIGTERM, signal.SIG_IGN)
Path(os.environ['TEST_ROOT'],'ready').write_text(str(os.getpid()))
while True: time.sleep(1)
''')
    binary.chmod(0o700)
    script = '''
import json,os,sys
from pathlib import Path
import stage2_run as run
root=Path(os.environ['TEST_ROOT'])
run.ROOT=root
run.monitor=lambda path,stop: (path.write_text(''),stop.wait(5))
manifest=dict(binary_path='fake',freeze_id='freeze',offered_eps=500,config=dict(writer_settings=[]))
with run.ci_lock(root/'ci.lock') as owner:
    owner.stop_timeout=0.1
    owner.begin_attempt(root)
    run.profile(manifest,'run-a',100,'warmup',60,0,0,root/'warmup')
    assert not owner.cleaning
    result,_,_=run.profile(manifest,'run-a',100,'measured',300,0,0,root/'measured')
    (root/'outcome').write_text(json.dumps(dict(status=result.status,reasons=result.reasons,confirmed=owner.confirmed)))
'''
    process = subprocess.Popen([sys.executable, '-B', '-c', script],
                               env={**os.environ, 'TEST_ROOT':str(tmp_path), 'IGNORE_TERM':str(int(ignore_term))},
                               stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        wait_file(tmp_path/'ready', process)
        runner_pid = int((tmp_path/'ready').read_text())
        assert os.getpgid(runner_pid) == runner_pid
        os.kill(process.pid, signum)
        stdout, stderr = process.communicate(timeout=5)
        assert process.returncode == 0, (stdout, stderr)
        value = json.loads((tmp_path/'outcome').read_text())
        assert value['status'] == 'INVALID'
        assert value['confirmed'] is True
        assert any(signal.Signals(signum).name in reason for reason in value['reasons'])
        assert (tmp_path/'measured/summary.json').is_file()
        assert (tmp_path/'measured/timing.json').is_file()
        assert not (tmp_path/'ci.lock').exists()
        lifecycle = [json.loads(line) for line in (tmp_path/'lifecycle.jsonl').read_text().splitlines()]
        assert any(row['event'] == 'signal_received' and row['signum'] == signum for row in lifecycle)
        sent = [row['signum'] for row in lifecycle if row['event'] == 'group_signal_sent']
        assert signal.SIGTERM in sent
        assert (signal.SIGKILL in sent) == ignore_term
        assert any(row['event'] == 'runner_stop' and row['confirmed'] for row in lifecycle)
        assert not any(row['event'] == 'normal_completed' for row in lifecycle)
        assert all(type(row['utc_us']) is int and type(row['monotonic_us']) is int for row in lifecycle)
        with pytest.raises(ProcessLookupError):
            os.killpg(runner_pid, 0)
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        if (tmp_path/'ready').exists():
            try:
                os.killpg(int((tmp_path/'ready').read_text()), signal.SIGKILL)
            except ProcessLookupError:
                pass


def test_pending_signal_during_lock_publication_releases_owned_lock(tmp_path, monkeypatch):
    path = tmp_path/'ci.lock'
    original = Path.mkdir
    def interrupted_mkdir(self, *args, **kwargs):
        original(self, *args, **kwargs)
        if self == path:
            os.kill(os.getpid(), signal.SIGTERM)
    monkeypatch.setattr(Path, 'mkdir', interrupted_mkdir)
    with pytest.raises(launcher.LauncherInterrupted):
        with launcher.ci_lock(path):
            pytest.fail('pending signal should interrupt before lock body')
    assert not path.exists()


def test_pending_signal_during_spawn_keeps_child_owned(tmp_path, monkeypatch):
    lock = tmp_path/'ci.lock'
    original = subprocess.Popen
    child = None
    def interrupted_spawn(*args, **kwargs):
        nonlocal child
        child = original(*args, **kwargs)
        os.kill(os.getpid(), signal.SIGHUP)
        return child
    monkeypatch.setattr(subprocess, 'Popen', interrupted_spawn)
    with pytest.raises(launcher.LauncherInterrupted):
        with launcher.ci_lock(lock) as owner:
            owner.stop_timeout = 0.1
            with (tmp_path/'stdout').open('w') as out, (tmp_path/'stderr').open('w') as err:
                launcher.start_runner([sys.executable,'-c','import time; time.sleep(30)'],out,err,dict(os.environ),owner)
    assert child is not None and child.poll() is not None
    assert not lock.exists()
    child.stdin.close()


def test_unconfirmed_group_is_quarantined_and_never_reclaimed(tmp_path, monkeypatch):
    lock = tmp_path/'ci.lock'
    monkeypatch.setattr(launcher.ProcessOwner, '_stop', lambda self: False)
    with launcher.ci_lock(lock) as owner:
        owner.begin_attempt(tmp_path)
        assert (lock/'pid').read_text().strip().isdigit()
    assert (lock/'pid').read_text().startswith('quarantine-stage2-')
    lifecycle = [json.loads(line) for line in (tmp_path/'lifecycle.jsonl').read_text().splitlines()]
    assert any(row['event'] == 'lock_quarantine' for row in lifecycle)
    assert not any(row['event'] == 'normal_completed' for row in lifecycle)
    with pytest.raises(FileExistsError):
        with launcher.ci_lock(lock):
            pytest.fail('quarantine entered')


def test_stop_is_idempotent_after_confirmed_exit(tmp_path, monkeypatch):
    owner = launcher.ProcessOwner(stop_timeout=0.1)
    with (tmp_path/'out').open('w') as out, (tmp_path/'err').open('w') as err:
        child = launcher.start_runner([sys.executable,'-c','pass'],out,err,dict(os.environ),owner)
        child.wait(timeout=5)
        assert owner.stop()
        monkeypatch.setattr(os, 'killpg', lambda *args: pytest.fail('confirmed PID must not be signaled twice'))
        assert owner.stop()
        child.stdin.close()


def test_signal_at_final_verify_cannot_leave_pass(tmp_path, monkeypatch):
    from classifier import Decision
    manifest = dict(run_ids=['run-a', 'run-b'], freeze_id='freeze')
    monkeypatch.setattr(launcher, 'CI_LOCK', tmp_path/'ci.lock')
    monkeypatch.setattr(launcher, 'require_go', lambda *args: None)
    monkeypatch.setattr(launcher, 'preparation', lambda *args: {})
    def fake_run(manifest, run_id, prepared, folder):
        folder.mkdir()
        return Decision('PASS', ())
    monkeypatch.setattr(launcher, 'run_experiment', fake_run)
    calls = []
    def verify(manifest):
        calls.append(1)
        if len(calls) == 2:
            os.kill(os.getpid(), signal.SIGTERM)
            os.kill(os.getpid(), signal.SIGINT)  # Repeated signals cannot unwind cleanup.
    monkeypatch.setattr(launcher.freeze, 'verify', verify)
    result = launcher.execute(manifest, tmp_path/'freeze.json', tmp_path)
    assert result['decision']['status'] == 'INVALID'
    assert any('SIGTERM' in reason for reason in result['decision']['reasons'])
    assert json.loads((tmp_path/'run-a/result.json').read_text()) == json.loads(json.dumps(result))
    assert not (tmp_path/'ci.lock').exists()


def test_unconfirmed_stop_saves_invalid_profile_and_quarantine(tmp_path, monkeypatch):
    binary = tmp_path/'fake'
    binary.write_text('#!/usr/bin/env python3\n')
    binary.chmod(0o700)
    monkeypatch.setattr(launcher, 'ROOT', tmp_path)
    monkeypatch.setattr(launcher, 'monitor', lambda path,stop: path.write_text(''))
    monkeypatch.setattr(launcher.ProcessOwner, '_stop', lambda self: False)
    manifest = dict(binary_path='fake',freeze_id='freeze',offered_eps=500,config=dict(writer_settings=[]))
    with launcher.ci_lock(tmp_path/'ci.lock'):
        result,_,_ = launcher.profile(manifest,'run-a',100,'measured',300,0,0,tmp_path/'phase')
    assert result.status == 'INVALID'
    saved = json.loads((tmp_path/'phase/summary.json').read_text())
    assert any('stop unconfirmed' in r for r in saved['decision']['reasons'])
    assert (tmp_path/'ci.lock/pid').read_text().startswith('quarantine-stage2-')


def test_group_survivor_requires_kill_and_quarantine(monkeypatch):
    class ExitedLeader:
        pid = 123
        def poll(self):
            return 0
    owner = launcher.ProcessOwner(stop_timeout=0)
    owner.child = ExitedLeader()
    owner.confirmed = False
    monkeypatch.setattr(owner, 'group_alive', lambda: True)
    sent = []
    monkeypatch.setattr(os, 'killpg', lambda pid,sig: sent.append((pid,sig)))
    assert not owner.stop()
    assert sent == [(123,signal.SIGTERM),(123,signal.SIGKILL)]


@pytest.mark.parametrize('phase', ['write_before', 'write_after', 'release_before', 'release_after'])
@pytest.mark.parametrize('status', ['PASS', 'FAIL'])
def test_signal_during_result_write_or_release_is_recorded(tmp_path, monkeypatch, phase, status):
    from classifier import Decision
    manifest = dict(run_ids=['run-a', 'run-b'], freeze_id='freeze')
    lock = tmp_path/'ci.lock'
    monkeypatch.setattr(launcher, 'CI_LOCK', lock)
    monkeypatch.setattr(launcher, 'require_go', lambda *args: None)
    monkeypatch.setattr(launcher, 'preparation', lambda *args: {})
    monkeypatch.setattr(launcher.freeze, 'verify', lambda *args: None)
    def fake_run(manifest, run_id, prepared, folder):
        folder.mkdir()
        return Decision(status, ('threshold breach',) if status == 'FAIL' else ())
    monkeypatch.setattr(launcher, 'run_experiment', fake_run)
    original_write = launcher.write_result
    original_rmdir = Path.rmdir
    injected = []
    def write(path, value):
        if phase.startswith('write') and path.name == 'result.json' and not injected:
            injected.append(True)
            if phase == 'write_after':
                identity = original_write(path, value)
            os.kill(os.getpid(), signal.SIGTERM)
            if phase == 'write_before':
                identity = original_write(path, value)
            return identity
        return original_write(path, value)
    def rmdir(path):
        if phase.startswith('release') and path == lock and not injected:
            injected.append(True)
            if phase == 'release_after':
                original_rmdir(path)
            os.kill(os.getpid(), signal.SIGTERM)
            if phase == 'release_before':
                original_rmdir(path)
        else:
            original_rmdir(path)
    monkeypatch.setattr(launcher, 'write_result', write)
    monkeypatch.setattr(Path, 'rmdir', rmdir)
    result = launcher.execute(manifest, tmp_path/'freeze.json', tmp_path)
    assert injected
    expected = 'FAIL' if status == 'FAIL' else 'INVALID'
    assert result['decision']['status'] == expected
    assert any('SIGTERM' in r for r in result['decision']['reasons'])
    saved = json.loads((tmp_path/'run-a/result.json').read_text())
    assert saved == json.loads(json.dumps(result))
    assert not lock.exists()
    archived = list((tmp_path/'run-a').glob('result-before-interruption-*.json'))
    assert len(archived) == (0 if phase == 'write_before' else 1)
    if archived:
        assert json.loads(archived[0].read_text())['decision']['status'] == status



def test_final_publication_never_replaces_preexisting_evidence(tmp_path):
    from classifier import Decision
    path = tmp_path/'result.json'
    before = b'previous exclusive result\n'
    path.write_bytes(before)
    owner = launcher.ProcessOwner()
    owner.cleaning = True
    owner.signum = signal.SIGTERM
    value = dict(decision=launcher.asdict(Decision('PASS', ())), next_action='PASS')
    with pytest.raises(FileExistsError):
        launcher.FinalResult(path, value, [], owner)
    assert path.read_bytes() == before
    assert not list(tmp_path.glob('result-before-interruption-*'))


def test_late_signal_publication_error_does_not_skip_quarantine(tmp_path, monkeypatch):
    from classifier import Decision
    manifest = dict(run_ids=['run-a', 'run-b'], freeze_id='freeze')
    monkeypatch.setattr(launcher, 'CI_LOCK', tmp_path/'ci.lock')
    monkeypatch.setattr(launcher, 'require_go', lambda *args: None)
    monkeypatch.setattr(launcher, 'preparation', lambda *args: {})
    monkeypatch.setattr(launcher.freeze, 'verify', lambda *args: None)
    monkeypatch.setattr(launcher.ProcessOwner, '_stop', lambda self: False)
    def fake_run(manifest, run_id, prepared, folder):
        folder.mkdir()
        return Decision('PASS', ())
    monkeypatch.setattr(launcher, 'run_experiment', fake_run)
    original_write = launcher.write_result
    def write(path, value):
        identity = original_write(path, value)
        if path.name == 'result.json':
            os.kill(os.getpid(), signal.SIGTERM)
        return identity
    def refused_link(*args, **kwargs):
        raise PermissionError('synthetic archive refusal')
    monkeypatch.setattr(launcher, 'write_result', write)
    monkeypatch.setattr(os, 'link', refused_link)
    with pytest.raises(ValueError, match='interrupted result publication failed'):
        launcher.execute(manifest, tmp_path/'freeze.json', tmp_path)
    assert (tmp_path/'ci.lock/pid').read_text().startswith('quarantine-stage2-')
    saved = json.loads(next((tmp_path/'run-a').glob('interrupted-finalization-*.json')).read_text())
    assert saved['result']['decision']['status'] == 'INVALID'
    assert any('SIGTERM' in r for r in saved['result']['decision']['reasons'])
    assert 'synthetic archive refusal' in saved['publication_error']


def test_late_signal_preserves_replaced_foreign_result(tmp_path):
    from classifier import Decision
    path = tmp_path/'result.json'
    foreign = b'foreign concurrent evidence\n'
    with launcher.ci_lock(tmp_path/'ci.lock') as owner:
        owner.cleaning = True
        value = dict(decision=launcher.asdict(Decision('PASS', ())), next_action='PASS')
        publication = launcher.FinalResult(path, value, [], owner)
        path.rename(tmp_path/'original-result.json')
        path.write_bytes(foreign)
        os.kill(os.getpid(), signal.SIGTERM)
        assert path.read_bytes() == foreign
    with pytest.raises(ValueError, match='ownership changed'):
        publication.checked_value()
    assert path.read_bytes() == foreign
    assert not list(tmp_path.glob('result-before-interruption-*'))


@pytest.mark.parametrize('publication_phase', ['initial', 'corrected'])
@pytest.mark.parametrize('status', ['PASS', 'FAIL'])
def test_replacement_before_ownership_capture_stays_foreign(tmp_path, monkeypatch, publication_phase, status):
    from classifier import Decision
    path = tmp_path/'result.json'
    foreign_path = tmp_path/'foreign.json'
    foreign = b'{"owner":"other"}\n'
    foreign_path.write_bytes(foreign)
    calls = []
    original_write = launcher.write_result
    def replace_before_return(path, value):
        identity = original_write(path, value)
        if path.name == 'result.json':
            calls.append(1)
            if len(calls) == (1 if publication_phase == 'initial' else 2):
                foreign_path.replace(path)
                os.kill(os.getpid(), signal.SIGTERM)
        return identity
    monkeypatch.setattr(launcher, 'write_result', replace_before_return)
    with launcher.ci_lock(tmp_path/'ci.lock') as owner:
        owner.cleaning = True
        value = dict(decision=launcher.asdict(Decision(status, ())), next_action=status)
        publication = launcher.FinalResult(path, value, [], owner)
        if publication_phase == 'corrected':
            os.kill(os.getpid(), signal.SIGTERM)
    with pytest.raises(ValueError, match='ownership changed'):
        publication.checked_value()
    assert path.read_bytes() == foreign
    for archive in tmp_path.glob('result-before-interruption-*'):
        assert archive.read_bytes() != foreign
    saved = json.loads(next(tmp_path.glob('interrupted-finalization-*')).read_text())
    assert saved['result']['decision']['status'] == ('FAIL' if status == 'FAIL' else 'INVALID')
    assert not (tmp_path/'ci.lock').exists()


@pytest.mark.parametrize('signum', [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
def test_existing_signal_latch_refuses_before_popen(tmp_path, monkeypatch, signum):
    owner = launcher.ProcessOwner()
    owner.signum = signum
    monkeypatch.setattr(subprocess, 'Popen', lambda *args, **kwargs: pytest.fail('latched owner started Popen'))
    with (tmp_path/'out').open('w') as out, (tmp_path/'err').open('w') as err:
        with pytest.raises(launcher.LauncherInterrupted):
            launcher.start_runner(['fake'], out, err, {}, owner)
    assert owner.child is None


def test_unconfirmed_owner_cannot_be_replaced_by_new_popen(tmp_path, monkeypatch):
    owner = launcher.ProcessOwner()
    previous = object()
    owner.child = previous
    owner.confirmed = False
    monkeypatch.setattr(subprocess, 'Popen', lambda *args, **kwargs: pytest.fail('unconfirmed child overwritten'))
    with (tmp_path/'out').open('w') as out, (tmp_path/'err').open('w') as err:
        with pytest.raises(ValueError, match='unconfirmed'):
            launcher.start_runner(['fake'], out, err, {}, owner)
    assert owner.child is previous


@pytest.mark.parametrize('signum', [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
@pytest.mark.parametrize('status', ['PASS', 'FAIL'])
def test_signal_inside_summary_publication_changes_profile(tmp_path, monkeypatch, signum, status):
    from classifier import Decision
    from test_stage2 import vector
    binary = tmp_path/'fake'
    row = vector(0)
    binary.write_text('#!/usr/bin/env python3\nimport json,sys\nprint('+repr(json.dumps(row))+')\n'
                      + "for pid in range(1,49): print(json.dumps(dict(type='writer_session',pid=pid,settings=[])),file=sys.stderr)\n"
                      + "print(json.dumps(dict(type='drain',requests=1,offered_eps=500,offered_end_us=300000000,drain_end_us=300000000)),file=sys.stderr)\n")
    binary.chmod(0o700)
    monkeypatch.setattr(launcher, 'ROOT', tmp_path)
    monkeypatch.setattr(launcher, 'monitor', lambda path, stop: path.write_text(''))
    monkeypatch.setattr(launcher, 'telemetry_valid', lambda *args: None)
    monkeypatch.setattr(launcher, 'classify', lambda *args: Decision(status, ('threshold',) if status == 'FAIL' else ()))
    originals = (launcher.freeze.write, launcher.write_result)
    injected = []
    def inject(original):
        def write(path, value):
            identity = original(path, value)
            if path.name == 'summary.json' and not injected:
                injected.append(True)
                os.kill(os.getpid(), signum)
            return identity
        return write
    monkeypatch.setattr(launcher.freeze, 'write', inject(originals[0]))
    monkeypatch.setattr(launcher, 'write_result', inject(originals[1]))
    manifest = dict(binary_path='fake',freeze_id='freeze',offered_eps=500,config=dict(writer_settings=[]))
    with launcher.ci_lock(tmp_path/'ci.lock'):
        result,_,_ = launcher.profile(manifest,'run-a',100,'measured',300,0,0,tmp_path/'profile')
    assert injected
    expected = 'FAIL' if status == 'FAIL' else 'INVALID'
    assert result.status == expected
    assert any(signal.Signals(signum).name in r for r in result.reasons)
    saved = json.loads((tmp_path/'profile/summary.json').read_text())
    assert saved['decision']['status'] == expected
    assert list((tmp_path/'profile').glob('summary-before-interruption-*.json'))


@pytest.mark.parametrize('signum', [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
def test_run_experiment_phase_boundary_stops_after_latched_summary(tmp_path, monkeypatch, signum):
    from classifier import Decision
    calls = []
    owner = None
    def fake_profile(manifest, run_id, batch, phase, seconds, ordinal, slot, folder, **kwargs):
        calls.append((batch,phase))
        folder.mkdir()
        launcher.freeze.write(folder/'timing.json',dict(start_monotonic_us=1,end_monotonic_us=2))
        previous = owner.cleaning
        owner.cleaning = True
        os.kill(os.getpid(), signum)
        owner.cleaning = previous
        return Decision('PASS', ()), 0, {}
    monkeypatch.setattr(launcher, 'profile', fake_profile)
    monkeypatch.setattr(launcher.freeze, 'verify', lambda *args: None)
    manifest = launcher.freeze.specification()
    manifest['freeze_id'] = 'freeze'
    prepared = dict(seal_sha256='fake',facts=dict(seed_eligibility=dict(minimum_existing_slot=0)))
    with launcher.ci_lock(tmp_path/'ci.lock') as owner:
        result = launcher.run_experiment(manifest,'run-a',prepared,tmp_path/'run-a')
    assert result.status == 'INVALID'
    assert calls == [(1,'warmup')]


@pytest.mark.parametrize('status', ['PASS', 'FAIL'])
def test_signal_at_execute_finalizing_transition_is_recovered(tmp_path, monkeypatch, status):
    from classifier import Decision
    import inspect
    manifest = dict(run_ids=['run-a','run-b'],freeze_id='freeze')
    monkeypatch.setattr(launcher, 'CI_LOCK', tmp_path/'ci.lock')
    monkeypatch.setattr(launcher, 'require_go', lambda *args: None)
    monkeypatch.setattr(launcher, 'preparation', lambda *args: {})
    monkeypatch.setattr(launcher.freeze, 'verify', lambda *args: None)
    def fake_run(manifest, run_id, prepared, folder):
        folder.mkdir()
        return Decision(status, ('threshold',) if status == 'FAIL' else ())
    monkeypatch.setattr(launcher, 'run_experiment', fake_run)
    source, first_line = inspect.getsourcelines(launcher.execute)
    transition = next(first_line+index for index,line in enumerate(source)
                      if line.strip() == 'owner.cleaning = True')
    injected = []
    def trace(frame, event, arg):
        if (event == 'line' and frame.f_code is launcher.execute.__code__
                and frame.f_lineno == transition and not injected):
            injected.append(True)
            os.kill(os.getpid(), signal.SIGTERM)
        return trace
    previous = sys.gettrace()
    try:
        sys.settrace(trace)
        result = launcher.execute(manifest,tmp_path/'freeze.json',tmp_path)
    finally:
        sys.settrace(previous)
    assert injected
    assert result['decision']['status'] == ('FAIL' if status == 'FAIL' else 'INVALID')
    assert any('SIGTERM' in r for r in result['decision']['reasons'])
    assert json.loads((tmp_path/'run-a/result.json').read_text()) == json.loads(json.dumps(result))
    assert not (tmp_path/'ci.lock').exists()


def test_first_signal_during_exception_recompute_stays_in_finalization(tmp_path, monkeypatch):
    from classifier import Decision
    manifest = dict(run_ids=['run-a','run-b'],freeze_id='freeze')
    monkeypatch.setattr(launcher, 'CI_LOCK', tmp_path/'ci.lock')
    monkeypatch.setattr(launcher, 'require_go', lambda *args: None)
    monkeypatch.setattr(launcher, 'preparation', lambda *args: {})
    monkeypatch.setattr(launcher.freeze, 'verify', lambda *args: None)
    def failed_run(manifest, run_id, prepared, folder):
        folder.mkdir()
        raise ValueError('synthetic run failure')
    def interrupted_recompute(*args):
        os.kill(os.getpid(),signal.SIGHUP)
        return Decision('INVALID', ('raw incomplete',))
    monkeypatch.setattr(launcher, 'run_experiment', failed_run)
    monkeypatch.setattr(launcher, 'recompute', interrupted_recompute)
    result = launcher.execute(manifest,tmp_path/'freeze.json',tmp_path)
    assert result['decision']['status'] == 'INVALID'
    assert any('SIGHUP' in r for r in result['decision']['reasons'])
    assert (tmp_path/'run-a/result.json').is_file()
    assert not (tmp_path/'ci.lock').exists()


@pytest.mark.parametrize('signum', [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
def test_summary_signal_stops_real_experiment_before_next_fake_runner(tmp_path, monkeypatch, signum):
    from classifier import Decision
    from test_stage2 import vector
    binary = tmp_path/'fake'
    binary.write_text('#!/usr/bin/env python3\nimport json,sys\nprint('+repr(json.dumps(vector(0)))+')\n'
                      + "seconds=int(sys.argv[3])\n"
                      + "for pid in range(1,49): print(json.dumps(dict(type='writer_session',pid=pid,settings=[])),file=sys.stderr)\n"
                      + "if sys.argv[7] == 'warmup': print(json.dumps(dict(type='overlap')),file=sys.stderr)\n"
                      + "print(json.dumps(dict(type='drain',requests=1,offered_eps=500,offered_end_us=seconds*1000000,drain_end_us=seconds*1000000)),file=sys.stderr)\n")
    binary.chmod(0o700)
    manifest = {**launcher.freeze.specification(), 'binary_path':'fake', 'freeze_id':'freeze',
                'config':dict(writer_settings=[])}
    monkeypatch.setattr(launcher, 'ROOT', tmp_path)
    monkeypatch.setattr(launcher.freeze, 'verify', lambda *args: None)
    monkeypatch.setattr(launcher, 'monitor', lambda path, stop: path.write_text(''))
    monkeypatch.setattr(launcher, 'telemetry_valid', lambda *args: None)
    monkeypatch.setattr(launcher, 'validate_warmup_overlap', lambda *args: None)
    monkeypatch.setattr(launcher, 'validate_seed_rows', lambda *args: None)
    monkeypatch.setattr(launcher, 'classify', lambda *args: Decision('PASS', ()))
    original_write = launcher.write_result
    injected = []
    def interrupted_write(path, value):
        identity = original_write(path, value)
        if path.name == 'summary.json' and not injected:
            injected.append(True)
            os.kill(os.getpid(), signum)
        return identity
    monkeypatch.setattr(launcher, 'write_result', interrupted_write)
    original_start = launcher.start_runner
    started = []
    def tracked_start(command, *args, **kwargs):
        started.append((command[2],command[7]))
        return original_start(command, *args, **kwargs)
    monkeypatch.setattr(launcher, 'start_runner', tracked_start)
    prepared = dict(seal_sha256='fake',facts=dict(seed_eligibility=dict(minimum_existing_slot=0)))
    with launcher.ci_lock(tmp_path/'ci.lock'):
        result = launcher.run_experiment(manifest,'run-a',prepared,tmp_path/'run-a')
    assert injected
    assert result.status == 'INVALID'
    assert started == [('1','warmup')]
    assert not (tmp_path/'run-a/b1-measured').exists()
    assert json.loads((tmp_path/'run-a/b1-warmup/summary.json').read_text())['decision']['status'] == 'INVALID'


def test_clean_runner_records_normal_completion_after_lock_release(tmp_path, monkeypatch):
    original_rmdir = Path.rmdir
    def checked_release(path):
        if path == tmp_path/'ci.lock':
            assert 'normal_completed' not in (tmp_path/'lifecycle.jsonl').read_text()
        return original_rmdir(path)
    monkeypatch.setattr(Path, 'rmdir', checked_release)
    with launcher.ci_lock(tmp_path/'ci.lock') as owner:
        owner.begin_attempt(tmp_path)
        with (tmp_path/'out').open('w') as out, (tmp_path/'err').open('w') as err:
            child = launcher.start_runner([sys.executable, '-c', 'pass'], out, err, dict(os.environ), owner)
            child.wait(timeout=5)
            assert owner.stop()
            child.stdin.close()
    lifecycle = [json.loads(line) for line in (tmp_path/'lifecycle.jsonl').read_text().splitlines()]
    assert lifecycle[-1]['event'] == 'normal_completed'
    assert any(row['event'] == 'runner_stop' and row['confirmed'] for row in lifecycle)
    assert not any(row['event'] in ('signal_received', 'group_signal_sent') for row in lifecycle)


@pytest.mark.parametrize('event,facts', [
    ('signal_received', dict(signum=signal.SIGTERM)),
    ('group_signal_sent', dict(signum=signal.SIGTERM)),
    ('group_signal_sent', dict(signum=signal.SIGKILL)),
    ('runner_stop', dict(confirmed=False, returncode=None)),
    ('lock_quarantine', dict(confirmed=False)),
])
def test_lifecycle_incident_overrides_normal_marker(tmp_path, monkeypatch, event, facts):
    import stage2_classifier as classifier
    from classifier import Decision
    freeze = dict(freeze_id='freeze')
    (tmp_path/'STARTED.json').write_text('{}')
    rows = [dict(event='normal_completed', phase='completed', utc_us=0, monotonic_us=0),
            dict(event=event, phase='publication', utc_us=0, monotonic_us=0, **facts)]
    (tmp_path/'lifecycle.jsonl').write_text(''.join(json.dumps(row)+'\n' for row in rows))
    monkeypatch.setattr(classifier, '_recompute', lambda *args: Decision('PASS', ()))
    decision = classifier.recompute(tmp_path, freeze, tmp_path)
    assert decision.status == 'INVALID'
    assert any('lifecycle' in reason for reason in decision.reasons)


@pytest.mark.parametrize('breach', [False, True])
def test_late_publication_signal_recomputes_and_gates_retry(complete_evidence, monkeypatch, breach):
    import os
    import signal
    root, manifest, folder = complete_evidence
    monkeypatch.setattr(launcher, 'ROOT', root)
    if breach:
        vectors = folder/'b1-warmup/requests.jsonl'
        rows = [json.loads(line) for line in vectors.read_text().splitlines()]
        rows[0] = {**rows[0], 'outcome':'error', 'error':'synthetic',
                   'failure_stage':'lookup', 'discarded':True}
        vectors.write_text(''.join(json.dumps(row)+'\n' for row in rows))
    initial = classifier.recompute(folder, manifest, root)
    assert initial.status == ('FAIL' if breach else 'PASS'), initial
    original_write = launcher.write_result
    injected = []
    def interrupted_write(path, value):
        identity = original_write(path, value)
        if path.name == 'result.json' and not injected:
            injected.append(True)
            os.kill(os.getpid(), signal.SIGTERM)
        return identity
    monkeypatch.setattr(launcher, 'write_result', interrupted_write)
    with launcher.ci_lock(root/'ci.lock') as owner:
        owner.lifecycle_path = folder/'lifecycle.jsonl'
        owner.phase = 'publication'
        owner.cleaning = True
        publication = launcher.FinalResult(folder/'result.json',
            dict(freeze_id=manifest['freeze_id'], decision=launcher.asdict(initial),
                 next_action=initial.status), [], owner)
    expected = 'FAIL' if breach else 'INVALID'
    assert publication.checked_value()['decision']['status'] == expected
    assert classifier.recompute(folder, manifest, root).status == expected
    statuses = launcher.attempt_history(folder.parent, manifest)
    assert statuses == [expected]
    assert classifier.next_action(statuses) == ('FAIL' if breach else 'RETRY')
    lifecycle = [json.loads(line) for line in (folder/'lifecycle.jsonl').read_text().splitlines()]
    received = next(row for row in lifecycle if row['event'] == 'signal_received')
    assert received['signum'] == signal.SIGTERM and received['phase'] == 'publication'
    assert type(received['utc_us']) is int and type(received['monotonic_us']) is int


@pytest.mark.parametrize('lifecycle', [None, '{unreadable', '',
    json.dumps(dict(event='normal_completed', phase='completed'))])
def test_missing_or_unreadable_lifecycle_is_invalid(complete_evidence, lifecycle):
    root, manifest, folder = complete_evidence
    path = folder/'lifecycle.jsonl'
    if lifecycle is None:
        path.unlink()
    else:
        path.write_text(lifecycle)
    decision = classifier.recompute(folder, manifest, root)
    assert decision.status == 'INVALID', decision
    assert any('lifecycle' in reason for reason in decision.reasons)


def test_normal_lifecycle_without_signals_passes(complete_evidence):
    root, manifest, folder = complete_evidence
    decision = classifier.recompute(folder, manifest, root)
    assert decision.status == 'PASS', decision
