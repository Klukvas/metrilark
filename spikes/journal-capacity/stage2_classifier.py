"""Independent full-vector stage-2 classification; no runner/launcher imports."""
from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass
import math
from typing import Any

from classifier import (Decision, OUTCOMES, PartialSuccess, STAGES, counters,
                        number, p95, validate_success)


@dataclass(frozen=True)
class Profile:
    run_id: str
    freeze_id: str
    roster_id: str
    batch: int
    seconds: int
    phase: str
    offered_eps: int = 500


def schedule(profile: Profile) -> tuple[int, int]:
    expected = 300 if profile.phase in ('repeat1', 'repeat2', 'repeat3') else (
        60 if profile.phase == 'warmup' or profile.batch in (1, 10) else 300)
    if (type(profile.offered_eps) is not int or profile.offered_eps != 500
            or profile.batch not in (1, 10, 100) or profile.seconds != expected
            or profile.phase not in ('warmup', 'measured', 'repeat1', 'repeat2', 'repeat3')):
        raise ValueError('unfrozen profile/rate')
    numerator = profile.batch * 1_000_000
    events = profile.seconds * profile.offered_eps
    if numerator % profile.offered_eps or events % profile.batch:
        raise ValueError('nonintegral schedule')
    return numerator // profile.offered_eps, events // profile.batch


def queue_growth(rows: Sequence[Mapping[str, Any]], seconds: int, interval: int) -> int:
    boundaries = (0, seconds * 1_000_000 - interval)
    pending = [sum(row['batch'] for row in rows
                   if row['scheduled_us'] <= boundary < row['result_us'])
               for boundary in boundaries]
    return pending[1] - pending[0]


def queue_failed(growth: int) -> bool:
    return growth > 500


def invalidate(decision: Decision, reason: str) -> Decision:
    # A known threshold breach cannot be retried for PASS after a later incident.
    return Decision('FAIL' if decision.status == 'FAIL' else 'INVALID',
                    decision.reasons + (reason,))


def validate_overlap(evidence: Mapping[str, Any], profile: Profile | None = None) -> None:
    writers = evidence['writers']
    if evidence['max_concurrent_open'] != 48 or len(writers) != 48:
        raise ValueError('overlap <48')
    if profile is not None:
        ordered = sorted(writers, key=lambda r: r['request_id'])
        for index, row in enumerate(ordered):
            expected = dict(request_id=index, ordinal=9_000_000_000 + profile.batch * 1000 + index,
                            run_id=profile.run_id, freeze_id=profile.freeze_id, roster_id=profile.roster_id,
                            batch=profile.batch, phase='overlap', offered_eps=500, interval_us=profile.batch*2000)
            if any(row[key] != value for key, value in expected.items()):
                raise ValueError('overlap writer identity/ordinal mismatch')
            if (type(row['received_utc_us']) is not int or type(row['body_utc_us']) is not int
                    or not 0 <= row['begin_us'] - row['received_us'] <= 2e6
                    or not 0 <= row['result_us'] - row['received_us'] <= 25e6):
                raise ValueError('overlap timestamp/deadline mismatch')
    pids = [row['pid'] for row in writers]
    if any(type(pid) is not int or pid <= 0 for pid in pids) or len(set(pids)) != 48:
        raise ValueError('overlap requires 48 distinct backend pids')
    for row in writers:
        if (row['outcome'] != 'success' or any(type(row[k]) is not int or row[k] < 0
                                             for k in ('locks', 'relation_locks', 'fastpath_locks'))
                or not 0 < row['relation_locks'] <= row['locks'] <= 1024
                or row['relation_locks'] != row['fastpath_locks']):
            raise ValueError('overlap lock envelope/PG18 fast-path mismatch')
    if evidence['lock_sum'] != sum(row['locks'] for row in writers):
        raise ValueError('overlap lock sum mismatch')


