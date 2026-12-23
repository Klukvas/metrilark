#!/usr/bin/env python3
"""Journal quick acceptance; --live runs the two-node, runtime and compose gates."""
from __future__ import annotations

import argparse
from collections.abc import Iterator
from contextlib import contextmanager
import hashlib
import importlib.util
import json
import os
import re
from pathlib import Path
import subprocess
import sys
import time
from typing import Any
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parents[2]


def sibling(name: str) -> Any:
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(name + ".py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


transport = sibling("cp_postgres")
acl = sibling("journal_acl")
COMMIT_PROCESSING = "journal.commit_processing(uuid,uuid,integer,xid8,bigint,xid8,bigint,timestamptz,timestamptz,bigint,xid8,uuid,jsonb)"
E2_MODULES = ("journal_e2_bootstrap", "journal_e2_allocator", "journal_e2_highwater", "journal_e2_hourly")
# The quick gate turns the audit red with the three canonical mutations of the
# slicing («grant, membership или overload»); journal-live repeats all of them.
QUICK_CONTROLS = frozenset({"grant", "membership", "overload"})
# 2-31: every key of class 10601 is taken only by its registered SQL
# functions of the journal migrations (direct advisory functions are revoked
# from PUBLIC). Key 1 is the worker's (3-02); failover takes the same key
# through its own function (4-07 D-3), so the two exclude each other.
ADVISORY_LOCKS = {
    (10601, 1): ("journal.processing_leader_try", "journal.processing_leader_try_failover"),
    (10601, 2): ("journal.bootstrap_dataset",),
    (10601, 3): ("journal.lifecycle_leader_try",),
    (10601, 4): ("journal.cleanup_leader_try",),
    (10601, 5): ("journal.sampler_leader_try",),
}
# Product Rust of the journal jobs leads only through those functions: no
# direct advisory call at all there, release included.
LEADER_MODULES = (
    "crates/ingestion/src/journal_lifecycle/",
    "crates/ingestion/src/journal_cleanup/",
    "crates/ingestion/src/budget_sampler/",
    "crates/ingestion/src/journal_runtime/",
)


class Database:
    """Route every actual session to a fixed database in the owned cluster."""

    def __init__(self, cluster: Any, name: str, shared_system_acl: dict | None = None) -> None:
        self.cluster = cluster
        self.name = name
        self.shared_system_acl = shared_system_acl
        self.shared_catalog_acl: dict | None = None
        self.harness_databases: set[str] = {name}

    def run(self, sql: str, role: str = "postgres", *, fail: bool = False) -> str:
        result = subprocess.run(self.cluster.command(role, self.name), input=sql, text=True, capture_output=True, timeout=35)
        if fail:
            assert result.returncode != 0, f"unexpected success: {role}: {sql[:100]}"
            return result.stderr
        assert result.returncode == 0, f"journal SQL failed: {result.stderr.strip()}"
        return result.stdout.rstrip("\n")

    def clone(self, name: str) -> Database:
        self.cluster.run(f"CREATE DATABASE {acl.ident(name)} TEMPLATE {acl.ident(self.name)}")
        clone = Database(self.cluster, name, self.shared_system_acl)
        clone.shared_catalog_acl = self.shared_catalog_acl
        self.harness_databases.add(name)
        clone.harness_databases = self.harness_databases
        # CREATE DATABASE does not copy database ACL/settings from its template.
        clone.run(f"REVOKE ALL ON DATABASE {acl.ident(name)} FROM PUBLIC")
        # Exact database settings of the product migrations (S1 timeout, S4 allow_degraded).
        for setting, value in acl.database_settings(acl.load()).items():
            clone.run(f"ALTER DATABASE {acl.ident(name)} SET {setting}={acl.literal(value)}")
        # Mirror the product database CONNECT of activated runtime roles (S3 ingest_writer, S4 journal_guard, S6 budget_sampler).
        for role in acl.load()["connect"]:
            clone.run(f"GRANT CONNECT ON DATABASE {acl.ident(name)} TO {acl.ident(role)}")
        return clone


@contextmanager
def fresh_journal(name: str) -> Iterator[Database]:
    """A migrated journal database in its own cluster, for checks that drop a role.

    DROP ROLE needs the role free in every database of the cluster, and the
    main gate keeps its clones (controls, fixtures) until the cluster ends.
    """
    with transport.Postgres() as cluster:
        cluster.run(f"CREATE DATABASE {acl.ident(name)}")
        pg = Database(cluster, name)
        pg.shared_system_acl = acl.catalog_relations(pg, shared_only=True)
        pg.shared_catalog_acl = acl.catalog.shared_snapshot(pg)
        migrate(pg)
        yield pg


def migrate(pg: Database) -> None:
    env = {**pg.cluster.env(), **{f"METRILARK__JOURNAL_MIGRATION_DB__{key}": value for key, value in {
        "HOST": "127.0.0.1", "PORT": str(pg.cluster.port), "USER": "postgres",
        "DATABASE": pg.name, "PASSWORD": "throwaway-ci", "MAX_CONNECTIONS": "2",
    }.items()}}
    before = None
    for attempt in range(2):
        result = subprocess.run([str(ROOT / "target/debug/metrilark"), "migrate-journal"], cwd=ROOT, env=env, text=True, capture_output=True, timeout=40)
        assert (result.returncode, result.stdout, result.stderr) == (0, "journal migrations applied\n", ""), (result.returncode, result.stdout, result.stderr)
        applied = pg.run("SELECT version,encode(checksum,'hex'),success FROM _sqlx_migrations ORDER BY version").splitlines()
        expected = [f"{int(path.name.split('_')[0])}\t{hashlib.sha384(path.read_bytes()).hexdigest()}\tt" for path in sorted((ROOT / "migrations/journal").glob("*.up.sql"))]
        assert expected and applied == expected, "journal embedded checksums/source differ"
        # Relation ownership/ACL, role login/settings, default ACL rows, and
        # schema/database ACL snapshots must remain unchanged on redrive.
        snapshot = pg.run("SELECT json_agg(t ORDER BY t.relname) FROM (SELECT relname,relkind,relowner,relacl FROM pg_class WHERE relnamespace='journal'::regnamespace) t")
        snapshot += pg.run("SELECT json_agg(t ORDER BY t.rolname) FROM (SELECT rolname,rolcanlogin,rolconfig FROM pg_roles WHERE rolname !~ '^pg_') t")
        snapshot += pg.run("SELECT json_agg(t ORDER BY t.defaclrole,t.defaclnamespace,t.defaclobjtype) FROM pg_default_acl t")
        snapshot += pg.run("SELECT json_agg(t ORDER BY t.nspname) FROM (SELECT nspname,nspowner,nspacl FROM pg_namespace WHERE nspname IN ('journal','public')) t")
        snapshot += pg.run("SELECT json_agg(t) FROM (SELECT datdba,datacl FROM pg_database WHERE datname=current_database()) t")
        # Routine identity, owner, raw ACL, SD flag, fixed settings and body digest.
        snapshot += pg.run("SELECT json_agg(t ORDER BY t.signature) FROM (SELECT p.oid::regprocedure::text AS signature,pg_get_userbyid(p.proowner) AS owner,p.proacl,p.prosecdef,p.proconfig,encode(sha256(convert_to(p.prosrc,'UTF8')),'hex') AS body FROM pg_proc p WHERE p.pronamespace='journal'::regnamespace) t")
        if attempt:
            assert before == snapshot, "migration redrive changed catalog"
        before = snapshot
    print("journal-migrations: native up/redrive identical relation/role/default/schema/database ACL + journal routine catalog + versions/checksums PASS", flush=True)
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    print(json.dumps({"commit": commit, "policy": acl.load()["version"], "migrations": applied}), flush=True)


def negative_controls(pg: Database, only: frozenset[str] | None = None) -> int:
    """Every registered control, or the named subset of the quick gate."""
    controls = (
        ("quota_seed_default", "ALTER TABLE journal.quota_usage ALTER COLUMN seeded SET DEFAULT true", None),
        ("quota_seed_nullable", "ALTER TABLE journal.quota_usage ALTER COLUMN seeded DROP NOT NULL", None),
        ("quota_seed_domain", "ALTER TABLE journal.quota_usage DROP CONSTRAINT quota_usage_count_check; ALTER TABLE journal.quota_usage ADD CONSTRAINT quota_usage_count_check CHECK (true)", None),
        ("grant", "GRANT SELECT (payload) ON journal.event TO journal_operator", None),
        ("membership", "GRANT journal_owner TO journal_operator", "REVOKE journal_owner FROM journal_operator"),
        ("overload", "CREATE FUNCTION journal.commit_processing(integer) RETURNS integer LANGUAGE sql AS 'SELECT $1'", None),
        # 3-02 S1: commit_processing EXECUTE is product state; missing it must go red.
        ("grant_execute", f"REVOKE EXECUTE ON FUNCTION {COMMIT_PROCESSING} FROM worker_reader", None),
        ("old_signature", "CREATE FUNCTION journal.commit_processing(uuid,uuid,integer,xid8,bigint,xid8,bigint,timestamptz,timestamptz,bigint,xid8,uuid) RETURNS boolean LANGUAGE sql AS 'SELECT false'", None),
        ("public_execute", "GRANT EXECUTE ON FUNCTION journal.quota_usage_hourly(timestamptz,timestamptz,uuid) TO PUBLIC", None),
        ("search_path", "ALTER FUNCTION journal.reserve_generation(integer,uuid,uuid,uuid,jsonb) RESET search_path", None),
        ("bootstrap_execute", "GRANT EXECUTE ON FUNCTION journal.bootstrap_dataset() TO journal_maint", None),
        ("default_missing", "ALTER DEFAULT PRIVILEGES FOR ROLE journal_maint GRANT EXECUTE ON FUNCTIONS TO PUBLIC", None),
        ("default_empty", "ALTER DEFAULT PRIVILEGES FOR ROLE journal_maint REVOKE ALL ON TABLES FROM journal_maint", None),
        ("statistics_default", "ALTER TABLE journal.event ALTER COLUMN payload SET STATISTICS -1", None),
        ("array_expression", "CREATE INDEX array_expression ON journal.journal_meta ((ARRAY[maint_pause_reason]))", None),
        ("integer_expression", "CREATE INDEX integer_expression ON journal.journal_meta ((length(maint_pause_reason)))", None),
        ("array_retained", "CREATE INDEX array_retained ON journal.guard_disk ((ARRAY[free_bytes])); INSERT INTO journal.guard_disk (free_bytes,at) VALUES (1,now()); ANALYZE journal.guard_disk; ALTER INDEX journal.array_retained ALTER COLUMN 1 SET STATISTICS 0", None),
        ("integer_retained", "CREATE INDEX integer_retained ON journal.guard_disk ((free_bytes+1)); INSERT INTO journal.guard_disk (free_bytes,at) VALUES (1,now()); ANALYZE journal.guard_disk; ALTER INDEX journal.integer_retained ALTER COLUMN 1 SET STATISTICS 0", None),
        ("catalog_public", "GRANT EXECUTE ON FUNCTION pg_catalog.pg_promote(boolean,integer) TO PUBLIC", None),
        ("catalog_role", "GRANT EXECUTE ON FUNCTION pg_catalog.pg_switch_wal() TO journal_maint", None),
        ("system_public", "GRANT SELECT ON pg_catalog.pg_authid TO PUBLIC", "REVOKE SELECT ON pg_catalog.pg_authid FROM PUBLIC"),
        ("system_column", "GRANT SELECT (rolpassword) ON pg_catalog.pg_authid TO journal_maint", "REVOKE SELECT (rolpassword) ON pg_catalog.pg_authid FROM journal_maint"),
        ("system_local", "GRANT SELECT ON pg_catalog.pg_statistic TO journal_maint", None),
        ("counted_scope", "ALTER TABLE journal.budget_snapshot DROP CONSTRAINT budget_snapshot_counted_scope_check", None),
        ("counted_origin", "ALTER TABLE journal.budget_snapshot DROP CONSTRAINT budget_snapshot_counted_origin_check", None),
        ("counted_epoch", "ALTER TABLE journal.budget_snapshot DROP CONSTRAINT budget_snapshot_counted_epoch_check", None),
        # 2-38: without the window a quota count cannot be placed in a window.
        ("window_scope", "ALTER TABLE journal.budget_snapshot DROP CONSTRAINT budget_snapshot_window_start_scope_check", None),
        # 2-33 open-round listing: PUBLIC EXECUTE, like the other readback functions.
        ("open_rounds_public_execute", "GRANT EXECUTE ON FUNCTION journal.readback_open_operations() TO PUBLIC", None),
        # S3 ingest_writer allowlist: grant / membership / overload repeated on the new policy.
        ("ingest_grant", "GRANT SELECT (payload) ON journal.event TO ingest_writer", None),
        ("ingest_seq_insert", "GRANT INSERT (seq) ON journal.event TO ingest_writer", None),
        ("ingest_table_insert", "GRANT INSERT ON journal.event TO ingest_writer", None),
        ("ingest_membership", "GRANT journal_maint TO ingest_writer", "REVOKE journal_maint FROM ingest_writer"),
        ("monitor_set_option", "GRANT pg_monitor TO journal_owner WITH SET TRUE", "GRANT pg_monitor TO journal_owner WITH SET FALSE"),
        ("ingest_overload", "CREATE FUNCTION journal.lock_keys(bigint) RETURNS timestamptz LANGUAGE sql AS 'SELECT now()'", None),
        # Missing S3 rights must turn the audit red too (exact, not only no-extra).
        ("ingest_revoke_execute", "REVOKE EXECUTE ON FUNCTION journal.lock_keys(bigint[]) FROM ingest_writer", None),
        ("ingest_revoke_payload_insert", "REVOKE INSERT (payload) ON journal.event FROM ingest_writer", None),
        ("ingest_revoke_meta_select", "REVOKE SELECT ON journal.journal_meta FROM ingest_writer", None),
        # S4 journal_guard allowlist: missing and extra rights, memberships and SET.
        ("guard_revoke_reload", "REVOKE EXECUTE ON FUNCTION pg_catalog.pg_reload_conf() FROM journal_guard", None),
        ("guard_revoke_log_insert", "REVOKE INSERT ON journal.durability_log FROM journal_guard", None),
        ("guard_revoke_monitor", "REVOKE pg_monitor FROM journal_guard", "GRANT pg_monitor TO journal_guard WITH INHERIT TRUE, SET FALSE"),
        ("guard_update_log", "GRANT UPDATE ON journal.durability_log TO journal_guard", None),
        ("guard_select_event", "GRANT SELECT ON journal.event TO journal_guard", None),
        ("guard_snapshot_insert", "GRANT INSERT ON journal.budget_snapshot TO journal_guard", None),
        ("guard_set_option", "GRANT pg_signal_backend TO journal_guard WITH SET TRUE", "GRANT pg_signal_backend TO journal_guard WITH SET FALSE"),
        ("guard_owner_membership", "GRANT journal_owner TO journal_guard", "REVOKE journal_owner FROM journal_guard"),
        # S4 database settings (pg_db_role_setting): the flag and per-role settings.
        ("database_flag_off", "DO $control$ BEGIN EXECUTE format('ALTER DATABASE %I SET journal.allow_degraded = %L', current_database(), 'off'); END $control$", None),
        ("database_role_setting", "DO $control$ BEGIN EXECUTE format('ALTER ROLE journal_guard IN DATABASE %I SET work_mem = %L', current_database(), '8MB'); END $control$", None),
        # S5 journal_maint and readback: extra and missing rights, grant/membership/overload.
        ("maint_readback_insert", "GRANT INSERT ON journal.readback_inventory TO journal_maint", None),
        ("maint_readback_update", "GRANT UPDATE ON journal.readback_manifest TO journal_maint", None),
        ("maint_readback_delete", "GRANT DELETE ON journal.readback_phase TO journal_maint", None),
        ("maint_readback_truncate", "GRANT TRUNCATE ON journal.readback_inventory TO journal_maint", None),
        ("maint_stat_file", "GRANT EXECUTE ON FUNCTION pg_catalog.pg_stat_file(text,boolean) TO journal_maint", None),
        ("maint_read_server_files", "GRANT pg_read_server_files TO journal_maint", "REVOKE pg_read_server_files FROM journal_maint"),
        ("owner_stat_file_overload", "GRANT EXECUTE ON FUNCTION pg_catalog.pg_stat_file(text) TO journal_owner", None),
        ("capture_revoke_execute", "REVOKE EXECUTE ON FUNCTION journal.readback_capture(uuid,oid,oid) FROM journal_maint", None),
        ("witness_public_execute", "GRANT EXECUTE ON FUNCTION journal.readback_sql_witness(uuid) TO PUBLIC", None),
        ("horizon_public_execute", "GRANT EXECUTE ON FUNCTION journal.readback_writer_horizon(timestamptz) TO PUBLIC", None),
        ("export_search_path", "ALTER FUNCTION journal.readback_export(uuid,text) RESET search_path", None),
        ("readback_grant", "GRANT SELECT ON journal.readback_inventory TO ingest_writer", None),
        ("readback_membership", "GRANT journal_owner TO journal_maint", "REVOKE journal_owner FROM journal_maint"),
        ("readback_overload", "CREATE FUNCTION journal.readback_capture(uuid) RETURNS integer LANGUAGE sql AS 'SELECT 1'", None),
        ("maint_revoke_login", "ALTER ROLE journal_maint NOLOGIN", "ALTER ROLE journal_maint LOGIN"),
        ("maint_create_journal", "GRANT CREATE ON SCHEMA journal TO journal_maint", None),
        ("maint_language", "GRANT USAGE ON LANGUAGE plpgsql TO journal_maint", None),
        ("maint_temp", "DO $control$ BEGIN EXECUTE format('GRANT TEMPORARY ON DATABASE %I TO journal_maint', current_database()); END $control$",
         "DO $control$ BEGIN EXECUTE format('REVOKE TEMPORARY ON DATABASE %I FROM journal_maint', current_database()); END $control$"),
        ("part_create_other", "GRANT CREATE ON SCHEMA journal_part TO ingest_writer", None),
        ("keytable_trigger", "CREATE TRIGGER s5_probe AFTER INSERT ON journal.dedup_event_key FOR EACH ROW EXECUTE FUNCTION pg_catalog.suppress_redundant_updates_trigger()", None),
        ("keytable_policy", "CREATE POLICY s5_probe ON journal.dedup_business_key USING (true)", None),
        # S6 budget_sampler allowlist: missing and extra rights, overloads, memberships and role attributes.
        ("sampler_revoke_execute", "REVOKE EXECUTE ON FUNCTION journal.key_stats(timestamptz,timestamptz) FROM budget_sampler", None),
        ("sampler_revoke_cursor_select", "REVOKE SELECT (seq) ON journal.journal_cursor FROM budget_sampler", None),
        ("sampler_revoke_quota_delete", "REVOKE DELETE ON journal.quota_usage FROM budget_sampler", None),
        ("sampler_nologin", "ALTER ROLE budget_sampler NOLOGIN", "ALTER ROLE budget_sampler LOGIN"),
        ("sampler_payload", "GRANT SELECT (payload) ON journal.event TO budget_sampler", None),
        ("sampler_snapshot_delete", "GRANT DELETE ON journal.budget_snapshot TO budget_sampler", None),
        ("sampler_key_select", "GRANT SELECT (organization_id) ON journal.dedup_event_key TO budget_sampler", None),
        ("sampler_log_insert", "GRANT INSERT ON journal.durability_log TO budget_sampler", None),
        ("sampler_overload", "CREATE FUNCTION journal.key_stats(timestamptz) RETURNS bigint LANGUAGE sql AS 'SELECT 0::bigint'", None),
        ("sampler_public_execute", "GRANT EXECUTE ON FUNCTION journal.db_size() TO PUBLIC", None),
        ("sampler_search_path", "ALTER FUNCTION journal.db_size() RESET search_path", None),
        ("sampler_owner_membership", "GRANT journal_owner TO budget_sampler", "REVOKE journal_owner FROM budget_sampler"),
        ("sampler_alter_role", "ALTER ROLE budget_sampler INHERIT", "ALTER ROLE budget_sampler NOINHERIT"),
        ("owner_key_widen", "GRANT SELECT (event_id) ON journal.dedup_event_key TO journal_owner", None),
        # S7 cleanup: a missing EXECUTE, a public EXECUTE, a reset path, meta DML,
        # the allocator, and an overload. Each must turn the audit red.
        ("cleanup_revoke_execute", "REVOKE EXECUTE ON FUNCTION journal.cleanup_ancestry() FROM journal_maint", None),
        ("cleanup_public_execute", "GRANT EXECUTE ON FUNCTION journal.cleanup_delete(timestamptz, uuid, boolean) TO PUBLIC", None),
        ("cleanup_search_path", "ALTER FUNCTION journal.cleanup_ancestry() RESET search_path", None),
        ("cleanup_meta_update", "GRANT UPDATE ON journal.journal_meta TO journal_maint", None),
        ("cleanup_allocator", "GRANT EXECUTE ON FUNCTION journal.reserve_generation(integer, uuid, uuid, uuid, jsonb) TO journal_maint", None),
        ("cleanup_overload", "CREATE FUNCTION journal.cleanup_ancestry(integer) RETURNS integer LANGUAGE sql AS 'SELECT 1'", None),
        # 2-31 advisory locks: a direct advisory right beyond the three, a missing
        # one, and every leader function granted, revoked, weakened or overloaded.
        ("advisory_public", "GRANT EXECUTE ON FUNCTION pg_catalog.pg_advisory_lock(integer,integer) TO PUBLIC", None),
        ("advisory_maint_shared", "GRANT EXECUTE ON FUNCTION pg_catalog.pg_try_advisory_lock_shared(integer,integer) TO journal_maint", None),
        ("advisory_sampler_bigint", "GRANT EXECUTE ON FUNCTION pg_catalog.pg_advisory_lock(bigint) TO budget_sampler", None),
        ("advisory_revoke_owner", "REVOKE EXECUTE ON FUNCTION pg_catalog.pg_try_advisory_lock(integer,integer) FROM journal_owner", None),
        ("advisory_revoke_writer", "REVOKE EXECUTE ON FUNCTION pg_catalog.pg_advisory_xact_lock(bigint) FROM ingest_writer", None),
        ("leader_lifecycle_sampler", "GRANT EXECUTE ON FUNCTION journal.lifecycle_leader_try() TO budget_sampler", None),
        ("leader_cleanup_sampler", "GRANT EXECUTE ON FUNCTION journal.cleanup_leader_try() TO budget_sampler", None),
        ("leader_release_public", "GRANT EXECUTE ON FUNCTION journal.cleanup_leader_release() TO PUBLIC", None),
        ("leader_sampler_maint", "GRANT EXECUTE ON FUNCTION journal.sampler_leader_try() TO journal_maint", None),
        # 3-02 S1: processing_leader_try EXECUTE is the approved product grant; revoke is red.
        ("leader_processing_worker", "REVOKE EXECUTE ON FUNCTION journal.processing_leader_try() FROM worker_reader", None),
        ("leader_revoke_sampler", "REVOKE EXECUTE ON FUNCTION journal.sampler_leader_try() FROM budget_sampler", None),
        ("leader_invoker", "ALTER FUNCTION journal.lifecycle_leader_try() SECURITY INVOKER", None),
        ("leader_owner", "ALTER FUNCTION journal.cleanup_leader_try() OWNER TO journal_maint", None),
        ("leader_overload", "CREATE FUNCTION journal.sampler_leader_try(integer) RETURNS boolean LANGUAGE sql AS 'SELECT false'", None),
        # 2-31 definer routines: the reader of the key tables or a leader function
        # without row_security=off would run a row policy of journal_maint as journal_owner.
        ("definer_row_security_reader", "ALTER FUNCTION journal.key_stats(timestamptz,timestamptz) RESET row_security", None),
        ("definer_row_security_leader", "ALTER FUNCTION journal.sampler_leader_try() SET row_security = on", None),
        # 2-40: LOGIN readers of journal_maint tables must keep role row_security=off.
        ("login_row_security_sampler", "ALTER ROLE budget_sampler RESET row_security", "ALTER ROLE budget_sampler SET row_security = off"),
        ("login_row_security_writer", "ALTER ROLE ingest_writer RESET row_security", "ALTER ROLE ingest_writer SET row_security = off"),
        ("login_row_security_worker", "ALTER ROLE worker_reader RESET row_security", "ALTER ROLE worker_reader SET row_security = off"),
        ("login_row_security_ledger", "ALTER ROLE ledger_journal RESET row_security", "ALTER ROLE ledger_journal SET row_security = off"),
        # 3-02 S1 worker_reader allowlist: missing rights and every forbidden widen.
        ("worker_revoke_standby", "REVOKE EXECUTE ON FUNCTION journal.standby_flush_lsn() FROM worker_reader", None),
        ("worker_nologin", "ALTER ROLE worker_reader NOLOGIN", "ALTER ROLE worker_reader LOGIN"),
        ("worker_cursor_update", "GRANT UPDATE ON journal.journal_cursor TO worker_reader", None),
        ("worker_highwater_update", "GRANT UPDATE ON journal.processing_highwater TO worker_reader", None),
        ("worker_event_delete", "GRANT DELETE ON journal.event TO worker_reader", None),
        ("worker_bytes_delete", "GRANT DELETE ON journal.org_processed_bytes TO worker_reader", None),
        ("worker_restart_delete", "GRANT DELETE ON journal.worker_restart TO worker_reader", None),
        ("worker_keys", "GRANT SELECT ON journal.dedup_event_key TO worker_reader", None),
        ("worker_meta_update", "GRANT UPDATE ON journal.journal_meta TO worker_reader", None),
        ("worker_seq", "GRANT USAGE ON SEQUENCE journal.event_seq TO worker_reader", None),
        ("worker_owner_membership", "GRANT journal_owner TO worker_reader", "REVOKE journal_owner FROM worker_reader"),
        # 3-03 S1 ledger_journal allowlist: missing rights and every forbidden widen.
        ("ledger_revoke_hourly", "REVOKE EXECUTE ON FUNCTION journal.quota_usage_hourly(timestamptz,timestamptz,uuid) FROM ledger_journal", None),
        ("ledger_nologin", "ALTER ROLE ledger_journal NOLOGIN", "ALTER ROLE ledger_journal LOGIN"),
        ("ledger_payload", "GRANT SELECT (payload) ON journal.event TO ledger_journal", None),
        ("ledger_cursor_update", "GRANT UPDATE ON journal.journal_cursor TO ledger_journal", None),
        ("ledger_highwater_update", "GRANT UPDATE ON journal.processing_highwater TO ledger_journal", None),
        ("ledger_event_table", "GRANT SELECT ON journal.event TO ledger_journal", None),
        ("ledger_position_delete", "GRANT DELETE ON journal.ledger_position TO ledger_journal", None),
        ("ledger_keys", "GRANT SELECT ON journal.dedup_event_key TO ledger_journal", None),
        ("ledger_meta_update", "GRANT UPDATE ON journal.journal_meta TO ledger_journal", None),
        ("ledger_seq", "GRANT USAGE ON SEQUENCE journal.event_seq TO ledger_journal", None),
        ("ledger_owner_membership", "GRANT journal_owner TO ledger_journal", "REVOKE journal_owner FROM ledger_journal"),
        # 2-40 council (b): journal_owner must not gain DML on journal_maint tables.
        ("owner_maint_dml", "GRANT INSERT ON journal.event TO journal_owner", None),
        # 4-07 S4 (K-12): the one journal membership, with all options pinned.
        ("installer_owner_membership", "GRANT journal_maint TO journal_owner WITH INHERIT TRUE, SET FALSE",
         "REVOKE journal_maint FROM journal_owner"),
        ("installer_set_option", "GRANT journal_maint TO journal_installer WITH SET TRUE",
         "GRANT journal_maint TO journal_installer WITH SET FALSE"),
        ("installer_admin_option", "GRANT journal_maint TO journal_installer WITH ADMIN TRUE",
         "REVOKE ADMIN OPTION FOR journal_maint FROM journal_installer"),
        # A member of journal_maint itself is refused by PG (circular membership).
        ("installer_member", "GRANT journal_installer TO journal_owner WITH INHERIT TRUE, SET FALSE",
         "REVOKE journal_installer FROM journal_owner"),
        ("installer_maint_owner", "ALTER FUNCTION journal.install_generation_bounds(integer) OWNER TO journal_maint",
         "ALTER FUNCTION journal.install_generation_bounds(integer) OWNER TO journal_installer"),
        ("installer_login", "ALTER ROLE journal_installer LOGIN", "ALTER ROLE journal_installer NOLOGIN"),
        # 2-06: the same trigger name calling another function must not satisfy
        # the quota-window carve-out. The count of the bound trigger drops to 0.
        ("legacy_quota_rebound", "DROP TRIGGER budget_snapshot_legacy_window ON journal.budget_snapshot; CREATE TRIGGER budget_snapshot_legacy_window BEFORE INSERT OR UPDATE ON journal.budget_snapshot FOR EACH ROW EXECUTE FUNCTION pg_catalog.suppress_redundant_updates_trigger()", None),
    )
    initial_failures = {
        "grant": "exact effective column ACL including secrets",
        "membership": "memberships including incoming SET ROLE",
        "overload": "routine inventory including all overloads",
        "grant_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "old_signature": "routine inventory including all overloads",
        "public_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "search_path": "journal routine owner/SD/search_path/raw ACL/body",
        "bootstrap_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "default_missing": "exact default ACL rows missing/extra",
        "default_empty": "exact default ACL rows missing/extra",
        "statistics_default": "sensitive parent/leaf statistics targets",
        "ingest_grant": "exact effective column ACL including secrets",
        "ingest_seq_insert": "exact effective column ACL including secrets",
        "ingest_table_insert": "exact effective table ACL (missing and extra)",
        "ingest_membership": "memberships including incoming SET ROLE",
        "monitor_set_option": "memberships including incoming SET ROLE",
        "ingest_overload": "routine inventory including all overloads",
        "ingest_revoke_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "ingest_revoke_payload_insert": "exact effective column ACL including secrets",
        "ingest_revoke_meta_select": "exact effective table ACL (missing and extra)",
        "guard_revoke_reload": "effective EXECUTE on template1 PUBLIC-protected functions",
        "guard_revoke_log_insert": "exact effective table ACL (missing and extra)",
        "guard_revoke_monitor": "memberships including incoming SET ROLE",
        "guard_update_log": "exact effective table ACL (missing and extra)",
        "guard_select_event": "exact effective table ACL (missing and extra)",
        "guard_snapshot_insert": "exact effective table ACL (missing and extra)",
        "guard_set_option": "memberships including incoming SET ROLE",
        "guard_owner_membership": "memberships including incoming SET ROLE",
        "database_flag_off": "exact database settings",
        "database_role_setting": "no per-role database settings",
        "maint_readback_insert": "exact effective table ACL (missing and extra)",
        "maint_readback_update": "exact effective table ACL (missing and extra)",
        "maint_readback_delete": "exact effective table ACL (missing and extra)",
        "maint_readback_truncate": "exact effective table ACL (missing and extra)",
        "maint_read_server_files": "memberships including incoming SET ROLE",
        "capture_revoke_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "witness_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "horizon_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "open_rounds_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "export_search_path": "journal routine owner/SD/search_path/raw ACL/body",
        "readback_grant": "exact effective table ACL (missing and extra)",
        "readback_membership": "memberships including incoming SET ROLE",
        "readback_overload": "routine inventory including all overloads",
        "maint_revoke_login": "roles/login/attributes",
        "maint_create_journal": "exact schema capabilities",
        "maint_language": "catalog ACL differs from baseline: pg_language.lanacl",
        "maint_temp": "exact database capabilities",
        "part_create_other": "exact schema capabilities",
        "keytable_trigger": "no triggers, rules, policies or RLS on journal tables",
        "keytable_policy": "no triggers, rules, policies or RLS on journal tables",
        "sampler_revoke_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "sampler_revoke_cursor_select": "exact effective column ACL including secrets",
        "sampler_revoke_quota_delete": "exact effective table ACL (missing and extra)",
        "sampler_nologin": "roles/login/attributes",
        "sampler_payload": "exact effective column ACL including secrets",
        "sampler_snapshot_delete": "exact effective table ACL (missing and extra)",
        "sampler_key_select": "exact effective column ACL including secrets",
        "sampler_log_insert": "exact effective table ACL (missing and extra)",
        "sampler_overload": "routine inventory including all overloads",
        "sampler_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "sampler_search_path": "journal routine owner/SD/search_path/raw ACL/body",
        "sampler_owner_membership": "memberships including incoming SET ROLE",
        "sampler_alter_role": "roles/login/attributes",
        "owner_key_widen": "exact effective column ACL including secrets",
        "cleanup_revoke_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "cleanup_public_execute": "journal routine owner/SD/search_path/raw ACL/body",
        "cleanup_search_path": "journal routine owner/SD/search_path/raw ACL/body",
        "cleanup_meta_update": "exact effective table ACL (missing and extra)",
        "cleanup_allocator": "journal routine owner/SD/search_path/raw ACL/body",
        "cleanup_overload": "routine inventory including all overloads",
        "advisory_public": "pg_catalog advisory functions",
        "advisory_maint_shared": "pg_catalog advisory functions",
        "advisory_sampler_bigint": "pg_catalog advisory functions",
        "advisory_revoke_owner": "pg_catalog advisory functions",
        "advisory_revoke_writer": "pg_catalog advisory functions",
        "leader_lifecycle_sampler": "journal routine owner/SD/search_path/raw ACL/body",
        "leader_cleanup_sampler": "journal routine owner/SD/search_path/raw ACL/body",
        "leader_release_public": "journal routine owner/SD/search_path/raw ACL/body",
        "leader_sampler_maint": "journal routine owner/SD/search_path/raw ACL/body",
        "leader_processing_worker": "journal routine owner/SD/search_path/raw ACL/body",
        "leader_revoke_sampler": "journal routine owner/SD/search_path/raw ACL/body",
        "leader_invoker": "journal routine owner/SD/search_path/raw ACL/body",
        "leader_owner": "journal routine owner/SD/search_path/raw ACL/body",
        "leader_overload": "routine inventory including all overloads",
        "definer_row_security_reader": "journal routine owner/SD/search_path/raw ACL/body",
        "definer_row_security_leader": "journal routine owner/SD/search_path/raw ACL/body",
        "login_row_security_sampler": "role row_security=off",
        "login_row_security_writer": "role row_security=off",
        "login_row_security_worker": "role row_security=off",
        "login_row_security_ledger": "role row_security=off",
        "worker_revoke_standby": "journal routine owner/SD/search_path/raw ACL/body",
        "worker_nologin": "roles/login/attributes",
        "worker_cursor_update": "exact effective table ACL (missing and extra)",
        "worker_highwater_update": "exact effective table ACL (missing and extra)",
        "worker_event_delete": "exact effective table ACL (missing and extra)",
        "worker_bytes_delete": "exact effective table ACL (missing and extra)",
        "worker_restart_delete": "exact effective table ACL (missing and extra)",
        "worker_keys": "exact effective table ACL (missing and extra)",
        "worker_meta_update": "exact effective table ACL (missing and extra)",
        "worker_seq": "exact effective sequence ACL",
        "worker_owner_membership": "memberships including incoming SET ROLE",
        "ledger_revoke_hourly": "journal routine owner/SD/search_path/raw ACL/body",
        "ledger_nologin": "roles/login/attributes",
        "ledger_payload": "exact effective column ACL including secrets",
        "ledger_cursor_update": "exact effective table ACL (missing and extra)",
        "ledger_highwater_update": "exact effective table ACL (missing and extra)",
        "ledger_event_table": "exact effective table ACL (missing and extra)",
        "ledger_position_delete": "exact effective table ACL (missing and extra)",
        "ledger_keys": "exact effective table ACL (missing and extra)",
        "ledger_meta_update": "exact effective table ACL (missing and extra)",
        "ledger_seq": "exact effective sequence ACL",
        "ledger_owner_membership": "memberships including incoming SET ROLE",
        "owner_maint_dml": "journal_owner DML on journal_maint objects",
        "installer_owner_membership": "memberships including incoming SET ROLE",
        "installer_set_option": "memberships including incoming SET ROLE",
        "installer_admin_option": "memberships including incoming SET ROLE",
        "installer_member": "memberships including incoming SET ROLE",
        "installer_maint_owner": "journal routine owner/SD/search_path/raw ACL/body",
        "installer_login": "roles/login/attributes",
        "legacy_quota_rebound": "legacy quota window trigger",
    }
    missing_failures = {"ingest_revoke_execute", "ingest_revoke_payload_insert", "ingest_revoke_meta_select",
                        "guard_revoke_reload", "guard_revoke_log_insert", "guard_revoke_monitor",
                        "capture_revoke_execute", "maint_revoke_login",
                        "sampler_revoke_execute", "sampler_revoke_cursor_select", "sampler_revoke_quota_delete", "sampler_nologin",
                        "cleanup_revoke_execute", "advisory_revoke_owner", "advisory_revoke_writer", "leader_revoke_sampler",
                        "grant_execute", "leader_processing_worker", "worker_revoke_standby", "worker_nologin",
                        "ledger_revoke_hourly", "ledger_nologin"}
    statistics_failures = {
        "array_expression": "sensitive expression-index statistics targets",
        "integer_expression": "sensitive expression-index statistics targets",
        "array_retained": "no preexisting sensitive statistics",
        "integer_retained": "no preexisting expression-index statistics",
    }
    function_failures = {
        "catalog_public": "pg_catalog function ACL differs from template1",
        "catalog_role": "effective EXECUTE",
        "maint_stat_file": "pg_catalog function ACL differs from template1",
        "owner_stat_file_overload": "pg_catalog function ACL differs from template1",
    }
    system_failures = {
        "system_public": "system relation ACL differs from template1",
        "system_column": "system column ACL differs from template1",
        "system_local": "system relation ACL differs from template1",
    }
    executed = 0
    assert only is None or only <= {name for name, _, _ in controls}, f"unknown quick controls: {only}"
    for name, mutation, cleanup in controls:
        if only is not None and name not in only:
            continue
        fixture = pg.clone("journal_negative_" + name)
        acl.check(fixture)
        try:
            fixture.run(mutation)
            try:
                acl.check(fixture)
            except AssertionError as error:
                label = str(error).split(":")[0]
                if name in initial_failures:
                    assert initial_failures[name] in str(error), f"negative {name} failed for unrelated reason: {error}"
                if name in missing_failures:
                    assert "missing=[" in str(error) and "missing=[]" not in str(error), f"negative {name} must report the missing right: {error}"
                if name in statistics_failures:
                    assert label == statistics_failures[name], f"negative {name} failed for unrelated reason: {error}"
                if name in function_failures:
                    assert function_failures[name] in str(error), f"negative {name} failed for unrelated reason: {error}"
                if name in system_failures:
                    assert system_failures[name] in str(error), f"negative {name} failed for unrelated reason: {error}"
                print(f"journal-negative-{name}: audit RED as required ({error})", flush=True)
                executed += 1
            else:
                raise AssertionError(f"negative {name} did not turn audit red")
        finally:
            if name in ("system_public", "system_column"):
                restore_shared_control(fixture, cleanup, column=name == "system_column")
            elif cleanup:
                fixture.run(cleanup)
    acl.check(pg)
    return executed


def restore_shared_control(pg: Database, cleanup: str, *, column: bool) -> None:
    """Restore exact NULL/empty ACLs, then verify the entire trusted inventory."""
    saved = pg.shared_system_acl
    assert saved, "missing trusted pre-migration shared system ACL baseline"
    kind = "columns" if column else "relations"
    key = ("pg_catalog", "pg_authid", "rolpassword") if column else ("pg_catalog", "pg_authid")
    raw = saved[kind][key]["acl"]
    value = "NULL" if raw is None else acl.literal(raw) + "::aclitem[]"
    # GRANT followed by REVOKE can materialize a default ACL formerly stored as
    # NULL. Only this fixed catalog field in our disposable cluster is restored.
    if column:
        restore = f"UPDATE pg_catalog.pg_attribute SET attacl={value} WHERE attrelid='pg_catalog.pg_authid'::regclass AND attname='rolpassword'"
    else:
        restore = f"UPDATE pg_catalog.pg_class SET relacl={value} WHERE oid='pg_catalog.pg_authid'::regclass"
    try:
        try:
            pg.run(cleanup)
        finally:
            pg.run(restore)
    finally:
        acl.equal(acl.catalog_relations(pg, shared_only=True), saved, "shared system ACL restore verification")


def catalog_negative_controls(pg: Database) -> int:
    controls = (
        ("lo_public", "SELECT lo_from_bytea(987654321,decode('6a6f75726e616c2d61636c2d70726f6265','hex')); GRANT SELECT ON LARGE OBJECT 987654321 TO PUBLIC", "large objects must be absent"),
        ("lo_empty", "SELECT lo_create(987654321)", "large objects must be absent"),
        ("fdw", "CREATE FOREIGN DATA WRAPPER journal_probe; GRANT USAGE ON FOREIGN DATA WRAPPER journal_probe TO PUBLIC", "ACL object inventory differs from baseline: pg_foreign_data_wrapper.fdwacl"),
        ("server", "CREATE FOREIGN DATA WRAPPER journal_probe; CREATE SERVER journal_probe FOREIGN DATA WRAPPER journal_probe; GRANT USAGE ON FOREIGN SERVER journal_probe TO PUBLIC", "pg_foreign_server.srvacl"),
        ("domain", "CREATE DOMAIN journal.probe AS integer; REVOKE USAGE ON DOMAIN journal.probe FROM PUBLIC; GRANT USAGE ON DOMAIN journal.probe TO journal_maint", "pg_type.typacl"),
        ("language", "GRANT USAGE ON LANGUAGE sql TO journal_maint", "catalog ACL differs from baseline: pg_language.lanacl"),
        ("tablespace", "GRANT CREATE ON TABLESPACE pg_default TO journal_maint", "catalog ACL differs from baseline: pg_tablespace.spcacl"),
        ("parameter", "GRANT SET ON PARAMETER log_min_duration_statement TO journal_maint", "pg_parameter_acl.paracl"),
        # S4: ALTER SYSTEM only on synchronous_standby_names, and exactly that one.
        ("guard_alter_other", "GRANT ALTER SYSTEM ON PARAMETER wal_sender_timeout TO journal_guard", "pg_parameter_acl.paracl"),
        ("guard_revoke_parameter", "REVOKE ALTER SYSTEM ON PARAMETER synchronous_standby_names FROM journal_guard", "pg_parameter_acl.paracl"),
    )
    columns = acl.catalog.discovered_columns(pg)
    print("journal-catalog-acl-columns: " + json.dumps(columns, sort_keys=True), flush=True)
    executed = 0
    for name, mutation, reason in controls:
        fixture = pg.clone("journal_negative_" + name)
        acl.check(fixture)
        before = acl.catalog.inventory(fixture, [], shared_only=True)
        try:
            fixture.run(mutation)
            try:
                acl.check(fixture)
            except AssertionError as error:
                assert reason in str(error), f"negative {name} failed for unrelated reason: {error}"
                print(f"journal-negative-{name}: audit RED as required ({error})", flush=True)
                executed += 1
            else:
                raise AssertionError(f"negative {name} did not turn audit red")
        finally:
            if name in ("tablespace", *PARAMETER_CONTROLS):
                restore_catalog_control(fixture, name, before)
    acl.check(pg)
    return executed


def catalog_discovery_controls(pg: Database) -> int:
    """Exercise view coverage in a clone without modifying pg_catalog itself."""
    fixture = pg.clone("journal_negative_acl_view")
    fixture.run("CREATE SCHEMA acl_fixture; CREATE VIEW acl_fixture.v AS SELECT '{}'::aclitem[] AS someacl")
    controls = (("view_unhandled", None, "unhandled ACL column v.someacl"),
                ("view_derived_mismatch", {("v", "someacl"): ("pg_class", "relacl")},
                 "derived ACL view definition mismatch: v.someacl"))
    executed = 0
    for name, rules, reason in controls:
        try:
            acl.catalog.discover(fixture, schema="acl_fixture", derived=rules)
        except AssertionError as error:
            assert reason in str(error), f"negative {name} failed for unrelated reason: {error}"
            print(f"journal-negative-{name}: audit RED as required ({error})", flush=True)
            executed += 1
        else:
            raise AssertionError(f"negative {name} did not turn audit red")
    return executed


# Shared pg_parameter_acl controls: (parameter, cleanup statement).
PARAMETER_CONTROLS = {
    "parameter": ("log_min_duration_statement", "REVOKE SET ON PARAMETER log_min_duration_statement FROM journal_maint"),
    "guard_alter_other": ("wal_sender_timeout", "REVOKE ALTER SYSTEM ON PARAMETER wal_sender_timeout FROM journal_guard"),
    "guard_revoke_parameter": ("synchronous_standby_names", "GRANT ALTER SYSTEM ON PARAMETER synchronous_standby_names TO journal_guard"),
}


def restore_catalog_control(pg: Database, name: str, before: dict) -> None:
    """Restore exactly the one mutated shared row in the disposable fixture."""
    if name == "tablespace":
        raw = before[("pg_tablespace.spcacl", ("pg_default",))]["acl"]
        value = "NULL" if raw is None else acl.literal(raw) + "::aclitem[]"
        cleanup = "REVOKE CREATE ON TABLESPACE pg_default FROM journal_maint"
        restore = f"UPDATE pg_catalog.pg_tablespace SET spcacl={value} WHERE spcname='pg_default'"
    else:
        parameter, cleanup = PARAMETER_CONTROLS[name]
        saved = before.get(("pg_parameter_acl.paracl", (parameter,)))
        if saved is None:
            # REVOKE may retain a row holding an empty/default ACL. The trusted
            # snapshot had no row: remove only this exact control-created row.
            restore = f"DELETE FROM pg_catalog.pg_parameter_acl WHERE parname={acl.literal(parameter)}"
        else:
            value = "NULL" if saved["acl"] is None else acl.literal(saved["acl"]) + "::aclitem[]"
            restore = f"UPDATE pg_catalog.pg_parameter_acl SET paracl={value} WHERE parname={acl.literal(parameter)}"
    try:
        try:
            pg.run(cleanup)
        finally:
            pg.run(restore)
    finally:
        acl.equal(acl.catalog.inventory(pg, [], shared_only=True), before, "shared catalog ACL restore verification")


def advisory_lock_selftest(root: Path = ROOT) -> None:
    counts = {owner: 0 for owners in ADVISORY_LOCKS.values() for owner in owners}
    paths = sorted((root / "crates/ingestion/src").rglob("*.rs"))
    paths += sorted((root / "migrations/journal").glob("*.up.sql"))
    for path in paths:
        text = re.sub(r"/\*.*?\*/", "", path.read_text(), flags=re.S)
        text = re.sub(r"//[^\n]*|--[^\n]*", "", text)
        relative = str(path.relative_to(root))
        if relative.startswith(LEADER_MODULES):
            direct = re.search(r"\bpg_\w*advisory\w*\s*\(", text, re.I)
            assert not direct, f"direct advisory call in {relative}: {direct.group(0) if direct else ''}"
        for call in re.finditer(r"\bpg_(?:try_)?advisory(?:_xact)?_lock(?:_shared)?\s*\(([^)]*)\)", text, re.I):
            arguments = call.group(1)
            if not re.search(r"\b10601\b", arguments):
                continue
            values = re.fullmatch(r"\s*10601\s*,\s*(\d+)\s*", arguments)
            assert values, f"unrecognized class 10601 lock in {relative}: {arguments}"
            key = (10601, int(values.group(1)))
            assert key in ADVISORY_LOCKS, f"unregistered advisory lock {key} in {relative}"
            owners = ADVISORY_LOCKS[key]
            # The routine lives in versioned migrations: the last CREATE FUNCTION before the call.
            functions = re.findall(r"\bCREATE\s+(?:OR\s+REPLACE\s+)?FUNCTION\s+([\w.]+)", text[:call.start()], re.I)
            assert relative.startswith("migrations/journal/") and functions and functions[-1].lower() in owners, f"wrong owner for {key}: {relative} (taken only by {owners})"
            counts[functions[-1].lower()] += 1
    missing = {key: count for key, count in counts.items() if not count}
    assert not missing, f"registered advisory locks missing acquisitions: {counts}"


def offline_tests(pattern: str, directory: Path = ROOT / "scripts/ci/tests") -> int:
    """A renamed or emptied test file must fail here, not pass on zero tests."""
    result = subprocess.run([sys.executable, "-I", "-m", "unittest", "discover", "-s", str(directory), "-p", pattern],
                            text=True, capture_output=True)
    sys.stderr.write(result.stderr)
    ran = re.search(r"^Ran (\d+) tests? in ", result.stderr, re.M)
    count = int(ran.group(1)) if ran else 0
    if result.returncode or not count:
        raise RuntimeError(f"journal selftests: {pattern} failed or ran no tests (exit {result.returncode}, ran {count})")
    return count


def selftests() -> None:
    advisory_lock_selftest()
    fast_parts_guard_selftest()
    fast_parts_stays_in_tests()
    for pattern in ("journal_ci_test.py", "journal_paths_test.py", "journal_evidence_test.py", "ingest_evidence_test.py", "journal_runtime_test.py", "journal_counted_test.py", "journal_window_test.py"):
        offline_tests(pattern)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_acl_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_fixtures_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_catalog_acl_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_acl_policy_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_s2_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_s3_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_s4_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_s5_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/journal_readback_checks.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_s6_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_worker_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_ledger_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_s7_test.py")], check=True)
    subprocess.run([sys.executable, "-I", str(ROOT / "scripts/ci/tests/journal_s8_test.py")], check=True)
    # py_compile is part of this mandatory step, not an unregistered manual test.
    subprocess.run([sys.executable, "-I", "-m", "py_compile", *[str(ROOT / "scripts/ci" / name) for name in ("journal_schema.py", "journal_paths.py", "journal_evidence.py", "journal_runtime.py", "journal_acl.py", "journal_catalog_acl.py", "tests/journal_catalog_acl_test.py", "tests/journal_acl_policy_test.py", "tests/journal_counted_test.py", "tests/journal_window_test.py", "journal_fixtures.py", "journal_advisory.py", "tests/journal_acl_test.py", "tests/journal_fixtures_test.py", "tests/journal_s2_test.py", "tests/journal_s3_test.py", "tests/journal_s4_test.py", "tests/journal_s5_test.py", "tests/journal_s6_test.py", "tests/journal_worker_test.py", "tests/journal_ledger_test.py", "journal_s6.py", "journal_worker.py", "journal_ledger.py", "journal_processing.py", "journal_purge.py", "deletion_e2e.py", "journal_restore_live.py", "journal_e3.py", "journal_e4.py", "journal_e5.py", "journal_e6.py", "journal_e7.py", "journal_e8.py", "journal_readback_checks.py", "journal_e2_support.py", "tests/journal_s7_test.py", "tests/journal_s8_test.py", *[name + ".py" for name in E2_MODULES])]], check=True)


def e2_cases() -> list[tuple[str, Any]]:
    """Every registered S2 E2 case, in module order; names are unique."""
    cases = [case for name in E2_MODULES for case in sibling(name).CASES]
    names = [name for name, _ in cases]
    assert len(names) == len(set(names)) and len(names) >= 40, names
    return cases


def quick() -> dict[str, int]:
    """The mandatory gate of every run: migrations, the exact ACL audit and the canonical red controls."""
    build_cli()
    with transport.Postgres() as cluster:
        counts = quick_cluster(cluster, full=False)
    # 3-02 S1: embed the two-node worker_reader LSN probe in journal-schema.
    e3 = sibling("journal_e3")
    worker = sibling("journal_worker")
    with e3.TwoNode() as nodes:
        e3.migrate(nodes)
        lsn = worker.worker_lsn(nodes, database=e3.DATABASE)
    counts = {**counts, "worker_lsn": 1, "journal_operator_acl_audit": journal_operator_acl_audit()}
    sibling("journal_evidence").write(ROOT, "journal-schema", counts)
    print(f"journal-schema: native migrations + exact ACL + {counts['executed_red_controls']} canonical red controls "
          f"(grant, membership, overload) + worker_reader LSN {lsn} + journal_operator ACL audit PASS; "
          f"all {red_controls()} controls, "
          f"fixtures, S6/S1 worker SQL and E2 run in journal-live", flush=True)
    return counts


# 4-08 S16: journal_operator's LOGIN, pg_hba and column grants on a scratch postgres:18.6-bookworm
# (`--pull=never`, the image journal_e3 and cp_postgres already use), plus the stand's HBA script.
OPERATOR_AUDIT_TESTS = 1
OPERATOR_AUDIT = ROOT / "tests/journal_operator_acl_audit.py"
OPERATOR_AUDIT_IMAGE = "postgres:18.6-bookworm"


def journal_operator_acl_audit() -> int:
    source = OPERATOR_AUDIT.read_text()
    if '"--pull=never"' not in source or f'"{OPERATOR_AUDIT_IMAGE}"' not in source:
        raise RuntimeError(f"journal_operator_acl_audit: {OPERATOR_AUDIT.name} no longer runs {OPERATOR_AUDIT_IMAGE} "
                           "with --pull=never; update OPERATOR_AUDIT_IMAGE")
    local = subprocess.run(["docker", "image", "inspect", "--format", "{{.Id}}", OPERATOR_AUDIT_IMAGE],
                           capture_output=True, text=True)
    if local.returncode:
        raise RuntimeError(f"journal_operator_acl_audit: image {OPERATOR_AUDIT_IMAGE} is not local and the audit runs "
                           f"it with --pull=never; `docker pull {OPERATOR_AUDIT_IMAGE}` (journal-schema's own "
                           "disposable cluster pulls it on a normal run)")
    ran = offline_tests(OPERATOR_AUDIT.name, OPERATOR_AUDIT.parent)
    if ran != OPERATOR_AUDIT_TESTS:
        raise RuntimeError(f"journal_operator_acl_audit: ran {ran} tests, expected {OPERATOR_AUDIT_TESTS}")
    return ran


def build_cli() -> None:
    subprocess.run(["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"], cwd=ROOT,
                   env={**os.environ, "SQLX_OFFLINE": "true", "CARGO_BUILD_JOBS": "1"}, check=True)


def prepared_journal(cluster: Any) -> Database:
    """`journal_s1` migrated, with the settings, session and advisory fixtures, ACL audited twice."""
    cluster.run("CREATE DATABASE journal_s1")
    pg = Database(cluster, "journal_s1")
    assert pg.run("SHOW server_version_num").startswith("18"), "requires PostgreSQL18"
    # template1 shares cluster-global catalogs. Capture them before any
    # migration/control can change PUBLIC protection in both databases.
    pg.shared_system_acl = acl.catalog_relations(pg, shared_only=True)
    pg.shared_catalog_acl = acl.catalog.shared_snapshot(pg)
    migrate(pg)
    acl.check(pg)
    fixtures = sibling("journal_fixtures")
    fixtures.settings(pg, acl.load())
    fixtures.sessions(pg, acl.load())
    fixtures.advisory(pg, acl.load())
    acl.check(pg)
    return pg


# One live suite of this step alone, on its own migrated journal (4-06 tail):
# `--live-only deletion-e2e [--test NAME ...]`. The suite keeps its own checks
# (exact test list, `1 passed` per test); the caller provides the services.
# `--live-only journal-restore` (whole suite only) starts its own ClickHouse
# and control plane and needs no compose services.
LIVE_ONLY = {"deletion-e2e": "deletion_e2e", "journal-restore": "journal_restore_live"}


# Test only: replaced parts go within seconds (the e2e compresses a two-hour
# window into minutes). Mounted by e2e_clickhouse() alone; every stand and
# production ClickHouse config lives in compose, config/, infra/ or deploy/,
# and fast_parts_stays_in_tests() refuses the file and its settings there.
FAST_PARTS = ROOT / "crates/worker/tests/deletion_e2e_live/clickhouse_fast_parts.xml"
E2E_CLICKHOUSE_PREFIX = "metrilark-deletion-e2e-ch"
CLICKHOUSE_LOGINS = ("MIGRATION", "WORKER", "BUILDER", "QUERY_RO", "MAINT", "REPROCESS", "BACKUP")
COMPOSE_FILE = "docker-compose.dev.yml"
COMPOSE_CLICKHOUSE_IMAGE = re.compile(
    r"^\s*image:\s*(clickhouse/clickhouse-server:[^\s@]+@sha256:[0-9a-f]{64})\s*$", re.M)
# Where a mount of the test file could come from: stand and production
# configs, the scripts that start stands or CI services, the workflows.
FAST_PARTS_NAME_SCOPE = ("config", "infra", "deploy", "scripts/dev", ".github")
# Where ClickHouse server configs live: none may set the shortened cleanup,
# so a copy of the test file under another name is caught as well.
FAST_PARTS_SETTINGS_SCOPE = ("config", "infra", "deploy", "scripts/dev")
FAST_PARTS_SETTINGS = re.compile(
    rb"\b(old_parts_lifetime|cleanup_delay_period|max_cleanup_delay_period"
    rb"|merge_tree_clear_old_parts_interval_seconds)\b")


def scope_files(root: Path, directories: tuple[str, ...], extra: list[Path]) -> list[Path]:
    places = [*root.glob("docker-compose*.yml"), *extra, *[root / d for d in directories]]
    return sorted({p for place in places for p in ([place] if place.is_file() else place.rglob("*"))
                   if p.is_file() and ".terraform" not in p.parts})


def fast_parts_leaks(root: Path, name: str) -> list[str]:
    """Files outside the tests that name the override or set its cleanup settings."""
    by_name = scope_files(root, FAST_PARTS_NAME_SCOPE, sorted((root / "scripts/ci").glob("*.sh")))
    leaks = [f"{p.relative_to(root)}: names {name}" for p in by_name if name.encode() in p.read_bytes()]
    by_setting = scope_files(root, FAST_PARTS_SETTINGS_SCOPE, [])
    return leaks + [f"{p.relative_to(root)}: sets {match.group(1).decode()}" for p in by_setting
                    for match in [FAST_PARTS_SETTINGS.search(p.read_bytes())] if match]


def fast_parts_stays_in_tests() -> None:
    """The test-only ClickHouse override reaches no stand or production config."""
    assert FAST_PARTS.is_file() and "/tests/" in FAST_PARTS.as_posix(), FAST_PARTS
    leaks = fast_parts_leaks(ROOT, FAST_PARTS.name)
    assert not leaks, f"test-only ClickHouse cleanup outside the e2e: {leaks}"


def fast_parts_guard_selftest() -> None:
    """The guard catches a copy under another name and a mount from each scanned place."""
    import tempfile

    name = FAST_PARTS.name
    planted = {
        "config/clickhouse/zz_cleanup.xml": "<clickhouse><merge_tree><old_parts_lifetime>1</old_parts_lifetime></merge_tree></clickhouse>",
        "deploy/local-staging/clickhouse-parts.xml": "<clickhouse><merge_tree><max_cleanup_delay_period>1</max_cleanup_delay_period></merge_tree></clickhouse>",
        "scripts/dev/staging-up.sh": f"docker run -v ./crates/worker/tests/deletion_e2e_live/{name}:/etc/x.xml\n",
        "scripts/ci/lib.sh": f"mount {name}\n",
        ".github/workflows/ci.yml": f"- {name}\n",
        "docker-compose.dev.yml": f"      - ./{name}:/etc/clickhouse-server/config.d/x.xml\n",
    }
    for path, text in planted.items():
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / "config/clickhouse").mkdir(parents=True)
            (root / "config/clickhouse/server.xml").write_text("<clickhouse><merge_tree/></clickhouse>")
            assert fast_parts_leaks(root, name) == [], "clean tree"
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            (root / path).write_text(text)
            leaks = fast_parts_leaks(root, name)
            assert len(leaks) == 1 and leaks[0].startswith(f"{path}: "), (path, leaks)
    print(f"fast-parts guard: {len(planted)} planted leaks caught, clean tree passes", flush=True)


