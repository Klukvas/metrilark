"""Offline stage2 regressions: fake runner only, no PostgreSQL/Docker/network."""
from dataclasses import replace
import inspect
import json
from pathlib import Path
import subprocess
import threading
import time

import pytest

from classifier import Decision, counters
import stage2_classifier as classifier
import stage2_freeze as freeze
import stage2_run as launcher


def vector(index: int, batch: int = 100, phase: str = 'measured',
           run: str = 'run-a', frozen: str = 'freeze', latency: int = 10000) -> dict:
    scheduled = index * batch * 2000
    return dict(request_id=index, run_id=run, freeze_id=frozen, roster_id=run + '-writers',
                batch=batch, phase=phase, offered_eps=500, interval_us=batch * 2000,
                scheduled_us=scheduled, scheduled_utc_us=scheduled + 1000000000,
                received_us=scheduled, body_utc_us=scheduled + 1000000000,
                received_utc_us=scheduled + 2000000000, begin_us=scheduled + 100,
                begin_utc_us=scheduled + 1000000100, commit_us=scheduled + 200,
                commit_utc_us=scheduled + 1000000200, result_us=scheduled + latency,
                result_utc_us=scheduled + 1000000000 + latency, pid=1, outcome='success',
                discarded=False, commit_started=True, failure_stage=None, error=None,
                pool_ms=0.1, advisory_ms=0.1, lookup_ms=1.0, insert_ms=0.1,
                sync_commit_ms=0.1, name_groups_per_packet=1, new_events=batch,
                duplicate_events=0, business_tags=0)


def summary(rows: list[dict], seconds: int = 300) -> dict:
    return {**counters(rows), 'scheduled_events': seconds * 500,
            'scheduled_requests': len(rows), 'offered_eps': 500,
            'offered_end_us': seconds * 1000000, 'drain_end_us': max(seconds * 1000000, max(r['result_us'] for r in rows))}


def overlap(count: int = 48) -> dict:
    writers = [dict(pid=i + 1, outcome='success', locks=848, relation_locks=540,
                    fastpath_locks=540) for i in range(count)]
    return dict(type='overlap', batch=100, offered_eps=500, max_concurrent_open=count,
                writers=writers, lock_sum=count * 848)


def fake_timing(folder: Path, start_us: int | None = None, end_us: int | None = None) -> None:
    folder.mkdir()
    now = time.monotonic_ns() // 1000
    freeze.write(folder / 'timing.json', dict(start_monotonic_us=now if start_us is None else start_us,
                                            end_monotonic_us=now if end_us is None else end_us))


@pytest.mark.parametrize('batch,seconds,interval,requests,events', [
    (1, 60, 2000, 30000, 30000), (10, 60, 20000, 3000, 30000),
    (100, 300, 200000, 1500, 150000)])
def test_schedule_totals_and_exact_recomputation(batch, seconds, interval, requests, events):
    profile = classifier.Profile('run-a', 'freeze', 'run-a-writers', batch, seconds, 'measured')
    assert classifier.schedule(profile) == (interval, requests)
    assert requests * batch == events
    rows = [vector(i, batch) for i in range(requests)]
    assert classifier.classify(rows, profile, summary(rows, seconds)).status == 'PASS'
    assert classifier.classify(rows[:-1], profile, summary(rows, seconds)).status == 'INVALID'
    assert classifier.classify(rows, replace(profile, offered_eps=501), summary(rows, seconds)).status == 'INVALID'
    assert classifier.classify(rows, profile, {**summary(rows, seconds), 'scheduled_events': events + 1}).status == 'INVALID'


@pytest.mark.parametrize('growth,fail', [(500, False), (501, True)])
def test_queue_boundary(growth, fail):
    assert classifier.queue_failed(growth) is fail
    rows = [dict(batch=1, scheduled_us=0, result_us=1)] + [
        dict(batch=1, scheduled_us=999999, result_us=1000001) for _ in range(growth + 1)]
    assert classifier.queue_growth(rows, 1, 1) == growth


def test_overlap_distinct_pids_envelope():
    classifier.validate_overlap(overlap())
    with pytest.raises(ValueError):
        classifier.validate_overlap(overlap(47))
    repeated = overlap()
    repeated['writers'][1]['pid'] = 1
    with pytest.raises(ValueError):
        classifier.validate_overlap(repeated)
    for key, value in [('locks', 1025), ('fastpath_locks', 539)]:
        evidence = overlap()
        evidence['writers'][0][key] = value
        with pytest.raises(ValueError):
            classifier.validate_overlap(evidence)


@pytest.mark.parametrize('seconds,drains,valid', [
    (3300, [30] * 15, True), (3300.000001, [], False), (3600, [30] * 15, False),
    (3300, [30] * 16, False), (3300, [30.000001], False)])
def test_budget_and_drains(seconds, drains, valid):
    if valid:
        classifier.validate_budget(seconds, drains)
    else:
        with pytest.raises(ValueError):
            classifier.validate_budget(seconds, drains)


@pytest.mark.parametrize('extra_us,status', [(0, 'PASS'), (1, 'INVALID')])
def test_warmup_drain_and_overlap_share_thirty_seconds(extra_us, status):
    evidence = overlap()
    evidence['writers'] = [dict(vector(i, phase='overlap'), pid=i+1,
        ordinal=9000100000+i, locks=848, relation_locks=540, fastpath_locks=540) for i in range(48)]
    evidence = {**evidence, 'start_us':80000000, 'end_us':90000000+extra_us}
    drain = dict(offered_end_us=60000000, drain_end_us=90000000+extra_us)
    profile = classifier.Profile('run-a', 'freeze', 'run-a-writers', 100, 60, 'warmup')
    if status == 'PASS':
        classifier.validate_warmup_overlap(evidence, profile, drain)
    else:
        with pytest.raises(ValueError, match='budget exceeded'):
            classifier.validate_warmup_overlap(evidence, profile, drain)


