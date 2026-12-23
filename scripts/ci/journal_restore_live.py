"""4-07 S12/S23b restore tests on real journal PostgreSQL (registered in journal_schema.py, journal-live).

Runs, each on its own disposable clone of the migrated journal-schema database
(bootstrapped as a deployment does, trust auth as the actual LOGIN roles):
- `restore_cursor_rollback_live` as `failover`;
- `restore_verify_live` as `failover` and `journal_maint`, with a throwaway
  ClickHouse whose logins share one secret (the fixture logs in as metrilark,
  worker and builder with one password and truncates the core tables, so the
  compose ClickHouse is not usable), migrated by `metrilark migrate-clickhouse`;
- the two journal cases of `rebase_live` with an owned control-plane
  PostgreSQL (journal-live starts no compose services); the reservation case
  on a clone named `metrilark_readback_fixture` after `reservation.sql`.
The exact list of ignored tests of each binary and `N passed; 0 failed;
0 ignored` per run are required; nothing is skipped.
"""
from __future__ import annotations

import importlib.util
import os
import re
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path
from types import ModuleType
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
CARGO = ["cargo", "test", "--locked", "-p", "metrilark-ops", "--test"]
LOGINS = ("failover", "journal_maint")
ROLLBACK_TESTS = (
    "restore_cursor_rollback_cannot_manufacture_replay_evidence",
    "restore_cursor_rollback_cannot_overwrite_an_intervening_cursor_change",
    "restore_cursor_rollback_ignores_the_live_watermark",
    "restore_cursor_rollback_refuses_while_another_session_leads",
    "restore_cursor_rollback_refuses_while_cleanup_holds_a_staged_hour",
    "restore_cursor_rollback_refuses_without_the_maintenance_pause",
    "restore_cursor_rollback_stays_inside_the_granted_columns",
    "restore_cursor_rollback_under_the_failover_login",
)
VERIFY_TESTS = (
    "agg_day::restore_verify_agg_day_fails_a_closed_day_the_builder_never_stored",
    "agg_day::restore_verify_agg_day_leaves_days_below_the_raw_floor_out",
    "agg_day::restore_verify_agg_day_names_a_day_that_differs_from_raw",
    "agg_day::restore_verify_agg_day_passes_on_a_built_day",
    "canary::canary_finds_a_missing_minute_and_excludes_another_project",
    "epochs::restore_verify_epochs_fail_when_the_stores_name_different_epochs",
    "epochs::restore_verify_epochs_fail_without_a_checkpoint_or_a_ledger_cursor",
    "epochs::restore_verify_epochs_read_the_newest_checkpoint_of_the_stream",
    "frozen_digest::restore_verify_frozen_digest_passes_when_clickhouse_still_matches",
    "frozen_digest::restore_verify_frozen_digest_shows_a_store_from_another_moment",
    "registry_rows::restore_verify_registry_rows_are_unavailable_while_the_cleanup_key_is_held",
    "registry_rows::restore_verify_registry_rows_fail_on_rows_that_came_back_with_the_copy",
    "registry_rows::restore_verify_registry_rows_pass_when_every_store_is_empty",
)
REBASE_JOURNAL = "restore_entrypoint_mirrors_the_rebased_cursor_on_journal"
REBASE_RESERVATION = "reservation::step8_rechecks_the_pending_lineage_and_readback_before_publish"
# The other two ignored rebase_live tests need only the compose control plane
# and run in `integration`; they are listed so a rename is still caught here.
REBASE_LISTED = (
    REBASE_JOURNAL,
    REBASE_RESERVATION,
    "restore_entrypoint_rebases_ledger_under_cp_failover",
    "restore_entrypoint_refusals_leave_the_cursor",
)
READBACK_DATABASE = "metrilark_readback_fixture"
RESERVATION_SQL = ROOT / "crates/ops/tests/rebase_live/reservation.sql"
EXPECTED_TESTS = (*ROLLBACK_TESTS, *VERIFY_TESTS, REBASE_JOURNAL, REBASE_RESERVATION)
EXPECTED_COUNT = len(EXPECTED_TESTS)