def compose_clickhouse_image() -> str:
    """The pinned image compose runs; the e2e must not drift from it."""
    images = set(COMPOSE_CLICKHOUSE_IMAGE.findall((ROOT / COMPOSE_FILE).read_text()))
    if len(images) != 1:
        raise RuntimeError(f"{COMPOSE_FILE}: expected one pinned clickhouse-server image, found {sorted(images)}")
    return images.pop()


def http_ready(url: str) -> bool:
    try:
        with urllib.request.urlopen(f"{url}/ping", timeout=2) as response:
            return response.status == 200
    except OSError:
        return False


def expected_fast_parts(path: Path) -> dict[str, str]:
    """The merge_tree settings the test file sets; an unreadable or empty file is an error."""
    import xml.etree.ElementTree as ElementTree

    merge_tree = ElementTree.parse(path).getroot().find("merge_tree")
    settings = {child.tag: (child.text or "").strip() for child in merge_tree} if merge_tree is not None else {}
    if not settings:
        raise RuntimeError(f"{path}: no <merge_tree> settings, the e2e would run on production-like parts timings")
    empty = sorted(name for name, value in settings.items() if not value)
    if empty:
        raise RuntimeError(f"{path}: empty value for {empty}")
    return settings


def fast_parts_mismatches(expected: dict[str, str], observed: dict[str, str]) -> list[str]:
    """Settings the server did not pick up (absent or other value)."""
    return [f"{name}: want {want}, server has {observed.get(name, 'nothing')}"
            for name, want in sorted(expected.items()) if observed.get(name) != want]


