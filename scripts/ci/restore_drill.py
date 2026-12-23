#!/usr/bin/env python3
"""Step restore-drill, scenarios (a), (b), (d) of ticket 4-07 S24.

    python3 -I scripts/ci/restore_drill.py --self-test
    python3 -I scripts/ci/restore_drill.py --state-dir <stand state> --stand-id <STAND_ID> [--scenario a|b|d]...
                                           [--report-json PATH] [--report-md PATH]

Scenarios, all on the `full` journal (4-14 D-8): a control-plane PITR with RPO <= 2 min (archive lag measured
without a forced WAL switch, then the PITR itself; the CLI steps on the restored instance stay a reported manual
step), b ClickHouse copy + replay with zero loss, d unclean ClickHouse (torn parts, worker refusal with its reason,
step 12 load, replay). Per-scenario measurements, criteria and results: docs/reviews/4-07-restore-drill.md.
Scenario (c) (copies of different ages, D-10) is a manual procedure in that document.

Every scenario asserts export_keys_shred(dry_run) = 0 (as cp_failover) and that the oldest full PG copy is at
most 22 days old. The moments of the CLI steps are read from `operator_event` (`restore.run`), never taken from
the driver's clock. Replay scenarios compare journal event ids with ClickHouse event ids (FINAL): no loss, no
foreign event, no duplicate; each scenario counts only its own event prefix.

Files: restore_drill.py (this: arguments, guard, run, exit code), restore_drill_logic.py (pure helpers),
restore_drill_session.py (the stand). Tests: scripts/ci/tests/restore_drill_test.py; `--self-test` runs them.

Exit codes: 0 every automated assertion passed and no manual step is pending; 2 they passed, manual steps are
pending (listed, "не выполнено вручную"; steps.sh treats it as a pass of the step); 1 an assertion
failed;
3 refused before or instead of measuring (stand-identity guard, scenario plan, unmet precondition).

Stand identity guard, before ANY side effect (the drill stops host processes, recreates control-pg, sets role
passwords, truncates ClickHouse parts): STAND_PROJECT of <state>/services.env is metrilark-stand-<12 hex>, the state
dir is named restore-drill-full-* (run_on_stand names it from its label), and --stand-id equals STAND_ID there.

DECISIONS
  Stands: b and d both move the journal cursor and activation (step 12 before.rs matches_copy,
  refuse_after_replay), so d would meet b's leftovers. Each of a+b and d gets its own full stand
  (steps.sh runs two); asking for b and d together is refused with exit 3.
  Tearing: only the parts written after the overlap checkpoint, with the e2e's own queries
  (tests/e2e-golden/sql/torn_parts*.ch.sql); the worker refusal must carry reason unclean_rollback_helper_unavailable.
  Checkpoints: step 12 rollback and the worker need an ingest_checkpoint written >= 10 min before the newest
  (overlap_checkpoint.ch.sql). The e2e only runs long enough; the drill waits the same way (heartbeat events, a
  progress line every 30 s, at most 14 min) and exits 3 if it never appears. Nothing is faked.

NEVER EXECUTED: the stand part was written from the code and the existing harnesses, not run.
Nothing printed carries a secret.

SOURCES (file:line on this branch; crates/cli/src/ and crates/ops/src/ abbreviated cli/, ops/)
  CLI grammar          cli/restore.rs:35-48, flags are `--name value` pairs :56-69, `run --step` :107-141:
                       step 1 --reason; 3a, 5a none; 5, 6, 10, 16 --started-at; 11a --started-at --mode;
                       step 12 --ch ID --started-at T [--phase before-replay|after-replay] and the five
                       --load-target/-port/-network/-image/-secrets together, never with after-replay
                       (cli/restore/ch_run/args.rs:36-102); 13 none, 14 --from --to --reason (ch_steps.rs)
  step 12 document     {phase, backup_id, started_at, complete, code, sub_steps[{name,status,..}]}
                       cli/restore/ch_run/report.rs:73-90; operator_event details {"step","result":doc+attempt},
                       pending rows have pending=true, complete=false: ops/restore/cp_failover/audit.rs:51-55, 339-376
  step 13 row          result {complete:true, done:{projects,updated,staging_floor}}
                       cli/restore/ch_steps.rs:20-26, 66-78
  verify document      {verified, checks[{check,outcome,code?,details?}], started_at} ops/restore/verify/mod.rs:123-187;
                       check 7 `ledger` is always unavailable ops/restore/verify/pending.rs:8
  operator_event       at, action='restore.run', details: migrations/postgres/202611130001_cp_schema.up.sql:349-357
  export_keys_shred    (dry_run boolean) bigint, session_user must be cp_failover:
                       migrations/postgres/202612160009_restore_bodies_a.up.sql:54-62
  CLI settings         METRILARK__FAILOVER_DB, RESTORE_DB, JOURNAL_FAILOVER_DB, CLICKHOUSE (admin), CLICKHOUSE_MAINT,
                       CLICKHOUSE_BUILDER, COLLECTOR_DB, JOURNAL_WORKER_DB, BACKUP_EVIDENCE/SOURCE:
                       cli/settings.rs:80-259,
                       354-369; step 12 loads them in cli/restore/ch_run/before.rs:31-41, after.rs:33-45
  stand                STAND_JOURNAL (light|full), *_PORT, SECRETS_DIR, BIN_DIR,
                       secrets clickhouse-admin/-maint/-builder,
                       control-pg-cp-collector, journal-worker-reader:
                       scripts/dev/stand_services.py:192, 295-330, 475-540;
                       stack.env METRILARK_LIVE_DEMO_PUBLIC_ID (staging_smoke.py:480),
                       _DEMO_PROJECT_ID (stand_restart.py:136);
                       post_event/journal_query staging_smoke.py:428-462; readiness stand_services.py:515-521
  tables               journal.event(project_id,event_id) migrations/journal/202611160001_journal_schema.up.sql:185-206;
                       journal.journal_cursor(seq,txid) :296-300; events_raw, events_raw_staging(project_id,event_id)
                       migrations/clickhouse/0001_analytics_tables.sql:5-56; project_id is uuid/UUID in both, the
                       stack.env TypeID prj_... goes through stand_levers.typeid_uuid
  unclean ClickHouse   system.detached_parts `broken*` in events_raw/events_raw_staging/quarantine:
                       crates/processing/src/startup.rs:67-75; tearing: tests/e2e-golden/faults_runtime.rs:500-540
  worker refusal       log code=processing_startup_refused: crates/worker/src/main.rs:495-520, parsed as
                       staging_smoke.py:248-259; a refused start exits before /readyz: stack_processes.py:215-249
  pgBackRest, copies   scripts/ci/stand_pg_backup_checks.py:78-93, 120-160, 233-281 (archive_timeout=60s:
                       deploy/local-staging/control-pg-start.sh:56); sidecar and scratch ClickHouse:
                       scripts/ci/stand_backup_checks.py:261-400

ASSUMPTIONS (cannot be read from the repo)
  1. That truncating the data files of the raw parts newer than the overlap checkpoint and restarting the stand's
     ClickHouse detaches them as `broken*` (the e2e does it); the drill checks system.detached_parts and exits 3 if not.
  2. That `pg_ctl` of the PITR directory on port 5445 inside control-pg starts without the stand's hba_file.
  3. That the worker writes a checkpoint while events keep arriving, so the heartbeat reaches 10 min of history.
  4. That the S7 helper's `docker exec ... psql -c "ALTER ROLE ..."` (outside this ticket) is acceptable for the
     temporary cp_failover password of a local stand: it shows in that child's argv until the role is cleared.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
import subprocess
import sys
import unittest
from collections.abc import Sequence
from pathlib import Path
from types import ModuleType

HERE = Path(__file__).resolve().parent


def load_module_by_path(name: str, path: Path) -> ModuleType:
    """`python3 -I` puts no script directory on sys.path: siblings and stand scripts load by path."""
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        if spec is None or spec.loader is None:
            raise RuntimeError(f"Cannot load {path}")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


def load_module(name: str) -> ModuleType:
    return load_module_by_path(name, HERE / f"{name}.py")


LOGIC = load_module("restore_drill_logic")


def parse_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--self-test", action="store_true", help="the offline unit tests, no Docker")
    parser.add_argument("--state-dir", type=Path)
    parser.add_argument("--stand-id", help="STAND_ID of the state dir: the drill refuses any other stand")
    parser.add_argument("--scenario", action="append", choices=LOGIC.SCENARIO_IDS, dest="scenarios")
    parser.add_argument("--report-json", type=Path)
    parser.add_argument("--report-md", type=Path)
    args = parser.parse_args(argv)
    if not args.self_test and (args.state_dir is None or args.stand_id is None):
        parser.error("--state-dir and --stand-id are required unless --self-test")
    return args


def refuse(problems: Sequence[str]) -> int:
    for problem in problems:
        print(f"restore-drill: refused: {problem}", file=sys.stderr)
    return LOGIC.EXIT_REFUSED


def read_stand_services(state_dir: Path) -> dict[str, str]:
    """services.env of the state dir, read with the stand's own parser; {} if there is none."""
    path = state_dir / "services.env"
    if not path.is_file():
        return {}
    services = load_module_by_path("metrilark_stand_services", HERE.parent / "dev/stand_services.py")
    return dict(services.read_services(path))