def summary_line(count: int) -> re.Pattern[str]:
    return re.compile(rf"test result: ok\. {count} passed; 0 failed; 0 ignored;")


def parse_listing(stdout: str) -> set[str]:
    return {line.removesuffix(": test") for line in stdout.splitlines() if line.endswith(": test")}


def check_listing(binary: str, listed: set[str], expected: tuple[str, ...]) -> None:
    if listed != set(expected):
        raise AssertionError(f"journal-restore-live: {binary} tests differ: "
                             f"missing={sorted(set(expected) - listed)} extra={sorted(listed - set(expected))}")


def check_passed(label: str, count: int, returncode: int, stdout: str) -> None:
    if returncode or not summary_line(count).search(stdout):
        raise AssertionError(f"journal-restore-live: {label} failed or ran other than {count} tests: exit={returncode}")


def base_environment() -> dict[str, str]:
    env = os.environ.copy()
    env["SQLX_OFFLINE"] = "true"
    env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
    # rustup and cargo must resolve inside the journal-schema subprocess.
    preferred = ["/opt/homebrew/opt/rustup/bin", str(Path.home() / ".cargo" / "bin")]
    toolchains = sorted((Path.home() / ".rustup" / "toolchains").glob("*/bin"))
    env["PATH"] = os.pathsep.join(preferred + [str(path) for path in toolchains] + [env.get("PATH", "")])
    return env


def journal_urls(port: int, database: str) -> dict[str, str]:
    base = f"127.0.0.1:{port}/{database}"
    return {
        "METRILARK_S23B_JOURNAL_ADMIN_URL": f"postgres://postgres@{base}",
        "METRILARK_S23B_JOURNAL_FAILOVER_URL": f"postgres://failover@{base}",
        "METRILARK_S23B_JOURNAL_MAINT_URL": f"postgres://journal_maint@{base}",
    }


def clickhouse_urls(clickhouse: dict[str, str]) -> dict[str, str]:
    return {"METRILARK_S23B_CH_URL": clickhouse["METRILARK__CLICKHOUSE__URL"],
            "METRILARK_S23B_CH_PASSWORD": clickhouse["METRILARK__CLICKHOUSE__PASSWORD"]}


def control_plane_env(port: int) -> dict[str, str]:
    """The owned control-plane cluster for the shared billing fixture (trust auth: any password)."""
    return {f"METRILARK__CONTROL_DB__{key}": value for key, value in {
        "HOST": "127.0.0.1", "PORT": str(port), "USER": "postgres", "DATABASE": "metrilark",
        "PASSWORD": "throwaway-ci"}.items()}


def cargo(arguments: list[str], env: dict[str, str]) -> subprocess.CompletedProcess[str]:
    result = subprocess.run([*CARGO, *arguments], cwd=ROOT, env=env, text=True, capture_output=True, timeout=1800)
    sys.stdout.write(result.stdout[-8000:])
    sys.stderr.write(result.stderr[-4000:])
    return result


def listed(binary: str, env: dict[str, str]) -> set[str]:
    result = subprocess.run([*CARGO, binary, "--", "--ignored", "--list"], cwd=ROOT, env=env, text=True,
                            capture_output=True, timeout=1800)
    assert result.returncode == 0, f"journal-restore-live: {binary} --list failed: {result.stderr[-4000:]}"
    return parse_listing(result.stdout)


def migrate_clickhouse(clickhouse: dict[str, str]) -> None:
    result = subprocess.run([str(ROOT / "target/debug/metrilark"), "migrate-clickhouse"], cwd=ROOT,
                            env={**os.environ, **clickhouse}, text=True, capture_output=True, timeout=180)
    if (result.returncode, result.stdout) != (0, "clickhouse migrations applied\n"):
        raise RuntimeError(f"journal-restore-live: migrate-clickhouse failed: {result.stderr.strip()[-2000:]}")