def read_merge_tree_settings(url: str, password: str, names: list[str]) -> dict[str, str]:
    """Effective server-wide MergeTree defaults, read over HTTP as the migration login."""
    listed = ", ".join(f"'{name}'" for name in names)
    query = f"SELECT name, value FROM system.merge_tree_settings WHERE name IN ({listed}) FORMAT TSV"
    request = urllib.request.Request(f"{url}/?{urllib.parse.urlencode({'query': query})}",
                                     headers={"X-ClickHouse-User": "metrilark", "X-ClickHouse-Key": password})
    with urllib.request.urlopen(request, timeout=10) as response:
        rows = [line.split("\t") for line in response.read().decode().splitlines() if line]
    return {row[0]: row[1] for row in rows if len(row) == 2}


def assert_fast_parts_applied(url: str, password: str) -> None:
    expected = expected_fast_parts(FAST_PARTS)
    missing = fast_parts_mismatches(expected, read_merge_tree_settings(url, password, sorted(expected)))
    assert not missing, f"e2e ClickHouse did not pick up the test parts config: {missing}"


@contextmanager
def e2e_clickhouse(*, one_secret: bool = False) -> Iterator[dict[str, str]]:
    """A throwaway ClickHouse 26.8 with the production config plus FAST_PARTS; yields its env.

    `one_secret`: every login gets the same random secret, for fixtures that
    log in as several users with one password (restore_verify_live)."""
    fast_parts_guard_selftest()
    fast_parts_stays_in_tests()
    image = compose_clickhouse_image()
    shared = hashlib.sha256(os.urandom(32)).hexdigest()[:32]
    secret = {login: shared if one_secret else hashlib.sha256(os.urandom(32)).hexdigest()[:32]
              for login in CLICKHOUSE_LOGINS}
    name = f"{E2E_CLICKHOUSE_PREFIX}-{os.urandom(4).hex()}"
    users = {f"METRILARK_DEV_CLICKHOUSE_{login}_PASSWORD": value for login, value in secret.items()}
    docker_env = {"CLICKHOUSE_SKIP_USER_SETUP": "1", "CLICKHOUSE_USER": "metrilark",
                  "CLICKHOUSE_PASSWORD": secret["MIGRATION"], "CLICKHOUSE_DB": "metrilark",
                  "CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT": "0", **users}
    config = ROOT / "config/clickhouse"
    # Named up front and removed by that name: a `docker run` that fails after
    # creating the container leaves nothing behind either.
    try:
        subprocess.run(["docker", "run", "-d", "--pull", "never", "--name", name,
                        "--ulimit", "nofile=262144:262144", "--tmpfs", "/var/lib/clickhouse:rw",
                        "-p", "127.0.0.1::8123",
                        *[arg for key, value in docker_env.items() for arg in ("-e", f"{key}={value}")],
                        "-v", f"{config / 'server.xml'}:/etc/clickhouse-server/config.d/metrilark.xml:ro",
                        "-v", f"{FAST_PARTS}:/etc/clickhouse-server/config.d/zz_test_fast_parts.xml:ro",
                        "-v", f"{config / 'users.xml'}:/etc/clickhouse-server/users.xml:ro", image],
                       check=True, capture_output=True, text=True)
        port = subprocess.check_output(["docker", "port", name, "8123"], text=True).strip().rsplit(":", 1)[1]
        url = f"http://127.0.0.1:{port}"
        deadline = time.monotonic() + 60
        while not http_ready(url):
            if time.monotonic() > deadline:
                logs = subprocess.run(["docker", "logs", "--tail", "30", name], capture_output=True, text=True)
                raise RuntimeError(f"e2e ClickHouse did not become ready: {(logs.stdout + logs.stderr)[-3000:]}")
            time.sleep(0.5)
        assert_fast_parts_applied(url, secret["MIGRATION"])
        env = {**users, "METRILARK_DEV_CLICKHOUSE_PORT": port}
        for section, (user, login) in {"CLICKHOUSE": ("metrilark", "MIGRATION"),
                                       "CLICKHOUSE_BUILDER": ("builder", "BUILDER"),
                                       "CLICKHOUSE_QUERY": ("query_ro", "QUERY_RO"),
                                       "CLICKHOUSE_MAINT": ("maint", "MAINT")}.items():
            env |= {f"METRILARK__{section}__URL": url, f"METRILARK__{section}__USER": user,
                    f"METRILARK__{section}__DATABASE": "metrilark", f"METRILARK__{section}__PASSWORD": secret[login]}
        yield env
    finally:
        subprocess.run(["docker", "rm", "-f", "-v", name], capture_output=True)


