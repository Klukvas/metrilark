"""4-07 S4 failover on real journal PostgreSQL (registered in journal_schema.py).

Runs as the actual LOGIN role failover on clones of the migrated journal-schema
database: the grants behave as the policy says (allowed statements succeed,
everything else is refused by the ACL), failover belongs to no role, and the
processing leader key (10601, 1) is shared with worker_reader through two
functions that exclude each other (D-3, K-11). The installer of reserve_generation belongs to the NOLOGIN
journal_installer, which journal_maint cannot change (K-12).
"""
from __future__ import annotations

from pathlib import Path
import subprocess
import time
from typing import Any

MIGRATIONS = Path(__file__).resolve().parents[2] / "migrations/journal"
# Up order; the down runs in reverse.
UPS = (MIGRATIONS / "202612160002_journal_failover_login.up.sql", MIGRATIONS / "202612160003_journal_installer_owner.up.sql",
       MIGRATIONS / "202612170001_journal_failover_closed_h.up.sql")
INSTALLER = "journal.install_generation_bounds(integer)"
RESERVE = "journal.reserve_generation(integer,uuid,uuid,uuid,jsonb)"

FAILOVER = "failover"
WORKER = "worker_reader"
EXPECTED_TESTS = ("failover_journal_grants_match_policy", "failover_leader_lock_is_key_1_and_session_gated",
                  "reserve_generation_refuses_tampered_installer", "failover_login_down_up")
LEADERS = {FAILOVER: "processing_leader_try_failover", WORKER: "processing_leader_try"}
KEY_ONE = "l.locktype='advisory' AND l.classid=10601 AND l.objid=1 AND l.objsubid=2 AND l.granted"
# Each statement runs in its own rolled-back transaction of an actual failover session.
ALLOWED = (
    "SELECT count(*) FROM journal.journal_meta",
    "SELECT count(*) FROM journal.generation_lineage",
    "SELECT count(*) FROM journal.processing_highwater",
    "SELECT count(*) FROM journal.journal_cursor",
    "SELECT txid, seq, accepted_at FROM journal.event LIMIT 1",
    "UPDATE journal.journal_meta SET maint_paused_at = now(), maint_pause_reason = 'restore' WHERE singleton",
    "UPDATE journal.journal_cursor SET dataset_id = dataset_id, activation_id = activation_id, epoch = epoch, txid = txid, "
    "seq = seq, accepted_at = accepted_at, processed_until = processed_until, registry_seq = 0, "
    "certificate_kind = certificate_kind, prefix_receipt_id = prefix_receipt_id, timestamp_state = timestamp_state WHERE singleton",
    # 4-07 S23b: the cursor rollback writes the processed certificate's closed_h.
    "UPDATE journal.journal_cursor SET closed_h = closed_h WHERE singleton",
    "SELECT count(*) FROM journal.ledger_position",
    "UPDATE journal.ledger_position SET at = at WHERE singleton",
    "SELECT count(*) FROM journal.ledger_position_history",
    "DELETE FROM journal.ledger_position_history WHERE epoch < 0",
    "INSERT INTO journal.ledger_position_history (dataset_id, activation_id, epoch, txid, seq, at) "
    "SELECT dataset_id, activation_id, epoch, txid, seq, at FROM journal.ledger_position",
)
# The ACL, not a constraint or an empty table, must refuse these.
DENIED = (
    "SELECT payload FROM journal.event LIMIT 1",
    "SELECT organization_id FROM journal.event LIMIT 1",
    "UPDATE journal.journal_meta SET phase = 'active'",
    "UPDATE journal.journal_meta SET generation = generation",
    # closed_h is granted (S23b); the cursor's other columns stay refused.
    "UPDATE journal.journal_cursor SET last_cycle_id = NULL",
    "UPDATE journal.journal_cursor SET input_sha256 = NULL",
    "UPDATE journal.journal_cursor SET singleton = singleton",
    "UPDATE journal.processing_highwater SET epoch = epoch",
    "INSERT INTO journal.generation_lineage SELECT * FROM journal.generation_lineage",
    "DELETE FROM journal.journal_cursor",
    "DELETE FROM journal.ledger_position",
    "UPDATE journal.ledger_position_history SET at = at",
    "SELECT pg_catalog.nextval('journal.event_seq')",
    "SELECT pg_catalog.setval('journal.event_seq', 1)",
    "SELECT * FROM journal.dedup_event_key LIMIT 1",
    "SELECT * FROM journal.quota_usage LIMIT 1",
    "SELECT journal.install_generation_bounds(2)",
    "SELECT journal.commit_processing(NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
    "SELECT journal.processing_leader_try()",
    "CREATE TABLE journal.failover_probe (id integer)",
    "CREATE TEMP TABLE failover_probe (id integer)",
)


