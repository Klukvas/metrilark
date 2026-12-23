"""Offline stage-2 registration. Creation is an explicit command, never an import side effect."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import time
from typing import Any

from freeze import RESOURCES, SEED, source_hashes

ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[1]
OUTPUT = ROOT / 'results/2-17-stage2'
SCHEMA = 'metrilark.journal-capacity.stage2.v1'
CRITERIA = 'docs/reviews/spike-journal-capacity.md'
HEADING = '## 2-17: критерии PASS/FAIL/INVALID (зарегистрированы до прогона)'
BUILD = 'cargo build --release --locked --offline --bin stage2'
PENDING = [
    'full_seed', 'seed_inventory', 'stats_before_data', 'fixtures',
    'diagnostic', 'equivalence', 'writer_sessions', 'effective_config',
    'resources', 'seed_eligibility', 'received_function', 'plan_pruning',
    'closed_logging', 'telemetry_ready',
]


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def write(path: Path, value: Any) -> None:
    with path.open('x') as target:
        json.dump(value, target, indent=2, sort_keys=True, ensure_ascii=False, allow_nan=False)
        target.write('\n')


def phase_plan() -> list[dict[str, Any]]:
    return [dict(batch=batch, phase=phase, seconds=seconds)
            for batch, measured in ((1, 60), (10, 60), (100, 300))
            for phase, seconds in [('warmup', 60), ('measured', measured),
                                   ('repeat1', 300), ('repeat2', 300), ('repeat3', 300)]]


def specification() -> dict[str, Any]:
    return dict(schema=SCHEMA, ticket='2-17', candidate='C', offered_eps=500,
                phase_plan=phase_plan(),
                profiles=[dict(batch=b, request_rate=500 // b, interval_us=b * 2000,
                               measured_seconds=s, events=s * 500, requests=s * 500 // b)
                          for b, s in ((1, 60), (10, 60), (100, 300))],
                budgets=dict(experiment_seconds=3300, drains_max=15, drain_seconds_max=30,
                             experiment_time_basis='planned_offered_windows',
                             overlap_within_warmup_drain=True),
                thresholds=dict(lookup_p95_ms=20, ack_p95_ms=200, total_p95_ms=200,
                                borderline_lookup_ms=16, borderline_ack_total_ms=160,
                                queue_growth_events=500, instability_ratio=1.25,
                                instability_delta_ms=5, errors=0, begin_seconds=2, ack_seconds=25),
                resources={**RESOURCES, 'reserve_bytes': 64 * 1024**2}, seed=SEED,
                config=dict(writer_settings=['0', '8s', '2s', 'force_custom_plan', 'on', 'off', 'UTC', 'read committed'],
                            name='purchase', name_groups_per_packet=1, event_w_hours=96,
                            business_w_hours=168, upper_hours=1, received_at='primary before locks',
                            lock_order='sorted', isolation='fresh READ COMMITTED', atomic_keys_journal=True,
                            bind_only_any=True, stored_kid_predicate=False,
                            admission_eps=600),
                pending_preparation=PENDING, previous_freeze=None,
                binary_path='target/release/stage2', binary_build_command=BUILD)


def historical_freezes() -> list[dict[str, str]]:
    return [dict(path=str(p.relative_to(ROOT)), sha256=sha(p))
            for p in sorted((ROOT / 'results').glob('2-10*/**/*freeze*.json')) if p.is_file()]


def git(*args: str) -> str:
    return subprocess.check_output(['git', *args], cwd=REPO, text=True).strip()


def criteria_registration() -> dict[str, str]:
    # HEAD comparison catches both staged and unstaged edits, unlike bare git diff.
    subprocess.run(['git', 'diff', '--quiet', 'HEAD', '--', CRITERIA], cwd=REPO, check=True)
    body = (REPO / CRITERIA).read_bytes()
    marker = HEADING.encode()
    if body.count(marker) != 1:
        raise ValueError('criteria section absent/duplicated')
    commit = git('log', '-1', '--format=%H', '--', CRITERIA)
    committed = subprocess.check_output(['git', 'show', f'{commit}:{CRITERIA}'], cwd=REPO)
    if committed != body:
        raise ValueError('criteria must be committed before freeze')
    return dict(path=CRITERIA, commit=commit,
                sha256=hashlib.sha256(body[body.index(marker):]).hexdigest())


def build_inputs(sources: dict[str, str]) -> dict[str, str]:
    return {key: value for key, value in sources.items()
            if key.startswith(('src/', 'sql/')) or key in ('Cargo.toml', 'Cargo.lock')}


def identity(manifest: dict[str, Any]) -> str:
    content = {key: value for key, value in manifest.items() if key != 'freeze_id'}
    return hashlib.sha256(json.dumps(content, sort_keys=True, allow_nan=False).encode()).hexdigest()


def create(run_ids: list[str]) -> dict[str, Any]:
    if len(run_ids) != 2 or len(set(run_ids)) != 2 or any(
            re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_-]*', item) is None for item in run_ids):
        raise ValueError('exactly two distinct preregistered safe run IDs required')
    criteria = criteria_registration()
    sources = source_hashes()
    manifest = {**specification(), 'run_ids': run_ids, 'criteria': criteria,
                'frozen_utc_us': time.time_ns() // 1000,
                'frozen_monotonic_us': time.monotonic_ns() // 1000,
                'source_sha256': sources, 'binary_build_inputs_sha256': build_inputs(sources),
                'sql_sha256': {k: v for k, v in sources.items() if k.startswith('sql/')},
                'binary_sha256': sha(ROOT / 'target/release/stage2'),
                'classifier_sha256': sha(ROOT / 'stage2_classifier.py'),
                'rejected_historical_freezes': historical_freezes()}
    manifest = {**manifest, 'freeze_id': identity(manifest)}
    OUTPUT.mkdir(parents=True, exist_ok=True)
    write(OUTPUT / 'freeze.json', manifest)
    return manifest


def verify(manifest: dict[str, Any]) -> None:
    if not isinstance(manifest, dict):
        raise ValueError('stage2 freeze mismatch: schema (object required)')
    for key, value in specification().items():
        if json.dumps(manifest.get(key), sort_keys=True) != json.dumps(value, sort_keys=True):
            raise ValueError('stage2 freeze mismatch: ' + key)
    if manifest.get('freeze_id') != identity(manifest):
        raise ValueError('freeze identity mismatch')
    current = source_hashes()
    for key, value in dict(source_sha256=current, binary_build_inputs_sha256=build_inputs(current),
                           sql_sha256={k: v for k, v in current.items() if k.startswith('sql/')},
                           binary_sha256=sha(ROOT / 'target/release/stage2'),
                           classifier_sha256=sha(ROOT / 'stage2_classifier.py'),
                           criteria=criteria_registration(),
                           rejected_historical_freezes=historical_freezes()).items():
        if manifest.get(key) != value:
            raise ValueError('stale freeze hash/registration: ' + key)
    ids = manifest.get('run_ids')
    if not isinstance(ids, list) or len(ids) != 2 or len(set(ids)) != 2 or any(
            not isinstance(v, str) or re.fullmatch(r'[A-Za-z0-9][A-Za-z0-9_-]*', v) is None for v in ids):
        raise ValueError('two preregistered run IDs required')


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--create', action='store_true')
    parser.add_argument('--run-ids', nargs=2, required=True)
    args = parser.parse_args()
    if not args.create:
        parser.error('--create required; phase 1 never creates a freeze')
    try:
        print(json.dumps(create(args.run_ids)))
        return 0
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(json.dumps(dict(status='BLOCKED', reason=str(error))))
        return 2


if __name__ == '__main__':
    raise SystemExit(main())