@contextmanager
def fast_parts_environment() -> Iterator[None]:
    """The process env points at the throwaway fast-parts ClickHouse; the old env returns after.

    The e2e must not use the compose ClickHouse: its replaced parts take 8-12 minutes to go
    (5-07 h2). The suite's cargo env is a copy of this process's env."""
    saved = dict(os.environ)
    with e2e_clickhouse() as clickhouse:
        os.environ.update(clickhouse)
        try:
            yield
        finally:
            os.environ.clear()
            os.environ.update(saved)


def restore_live(pg: Database) -> int:
    """journal_restore_live.py on clones of an untouched migrated journal, with its one-secret ClickHouse."""
    restore = sibling("journal_restore_live")
    with e2e_clickhouse(one_secret=True) as clickhouse:
        passed = restore.run(pg, clickhouse)
    assert passed == restore.EXPECTED_COUNT, "journal-restore: incomplete acceptance"
    return passed


def live_only(suite: str, tests: list[str]) -> int:
    module = sibling(LIVE_ONLY[suite])
    unknown = sorted(set(tests) - set(module.EXPECTED_TESTS))
    assert not unknown, f"{suite}: unknown tests {unknown}"
    # prepared_journal migrates with target/debug/metrilark; a lone suite may come first.
    build_cli()
    if suite == "journal-restore":
        # Each binary runs whole on its own clone (shared cursor, pause, leader key, tables).
        assert not tests, "journal-restore: --test is not supported, the suite runs whole"
        with transport.Postgres() as cluster:
            passed = restore_live(prepared_journal(cluster))
        print(f"{suite}: {passed} of {len(module.EXPECTED_TESTS)} live tests PASS", flush=True)
        return passed
    with transport.Postgres() as cluster, fast_parts_environment():
        pg = prepared_journal(cluster)
        passed = one_by_one(module, pg, tests) if tests else module.run(pg)
    expected = len(tests) if tests else len(module.EXPECTED_TESTS)
    assert passed == expected, f"{suite}: incomplete acceptance"
    print(f"{suite}: {passed} of {len(module.EXPECTED_TESTS)} live tests PASS", flush=True)
    return passed