def grants_match_policy(pg: Any) -> None:
    """failover_journal_grants_match_policy: allowed works, the rest is refused by the ACL."""
    for sql in ALLOWED:
        pg.run(f"BEGIN; {sql}; ROLLBACK", FAILOVER)
    for sql in DENIED:
        error = pg.run(f"BEGIN; {sql}; ROLLBACK", FAILOVER, fail=True)
        assert "permission denied" in error, (sql, error)
    memberships = pg.run("SELECT count(*) FROM pg_catalog.pg_auth_members m WHERE m.member = 'failover'::regrole OR m.roleid = 'failover'::regrole")
    assert memberships == "0", f"failover memberships: {memberships}"
    assert pg.run("SELECT pg_catalog.pg_has_role('failover', 'journal_owner', 'USAGE'), pg_catalog.pg_has_role('failover', 'journal_maint', 'USAGE')") == "f\tf"
    print(f"journal-failover: {len(ALLOWED)} allowed statements and {len(DENIED)} ACL refusals as failover, no membership PASS", flush=True)


# journal_maint's attempts on the installer; each must fail on ownership.
TAMPER = (
    f"ALTER FUNCTION {INSTALLER} SET search_path = public, pg_temp",
    f"ALTER FUNCTION {INSTALLER} SECURITY INVOKER",
    f"ALTER FUNCTION {INSTALLER} RESET row_security",
    f"ALTER FUNCTION {INSTALLER} OWNER TO journal_maint",
    f"ALTER FUNCTION {INSTALLER} RENAME TO install_generation_bounds_old",
    "CREATE OR REPLACE FUNCTION journal.install_generation_bounds(epoch integer) RETURNS void LANGUAGE sql AS 'SELECT'",
    f"DROP FUNCTION {INSTALLER}",
    f"REVOKE EXECUTE ON FUNCTION {INSTALLER} FROM journal_owner",
)
INSTALLER_ROW = ("SELECT p.proname, pg_catalog.pg_get_userbyid(p.proowner), p.prosecdef, p.proconfig::text, p.proacl::text, "
                 "pg_catalog.md5(p.prosrc) FROM pg_catalog.pg_proc p WHERE p.oid = 'journal.install_generation_bounds(integer)'::regprocedure")


def installer_closed(pg: Any) -> None:
    """reserve_generation_refuses_tampered_installer: journal_maint cannot change what reserve_generation runs."""
    before = pg.run(INSTALLER_ROW)
    assert before.split("\t")[1] == "journal_installer", before
    for sql in TAMPER:
        error = pg.run(sql, "journal_maint", fail=True)
        assert "must be owner" in error or "permission denied" in error, (sql, error)
    assert pg.run(INSTALLER_ROW) == before, "a refused attempt changed the installer"
    # The owner logs in nowhere, has no members, and inherits journal_maint only.
    error = pg.run("SELECT 1", "journal_installer", fail=True)
    assert "not permitted to log in" in error, error
    assert pg.run("SELECT pg_catalog.pg_get_userbyid(m.roleid), pg_catalog.pg_get_userbyid(m.member), m.inherit_option, m.set_option, "
                  "m.admin_option FROM pg_catalog.pg_auth_members m WHERE 'journal_installer'::regrole IN (m.roleid, m.member)") == (
        "journal_maint\tjournal_installer\tt\tf\tf")
    # 2-40: journal_owner and journal_maint stay outside the installer's membership.
    assert pg.run("SELECT pg_catalog.pg_has_role('journal_owner', 'journal_maint', 'USAGE'), "
                  "pg_catalog.pg_has_role('journal_maint', 'journal_installer', 'USAGE'), "
                  "pg_catalog.pg_has_role('failover', 'journal_installer', 'USAGE')") == "f\tf\tf"
    # failover reaches the installer only through reserve_generation, whose CAS refuses a foreign request.
    assert pg.run(f"SELECT has_function_privilege('failover', '{RESERVE}', 'EXECUTE'), "
                  f"has_function_privilege('failover', '{INSTALLER}', 'EXECUTE')") == "t\tf"
    error = pg.run("SELECT journal.reserve_generation(2, gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), '{}'::jsonb)",
                   FAILOVER, fail=True)
    # The ACL lets failover in; the body refuses the foreign request (no write).
    assert "permission denied" not in error and error.startswith("ERROR:  journal "), error
    print(f"journal-failover: {len(TAMPER)} installer changes refused to journal_maint without a write; "
          "journal_installer NOLOGIN with one membership; failover EXECUTE reserve_generation only PASS", flush=True)


def holding(pg: Any, role: str) -> subprocess.Popen:
    """A session of `role` that takes key 1 through its own function and keeps it for 3 s."""
    holder = subprocess.Popen(pg.cluster.command(role, pg.name), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, text=True)
    assert holder.stdin is not None
    holder.stdin.write(f"SELECT journal.{LEADERS[role]}();\nSELECT pg_catalog.pg_sleep(3);\n")
    holder.stdin.close()
    deadline = time.monotonic() + 10
    while pg.run(f"SELECT count(*) FROM pg_catalog.pg_stat_activity WHERE usename = '{role}' AND state = 'active' AND query LIKE '%pg_sleep(3)%'") != "1":
        assert time.monotonic() < deadline, f"{role} never held key 1"
        time.sleep(0.05)
    return holder