def validate_budget(offered_seconds: float, drains: Sequence[float]) -> None:
    """Charge planned offered windows; each warmup drain includes its overlap."""
    if not 0 <= offered_seconds <= 3300 or len(drains) > 15 or any(not 0 <= d <= 30 for d in drains):
        raise ValueError('experiment/drain budget exceeded')


def validate_warmup_overlap(evidence: Mapping[str, Any], profile: Profile,
                            drain: Mapping[str, Any]) -> None:
    validate_overlap(evidence, profile)
    if evidence['batch'] != profile.batch or evidence['offered_eps'] != profile.offered_eps:
        raise ValueError('overlap profile mismatch')
    start, end = evidence['start_us'], evidence['end_us']
    if (type(start) is not int or type(end) is not int
            or drain['offered_end_us'] != profile.seconds * 1_000_000
            or not drain['offered_end_us'] <= start <= end <= drain['drain_end_us']):
        raise ValueError('overlap must follow warmup inside its drain')
    validate_budget(profile.seconds, [(drain['drain_end_us'] - drain['offered_end_us']) / 1e6])


def observed_failures(rows: Sequence[Mapping[str, Any]]) -> Decision:
    """Positive failure evidence does not require a complete measurement set."""
    reasons = []
    for row in rows:
        if row.get('outcome') in ('error', 'reject', 'unresolved', 'drop'):
            reasons.append('non-success outcomes')
        for first, last, limit, reason in (
                ('received_us', 'begin_us', 2e6, 'BEGIN >2s'),
                ('received_us', 'result_us', 25e6, 'ACK >25s')):
            values = (row.get(first), row.get(last))
            if (all(type(v) in (int, float) and math.isfinite(v) and v >= 0 for v in values)
                    and values[1] - values[0] > limit):
                reasons.append(reason)
        if (row.get('outcome') == 'success'
                and all(type(row.get(k)) is int and row[k] >= 0
                        for k in ('new_events', 'duplicate_events', 'batch'))
                and row['new_events'] + row['duplicate_events'] != row['batch']):
            reasons.append('partial success')
    return Decision('FAIL' if reasons else 'INVALID', tuple(dict.fromkeys(reasons)))


def classify(rows: Sequence[Mapping[str, Any]], profile: Profile,
             summary: Mapping[str, Any] | None) -> Decision:
    known = observed_failures(rows)
    try:
        interval, expected = schedule(profile)
        ordered = sorted(rows, key=lambda row: row['request_id'])
        if len(ordered) != expected:
            raise ValueError('missing scheduled vectors')
        for index, row in enumerate(ordered):
            identities = dict(request_id=index, run_id=profile.run_id, freeze_id=profile.freeze_id,
                              roster_id=profile.roster_id, batch=profile.batch, phase=profile.phase,
                              offered_eps=profile.offered_eps, interval_us=interval,
                              name_groups_per_packet=1)
            if any(row[k] != v for k, v in identities.items()):
                raise ValueError('vector identity/config mismatch')
            if number(row, 'scheduled_us') != index * interval:
                raise ValueError('cadence mismatch')
            if number(row, 'result_us') < row['scheduled_us'] or row['outcome'] not in OUTCOMES:
                raise ValueError('result timeline/outcome mismatch')
            for k in ('scheduled_utc_us', 'result_utc_us', 'body_utc_us'):
                if type(row[k]) is not int:
                    raise ValueError('missing integer UTC ' + k)
            if not isinstance(row['discarded'], bool) or not isinstance(row['commit_started'], bool):
                raise ValueError('missing wire disposition')
            for stage in STAGES:
                if row[stage] is not None and number(row, stage) < 0:
                    raise ValueError('invalid stage')
            if row['outcome'] == 'success':
                if type(row['received_utc_us']) is not int:
                    raise ValueError('missing primary received_at')
                try:
                    validate_success(row, index)
                except PartialSuccess:
                    # The pre-scan already proved FAIL; keep validating the rest
                    # of the vectors and summary for accompanying evidence defects.
                    pass
            elif not row['error'] or not row['failure_stage']:
                raise ValueError('missing failure provenance')
            if row['outcome'] in ('error', 'unresolved') and not row['discarded']:
                raise ValueError('uncertain connection reused')
        known = (known if known.status == 'FAIL' else thresholds(ordered, profile, interval))
        if summary is None:
            return known
        if any(summary[k] != v for k, v in counters(ordered).items()):
            raise ValueError('totals mismatch')
        end = profile.seconds * 1_000_000
        if (summary['scheduled_events'] != profile.seconds * 500
                or summary['scheduled_requests'] != expected or summary['offered_eps'] != 500
                or type(summary['offered_end_us']) is not int or summary['offered_end_us'] != end
                or not end <= number(summary, 'drain_end_us') <= end + 30_000_000
                or any(row['result_us'] > summary['drain_end_us'] for row in ordered)):
            raise ValueError('offered/drain window mismatch')
        return known
    except PartialSuccess as error:
        return Decision('FAIL', known.reasons + (str(error),))
    except (KeyError, TypeError, ValueError, OverflowError) as error:
        return invalidate(known, str(error))