def one_by_one(module: Any, pg: Database, tests: list[str]) -> int:
    """The suite's own loop for chosen tests: a clone each, the full list checked, `1 passed` each."""
    passed = 0
    for name in tests:
        db = pg.clone(f"deletion_e2e_{name[:40]}")
        try:
            env = module.environment(pg, db.name)
            if passed == 0:
                listed = module.listed_tests(env)
                assert listed == set(module.EXPECTED_TESTS), f"{name}: test list differs: {sorted(listed)}"
            result = subprocess.run([*module.CARGO, name, "--", "--ignored", "--exact", "--nocapture"], cwd=ROOT,
                                    env=env, text=True, capture_output=True, timeout=900)
            sys.stdout.write(result.stdout[-8000:])
            sys.stderr.write(result.stderr[-4000:])
            assert result.returncode == 0 and module.PASSED.search(result.stdout), f"{name} failed: exit={result.returncode}"
            passed += 1
        finally:
            pg.cluster.run(f'DROP DATABASE "{db.name}" WITH (FORCE)')
            pg.harness_databases.discard(db.name)
    return passed


def quick_suites(pg: Database, pristine: Database) -> dict[str, int]:
    """The quick path on `pg`; `pristine` is `pg` as migrated, for suites that bootstrap it themselves."""
    reds = negative_controls(pg, only=QUICK_CONTROLS)
    assert reds == len(QUICK_CONTROLS), f"quick red controls executed={reds}, required={len(QUICK_CONTROLS)}"
    # 3-02 S1 smoke: commit_processing without the processing leader lock is refused.
    sibling("journal_worker").commit_without_lock(pg)
    # 3-02 S4: CAS/restart/SQL-shape checks under worker_reader (library only).
    # Bootstraps `pg` (ready()); the ledger, purge and deletion suites below rely on it.
    sibling("journal_processing").run(pg)
    # 3-03 S3: ledger cycle_live E3 on journal clone + owned CP.
    sibling("journal_ledger").run_cycle_live(pg)
    # 4-06 S7: journal_purge as journal_maint on journal clones.
    purged = sibling("journal_purge")
    purge_live = purged.run(pg)
    assert purge_live == len(purged.EXPECTED_TESTS), "journal-purge: incomplete acceptance"
    # 4-06 S21: the worker's deletion cycle end to end on journal clones.
    e2e = sibling("deletion_e2e")
    with fast_parts_environment():
        assert e2e.run(pg) == len(e2e.EXPECTED_TESTS), "deletion-e2e: incomplete acceptance"
    # 4-07 S4: failover LOGIN grants and the shared processing leader key.
    failover = sibling("journal_failover")
    assert failover.run(pg, acl, fresh_journal) == len(failover.EXPECTED_TESTS), "journal-failover: incomplete acceptance"
    # 4-07 S13: the shared allocator core as the actual failover LOGIN; its test
    # calls journal.bootstrap_dataset(), which refuses an initialised journal.
    allocator = sibling("journal_allocator")
    assert allocator.run(pristine) == len(allocator.EXPECTED_TESTS), "journal-allocator: incomplete acceptance"
    return {"executed_red_controls": reds, "e2": 0, "commit_without_lock": 1, "processing_e4": 1, "ledger_e3": 1,
            "purge_live": purge_live}