@pytest.mark.parametrize('offset', [-1, 1])
def test_actual_offered_end_must_equal_planned_window(offset):
    rows = [vector(i) for i in range(1500)]
    control = {**summary(rows), 'offered_end_us':300000000+offset}
    result = classifier.classify(rows, classifier.Profile('run-a', 'freeze', 'run-a-writers', 100, 300, 'measured'), control)
    assert result.status == 'INVALID'
    assert 'offered/drain window mismatch' in result.reasons


def test_invalid_retry_and_fail_terminal():
    assert classifier.next_action([]) == 'START'
    assert classifier.next_action(['INVALID']) == 'RETRY'
    assert classifier.next_action(['INVALID', 'INVALID']) == 'CLOSED'
    assert classifier.next_action(['FAIL']) == 'FAIL'
    assert classifier.next_action(['INVALID', 'PASS']) == 'PASS'
    with pytest.raises(ValueError):
        classifier.next_action(['FAIL', 'PASS'])


def test_borderline_all_three_and_instability_survives_clean_repeats():
    clean = Decision('PASS', ())
    borderline = Decision('PASS', (), repeat_required=True)
    profiles = {batch: (clean, []) for batch in (1, 10, 100)}
    assert classifier.experiment(profiles).status == 'PASS'
    for count in (0, 1, 2):
        assert classifier.experiment({**profiles, 100: (borderline, [clean] * count)}).status == 'INVALID'
    assert classifier.experiment({**profiles, 100: (borderline, [clean] * 3)}).status == 'PASS'
    assert classifier.experiment({batch: (borderline, [clean]*3) for batch in (1,10,100)}).status == 'PASS'
    rows = [vector(i, latency=10000 if i < 1000 else 20000) for i in range(1500)]
    result = classifier.classify(rows, classifier.Profile('run-a', 'freeze', 'run-a-writers', 100, 300, 'measured'), summary(rows))
    assert result.status == 'FAIL' and 'terminal instability' in result.reasons
    assert classifier.experiment({**profiles, 100: (result, [clean] * 3)}).status == 'FAIL'


@pytest.mark.parametrize('lookup,latency,borderline,status', [
    (16, 10000, True, 'PASS'), (20, 200000, True, 'PASS'),
    (1, 160000, True, 'PASS'), (20.000001, 10000, False, 'FAIL'),
    (1, 200001, False, 'FAIL')])
def test_latency_edges(lookup, latency, borderline, status):
    rows = [{**vector(i, latency=latency), 'lookup_ms': lookup} for i in range(1500)]
    result = classifier.classify(rows, classifier.Profile('run-a', 'freeze', 'run-a-writers', 100, 300, 'measured'), summary(rows))
    assert (result.status, result.repeat_required) == (status, borderline)


@pytest.mark.parametrize('outcome', ['reject', 'error', 'unresolved', 'drop', 'partial'])
def test_errors_fail(outcome):
    rows = [vector(i) for i in range(1500)]
    rows[0] = ({**rows[0], 'new_events': 99} if outcome == 'partial' else
               {**rows[0], 'outcome': outcome, 'error': 'synthetic', 'failure_stage': 'lookup', 'discarded': True})
    result = classifier.classify(rows, classifier.Profile('run-a', 'freeze', 'run-a-writers', 100, 300, 'measured'), summary(rows))
    assert result.status == 'FAIL'


HISTORICAL = freeze.historical_freezes()


@pytest.mark.parametrize('historical', HISTORICAL, ids=[r['path'] for r in HISTORICAL])
def test_every_historical_freeze_rejected_before_start(historical, monkeypatch):
    def forbidden(*args, **kwargs):
        pytest.fail('historical freeze must fail before process start')
    monkeypatch.setattr(subprocess, 'run', forbidden)
    with pytest.raises(ValueError, match='stage2 freeze mismatch: schema'):
        freeze.verify(json.loads((freeze.ROOT / historical['path']).read_text()))


@pytest.fixture
def registered(tmp_path, monkeypatch):
    binary = tmp_path / 'target/release/stage2'
    binary.parent.mkdir(parents=True)
    binary.write_text('#!/usr/bin/env python3\n')
    monkeypatch.setattr(freeze, 'ROOT', tmp_path)
    monkeypatch.setattr(freeze, 'OUTPUT', tmp_path / 'results/2-17-stage2')
    monkeypatch.setattr(freeze, 'source_hashes', lambda: {'src/bin/stage2.rs': 'a' * 64, 'sql/stage2_lock_keys.sql': 'b' * 64})
    monkeypatch.setattr(freeze, 'criteria_registration', lambda: dict(path=freeze.CRITERIA, commit='c' * 40, sha256='d' * 64))
    monkeypatch.setattr(freeze, 'historical_freezes', lambda: [])
    (tmp_path / 'stage2_classifier.py').write_text('classifier')
    manifest = freeze.create(['run-a', 'run-b'])
    return manifest, tmp_path