def thresholds(rows: Sequence[Mapping[str, Any]], profile: Profile, interval: int) -> Decision:
    lookup = p95([number(row, 'lookup_ms') for row in rows])
    total = [(row['result_us'] - row['scheduled_us']) / 1000 for row in rows]
    ack = p95([(row['result_us'] - row['received_us']) / 1000 for row in rows])
    total_p95 = p95(total)
    thirds = [p95([value for row, value in zip(rows, total, strict=True)
                   if third * profile.seconds * 1e6 / 3 <= row['scheduled_us']
                   < (third + 1) * profile.seconds * 1e6 / 3]) for third in range(3)]
    reasons = tuple(reason for condition, reason in (
        (lookup > 20, 'lookup p95 >20ms'), (ack > 200, 'ACK p95 >200ms'),
        (total_p95 > 200, 'scheduled result p95 >200ms'),
        (thirds[2] > thirds[0] * 1.25 and thirds[2] - thirds[0] > 5, 'terminal instability'),
        (queue_failed(queue_growth(rows, profile.seconds, interval)), 'queue growth >500 events'),
        (any(r['begin_us'] - r['received_us'] > 2e6 for r in rows), 'BEGIN >2s'),
        (any(r['result_us'] - r['received_us'] > 25e6 for r in rows), 'ACK >25s'),
    ) if condition)
    borderline = 16 <= lookup <= 20 or 160 <= ack <= 200 or 160 <= total_p95 <= 200
    return Decision('FAIL' if reasons else 'PASS', reasons, lookup, ack, total_p95,
                    borderline and not reasons)


def experiment(profiles: Mapping[int, tuple[Decision, Sequence[Decision]]]) -> Decision:
    # A measured failure remains terminal even if supplied clean repeats.
    if any(base.status == 'FAIL' or any(r.status == 'FAIL' for r in repeats)
           for base, repeats in profiles.values()):
        return Decision('FAIL', ('profile threshold failed; no retry for PASS',))
    if set(profiles) != {1, 10, 100}:
        return Decision('INVALID', ('B1/B10/B100 mandatory',))
    for batch, (base, repeats) in profiles.items():
        if base.status != 'PASS' or any(r.status != 'PASS' for r in repeats):
            return Decision('INVALID', (f'B{batch}: invalid measurement',))
        if len(repeats) != (3 if base.repeat_required else 0):
            return Decision('INVALID', (f'B{batch}: all three 300s PASS repeats required for borderline',))
    return Decision('PASS', ())