def quick_cluster(cluster: Any, *, full: bool) -> dict[str, int]:
    """Single-PostgreSQL acceptance. `full` adds every red control, the SQL fixtures, S6 and E2:
    108 controls are 108 database clones with two audits each, far beyond a ten-minute gate."""
    pg = prepared_journal(cluster)
    fixtures = sibling("journal_fixtures")
    if not full:
        # journal_processing bootstraps `pg` (e1) and the suites after it build on
        # that; the allocator test bootstraps e1 itself, so it gets a copy of the
        # journal as migrated, taken before anything touches it.
        pristine = pg.clone("journal_migrated")
        try:
            return quick_suites(pg, pristine)
        finally:
            pg.cluster.run(f'DROP DATABASE "{pristine.name}" WITH (FORCE)')
            pg.harness_databases.discard(pristine.name)
    # 4-07 S12/S23b first: its clones need the journal as migrated, before any
    # suite below touches it (bootstrap, lineage). Deferred with this step only.
    restore_live(pg)
    reds = negative_controls(pg) + catalog_negative_controls(pg) + catalog_discovery_controls(pg)
    assert reds == red_controls(), f"red controls executed={reds}, registered={red_controls()}"
    fixtures.ddl(pg.clone("journal_ddl"))
    fixtures.operator(pg.clone("journal_future_operator"), acl.load())
    sibling("journal_s6").run(pg, acl)
    sibling("journal_worker").run(pg, acl)
    sibling("journal_ledger").run(pg, acl)
    sibling("journal_advisory").run(pg, acl)
    failover = sibling("journal_failover")
    assert failover.run(pg, acl, fresh_journal) == len(failover.EXPECTED_TESTS), "journal-failover: incomplete acceptance"
    allocator = sibling("journal_allocator")
    assert allocator.run(pg) == len(allocator.EXPECTED_TESTS), "journal-allocator: incomplete acceptance"
    acl.check(pg)
    executed = sibling("journal_e2_support").run_cases(pg, e2_cases())
    acl.check(pg)
    assert executed == len(e2_cases()), "E2 acceptance incomplete"
    print(f"journal-live: native migrations + exact ACL + {reds} red controls + fixtures + S6 SQL + E2 {executed} cases PASS", flush=True)
    return {"executed_red_controls": reds, "e2": executed}