def run_live(args: argparse.Namespace) -> int:
    scenarios = LOGIC.plan_scenarios(args.scenarios)
    state_dir = args.state_dir.resolve()
    try:
        services = read_stand_services(state_dir)
    except (OSError, RuntimeError) as error:
        return refuse([f"services.env of the state dir is unreadable: {error}"])
    if problems := LOGIC.plan_problems(scenarios) + LOGIC.guard_problems(state_dir, services, args.stand_id):
        return refuse(problems)
    session_module = load_module("restore_drill_session")
    results: list[dict[str, object]] = []
    with session_module.Session(state_dir) as session:
        for scenario in scenarios:
            try:
                results.append(session_module.run_scenario(session, scenario))
            except (OSError, RuntimeError, ValueError, KeyError, subprocess.SubprocessError) as error:
                results.append({"scenario": scenario.id, "fields": {}, "manual": list(scenario.manual),
                                "problems": [LOGIC.describe_error(error)]})
    return report(args, results)


def report(args: argparse.Namespace, results: list[dict[str, object]]) -> int:
    text = LOGIC.render_report(results)
    print(text)
    if args.report_md:
        args.report_md.write_text(text)
    if args.report_json:
        args.report_json.write_text(json.dumps(results, indent=2, default=str))
    code = LOGIC.exit_code(results)
    manual = [f"({item['scenario']}) {step}" for item in results for step in item["manual"]]  # type: ignore[union-attr]
    failed = [str(item["scenario"]) for item in results if item["problems"]]
    print(f"restore-drill: exit {code}; failed {', '.join(failed) or 'none'}")
    if code == LOGIC.EXIT_MANUAL:
        print("restore-drill: MANUAL STEPS PENDING (не выполнено вручную):\n  " + "\n  ".join(manual))
    return code


def self_test() -> int:
    """The offline unit tests of this drill. The variable keeps the test that runs this script from recursing."""
    os.environ["RESTORE_DRILL_SELF_TEST"] = "1"
    suite = unittest.defaultTestLoader.discover(str(HERE / "tests"), pattern="restore_drill_test.py")
    result = unittest.TextTestRunner(verbosity=0).run(suite)
    print(f"restore-drill self-test: {'passed' if result.wasSuccessful() else 'failed'}")
    return 0 if result.wasSuccessful() else 1


def main(argv: Sequence[str]) -> int:
    args = parse_args(argv)
    return self_test() if args.self_test else run_live(args)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