def next_action(statuses: Sequence[str]) -> str:
    if not statuses:
        return 'START'
    if len(statuses) > 2 or any(status not in ('PASS', 'FAIL', 'INVALID') for status in statuses):
        raise ValueError('invalid attempt history')
    if len(statuses) == 2 and statuses[0] != 'INVALID':
        raise ValueError('only INVALID may be repeated')
    if statuses[-1] == 'INVALID':
        return 'RETRY' if len(statuses) == 1 else 'CLOSED'
    return statuses[-1]



def validate_preparation_facts(facts: Mapping[str, Any], manifest: Mapping[str, Any],
                               original: Mapping[str, Any]) -> None:
    """Pure semantic validation shared with launcher; no runtime or launcher imports."""
    settings = ['0', '8s', '2s', 'force_custom_plan', 'on', 'off', 'UTC', 'read committed']
    required = {'full_seed', 'seed_inventory', 'stats_before_data', 'fixtures', 'diagnostic',
                'equivalence', 'writer_sessions', 'effective_config', 'resources',
                'seed_eligibility', 'received_function', 'plan_pruning', 'closed_logging', 'telemetry_ready'}
    if set(facts) != required or any(v['status'] != 'PASS' for v in facts.values()):
        raise ValueError('missing/non-PASS preparation facts')
    if facts['effective_config']['writer_settings'] != settings:
        raise ValueError('writer settings mismatch')
    resources = dict(primary_memory_bytes=3*1024**3, standby_memory_bytes=1024**3,
                     control_memory_bytes=256*1024**2, docker_cpus=5, docker_memory_bytes=10*1024**3,
                     writers=48, max_locks_per_transaction=1024, reserve_bytes=64*1024**2)
    seed = dict(event_rows=13824000, business_rows=4838400, organizations=50,
                environments=400, duplicate_percent=10, live_kids=2, uuid_v7=False)
    if facts['resources']['resources'] != resources or manifest['resources'] != resources:
        raise ValueError('resource envelope mismatch')
    if facts['seed_inventory']['seed'] != seed or manifest['seed'] != seed:
        raise ValueError('full original seed mismatch')
    full = facts['full_seed']
    if (full['combined_sha256'] != original['combined_sha256']
            or {k: v['sha256'] for k, v in full['full_tables'].items()}
            != {k: v['sha256'] for k, v in original['full_tables'].items()}):
        raise ValueError('full seed hashes mismatch')
    if facts['received_function']['sql_sha256'] != manifest['sql_sha256']['sql/stage2_lock_keys.sql']:
        raise ValueError('received_at function mismatch')
    plan = facts['plan_pruning']
    if (plan['named_executions'] < 6 or plan['generic_plans'] != 0 or plan['subplans_removed'] != 0
            or plan['jit'] is not False or plan['plan_cache_mode'] != 'force_custom_plan'
            or plan['timezone'] != 'UTC' or plan['exact_leaves'] != [97, 169]
            or plan['offset_leaves'] != [98, 170] or plan['offset_pruned'] != 71):
        raise ValueError('plan/config measurement mismatch')
    sessions = facts['writer_sessions']['sessions']
    if len(sessions) != 48 or len({r['pid'] for r in sessions}) != 48 or any(r['settings'] != settings for r in sessions):
        raise ValueError('48 writer sessions mismatch')
    for name, obligations in {
        'stats_before_data': ['all_parents_and_leaves', 'before_data', 'sensitive_stats_zero', 'no_extended_stats'],
        'fixtures': ['partitioned', 'integer_microseconds', 'tuple_isolation', 'two_kids_no_stored_predicate'],
        'diagnostic': ['original_and_C', 'bind_only_any', 'empty_business', 'sorted_locks', 'atomic_keys_journal'],
        'equivalence': ['pruning_off_reference', 'w_minus_equal_plus_us', 'upper_minus_equal_us', 'hour_and_offset', 'timezone_dst'],
        'closed_logging': ['no_sensitive_logs', 'no_preload_extensions'],
        'telemetry_ready': ['cpu', 'io', 'wal', 'checkpoints', 'background', 'full_vectors'],
    }.items():
        if any(facts[name].get(key) is not True for key in obligations):
            raise ValueError('preparation obligation missing: ' + name)
    if not 0 <= facts['diagnostic']['seconds'] <= 1800:
        raise ValueError('diagnostic budget exceeded')
    eligible = facts['seed_eligibility']
    minimum = eligible['minimum_existing_slot']
    earliest = eligible['seed_base_utc_us'] - 96*3600000000 + minimum*10000000
    if (type(minimum) is not int or not 0 <= minimum < 34560
            or eligible['earliest_accepted_utc_us'] != earliest
            or eligible['latest_permitted_received_utc_us'] != earliest + 96*3600000000
            or eligible['primary_observed_utc_us'] + (3300+450)*1000000 > eligible['latest_permitted_received_utc_us']):
        raise ValueError('primary eligible suffix cannot cover protocol')