def live() -> dict[str, int]:
    # 2-30: `ingest` and `worker` as processes on an empty journal. First, so a
    # red stack ends the run before the heavy suites and no evidence is written.
    stack = sibling("ingest_stack")
    ingest_stack_count = stack.run()
    assert ingest_stack_count == len(stack.EXPECTED_TESTS), "ingest-stack: incomplete acceptance"
    build_cli()
    with transport.Postgres() as cluster:
        single = quick_cluster(cluster, full=True)
    # E3 owns its own two-node primary + synchronous standby cluster; E4 (the
    # real journal-guard process) and E6 (the real budget_sampler loop, with
    # the E4 guard builds) run after it on the same fixture.
    e3 = sibling("journal_e3")
    e4 = sibling("journal_e4")
    e6 = sibling("journal_e6")
    e7 = sibling("journal_e7")
    e4.build_guards()
    with e3.TwoNode() as nodes:
        e3.migrate(nodes)
        passed = e3.run_tests(nodes)
        guarded = e4.run_tests(nodes)
        sampled = e6.run_tests(nodes)
        cleaned = e7.run_tests(nodes)
    # E5 owns its own two-node cluster (lifecycle leaves of journal_part; the
    # E3 fixture leaves would be foreign there) and the native actor in both
    # containers; the actor build cache stays in its named volume.
    e5 = sibling("journal_e5")
    actor = e5.build_actor()
    with e5.E5Nodes() as nodes:
        readbacks = e5.run_tests(nodes, e5.prepare(nodes, actor))
    runtime = sibling("journal_runtime")
    runtime_count = runtime.run()
    assert runtime_count == len(runtime.EXPECTED_TESTS), "runtime acceptance incomplete"
    e8 = sibling("journal_e8")
    composed = e8.run()
    counts = {**single,
              "e3": passed, "e3_adapter": passed, "e4": guarded, "e5": readbacks,
              "e6": sampled, "e7": cleaned, "runtime": runtime_count, "e8": composed,
              "ingest-stack": ingest_stack_count}
    for module, count in ((e3, passed), (e4, guarded), (e5, readbacks),
                          (e6, sampled), (e7, cleaned), (e8, composed)):
        assert count == len(module.EXPECTED_TESTS), f"{module.__name__}: incomplete acceptance"
    sibling("journal_evidence").write(ROOT, "journal-live", counts)
    print(f"journal-live: E3 {passed} + adapter {passed} + E4 {guarded} + E5 {readbacks} + E6 {sampled} + E7 {cleaned} + runtime {runtime_count} + E8 {composed} PASS", flush=True)
    return counts


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--source-only", action="store_true", help="offline selftests only")
    mode.add_argument("--live", action="store_true", help="heavy live acceptance only")
    mode.add_argument("--live-only", choices=sorted(LIVE_ONLY), help="one live suite alone (deletion-e2e: services from the env; journal-restore: owns its services)")
    parser.add_argument("--test", action="append", default=[], help="with --live-only deletion-e2e: one test of the suite")
    args = parser.parse_args()
    if args.test and not args.live_only:
        parser.error("--test needs --live-only")
    if args.live_only:
        # The suite alone: the offline selftests are --source-only's job.
        live_only(args.live_only, args.test)
        return
    selftests()
    if args.source_only:
        return
    if args.live:
        live()
    else:
        quick()


def red_controls() -> int:
    """Registered negative controls that must turn the audit red."""
    source = Path(__file__).read_text()
    blocks = [source.split(f"def {name}(", 1)[1].split("\n    )\n", 1)[0] for name in ("negative_controls", "catalog_negative_controls")]
    discovery = source.split("def catalog_discovery_controls(", 1)[1].split("def restore_catalog_control", 1)[0]
    count = sum(len(re.findall(r'^        \("[a-z_]+", ', block, re.M)) for block in blocks)
    return count + len(re.findall(r'\("view_[a-z_]+", ', discovery))


if __name__ == "__main__":
    main()
