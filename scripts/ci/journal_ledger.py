"""3-03 S1 SQL-level checks on real journal PostgreSQL (registered in journal_schema.py).

Actual LOGIN allowlist matrix of ledger_journal, down/up of migration
202612080100, EXECUTE of quota_usage_hourly, and S3 E3 Rust cycle_live on a
disposable journal clone plus owned control-plane PostgreSQL.
"""
from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
from pathlib import Path
from types import ModuleType
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/journal/202612080100_journal_ledger_journal"
# 4-07 S4 grants failover EXECUTE on the same quota_usage_hourly. A down/up of
# 202612080100 alone appends ledger_journal after failover in the raw proacl,
# which the exact ACL audit rejects; a real rollback undoes the later grant
# first, newest first (same rule as cp_restore_schema LATER_GRANT_MIGRATIONS).
LATER_GRANT_MIGRATIONS = (
    ROOT / "migrations/journal/202612160002_journal_failover_login",
)
LEDGER = "ledger_journal"
HOURLY = "journal.quota_usage_hourly(timestamp with time zone, timestamp with time zone, uuid)"
EVENT_COLUMNS = (
    "txid", "seq", "accepted_at", "organization_id", "project_id", "environment_id",
    "env_kind", "source_class", "bill_class", "tariff_rules_version",
)
CYCLE_LIVE_TESTS = (
    "bootstrap::cursor_bootstrap_from_journal_receipt_starts_the_ledger",
    "bootstrap::cursor_bootstrap_refuses_other_epochs_and_foreign_callers",
    "lag_after_cp_downtime_catches_full_tail",
    "batch_over_limit_matches_single_pass_total",
    "replay_of_same_tail_does_not_change_usage",
    "foreign_epoch_stops_without_cp_dml",
    "late_row_into_sealed_hour_writes_adjustment",
    "mirror_writes_only_after_commit_and_purges_old_history",
    "hourly_invalid_interval_maps_to_invalid_interval",
    "window_close_insert_path",
    "reconcile_job_pass_and_window_close",
    "expire_step_monthly_live",
)
CONTROL_DATABASE = "metrilark_ledger_cycle"