def bootstrapped(db: Any) -> None:
    """One active generation-1 dataset and no lineage, as a deployment has after `bootstrap_dataset()`.

    The caller clones a journal no other suite has touched yet (journal_schema.py
    runs this suite first); a clone that is not in that state fails here, by name."""
    if db.run("SELECT count(*) FROM journal.journal_meta") == "0":
        db.run("SELECT journal.bootstrap_dataset()")
    state = db.run("SELECT (SELECT count(*) FROM journal.journal_meta) || ',' || "
                   "(SELECT count(*) FROM journal.journal_meta WHERE generation = 1 AND phase = 'active') || ',' || "
                   "(SELECT count(*) FROM journal.generation_lineage)")
    assert state == "1,1,0", f"{db.name}: expected one active generation-1 dataset and no lineage, got {state}"


def on_clone(pg: Any, name: str, body: Callable[[Any], None]) -> None:
    db = pg.clone(name)
    try:
        bootstrapped(db)
        body(db)
    finally:
        pg.cluster.run(f'DROP DATABASE "{db.name}" WITH (FORCE)')
        pg.harness_databases.discard(db.name)


def run_binary(binary: str, expected: tuple[str, ...], env: dict[str, str]) -> int:
    check_listing(binary, listed(binary, env), expected)
    # The cases share singletons (cursor, pause, leader key, ClickHouse tables): one at a time.
    result = cargo([binary, "--", "--ignored", "--test-threads=1"], env)
    check_passed(binary, len(expected), result.returncode, result.stdout)
    return len(expected)


def run_one(name: str, env: dict[str, str]) -> int:
    result = cargo(["rebase_live", name, "--", "--ignored", "--exact", "--nocapture"], env)
    check_passed(name, 1, result.returncode, result.stdout)
    return 1


def sibling(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run(pg: Any, clickhouse: dict[str, str]) -> int:
    """`clickhouse`: env of journal_schema.e2e_clickhouse(one_secret=True)."""
    for role in LOGINS:
        assert pg.run(f"SELECT rolcanlogin FROM pg_roles WHERE rolname = '{role}'") == "t", f"{role} must be a product LOGIN"
    migrate_clickhouse(clickhouse)
    base = base_environment()
    passed = 0

    def rollback(db: Any) -> None:
        nonlocal passed
        passed += run_binary("restore_cursor_rollback_live", ROLLBACK_TESTS,
                             {**base, **journal_urls(pg.cluster.port, db.name)})

    def verify(db: Any) -> None:
        nonlocal passed
        passed += run_binary("restore_verify_live", VERIFY_TESTS,
                             {**base, **journal_urls(pg.cluster.port, db.name), **clickhouse_urls(clickhouse)})

    on_clone(pg, "journal_restore_rollback", rollback)
    on_clone(pg, "journal_restore_verify", verify)
    with sibling("cp_postgres").Postgres() as control:
        cp = control_plane_env(control.port)

        def rebase_env(db: Any) -> dict[str, str]:
            return {**base, **cp, "METRILARK_E3_ADMIN_URL": f"postgres://postgres@127.0.0.1:{pg.cluster.port}/{db.name}"}

        def journal(db: Any) -> None:
            nonlocal passed
            check_listing("rebase_live", listed("rebase_live", rebase_env(db)), REBASE_LISTED)
            passed += run_one(REBASE_JOURNAL, rebase_env(db))

        def reservation(db: Any) -> None:
            nonlocal passed
            db.run(RESERVATION_SQL.read_text())
            passed += run_one(REBASE_RESERVATION, rebase_env(db))

        on_clone(pg, "journal_restore_rebase", journal)
        on_clone(pg, READBACK_DATABASE, reservation)
    print(f"journal-restore-live: cursor rollback {len(ROLLBACK_TESTS)}, verify store reads {len(VERIFY_TESTS)}, "
          f"rebase journal mirror + step 8 reservation 2 as failover/journal_maint, {passed} PASS", flush=True)
    return passed