def test_stage2_freeze_exclusive_stale_hash_and_rate(registered):
    manifest, root = registered
    freeze.verify(manifest)
    with pytest.raises(FileExistsError):
        freeze.create(['run-a', 'run-b'])
    with pytest.raises(ValueError):
        freeze.verify({**manifest, 'offered_eps': 501})
    stale = {**manifest, 'source_sha256': {'src/bin/stage2.rs': 'e' * 64}}
    stale = {**stale, 'freeze_id': freeze.identity(stale)}
    with pytest.raises(ValueError, match='stale freeze hash'):
        freeze.verify(stale)
    (root / 'stage2_classifier.py').write_text('changed')
    with pytest.raises(ValueError, match='stale freeze hash'):
        freeze.verify(manifest)


def test_actual_dirty_criteria_cannot_be_frozen(monkeypatch):
    def dirty(command, **kwargs):
        assert command == ['git', 'diff', '--quiet', 'HEAD', '--', freeze.CRITERIA]
        raise subprocess.CalledProcessError(1, command)
    monkeypatch.setattr(subprocess, 'run', dirty)
    with pytest.raises((subprocess.CalledProcessError, ValueError)):
        freeze.criteria_registration()


def test_execution_blocked_without_go_preparation_or_lock(registered, monkeypatch, capsys):
    manifest, root = registered
    folder = root / 'results/2-17-stage2'
    monkeypatch.setattr(launcher, 'OUTPUT', folder)
    monkeypatch.setattr(launcher, 'ROOT', root)
    path = folder / 'freeze.json'
    assert launcher.main(['--freeze', str(path), '--execute']) == 2
    assert 'BLOCKED' in capsys.readouterr().out
    freeze.write(folder / 'go.json', dict(schema=freeze.SCHEMA, ticket='2-17', authorization='GO 2-17 PHASE 2', orchestrator='test', freeze_sha256=freeze.sha(path)))
    lock = root / 'ci.lock'
    original = launcher.ci_lock
    monkeypatch.setattr(launcher, 'ci_lock', lambda: original(lock))
    with pytest.raises(FileNotFoundError):
        launcher.execute(manifest, path, folder)
    lock.mkdir()
    (lock / 'pid').write_text('quarantine-3bis-123')
    with pytest.raises(FileExistsError):
        launcher.execute(manifest, path, folder)
    assert (lock / 'pid').read_text() == 'quarantine-3bis-123'
    assert not (folder / 'run-a').exists()


def test_lock_publishes_compatible_pid_and_preserves_busy(tmp_path):
    lock = tmp_path / 'ci.lock'
    with launcher.ci_lock(lock):
        assert int((lock / 'pid').read_text()) > 0
        with pytest.raises(FileExistsError):
            with launcher.ci_lock(lock):
                pytest.fail('busy lock entered')
    assert not lock.exists()


@pytest.mark.parametrize('extra_drain,offered_offset,failed_runner,extra_session', [
    (0,0,False,False), (1,0,False,False), (0,1,False,False),
    (0,0,True,False), (0,0,True,True), (0,0,False,True)])
def test_launcher_with_fake_binary_only(registered, monkeypatch, extra_drain, offered_offset, failed_runner, extra_session):
    manifest, root = registered
    binary = root / manifest['binary_path']
    body = '''
import json, os, sys
assert os.environ['JOURNAL_CAPACITY_STAGE2_GATE'] == 'VERIFIED_BY_STAGE2_RUN'
url, batch, seconds, run, frozen, roster, phase, ordinal, offered = sys.argv[1:]
batch, seconds, offered = int(batch), int(seconds), int(offered)
assert offered == 500
settings = ['0','8s','2s','force_custom_plan','on','off','UTC','read committed']
replacement = phase == 'warmup' and os.environ['STAGE2_TEST_EXTRA_SESSION'] == '1'
for pid in range(1,50 if replacement else 49): print(json.dumps(dict(type='writer_session',pid=pid,settings=settings)),file=sys.stderr)
for i in range(seconds*offered//batch):
    row = vector(i,batch,phase,run,frozen)
    if phase == 'warmup' and os.environ['STAGE2_TEST_FAILED_RUNNER'] == '1': row['lookup_ms'] = 21
    print(json.dumps(row))
drain_end = seconds*1000000
if phase == 'warmup':
    evidence=overlap()
    evidence['batch']=batch
    evidence['writers']=[dict(vector(i,batch,'overlap',run,frozen),ordinal=9000000000+batch*1000+i,pid=i+1,locks=848,relation_locks=540,fastpath_locks=540) for i in range(48)]
    evidence.update(start_us=seconds*1000000+20000000,end_us=seconds*1000000+30000000)
    drain_end += 30000000+int(os.environ['STAGE2_TEST_DRAIN_EXTRA_US'])
    print(json.dumps(evidence),file=sys.stderr)
print(json.dumps(dict(type='drain',requests=seconds*offered//batch,offered_eps=500,interval_us=batch*2000,offered_end_us=seconds*1000000+int(os.environ['STAGE2_TEST_OFFERED_OFFSET_US']),drain_end_us=drain_end,utc_start_us=1000000000,utc_end_us=1000000000)),file=sys.stderr)
if phase == 'warmup' and os.environ['STAGE2_TEST_FAILED_RUNNER'] == '1' and not replacement: sys.exit(1)
'''
    binary.write_text('#!/usr/bin/env python3\n' + inspect.getsource(vector) + '\n' + inspect.getsource(overlap) + body)
    binary.chmod(0o700)
    monkeypatch.setattr(launcher, 'ROOT', root)
    monkeypatch.setenv('STAGE2_TEST_DRAIN_EXTRA_US', str(extra_drain))
    monkeypatch.setenv('STAGE2_TEST_OFFERED_OFFSET_US', str(offered_offset))
    monkeypatch.setenv('STAGE2_TEST_FAILED_RUNNER', '1' if failed_runner else '0')
    monkeypatch.setenv('STAGE2_TEST_EXTRA_SESSION', '1' if extra_session else '0')
    def fake_monitor(path: Path, stop: threading.Event):
        path.write_text(json.dumps(dict(utc_us=1000000000, monotonic_us=1, wal_checkpoint_activity={}, docker={}, cgroup_cpu_io_counters={})) + '\n')
        stop.wait(5)
    monkeypatch.setattr(launcher, 'monitor', fake_monitor)
    for phase, seconds in [('warmup', 60), ('measured', 300)]:
        result, drain, _ = launcher.profile(manifest, 'run-a', 100, phase, seconds, 100000000, 0, root / phase)
        expected = 'INVALID' if offered_offset or (phase == 'warmup' and (extra_drain or extra_session)) else 'PASS'
        if failed_runner and phase == 'warmup':
            expected = 'FAIL'
        assert result.status == expected, result
        assert drain == ((30000000+extra_drain if phase == 'warmup' else 0)-offered_offset)/1e6