def validate_seed_rows(rows: Sequence[Mapping[str, Any]], eligible: Mapping[str, Any]) -> None:
    for row in rows:
        if row['outcome'] != 'success':
            continue
        candidates = sum((row['ordinal'] + index) % 10 == 0 for index in range(row['batch']))
        if (row['offered_existing_candidates'] != candidates or row['duplicate_events'] < candidates
                or not eligible['primary_observed_utc_us'] <= row['received_utc_us'] <= eligible['latest_permitted_received_utc_us']):
            raise ValueError('primary seed eligibility/duplicate workload mismatch')


def _recompute(folder: Any, manifest: Mapping[str, Any], root: Any) -> Decision:
    """Read raw evidence independently; never trust launcher decisions or counters."""
    import hashlib
    import json
    from pathlib import Path

    folder, root = Path(folder), Path(root)
    try:
        if manifest['schema'] != 'metrilark.journal-capacity.stage2.v1' or manifest['ticket'] != '2-17' or manifest['offered_eps'] != 500:
            raise ValueError('wrong freeze schema/ticket/rate')
        frozen_content = {key: value for key, value in manifest.items() if key != 'freeze_id'}
        if hashlib.sha256(json.dumps(frozen_content, sort_keys=True, allow_nan=False).encode()).hexdigest() != manifest['freeze_id']:
            raise ValueError('freeze identity mismatch')
        sources = {str(path.relative_to(root)): hashlib.sha256(path.read_bytes()).hexdigest()
                   for path in root.rglob('*') if path.is_file()
                   and (path.suffix in ('.rs', '.py', '.sql', '.toml', '.lock', '.yml', '.sh') or path.name == '.gitignore')
                   and not set(path.relative_to(root).parts).intersection({'target', 'results', '__pycache__', '.venv'})}
        if sources != manifest['source_sha256']:
            raise ValueError('stale source hashes')
        if hashlib.sha256((root / manifest['binary_path']).read_bytes()).hexdigest() != manifest['binary_sha256']:
            raise ValueError('stale binary hash')
        marker = '## 2-17: критерии PASS/FAIL/INVALID (зарегистрированы до прогона)'.encode()
        criteria = (root.parents[1] / manifest['criteria']['path']).read_bytes()
        if criteria.count(marker) != 1 or hashlib.sha256(criteria[criteria.index(marker):]).hexdigest() != manifest['criteria']['sha256']:
            raise ValueError('stale criteria hash')
        def read(path: Path) -> Any:
            return json.loads(path.read_text())
        def lines(path: Path) -> list[dict[str, Any]]:
            values = [json.loads(line) for line in path.read_text().splitlines()]
            if any(not isinstance(value, dict) for value in values):
                raise ValueError('invalid raw evidence')
            return values
        start = read(folder / 'STARTED.json')
        run_id = start['run_id']
        if start['freeze_id'] != manifest['freeze_id'] or run_id not in manifest['run_ids']:
            raise ValueError('run not preregistered')
        prepared_path = folder.parent / f'preparation-{run_id}.json'
        if hashlib.sha256(prepared_path.read_bytes()).hexdigest() != start['preparation_sha256']:
            raise ValueError('preparation seal changed')
        prepared = read(prepared_path)
        if prepared.get('schema') != manifest['schema'] or prepared['status'] != 'PASS' or prepared['freeze_id'] != manifest['freeze_id'] or prepared['run_id'] != run_id:
            raise ValueError('preparation mismatch')
        if set(prepared['checks']) != set(manifest['pending_preparation']):
            raise ValueError('missing preparation facts')
        for item in prepared['checks'].values():
            relative = Path(item['path'])
            if relative.is_absolute() or '..' in relative.parts:
                raise ValueError('foreign preparation evidence')
            path = folder.parent / relative
            if hashlib.sha256(path.read_bytes()).hexdigest() != item['sha256'] or read(path)['status'] != 'PASS':
                raise ValueError('preparation fact changed/non-PASS')
        facts = {name: read(folder.parent / item['path']) for name, item in prepared['checks'].items()}
        earliest = manifest['frozen_utc_us']
        if run_id == manifest['run_ids'][1]:
            previous_folder = folder.parent / manifest['run_ids'][0]
            previous_decision = recompute(previous_folder, manifest, root)
            if previous_decision.status != 'INVALID':
                raise ValueError('only independently INVALID may be repeated: ' + previous_decision.status
                                 + '; ' + '; '.join(previous_decision.reasons))
            previous = read(previous_folder / 'STARTED.json')
            earliest = max(earliest, previous['utc_us'])
            if (previous_folder / 'result.json').is_file():
                earliest = max(earliest, read(previous_folder / 'result.json')['finished_utc_us'])
        if (type(prepared.get('prepared_utc_us')) is not int
                or not earliest <= prepared['prepared_utc_us'] <= start['utc_us']
                or any(type(f.get('observed_utc_us')) is not int
                       or not earliest <= f['observed_utc_us'] <= prepared['prepared_utc_us']
                       for f in facts.values())):
            raise ValueError('stale/missing preparation timestamps')
        validate_preparation_facts(facts, manifest, read(root / 'results/stage1-20261113/seed-manifest.json'))
        profiles = {}
        drains = []
        nominal_seconds = 0.0
        last_end = start['monotonic_us']
        pauses = []
        known = Decision('INVALID', ())
        def timing(path: Path, batch: int, phase: str, seconds: int) -> float:
            nonlocal last_end
            value = read(path / 'timing.json')
            if (value['run_id'] != run_id or value['batch'] != batch or value['phase'] != phase
                    or value['seconds'] != seconds
                    or not last_end <= value['start_monotonic_us'] <= value['end_monotonic_us']):
                raise ValueError('phase monotonic timing/order mismatch')
            pauses.append(dict(start_monotonic_us=last_end, end_monotonic_us=value['start_monotonic_us']))
            last_end = value['end_monotonic_us']
            return (value['end_monotonic_us'] - value['start_monotonic_us']) / 1e6
        used = set()
        for batch, measured in ((1, 60), (10, 60), (100, 300)):
            base = None
            repeats = []
            for phase, seconds in [('warmup', 60), ('measured', measured), ('repeat1', 300), ('repeat2', 300), ('repeat3', 300)]:
                if phase.startswith('repeat') and (base is None or not base.repeat_required):
                    continue
                phase_folder = folder / f'b{batch}-{phase}'
                used.add(phase_folder.name)
                records = lines(phase_folder / 'controls.jsonl')
                expected_settings = ['0', '8s', '2s', 'force_custom_plan', 'on', 'off', 'UTC', 'read committed']
                sessions = [r for r in records if r.get('type') == 'writer_session']
                drainage = [r for r in records if r.get('type') == 'drain']
                if len(drainage) != 1:
                    raise ValueError('missing drain')
                drain = drainage[0]
                vectors = lines(phase_folder / 'requests.jsonl')
                calculated = {**counters(vectors), 'offered_eps': drain['offered_eps'],
                              'scheduled_events': seconds * 500, 'scheduled_requests': seconds * 500 // batch,
                              'offered_end_us': drain['offered_end_us'], 'drain_end_us': drain['drain_end_us']}
                phase_elapsed = timing(phase_folder, batch, phase, seconds)
                frozen_profile = Profile(run_id, manifest['freeze_id'], run_id + '-writers', batch, seconds, phase)
                result = classify(vectors, frozen_profile, calculated)
                known = result
                if len({r['pid'] for r in sessions}) != 48 or any(r['settings'] != expected_settings for r in sessions):
                    raise ValueError('writer settings/roster mismatch')
                overlaps = [r for r in records if r.get('type') == 'overlap']
                if len(overlaps) != (1 if phase == 'warmup' else 0):
                    raise ValueError('one overlap required inside each warmup drain only')
                if phase == 'warmup':
                    validate_warmup_overlap(overlaps[0], frozen_profile, drain)
                validate_seed_rows(vectors, facts['seed_eligibility'])
                telemetry = lines(phase_folder / 'monitor.jsonl')
                if (not telemetry or any('monitor_error' in r for r in telemetry)
                        or telemetry[0]['utc_us'] > drain['utc_start_us'] + 5e6
                        or telemetry[-1]['utc_us'] < drain['utc_end_us'] - 5e6
                        or any(not 0 <= b['utc_us'] - a['utc_us'] <= 5e6 for a, b in zip(telemetry, telemetry[1:]))
                        or any(not all(k in r for k in ('monotonic_us', 'wal_checkpoint_activity', 'docker', 'cgroup_cpu_io_counters')) for r in telemetry)):
                    raise ValueError('missing/incomplete telemetry')
                drains.append((drain['drain_end_us'] - drain['offered_end_us']) / 1e6)
                nominal_seconds += seconds
                if phase_elapsed < seconds + drains[-1]:
                    raise ValueError('recorded phase shorter than offered/drain window')
                validate_budget(nominal_seconds, drains)
                if result.status != 'PASS':
                    return result
                if phase == 'measured':
                    base = result
                elif phase.startswith('repeat'):
                    repeats.append(result)
            profiles[batch] = (base, repeats)
        if {p.name for p in folder.iterdir() if p.is_dir()} != used:
            raise ValueError('unplanned profile evidence')
        budget = read(folder / 'budget.json')
        if not last_end <= budget['end_monotonic_us']:
            raise ValueError('experiment monotonic end mismatch')
        pauses.append(dict(start_monotonic_us=last_end, end_monotonic_us=budget['end_monotonic_us']))
        if (budget['drains'] != drains or budget['charged_seconds'] != nominal_seconds
                or budget['planned_seconds'] != nominal_seconds or budget['pauses'] != pauses):
            raise ValueError('budget evidence mismatch')
        validate_budget(budget['charged_seconds'], drains)
        return experiment(profiles)
    except (OSError, KeyError, TypeError, ValueError, OverflowError) as error:
        return invalidate(locals().get('known', Decision('INVALID', ())), str(error))