def sibling(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules.setdefault(name, module)
    spec.loader.exec_module(module)
    return module
FOREIGN_ROLES = ("ingest_writer", "journal_guard", "worker_reader", "budget_sampler")


def outcome(pg: Any, role: str, sql: str) -> tuple[int, str]:
    result = subprocess.run(pg.cluster.command(role, pg.name), input=sql, text=True, capture_output=True, timeout=35)
    return result.returncode, result.stderr


def statements(table: str, columns: list[str], right: str) -> str:
    return {
        "SELECT": f"SELECT * FROM journal.{table} LIMIT 0",
        "INSERT": f"INSERT INTO journal.{table} DEFAULT VALUES",
        "UPDATE": f'UPDATE journal.{table} SET "{columns[-1]}" = NULL WHERE false',
        "DELETE": f"DELETE FROM journal.{table} WHERE false",
        "TRUNCATE": f"TRUNCATE journal.{table}",
    }[right]


def denied(pg: Any, sql: str) -> bool:
    code, error = outcome(pg, LEDGER, f"BEGIN; {sql}; ROLLBACK")
    assert code == 0 or "ERROR" in error, error
    return code != 0 and "permission denied" in error


def sessions(pg: Any, policy: dict[str, Any]) -> tuple[int, int]:
    """Every table right and every granted/denied column of the actual LOGIN."""
    assert pg.run(
        "SELECT session_user, current_setting('synchronous_commit'), current_setting('row_security')",
        LEDGER,
    ) == f"{LEDGER}\tlocal\toff"
    granted = policy["table_grants"][LEDGER]
    columns_policy = policy["column_grants"][LEDGER]
    allowed = refused = 0
    for table in sorted(policy["tables"]):
        columns = pg.run(
            f"SELECT attname FROM pg_attribute WHERE attrelid = 'journal.{table}'::regclass "
            f"AND attnum > 0 AND NOT attisdropped ORDER BY attnum"
        ).splitlines()
        for right in ("SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"):
            expected = right in granted.get(table, [])
            assert denied(pg, statements(table, columns, right)) != expected, (table, right, expected)
            allowed, refused = allowed + expected, refused + (not expected)
        for column in columns:
            readable = (
                "SELECT" in granted.get(table, [])
                or column in columns_policy.get(table, {}).get("SELECT", [])
            )
            assert denied(pg, f'SELECT "{column}" FROM journal.{table} LIMIT 0') != readable, (
                table, column, readable,
            )
            allowed, refused = allowed + readable, refused + (not readable)
    for sql in (
        "SELECT nextval('journal.event_seq')",
        "SET ROLE journal_owner",
        "CREATE TEMP TABLE ledger_escape (x integer)",
        "CREATE TABLE journal.ledger_escape (x integer)",
        "SELECT journal.standby_flush_lsn()",
        "SELECT journal.processing_leader_try()",
        "SELECT * FROM pg_catalog.pg_ls_waldir()",
    ):
        assert denied(pg, sql), sql
        refused += 1
    # EXECUTE is granted; the body may return Unavailable for the current hour.
    code, error = outcome(
        pg, LEDGER,
        "SELECT evidence_kind FROM journal.quota_usage_hourly("
        "date_trunc('hour', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' - interval '2 hours',"
        "date_trunc('hour', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' - interval '1 hour') "
        "LIMIT 1",
    )
    assert code == 0, error
    allowed += 1
    for role in FOREIGN_ROLES:
        code, error = outcome(
            pg, role,
            "SELECT * FROM journal.quota_usage_hourly("
            "date_trunc('hour', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' - interval '2 hours',"
            "date_trunc('hour', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' - interval '1 hour')",
        )
        assert code != 0 and "permission denied for function" in error, (role, error)
        refused += 1
    # Allowed event columns are exactly the §12 list; payload stays closed above.
    assert set(columns_policy["event"]["SELECT"]) == set(EVENT_COLUMNS)
    return allowed, refused


def run_file(pg: Any, path: Path) -> None:
    pg.run("BEGIN;\n" + path.read_text() + "\nCOMMIT;")


def down_up(pg: Any, acl: Any) -> None:
    """Down removes exactly the S1 allowlist; up restores the exact policy."""
    for migration in LATER_GRANT_MIGRATIONS:
        run_file(pg, migration.with_suffix(".down.sql"))
    run_file(pg, MIGRATION.with_suffix(".down.sql"))
    try:
        assert pg.run(f"SELECT rolcanlogin FROM pg_roles WHERE rolname = '{LEDGER}'") == "f"
        assert pg.run(
            f"SELECT has_database_privilege('{LEDGER}', current_database(), 'CONNECT') "
            f"OR has_schema_privilege('{LEDGER}', 'journal', 'USAGE')"
        ) == "f"
        rights = pg.run(
            f"SELECT count(*) FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid "
            f"CROSS JOIN unnest(ARRAY['SELECT','INSERT','UPDATE']) p "
            f"WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind IN ('r','p') "
            f"AND a.attnum > 0 AND has_column_privilege('{LEDGER}', c.oid, a.attnum, p)"
        )
        assert rights == "0", f"down left ledger_journal column/table rights: {rights}"
        # DELETE has no column form (has_column_privilege rejects it): check it per table.
        deletes = pg.run(
            f"SELECT count(*) FROM pg_class c "
            f"WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind IN ('r','p') "
            f"AND has_table_privilege('{LEDGER}', c.oid, 'DELETE')"
        )
        assert deletes == "0", f"down left ledger_journal DELETE rights: {deletes}"
        assert LEDGER not in pg.run(
            f"SELECT COALESCE(proacl::text, '') FROM pg_proc WHERE oid = '{HOURLY}'::regprocedure"
        ), HOURLY
    finally:
        run_file(pg, MIGRATION.with_suffix(".up.sql"))
        for migration in reversed(LATER_GRANT_MIGRATIONS):
            run_file(pg, migration.with_suffix(".up.sql"))
    acl.check(pg)


def control_plane() -> Any:
    """Owned PostgreSQL with every control-plane migration (same shape as ingest_real_path)."""
    cluster = sibling("cp_postgres").Postgres()
    cluster.__enter__()
    try:
        cluster.run(f"CREATE DATABASE {CONTROL_DATABASE}")
        for migration in sorted((ROOT / "migrations/postgres").glob("*.up.sql")):
            subprocess.run(
                cluster.command(database=CONTROL_DATABASE) + ["-1"],
                input=migration.read_text(),
                text=True,
                check=True,
                capture_output=True,
                timeout=120,
            )
    except BaseException:
        cluster.close()
        raise
    return cluster


def run_cycle_live(pg: Any) -> None:
    """Full Rust ledger run_once on disposable journal + owned CP (E3 / ADR-0004)."""
    # Product LOGIN from 3-03 S1 — processing cas80 must not leave this NOLOGIN.
    assert pg.run(f"SELECT rolcanlogin FROM pg_roles WHERE rolname = '{LEDGER}'") == "t", (
        "ledger_journal must stay LOGIN after journal_processing (not FUTURE_ROLES NOLOGIN)"
    )
    cluster = control_plane()
    try:
        env = os.environ.copy()
        env["METRILARK_LEDGER_CYCLE_JOURNAL_HOST"] = "127.0.0.1"
        env["METRILARK_LEDGER_CYCLE_JOURNAL_PORT"] = str(pg.cluster.port)
        env["METRILARK_LEDGER_CYCLE_CONTROL_HOST"] = "127.0.0.1"
        env["METRILARK_LEDGER_CYCLE_CONTROL_PORT"] = str(cluster.port)
        env["METRILARK_LEDGER_CYCLE_CONTROL_DATABASE"] = CONTROL_DATABASE
        env["SQLX_OFFLINE"] = "true"
        env.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
        # Match ticket PATH: rustup + cargo must resolve inside journal-schema.
        preferred = [
            "/opt/homebrew/opt/rustup/bin",
            str(Path.home() / ".cargo" / "bin"),
        ]
        cargo_home = Path.home() / ".rustup" / "toolchains"
        toolchain_bins = sorted(cargo_home.glob("*/bin"))
        env["PATH"] = os.pathsep.join(
            preferred + [str(p) for p in toolchain_bins] + [env.get("PATH", "")]
        )
        for name in CYCLE_LIVE_TESTS:
            # Fresh journal clone per test so event tails do not accumulate.
            db = pg.clone(f"journal_ledger_{name.rsplit('::', 1)[-1][:40]}")
            env["METRILARK_LEDGER_CYCLE_JOURNAL_DATABASE"] = db.name
            try:
                cmd = [
                    "cargo",
                    "test",
                    "-p",
                    "metrilark-metering",
                    "--test",
                    "cycle_live",
                    "--locked",
                    name,
                    "--",
                    "--ignored",
                    "--exact",
                    "--nocapture",
                ]
                result = subprocess.run(
                    cmd, cwd=ROOT, env=env, text=True, capture_output=True, timeout=600
                )
                sys.stdout.write(result.stdout[-8000:])
                sys.stderr.write(result.stderr[-4000:])
                assert result.returncode == 0, f"{name} failed: exit={result.returncode}"
            finally:
                pg.cluster.run(f'DROP DATABASE "{db.name}" WITH (FORCE)')
                pg.harness_databases.discard(db.name)
    finally:
        cluster.close()
    print(
        "journal-ledger: Rust cycle_live E3/E5 (cursor bootstrap/lag/batch/replay/epoch/late/mirror/hourly22P02) PASS",
        flush=True,
    )


def ready_base(source: Any) -> Any:
    """cycle_live reads journal_meta and the bottom ledger_position of a bootstrapped journal.
    journal-schema gets that state from journal_processing on its own database; journal-live
    hands over a fresh migrated one, so the full path makes the same ready() state on a clone."""
    base = source.clone("journal_ledger_cycle_base")
    sibling("journal_e2_highwater").ready(base)
    return base


def run(source: Any, acl: Any) -> str:
    policy = acl.load()
    roundtrip = source.clone("journal_ledger_down_up")
    down_up(roundtrip, acl)
    clone = source.clone("journal_ledger_runtime")
    allowed, refused = sessions(clone, policy)
    base = ready_base(source)
    try:
        run_cycle_live(base)
    finally:
        source.cluster.run(f'DROP DATABASE "{base.name}" WITH (FORCE)')
        source.harness_databases.discard(base.name)
    summary = (
        f"journal-ledger: down/up exact; ledger_journal actual LOGIN {allowed} allowed/"
        f"{refused} denied; EXECUTE quota_usage_hourly; payload/keys/seq/TEMP/CREATE/"
        f"foreign EXECUTE denied; cycle_live E3 PASS"
    )
    print(summary, flush=True)
    return summary