def test_launcher_fail_not_repeated_and_borderline_plan(registered, monkeypatch):
    manifest, root = registered
    calls = []
    clock = [0]
    monkeypatch.setattr(launcher.time, 'monotonic_ns', lambda: clock[0]*1000)
    verify = freeze.verify
    def verify_with_overhead(manifest):
        clock[0] += 1000000
        verify(manifest)
    monkeypatch.setattr(freeze, 'verify', verify_with_overhead)
    def fake_profile(manifest, run_id, batch, phase, seconds, ordinal, slot, folder, **kwargs):
        calls.append((batch, phase, seconds))
        start = clock[0]
        clock[0] += (seconds+30)*1000000+100000  # Runner setup is not offered time.
        fake_timing(folder, start, clock[0])
        return Decision('PASS', (), repeat_required=phase == 'measured'), 30, {}
    monkeypatch.setattr(launcher, 'profile', fake_profile)
    prepared = dict(seal_sha256='a'*64, facts=dict(seed_eligibility=dict(minimum_existing_slot=0)))
    result = launcher.run_experiment(manifest, 'run-a', prepared, root / 'attempt')
    assert result.status == 'PASS'
    assert len(calls) == 15  # Overlap shares the warmup runner and drain.
    assert calls[-1] == (100, 'repeat3', 300)
    assert sum(s for _, _, s in calls) == 3300
    budget = launcher.load(root / 'attempt/budget.json')
    assert budget['charged_seconds'] == budget['planned_seconds'] == 3300
    assert budget['drains'] == [30]*15
    assert budget['end_monotonic_us']/1e6 > 3300+sum(budget['drains'])
    assert len(budget['pauses']) == 16
    assert all(p['end_monotonic_us'] >= p['start_monotonic_us'] for p in budget['pauses'])
    calls.clear()
    def failed(*args, **kwargs):
        calls.append(args[3])
        fake_timing(args[7])
        return Decision('FAIL', ('threshold',)), 0, {}
    monkeypatch.setattr(launcher, 'profile', failed)
    assert launcher.run_experiment(manifest, 'run-b', prepared, root / 'attempt2').status == 'FAIL'
    assert calls == ['warmup']


def test_attempt_history_retains_both_invalids(registered):
    manifest, root = registered
    for run in manifest['run_ids']:
        folder = root / run
        folder.mkdir()
        freeze.write(folder / 'result.json', dict(freeze_id=manifest['freeze_id'], decision=dict(status='INVALID')))
    assert classifier.next_action(launcher.attempt_history(root, manifest)) == 'CLOSED'
    assert (root / 'run-a/result.json').is_file() and (root / 'run-b/result.json').is_file()


def test_offered_501_launcher_refuses_before_process(registered, monkeypatch):
    manifest, root = registered
    def forbidden(*args, **kwargs):
        pytest.fail('501 must not start a child')
    monkeypatch.setattr(subprocess, 'run', forbidden)
    with pytest.raises(ValueError, match='unfrozen profile/rate'):
        launcher.profile({**manifest, 'offered_eps': 501}, 'run-a', 100, 'measured', 300,
                         100000000, 0, root / 'must-not-exist')
    assert not (root / 'must-not-exist').exists()


def test_explicit_fail_is_sticky_after_measurement_incident():
    failed = Decision('FAIL', ('terminal instability',))
    assert classifier.invalidate(failed, 'telemetry missing').status == 'FAIL'
    assert classifier.invalidate(Decision('PASS', ()), 'freeze changed').status == 'INVALID'


def test_overlap_from_other_run_is_invalid():
    evidence = overlap()
    evidence['writers'] = [dict(vector(i, phase='overlap'), pid=i+1,
                                ordinal=9000100000+i, locks=848,
                                relation_locks=540, fastpath_locks=540) for i in range(48)]
    profile = classifier.Profile('run-a', 'freeze', 'run-a-writers', 100, 60, 'overlap')
    classifier.validate_overlap(evidence, profile)
    with pytest.raises(ValueError, match='identity'):
        classifier.validate_overlap(evidence, replace(profile, run_id='run-b'))