def lifecycle_defects(folder: Any) -> list[str]:
    """Lifecycle facts are independent of summary/result publication."""
    import json

    defects = []
    completed = False
    try:
        rows = [json.loads(line) for line in (folder / 'lifecycle.jsonl').read_text().splitlines()]
        for row in rows:
            if (not isinstance(row, dict)
                    or any(type(row.get(key)) is not int or row[key] < 0
                           for key in ('utc_us', 'monotonic_us'))
                    or not isinstance(row.get('phase'), str)):
                raise ValueError('malformed lifecycle record')
            event = row.get('event')
            if event in ('signal_received', 'group_signal_sent'):
                if type(row.get('signum')) is not int:
                    raise ValueError('missing lifecycle signal number')
                defects.append(f'lifecycle {event}: signal {row["signum"]} during {row["phase"]}')
            elif event == 'runner_stop':
                if type(row.get('confirmed')) is not bool:
                    raise ValueError('missing lifecycle stop confirmation')
                if not row['confirmed'] or row.get('returncode') != 0:
                    defects.append('lifecycle runner termination unconfirmed or unsuccessful')
            elif event == 'lock_quarantine':
                defects.append('lifecycle CI lock quarantine')
            elif event == 'normal_completed':
                completed = True
            elif event not in ('attempt_started', 'runner_started'):
                raise ValueError('unknown lifecycle event')
        if not completed:
            defects.append('lifecycle normal completion missing')
    except (OSError, TypeError, ValueError) as error:
        defects.append('missing/unreadable lifecycle evidence: ' + str(error))
    return defects