def lock_is_key_one(pg: Any) -> None:
    """failover_leader_lock_is_key_1_and_session_gated: the two leaders exclude each other."""
    for holder_role, other in ((WORKER, FAILOVER), (FAILOVER, WORKER)):
        holder = holding(pg, holder_role)
        try:
            owner = pg.run(f"SELECT a.usename FROM pg_catalog.pg_locks l JOIN pg_catalog.pg_stat_activity a ON a.pid = l.pid WHERE {KEY_ONE}")
            assert owner == holder_role, (holder_role, owner)
            assert pg.run(f"SELECT journal.{LEADERS[other]}()", other) == "f", f"{other} took key 1 held by {holder_role}"
            output = holder.stdout.read() if holder.stdout else ""
            errors = holder.stderr.read() if holder.stderr else ""
            assert holder.wait(timeout=30) == 0 and output.splitlines() == ["t", ""], (output, errors)
        finally:
            if holder.poll() is None:
                holder.kill()
        assert pg.run(f"SELECT journal.{LEADERS[other]}()", other) == "t", f"{other} did not get the freed key 1"
    # Session gate: a synthetic grant to a foreign LOGIN role reaches the body, which refuses it.
    clone = pg.clone("journal_failover_gate")
    try:
        clone.run(f"GRANT EXECUTE ON FUNCTION journal.{LEADERS[FAILOVER]}() TO {WORKER}, journal_maint")
        for role in (WORKER, "journal_maint"):
            error = clone.run(f"SELECT journal.{LEADERS[FAILOVER]}()", role, fail=True)
            assert f"{LEADERS[FAILOVER]}: only failover" in error, (role, error)
    finally:
        pg.cluster.run(f'DROP DATABASE "{clone.name}" WITH (FORCE)')
        pg.harness_databases.discard(clone.name)
    print("journal-failover: key (10601,1) held by worker_reader refuses failover and back; foreign session_user refused PASS",
          flush=True)


def run_file(pg: Any, path: Path) -> None:
    pg.run("BEGIN;\n" + path.read_text() + "\nCOMMIT;")


def down_up(fresh: Any, acl: Any) -> None:
    """failover_login_down_up: downs leave failover the 2-01 NOLOGIN role and the installer journal_maint's; ups restore the policy.

    Roles are cluster-wide and DROP ROLE needs no dependency in any database,
    so this runs in a fresh cluster of its own, not on a clone of the gate.
    """
    with fresh("journal_failover_down_up") as pg:
        down_up_in(pg, acl)


def down_up_in(pg: Any, acl: Any) -> None:
    for path in reversed(UPS):
        run_file(pg, path.with_name(path.name.replace(".up.", ".down.")))
    try:
        assert pg.run("SELECT count(*) FROM pg_roles WHERE rolname = 'journal_installer'") == "0"
        assert pg.run(INSTALLER_ROW).split("\t")[1:5] == ["journal_maint", "t", '{"search_path=pg_catalog, journal, pg_temp",row_security=off}',
                                                         "{journal_maint=X/journal_maint,journal_owner=X/journal_maint}"]
        assert pg.run("SELECT rolcanlogin, COALESCE(rolconfig::text, '') LIKE '%row_security%' FROM pg_roles WHERE rolname = 'failover'") == "f\tf"
        assert pg.run("SELECT has_database_privilege('failover', current_database(), 'CONNECT') OR has_schema_privilege('failover', 'journal', 'USAGE')") == "f"
        rights = pg.run(
            "SELECT count(*) FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid "
            "CROSS JOIN unnest(ARRAY['SELECT','INSERT','UPDATE']) p "
            "WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind IN ('r','p') AND a.attnum > 0 "
            "AND has_column_privilege('failover', c.oid, a.attnum, p)")
        assert rights == "0", f"down left failover column/table rights: {rights}"
        assert pg.run("SELECT count(*) FROM pg_proc p WHERE p.pronamespace = 'journal'::regnamespace AND has_function_privilege('failover', p.oid, 'EXECUTE')") == "0"
        assert pg.run("SELECT to_regprocedure('journal.processing_leader_try_failover()') IS NULL") == "t"
    finally:
        for path in UPS:
            run_file(pg, path)
    acl.check(pg)
    print("journal-failover: downs leave failover NOLOGIN without rights, the installer journal_maint's 2-01 ACL and no "
          "journal_installer; ups restore the exact ACL PASS", flush=True)


def run(pg: Any, acl: Any, fresh: Any) -> int:
    assert pg.run("SELECT rolcanlogin FROM pg_roles WHERE rolname = 'failover'") == "t", "failover must be a product LOGIN"
    grants_match_policy(pg)
    lock_is_key_one(pg)
    installer_closed(pg)
    down_up(fresh, acl)
    return len(EXPECTED_TESTS)
