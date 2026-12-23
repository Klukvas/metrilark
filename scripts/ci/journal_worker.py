"""3-02 S1 SQL-level checks on real journal PostgreSQL (registered in journal_schema.py).

Actual LOGIN allowlist matrix of worker_reader, down/up of migration
202612070001, and the two-node LSN probe for standby_flush_lsn. The processing
cycle stays out of the worker binary until S5.
"""
from __future__ import annotations

import re
import subprocess
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/journal/202612070001_journal_worker_reader"
# S5 grant on top of the S1 allowlist; undone before S1, reapplied after it.
BUDGET = ROOT / "migrations/journal/202612071001_worker_budget_snapshot"
WORKER = "worker_reader"
COMMIT = ("journal.commit_processing(uuid,uuid,integer,xid8,bigint,xid8,bigint,"
          "timestamptz,timestamptz,bigint,xid8,uuid,jsonb)")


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
    code, error = outcome(pg, WORKER, f"BEGIN; {sql}; ROLLBACK")
    assert code == 0 or "ERROR" in error, error
    return code != 0 and "permission denied" in error


def commit_without_lock(pg: Any) -> None:
    """Quick smoke: commit_processing without the processing leader lock is refused."""
    # Required args non-NULL so the helper reaches the leader-lock gate (before exposure).
    # Call by name, not GRANT identity signature (types belong in ON FUNCTION …).
    sql = (
        "SELECT journal.commit_processing("
        "'10000000-0000-0000-0000-000000000001'::uuid,"
        "'20000000-0000-0000-0000-000000000001'::uuid,"
        "1,NULL::xid8,NULL::bigint,NULL::xid8,NULL::bigint,"
        "NULL::timestamptz,NULL::timestamptz,0::bigint,'1'::xid8,"
        "'30000000-0000-0000-0000-000000000001'::uuid,'{}'::jsonb)"
    )
    code, error = outcome(pg, WORKER, sql)
    assert code != 0 and "leader lock is not held" in error, error
    print("journal-worker: commit_processing without leader lock refused PASS", flush=True)


def sessions(pg: Any, policy: dict[str, Any]) -> tuple[int, int]:
    """Every table right and every granted/denied column of the actual LOGIN."""
    assert pg.run("SELECT session_user, current_setting('synchronous_commit'), current_setting('row_security')", WORKER) == f"{WORKER}\tlocal\toff"
    granted = policy["table_grants"][WORKER]
    allowed = refused = 0
    for table in sorted(policy["tables"]):
        columns = pg.run(f"SELECT attname FROM pg_attribute WHERE attrelid = 'journal.{table}'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum").splitlines()
        for right in ("SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"):
            expected = right in granted.get(table, [])
            assert denied(pg, statements(table, columns, right)) != expected, (table, right, expected)
            allowed, refused = allowed + expected, refused + (not expected)
        for column in columns:
            readable = "SELECT" in granted.get(table, [])
            assert denied(pg, f'SELECT "{column}" FROM journal.{table} LIMIT 0') != readable, (table, column, readable)
            allowed, refused = allowed + readable, refused + (not readable)
    for sql in ("SELECT nextval('journal.event_seq')", "SET ROLE journal_owner",
                "CREATE TEMP TABLE worker_escape (x integer)", "CREATE TABLE journal.worker_escape (x integer)",
                "SELECT * FROM journal.quota_usage_hourly(now(), now())",
                "SELECT pg_catalog.pg_advisory_lock(10601, 1)",
                "SELECT * FROM pg_catalog.pg_ls_waldir()"):
        assert denied(pg, sql), sql
        refused += 1
    # EXECUTE of the three helpers is granted; bodies may still refuse NULL args.
    for call in ("SELECT journal.standby_flush_lsn()", "SELECT journal.processing_leader_try()"):
        code, error = outcome(pg, WORKER, call)
        assert code == 0, (call, error)
        allowed += 1
    code, error = outcome(pg, WORKER, f"SELECT {COMMIT}(NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL)")
    assert code != 0 and "permission denied" not in error, error
    allowed += 1
    return allowed, refused


def run_file(pg: Any, path: Path) -> None:
    pg.run("BEGIN;\n" + path.read_text() + "\nCOMMIT;")