def preparation_facts(manifest: dict, original: dict) -> dict:
    settings = manifest['config']['writer_settings']
    facts = {name: dict(status='PASS', observed_utc_us=2) for name in manifest['pending_preparation']}
    facts['resources']['resources'] = manifest['resources']
    facts['seed_inventory']['seed'] = manifest['seed']
    facts['full_seed'].update(original)
    facts['effective_config']['writer_settings'] = settings
    facts['received_function']['sql_sha256'] = manifest['sql_sha256']['sql/stage2_lock_keys.sql']
    facts['writer_sessions']['sessions'] = [dict(pid=i+1, settings=settings) for i in range(48)]
    facts['plan_pruning'].update(named_executions=6, generic_plans=0, subplans_removed=0,
        jit=False, plan_cache_mode='force_custom_plan', timezone='UTC', exact_leaves=[97,169],
        offset_leaves=[98,170], offset_pruned=71)
    for name, keys in {
        'stats_before_data': ['all_parents_and_leaves','before_data','sensitive_stats_zero','no_extended_stats'],
        'fixtures': ['partitioned','integer_microseconds','tuple_isolation','two_kids_no_stored_predicate'],
        'diagnostic': ['original_and_C','bind_only_any','empty_business','sorted_locks','atomic_keys_journal'],
        'equivalence': ['pruning_off_reference','w_minus_equal_plus_us','upper_minus_equal_us','hour_and_offset','timezone_dst'],
        'closed_logging': ['no_sensitive_logs','no_preload_extensions'],
        'telemetry_ready': ['cpu','io','wal','checkpoints','background','full_vectors'],
    }.items():
        facts[name].update({key: True for key in keys})
    facts['diagnostic']['seconds'] = 60
    facts['seed_eligibility'].update(minimum_existing_slot=0, seed_base_utc_us=1000000000000,
        earliest_accepted_utc_us=1000000000000-96*3600000000,
        latest_permitted_received_utc_us=1000000000000, primary_observed_utc_us=1)
    return facts


def test_primary_seed_eligibility_and_preparation_semantics():
    manifest = {**freeze.specification(), 'sql_sha256': {'sql/stage2_lock_keys.sql': 'a'*64}}
    original = dict(combined_sha256='b'*64, full_tables={'event': {'sha256':'c'*64}, 'business': {'sha256':'d'*64}})
    facts = preparation_facts(manifest, original)
    classifier.validate_preparation_facts(facts, manifest, original)
    eligible = facts['seed_eligibility']
    rows = [dict(vector(0), ordinal=100000001, offered_existing_candidates=10, duplicate_events=10)]
    classifier.validate_seed_rows(rows, eligible)
    with pytest.raises(ValueError):
        classifier.validate_seed_rows([{**rows[0], 'received_utc_us': eligible['latest_permitted_received_utc_us']+1}], eligible)
    facts['resources']['resources'] = {**manifest['resources'], 'docker_cpus': 6}
    with pytest.raises(ValueError, match='resource envelope'):
        classifier.validate_preparation_facts(facts, manifest, original)