def recompute(folder: Any, manifest: Mapping[str, Any], root: Any) -> Decision:
    """Scan every phase before structural validation, including interrupted JSONL."""
    import json
    from pathlib import Path

    folder = Path(folder)
    failures: list[str] = []
    defects: list[str] = []
    for path in sorted(folder.glob('*/requests.jsonl')):
        rows = []
        try:
            for line_number, line in enumerate(path.read_text().splitlines(), 1):
                try:
                    row = json.loads(line)
                    if not isinstance(row, dict):
                        raise ValueError('nonobject vector')
                    rows.append(row)
                except (TypeError, ValueError) as error:
                    defects.append(f'{path.parent.name} line {line_number}: {error}')
        except OSError as error:
            defects.append(str(error))
        raw = observed_failures(rows)
        failures.extend(raw.reasons)
        # A full valid vector set can prove latency even if preparation/timing is lost.
        try:
            batch_text, phase = path.parent.name.split('-', 1)
            batch = int(batch_text.removeprefix('b'))
            seconds = 300 if phase.startswith('repeat') or (phase == 'measured' and batch == 100) else 60
            profile = Profile(folder.name, manifest['freeze_id'], folder.name + '-writers', batch, seconds, phase)
            result = classify(rows, profile, None)
            if result.status == 'FAIL':
                failures.extend(result.reasons)
        except (KeyError, TypeError, ValueError) as error:
            defects.append(str(error))
    result = _recompute(folder, manifest, root)
    if (folder / 'STARTED.json').exists() or (folder / 'lifecycle.jsonl').exists():
        defects.extend(lifecycle_defects(folder))
    if failures:
        result = Decision('FAIL', tuple(dict.fromkeys([*failures, *result.reasons, *defects])))
    elif defects:
        result = invalidate(result, '; '.join(defects))
    recorded = folder / 'result.json'
    if recorded.is_file():
        try:
            value = json.loads(recorded.read_text())
            status = value['decision']['status']
            if value['freeze_id'] != manifest['freeze_id'] or status != result.status:
                reason = f'recorded/recomputed status mismatch: {status}/{result.status}'
                result = Decision(result.status, result.reasons + (reason,), result.lookup_p95_ms,
                                  result.ack_p95_ms, result.total_p95_ms, result.repeat_required)
        except (OSError, KeyError, TypeError, ValueError) as error:
            result = Decision(result.status, result.reasons + ('invalid recorded result: ' + str(error),),
                              result.lookup_p95_ms, result.ack_p95_ms, result.total_p95_ms, result.repeat_required)
    return result


if __name__ == '__main__':
    import argparse
    from dataclasses import asdict
    import json
    from pathlib import Path
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('freeze', type=Path)
    parser.add_argument('evidence', type=Path)
    args = parser.parse_args()
    result = recompute(args.evidence, json.loads(args.freeze.read_text()), Path(__file__).resolve().parent)
    print(json.dumps(asdict(result)))
    raise SystemExit(0 if result.status == 'PASS' else 1 if result.status == 'FAIL' else 2)