def down_up(pg: Any, acl: Any) -> None:
    """Downs in reverse order (S5 budget, then S1) leave worker_reader no rights; ups restore the exact policy."""
    run_file(pg, BUDGET.with_suffix(".down.sql"))
    run_file(pg, MIGRATION.with_suffix(".down.sql"))
    try:
        assert pg.run(f"SELECT rolcanlogin FROM pg_roles WHERE rolname = '{WORKER}'") == "f"
        assert pg.run(f"SELECT has_database_privilege('{WORKER}', current_database(), 'CONNECT') OR has_schema_privilege('{WORKER}', 'journal', 'USAGE')") == "f"
        rights = pg.run(
            f"SELECT count(*) FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid "
            f"CROSS JOIN unnest(ARRAY['SELECT','INSERT','UPDATE']) p "
            f"WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind IN ('r','p') AND a.attnum > 0 "
            f"AND has_column_privilege('{WORKER}', c.oid, a.attnum, p)")
        assert rights == "0", f"down left worker_reader column/table rights: {rights}"
        for oid in (COMMIT, "journal.standby_flush_lsn()", "journal.processing_leader_try()"):
            assert WORKER not in pg.run(
                f"SELECT COALESCE(proacl::text, '') FROM pg_proc WHERE oid = '{oid}'::regprocedure"), oid
    finally:
        run_file(pg, MIGRATION.with_suffix(".up.sql"))
        run_file(pg, BUDGET.with_suffix(".up.sql"))
    acl.check(pg)


def worker_lsn(nodes: Any, *, database: str = "journal_e3") -> str:
    """E1 on the two-node fixture: worker_reader sees sync LSN, then NULL when standby stops."""
    from importlib.util import module_from_spec, spec_from_file_location

    spec = spec_from_file_location("journal_e3", Path(__file__).with_name("journal_e3.py"))
    assert spec and spec.loader
    e3 = module_from_spec(spec)
    spec.loader.exec_module(e3)

    def run_as(role: str, sql: str) -> str:
        result = subprocess.run(
            ["docker", "exec", "-i", nodes.primary, "psql", "-X", "-q", "-h", "127.0.0.1",
             "-U", role, "-d", database, "-v", "ON_ERROR_STOP=1", "-A", "-t"],
            input=sql, text=True, capture_output=True, timeout=30)
        if result.returncode:
            raise RuntimeError(f"worker LSN SQL failed as {role}: {result.stderr.strip()[:600]}")
        return result.stdout.strip()

    live = run_as(WORKER, "SELECT journal.standby_flush_lsn()::text")
    assert re.fullmatch(r"[0-9A-F]+/[0-9A-F]+", live), live
    # Stop the standby: sync streaming ends and the helper must return NULL.
    e3.docker("stop", "-t", "2", nodes.standby)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        value = run_as(WORKER, "SELECT journal.standby_flush_lsn() IS NULL")
        if value == "t":
            break
        time.sleep(0.3)
    else:
        raise RuntimeError("standby_flush_lsn did not become NULL after standby stop")
    # Restart for callers that continue on the same fixture (journal-live E3).
    e3.docker("start", nodes.standby)
    e3.wait(lambda: nodes.psql(
        "SELECT count(*) FROM pg_stat_replication WHERE application_name = 'journal_standby' AND state = 'streaming'",
        "postgres") == "1", "standby streaming after worker LSN probe")
    e3.wait(lambda: nodes.psql(
        "SELECT count(*) FROM pg_stat_replication WHERE sync_state = 'sync' AND state = 'streaming'",
        "postgres") == "1", "standby synchronous after worker LSN probe")
    restored = run_as(WORKER, "SELECT journal.standby_flush_lsn() IS NOT NULL")
    assert restored == "t", restored
    return live


def run(source: Any, acl: Any) -> str:
    policy = acl.load()
    roundtrip = source.clone("journal_worker_down_up")
    down_up(roundtrip, acl)
    clone = source.clone("journal_worker_runtime")
    allowed, refused = sessions(clone, policy)
    summary = (f"journal-worker: down/up exact; worker_reader actual LOGIN {allowed} allowed/{refused} denied; "
               f"EXECUTE standby_flush_lsn/processing_leader_try/commit_processing; "
               f"direct cursor/H/event DML, keys, seq, TEMP/CREATE, advisory lock denied PASS")
    print(summary, flush=True)
    return summary