@pytest.fixture
def complete_evidence(tmp_path):
    root = tmp_path / 'repo/spikes/journal-capacity'
    root.mkdir(parents=True)
    binary = root / 'target/release/stage2'
    binary.parent.mkdir(parents=True)
    binary.write_text('fake binary never executed')
    source = root / 'fake.rs'
    source.write_text('offline synthetic source')
    report = root.parents[1] / freeze.CRITERIA
    report.parent.mkdir(parents=True)
    report.write_text(freeze.HEADING + '\nOffline criteria\n')
    manifest = {**freeze.specification(), 'run_ids':['run-a','run-b'],
                'frozen_utc_us':1, 'source_sha256': {'fake.rs':freeze.sha(source)}, 'binary_sha256':freeze.sha(binary),
                'criteria':dict(path=freeze.CRITERIA, commit='a'*40, sha256=freeze.sha(report)),
                'sql_sha256':{'sql/stage2_lock_keys.sql':'a'*64}}
    manifest['freeze_id'] = freeze.identity(manifest)
    output = root / 'results/2-17-stage2'
    output.mkdir(parents=True)
    folder = output / 'run-a'
    folder.mkdir()
    original = dict(combined_sha256='b'*64, full_tables={'event':{'sha256':'c'*64}, 'business':{'sha256':'d'*64}})
    seed = root / 'results/stage1-20261113/seed-manifest.json'
    seed.parent.mkdir()
    freeze.write(seed, original)
    facts = preparation_facts(manifest, original)
    checks = {}
    for name, fact in facts.items():
        path = output / (name + '.json')
        freeze.write(path, fact)
        checks[name] = dict(path=path.name, sha256=freeze.sha(path))
    prep_path = output / 'preparation-run-a.json'
    freeze.write(prep_path, dict(schema=manifest['schema'], prepared_utc_us=3, status='PASS', freeze_id=manifest['freeze_id'], run_id='run-a', checks=checks))
    freeze.write(folder / 'STARTED.json', dict(run_id='run-a', freeze_id=manifest['freeze_id'],
                 preparation_sha256=freeze.sha(prep_path), utc_us=4, monotonic_us=0))
    now = 0
    drains = []
    pauses = []
    for batch, measured in ((1,60),(10,60),(100,300)):
        for phase, seconds in [('warmup',60),('measured',measured)]:
            phase_dir = folder / f'b{batch}-{phase}'
            phase_dir.mkdir()
            settings = manifest['config']['writer_settings']
            controls = [dict(type='writer_session',pid=i+1,settings=settings) for i in range(48)]
            rows = [dict(vector(i,batch,phase,'run-a',manifest['freeze_id']),
                ordinal=100000001+i,offered_existing_candidates=sum((100000001+i+j)%10==0 for j in range(batch)),
                duplicate_events=batch, new_events=0) for i in range(seconds*500//batch)]
            drain = summary(rows,seconds)['drain_end_us']
            if phase == 'warmup':
                evidence = overlap()
                evidence['batch'] = batch
                evidence['writers'] = [dict(vector(i,batch,'overlap','run-a',manifest['freeze_id']),
                    ordinal=9000000000+batch*1000+i,pid=i+1,locks=848,relation_locks=540,fastpath_locks=540) for i in range(48)]
                drain = seconds*1000000+30000000
                controls.append({**evidence, 'start_us':seconds*1000000+20000000, 'end_us':drain})
            drains.append((drain-seconds*1000000)/1e6)
            controls.append(dict(type='drain',offered_eps=500,offered_end_us=seconds*1000000,
                                 drain_end_us=drain,utc_start_us=1000000000,utc_end_us=1000000000))
            duration = drain+100000
            (phase_dir/'requests.jsonl').write_text(''.join(json.dumps(r)+'\n' for r in rows))
            (phase_dir/'controls.jsonl').write_text(''.join(json.dumps(r)+'\n' for r in controls))
            (phase_dir/'monitor.jsonl').write_text(json.dumps(dict(utc_us=1000000000,monotonic_us=0,
                wal_checkpoint_activity={},docker={},cgroup_cpu_io_counters={}))+'\n')
            pauses.append(dict(start_monotonic_us=now,end_monotonic_us=now+1000000))
            now += 1000000
            freeze.write(phase_dir/'timing.json',dict(run_id='run-a',batch=batch,phase=phase,seconds=seconds,
                         start_monotonic_us=now,end_monotonic_us=now+duration))
            now += duration
    pauses.append(dict(start_monotonic_us=now,end_monotonic_us=now+1000000))
    freeze.write(folder/'budget.json',dict(charged_seconds=600,planned_seconds=600,drains=drains,
                                         end_monotonic_us=now+1000000,pauses=pauses))
    (folder/'lifecycle.jsonl').write_text(json.dumps(dict(event='normal_completed',
        phase='completed', utc_us=4, monotonic_us=now+1000000))+'\n')
    return root, manifest, folder


def test_independent_raw_audit_and_tamper(complete_evidence):
    root, manifest, folder = complete_evidence
    output = folder.parent
    prep_path = output/'preparation-run-a.json'
    result = classifier.recompute(folder,manifest,root)
    assert result.status == 'PASS', result
    freeze.write(folder/'result.json', dict(freeze_id=manifest['freeze_id'],decision=dict(status='INVALID')))
    assert classifier.recompute(folder,manifest,root).status == 'PASS'
    (folder/'result.json').write_text('{malformed')
    audited = classifier.recompute(folder,manifest,root)
    assert audited.status == 'PASS' and any('invalid recorded result' in r for r in audited.reasons)
    (folder/'result.json').unlink()
    seal = json.loads(prep_path.read_text())
    stale = {**seal, 'prepared_utc_us':0}
    prep_path.write_text(json.dumps(stale))
    started = json.loads((folder/'STARTED.json').read_text())
    (folder/'STARTED.json').write_text(json.dumps({**started,'preparation_sha256':freeze.sha(prep_path)}))
    assert classifier.recompute(folder,manifest,root).status == 'INVALID'
    prep_path.write_text(json.dumps(seal))
    (folder/'STARTED.json').write_text(json.dumps({**started,'preparation_sha256':freeze.sha(prep_path)}))
    controls_path = folder/'b1-warmup/controls.jsonl'
    controls_before = controls_path.read_text()
    entries = [json.loads(line) for line in controls_before.splitlines()]
    entries[0]['settings'][0] = 'wrong'
    controls_path.write_text(''.join(json.dumps(row)+'\n' for row in entries))
    assert classifier.recompute(folder,manifest,root).status == 'INVALID'
    controls_path.write_text(controls_before)
    # Neither extending the combined drain nor changing offered end is accepted.
    entries = [json.loads(line) for line in controls_before.splitlines()]
    for field, value in [('offered_end_us',60000001), ('drain_end_us',90000001)]:
        changed = [{**r, field:value} if r['type'] == 'drain' else r for r in entries]
        controls_path.write_text(''.join(json.dumps(row)+'\n' for row in changed))
        assert classifier.recompute(folder,manifest,root).status == 'INVALID'
    controls_path.write_text(controls_before)
    vectors_path = folder/'b1-warmup/requests.jsonl'
    vectors_before = vectors_path.read_text()
    vectors = [json.loads(line) for line in vectors_before.splitlines()]
    vectors[0] = {**vectors[0], 'outcome':'error', 'error':'synthetic replacement',
                  'failure_stage':'lookup', 'discarded':True}
    vectors_path.write_text(''.join(json.dumps(row)+'\n' for row in vectors))
    replacement = dict(type='writer_session',pid=49,settings=manifest['config']['writer_settings'])
    controls_path.write_text(controls_before+json.dumps(replacement)+'\n')
    assert classifier.recompute(folder,manifest,root).status == 'FAIL'
    freeze.write(folder/'result.json', dict(freeze_id=manifest['freeze_id'],decision=dict(status='INVALID')))
    retry = output/'run-b'
    retry.mkdir()
    retry_prep = output/'preparation-run-b.json'
    freeze.write(retry_prep, {**seal, 'run_id':'run-b'})
    freeze.write(retry/'STARTED.json', {**started, 'run_id':'run-b', 'preparation_sha256':freeze.sha(retry_prep)})
    denied = classifier.recompute(retry,manifest,root)
    assert denied.status == 'INVALID', denied
    assert any('only independently INVALID may be repeated: FAIL' in r for r in denied.reasons)
    (folder/'result.json').unlink()
    vectors_path.write_text(vectors_before)
    controls_path.write_text(controls_before)
    timing = folder/'b100-warmup/timing.json'
    before = json.loads(timing.read_text())
    timing.write_text(json.dumps({**before,'run_id':'run-b'}))
    assert classifier.recompute(folder,manifest,root).status == 'INVALID'


def test_fail_is_not_erased_by_drain_budget(registered, monkeypatch):
    manifest, root = registered
    prepared = dict(seal_sha256='a'*64, facts=dict(seed_eligibility=dict(minimum_existing_slot=0)))
    def fake_profile(*args, **kwargs):
        fake_timing(args[7])
        return Decision('FAIL', ('latency',)), 30.000001, {}
    monkeypatch.setattr(launcher, 'profile', fake_profile)
    result = launcher.run_experiment(manifest, 'run-a', prepared, root / 'fail-drain')
    assert result.status == 'FAIL'
    assert classifier.next_action([result.status]) == 'FAIL'


@pytest.mark.parametrize('statuses,action', [(['INVALID','INVALID'],'CLOSED'), (['FAIL'],'FAIL')])
def test_execute_consumes_only_registered_attempts(registered, monkeypatch, statuses, action):
    manifest, root = registered
    folder = root / 'results/2-17-stage2'
    path = folder / 'freeze.json'
    freeze.write(folder / 'go.json', dict(schema=freeze.SCHEMA,ticket='2-17',authorization='GO 2-17 PHASE 2',
                 orchestrator='offline test',freeze_sha256=freeze.sha(path)))
    original_lock = launcher.ci_lock
    monkeypatch.setattr(launcher, 'ci_lock', lambda: original_lock(root / 'ci.lock'))
    prepared = dict(seal_sha256='a'*64, facts={})
    after_values = []
    def fake_preparation(folder, manifest, run, after):
        after_values.append(after)
        return prepared
    monkeypatch.setattr(launcher, 'preparation', fake_preparation)
    remaining = iter(statuses)
    calls = []
    def fake_experiment(manifest, run_id, prepared, evidence):
        calls.append(run_id)
        evidence.mkdir()
        status = next(remaining)
        if status == 'FAIL':
            raw = evidence / 'b100-measured'
            raw.mkdir()
            row = {**vector(0), 'outcome':'error', 'error':'SQL failure', 'discarded':True, 'failure_stage':'lookup'}
            (raw / 'requests.jsonl').write_text(json.dumps(row)+'\n')
        return Decision(status, ('synthetic offline outcome',))
    monkeypatch.setattr(launcher, 'run_experiment', fake_experiment)
    for index, expected in enumerate(statuses):
        result = launcher.execute(manifest,path,folder)
        assert result['decision']['status'] == expected
        assert result['run_id'] == manifest['run_ids'][index]
    assert result['next_action'] == action
    if len(statuses) == 2:
        assert after_values[1] > 0
        assert (folder/'run-a/result.json').is_file() and (folder/'run-b/result.json').is_file()
    with pytest.raises(ValueError, match='closed'):
        launcher.execute(manifest,path,folder)
    assert len(calls) == len(statuses)


@pytest.mark.parametrize('breach,expected', [('latency','FAIL'),('error','FAIL'),('none','INVALID')])
def test_classifier_keeps_actual_threshold_fail_when_drain_invalid(breach, expected):
    rows = [vector(i, latency=210000 if breach == 'latency' else 10000) for i in range(1500)]
    if breach == 'error':
        rows[0] = {**rows[0], 'outcome':'error', 'error':'synthetic', 'failure_stage':'lookup', 'discarded':True}
    invalid_drain = {**summary(rows), 'drain_end_us':330000001}
    decision = classifier.classify(rows, classifier.Profile('run-a','freeze','run-a-writers',100,300,'measured'), invalid_drain)
    assert decision.status == expected
    assert 'offered/drain window mismatch' in decision.reasons


@pytest.mark.parametrize('outcome', ['error', 'reject', 'unresolved', 'drop', 'partial'])
@pytest.mark.parametrize('missing', [False, True])
def test_fail_precedes_vector_completeness(outcome, missing):
    rows = [vector(i) for i in range(1500)]
    if outcome == 'partial':
        rows[0] = {**rows[0], 'new_events':99}
    else:
        rows[0] = {**rows[0], 'outcome':outcome, 'error':'SQL failure',
                   'failure_stage':'lookup', 'discarded':True}
    if missing:
        rows = rows[:-1]
    result = classifier.classify(rows, classifier.Profile('run-a','freeze','run-a-writers',100,300,'measured'), summary(rows))
    assert result.status == 'FAIL', result
    if missing:
        assert 'missing scheduled vectors' in result.reasons
        assert result.lookup_p95_ms is None


def test_raw_failure_survives_missing_start_and_preparation(tmp_path):
    folder = tmp_path/'run-a'
    phase = folder/'b100-measured'
    phase.mkdir(parents=True)
    row = {**vector(0), 'outcome':'error', 'error':'SQL failure', 'discarded':True, 'failure_stage':'lookup'}
    (phase/'requests.jsonl').write_text(json.dumps(row)+'\n')
    result = classifier.recompute(folder, {'run_ids':['run-a','run-b'], 'freeze_id':'freeze'}, tmp_path)
    assert result.status == 'FAIL', result
    assert len(result.reasons) >= 2


@pytest.mark.parametrize('recorded', ['INVALID', 'PASS', 'malformed'])
@pytest.mark.parametrize('independent', ['PASS', 'FAIL', 'INVALID'])
def test_recorded_result_cannot_change_independent_status(tmp_path, monkeypatch, recorded, independent):
    folder = tmp_path/'run-a'
    folder.mkdir()
    path = folder/'result.json'
    path.write_text('{' if recorded == 'malformed' else json.dumps(dict(freeze_id='freeze', decision=dict(status=recorded))))
    monkeypatch.setattr(classifier, '_recompute', lambda *args: Decision(independent, ()))
    result = classifier.recompute(folder, {'freeze_id':'freeze'}, tmp_path)
    assert result.status == independent
    if recorded != independent:
        assert result.reasons


def test_started_with_no_data_is_independently_invalid_retry(registered, monkeypatch):
    manifest, root = registered
    monkeypatch.setattr(launcher, 'ROOT', root)
    folder = root/'run-a'
    folder.mkdir()
    freeze.write(folder/'STARTED.json', dict(run_id='run-a', freeze_id=manifest['freeze_id']))
    statuses = launcher.attempt_history(root, manifest)
    assert statuses == ['INVALID']
    assert classifier.next_action(statuses) == 'RETRY'


def test_recorded_invalid_raw_fail_closes_retry_and_exposes_mismatch(registered, monkeypatch):
    manifest, root = registered
    monkeypatch.setattr(launcher, 'ROOT', root)
    folder = root/'run-a'
    phase = folder/'b100-measured'
    phase.mkdir(parents=True)
    row = {**vector(0), 'outcome':'error', 'error':'SQL failure', 'discarded':True, 'failure_stage':'lookup'}
    (phase/'requests.jsonl').write_text(json.dumps(row)+'\n{')
    freeze.write(folder/'result.json', dict(freeze_id=manifest['freeze_id'], decision=dict(status='INVALID')))
    assert launcher.attempt_history(root, manifest) == ['FAIL']
    audit = json.loads(next(folder.glob('audit-*.json')).read_text())
    assert 'recorded/recomputed status mismatch: INVALID/FAIL' in audit['decision']['reasons']
    assert classifier.next_action(['FAIL']) == 'FAIL'
    (root/'run-b').mkdir()
    result = classifier.recompute(root/'run-b', manifest, root)
    assert result.status == 'INVALID'


@pytest.mark.parametrize('loss', ['drain', 'controls', 'vector'])
@pytest.mark.parametrize('breach', ['error', 'latency', 'none'])
def test_launcher_raw_fail_survives_evidence_loss(registered, monkeypatch, loss, breach):
    manifest, root = registered
    monkeypatch.setattr(launcher, 'ROOT', root)
    rows = [vector(i, frozen=manifest['freeze_id']) for i in range(1500)]
    if breach == 'error':
        rows[0] = {**rows[0], 'outcome':'error', 'error':'SQL failure', 'failure_stage':'lookup', 'discarded':True}
    elif breach == 'latency':
        rows = [{**r, 'lookup_ms':21} for r in rows]
    if loss == 'vector':
        rows = rows[:-1]
    binary = root/manifest['binary_path']
    content = ''.join(json.dumps(r)+'\n' for r in rows)
    binary.write_text('#!/usr/bin/env python3\nimport sys\nsys.stdout.write('+repr(content)+')\n'
                      + ('sys.stderr.write("{broken")\n' if loss == 'controls' else ''))
    binary.chmod(0o700)
    monkeypatch.setattr(launcher, 'monitor', lambda path, stop: path.write_text(''))
    result, _, _ = launcher.profile(manifest, 'run-a',100,'measured',300,0,0,root/'raw-loss')
    expected = 'FAIL' if breach == 'error' or (breach == 'latency' and loss != 'vector') else 'INVALID'
    assert result.status == expected, result
    if loss == 'vector':
        assert result.lookup_p95_ms is None
    assert any('drain' in reason or 'JSON' in reason or 'Expecting' in reason or 'vectors' in reason
               for reason in result.reasons)


def test_execute_rejects_recorded_invalid_with_raw_fail(registered, monkeypatch):
    manifest, root = registered
    folder = root/'results/2-17-stage2'
    previous = folder/'run-a'
    phase = previous/'b100-measured'
    phase.mkdir(parents=True)
    row = {**vector(0), 'outcome':'error', 'error':'SQL failure', 'failure_stage':'lookup', 'discarded':True}
    (phase/'requests.jsonl').write_text(json.dumps(row)+'\n')
    freeze.write(previous/'result.json', dict(freeze_id=manifest['freeze_id'], decision=dict(status='INVALID')))
    freeze.write(folder/'go.json', dict(schema=freeze.SCHEMA,ticket='2-17',authorization='GO 2-17 PHASE 2',orchestrator='test',freeze_sha256=freeze.sha(folder/'freeze.json')))
    monkeypatch.setattr(launcher, 'ROOT', root)
    monkeypatch.setattr(launcher, 'CI_LOCK', root/'ci.lock')
    monkeypatch.setattr(launcher, 'preparation', lambda *args: pytest.fail('forbidden retry preparation'))
    with pytest.raises(ValueError, match='closed: FAIL'):
        launcher.execute(manifest, folder/'freeze.json', folder)
    assert not (folder/'run-b').exists()



def test_partial_success_keeps_drain_defect():
    rows = [vector(i) for i in range(1500)]
    rows[0] = {**rows[0], 'new_events':99}
    value = {**summary(rows), 'drain_end_us':330000001}
    result = classifier.classify(rows, classifier.Profile('run-a','freeze','run-a-writers',100,300,'measured'), value)
    assert result.status == 'FAIL'
    assert 'partial success' in result.reasons
    assert 'offered/drain window mismatch' in result.reasons

