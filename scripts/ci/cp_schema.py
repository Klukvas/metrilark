#!/usr/bin/env python3
"""Ticket 1-03: policy/source controls, real PG18 migration/ACL/invariant gate."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import uuid
from pathlib import Path

# -I intentionally ignores PYTHONPATH/current directory; load only owned siblings.
import importlib.util
import sys


def sibling(name: str):
    spec = importlib.util.spec_from_file_location(
        name, Path(__file__).with_name(name + ".py")
    )
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


policy_module = sibling("cp_policy")
source = sibling("cp_source_checks")
transport = sibling("cp_postgres")
catalog = sibling("cp_catalog")
behavior = sibling("cp_behavior")
review = sibling("cp_review_regressions")
billing = sibling("cp_billing_schema")
export_schema = sibling("cp_export_schema")
restore_schema = sibling("cp_restore_schema")
later_grants = sibling("cp_later_grants")
ingest_pause_schema = sibling("cp_ingest_pause_schema")
maintenance_notice_schema = sibling("cp_maintenance_notice_schema")
org_set_plan_schema = sibling("cp_org_set_plan_schema")
user_identity_schema = sibling("cp_user_identity_schema")
restore_bodies = sibling("cp_restore_bodies")
registry_reconcile = sibling("cp_registry_reconcile")
ROOT = Path(__file__).resolve().parents[2]


def migrate(pg) -> None:
    for _ in range(2):
        result = subprocess.run(
            [str(ROOT / "target/debug/metrilark"), "migrate"],
            cwd=ROOT,
            env=pg.env(),
            capture_output=True,
            text=True,
            timeout=30,
        )
        assert (
            result.returncode == 0
            and result.stdout == "control-plane migrations applied\n"
            and not result.stderr
        ), (result.returncode, result.stdout, result.stderr)
    actual = pg.run(
        "SELECT version,encode(checksum,'hex') FROM _sqlx_migrations WHERE success ORDER BY version"
    ).splitlines()
    expected = [
        str(path.name.split("_")[0])
        + "\t"
        + hashlib.sha384(path.read_bytes()).hexdigest()
        for path in sorted((ROOT / "migrations/postgres").glob("*.up.sql"))
    ]
    assert (
        actual == expected
    ), "embedded migration checksums differ from current SQL source"
    print("cp-migrations: native CLI up + idempotent redrive PASS")


def migration_failure(pg, code: str, version: int | None = None,
                      sqlstate: str | None = None, overrides: dict[str, str] | None = None) -> None:
    result = subprocess.run(
        [str(ROOT / "target/debug/metrilark"), "migrate"], cwd=ROOT,
        env={**pg.env(), "RUST_LOG": "error", **(overrides or {})},
        capture_output=True, text=True, timeout=30,
    )
    assert result.returncode != 0, code
    assert result.stderr == code + "\n", "migration stderr must be one stable code"
    lines = result.stdout.splitlines()
    assert len(lines) == 1, "migration failure must emit exactly one event"
    event = json.loads(lines[0])
    assert event["message"] == "control plane migration failed"
    assert event["code"] == code
    assert event.get("version") == version
    assert event.get("sqlstate") == sqlstate
    output = result.stdout + result.stderr
    for private in [
        "throwaway-ci", "wrong-password-canary", "private-migration-canary", "cp_api",
        "SELECT ", "DO $", "RAISE", "control plane role already exists", "postgres://",
    ]:
        assert private not in output, "migration output contains private database data"


def applied_migration_failures(pg) -> None:
    version = 202611130001
    checksum = pg.run(f"SELECT encode(checksum,'hex') FROM _sqlx_migrations WHERE version={version}")
    try:
        pg.run(f"UPDATE _sqlx_migrations SET checksum=decode('00','hex') WHERE version={version}")
        migration_failure(pg, "control_plane_migration_checksum_mismatch", version)
    finally:
        pg.run(f"UPDATE _sqlx_migrations SET checksum=decode('{checksum}','hex') WHERE version={version}")
    try:
        pg.run(f"UPDATE _sqlx_migrations SET success=false WHERE version={version}")
        migration_failure(pg, "control_plane_migration_dirty", version)
    finally:
        pg.run(f"UPDATE _sqlx_migrations SET success=true WHERE version={version}")
    try:
        pg.run("INSERT INTO _sqlx_migrations (version,description,success,checksum,execution_time) VALUES (999999999999,'private-migration-canary',true,decode('00','hex'),0)")
        migration_failure(pg, "control_plane_migration_unknown_applied", 999999999999)
    finally:
        pg.run("DELETE FROM _sqlx_migrations WHERE version=999999999999")
    print("cp-migrations: checksum/dirty/unknown-applied private-output checks PASS")


def preflight_failure(pg) -> None:
    pg.run("CREATE ROLE cp_api NOLOGIN")
    try:
        migration_failure(pg, "control_plane_migration_preflight_conflict", 202611130001, "P0001")
    finally:
        pg.run("DROP ROLE cp_api")
    print("cp-migrations: clean-database preflight conflict private-output check PASS")


def password_failure(pg) -> None:
    # The owned cluster normally trusts TCP. Override only this disposable login,
    # restoring the exact HBA bytes even if the CLI/output assertion fails.
    role = "migration_password_probe"
    hba_path = pg.run("SHOW hba_file")
    original = subprocess.check_output(["docker", "exec", pg.name, "cat", hba_path])
    pg.run(f"CREATE ROLE {role} LOGIN PASSWORD 'throwaway-ci'")
    def write_hba(content: bytes) -> None:
        subprocess.run(["docker", "exec", "-i", pg.name, "sh", "-c", 'cat > "$1"', "sh", hba_path], input=content, check=True, capture_output=True)
        pg.run("SELECT pg_reload_conf()")
    try:
        write_hba(f"host all {role} all scram-sha-256\n".encode() + original)
        migration_failure(pg, "migration_credentials_invalid", sqlstate="28P01", overrides={
            "METRILARK__MIGRATION_DB__USER": role,
            "METRILARK__MIGRATION_DB__PASSWORD": "wrong-password-canary",
        })
    finally:
        write_hba(original)
        pg.run(f"DROP ROLE {role}")
    print("cp-migrations: wrong-password private-output check PASS")


def before_state(pg) -> str:
    return pg.run(
        "SELECT EXISTS(SELECT 1 FROM pg_database d CROSS JOIN LATERAL aclexplode(COALESCE(d.datacl,acldefault('d',d.datdba))) a WHERE d.datname=current_database() AND a.grantee=0 AND a.privilege_type='TEMPORARY'),EXISTS(SELECT 1 FROM pg_namespace n CROSS JOIN LATERAL aclexplode(COALESCE(n.nspacl,acldefault('n',n.nspowner))) a WHERE n.nspname='public' AND a.grantee=0 AND a.privilege_type='USAGE'),EXISTS(SELECT 1 FROM pg_namespace n CROSS JOIN LATERAL aclexplode(COALESCE(n.nspacl,acldefault('n',n.nspowner))) a WHERE n.nspname='public' AND a.grantee=0 AND a.privilege_type='CREATE'),EXISTS(SELECT 1 FROM pg_extension WHERE extname='pgcrypto'),EXISTS(SELECT 1 FROM pg_roles WHERE rolname='ledger_writer'),to_regtype('public.quota_state_input') IS NOT NULL,to_regtype('public.quota_state_project_input') IS NOT NULL"
    )


def version_of(path: Path) -> int:
    return int(path.name.split("_")[0])


def down(pg, through: int | None = None) -> None:
    """Full down; `through` limits it to a partial state migrated up to that version."""
    for path in sorted((ROOT / "migrations/postgres").glob("*.down.sql"), reverse=True):
        if through is None or version_of(path) <= through:
            pg.run("BEGIN;\n" + path.read_text() + "\nCOMMIT;")
    assert (
        pg.run(
            "SELECT count(*) FROM pg_roles WHERE rolname='cp_owner' OR rolname IN ('cp_api','cp_janitor','cp_operator_cli','cp_readonly','cp_ingest','salt_rotator','cp_collector','cp_deletion_runner','cp_restore','cp_failover','ledger_writer')"
        )
        == "0"
    )
    assert (
        pg.run(
            "SELECT count(*) FROM pg_class WHERE relnamespace='public'::regnamespace AND relkind IN ('r','p','v','S') AND relname <> '_sqlx_migrations'"
        )
        == "0"
    )
    assert (
        pg.run(
            "SELECT count(*) FROM pg_db_role_setting s WHERE NOT EXISTS (SELECT 1 FROM pg_roles r WHERE r.oid=s.setrole) AND s.setrole<>0"
        )
        == "0"
    ), "role settings outlived their role"
    assert pg.run("SELECT count(*) FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace WHERE n.nspname='public' AND t.typname IN ('quota_state_input','quota_state_project_input','ingest_outcome_hourly_input','ingest_outcome_last_input','sdk_seen_input')") == "0", "composite types survived DOWN"
    assert pg.run("SELECT count(*) FROM pg_proc WHERE pronamespace='public'::regnamespace AND proname IN ('quota_seed','quota_state_upsert','quota_anomaly_report','ledger_record_ordinary_seal','ledger_restore_gap','diagnostic_token_lookup','diagnostic_token_reserve','diagnostic_token_outcome','ingest_outcome_report','sdk_seen_report')") == "0", "routines survived DOWN"
    pg.run("DELETE FROM _sqlx_migrations")
    print("cp-migrations: complete down, no product roles/objects PASS")


FOLLOWUPS = ROOT / "migrations/postgres/202611240001_ingest_followups"


def followups_down_up(pg) -> None:
    """2-29 down restores the salt_rotator defaults and the 1-03 stub; up returns both."""
    settings = "SELECT array_to_string(rolconfig,'|') FROM pg_roles WHERE rolname='salt_rotator'"
    configured = pg.run(settings)
    assert {"lock_timeout=5s", "statement_timeout=25s"} <= set(configured.split("|")), configured
    assert pg.run("SHOW lock_timeout; SHOW statement_timeout;", "salt_rotator") == "5s\n25s"
    sources = "SELECT md5(prosrc) FROM pg_proc WHERE proname IN ('backend_key_touch','project_materialize_timezone') ORDER BY proname"
    live = pg.run(sources)
    pg.run("BEGIN;\n" + FOLLOWUPS.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        remaining = pg.run(settings).split("|")
        assert not [s for s in remaining if s.startswith(("lock_timeout=", "statement_timeout="))], remaining
        assert pg.run("SHOW lock_timeout", "salt_rotator") == "0"
        error = pg.run("SELECT public.backend_key_touch(NULL::uuid,NULL::boolean)", "cp_ingest", fail=True)
        assert "not available in this stage" in error, error
    finally:
        pg.run("BEGIN;\n" + FOLLOWUPS.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(settings) == configured and pg.run(sources) == live
    print("cp-migrations: 2-29 salt_rotator timeouts; down restores defaults/stub; up again PASS")


BACKFILL_BASE = 202611130011
PLAN_VERSION = 202611200001


def migrate_partially(pg, through: int = BACKFILL_BASE) -> None:
    """Apply migrations up to BACKFILL_BASE exactly as sqlx records them.

    The native migrator embeds every migration and has no target version, so
    the earlier files run through psql, each in its own transaction like
    sqlx's, and get the _sqlx_migrations row sqlx itself would write: same
    DDL, version, description and SHA-384 checksum of the file bytes. The
    native `migrate` then validates those rows and applies only the rest.
    """
    pg.run(
        "CREATE TABLE IF NOT EXISTS _sqlx_migrations (version BIGINT PRIMARY KEY, description TEXT NOT NULL, installed_on TIMESTAMPTZ NOT NULL DEFAULT now(), success BOOLEAN NOT NULL, checksum BYTEA NOT NULL, execution_time BIGINT NOT NULL)"
    )
    assert pg.run("SELECT count(*) FROM _sqlx_migrations") == "0"
    for path in sorted((ROOT / "migrations/postgres").glob("*.up.sql")):
        version = version_of(path)
        if version > through:
            continue
        description = path.name.removesuffix(".up.sql").split("_", 1)[1].replace("_", " ")
        checksum = hashlib.sha384(path.read_bytes()).hexdigest()
        pg.run(
            "BEGIN;\n" + path.read_text()
            + f"\n;INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) VALUES({version},'{description}',true,decode('{checksum}','hex'),-1);\nCOMMIT;"
        )


def seed_trial_orgs(pg, trial_starts: dict[str, str]) -> dict[str, str]:
    """One owner-backed organization per label; value is the trial_started_at SQL."""
    user, ids = str(uuid.uuid4()), {label: str(uuid.uuid4()) for label in trial_starts}
    statements = [f"INSERT INTO public.\"user\"(id) VALUES('{user}');"]
    for label, organization in ids.items():
        statements.append(
            f"INSERT INTO organization(id,name,created_by,trial_eligible,trial_started_at) VALUES('{organization}','Backfill','{user}',true,{trial_starts[label]}); INSERT INTO membership(organization_id,user_id,role) VALUES('{organization}','{user}','owner');"
        )
    pg.run("BEGIN; " + " ".join(statements) + " COMMIT;")
    return ids


def backfill_unaligned_fails(pg) -> None:
    migrate_partially(pg)
    seed_trial_orgs(pg, {"unaligned": "date_trunc('hour', now()) - interval '2 days' + interval '17 minutes'"})
    migration_failure(pg, "control_plane_migration_execute_failed", PLAN_VERSION, "23514")
    state = pg.run(
        "SELECT (SELECT max(version) FROM _sqlx_migrations), (SELECT count(*) FROM _sqlx_migrations), to_regclass('public.plan') IS NULL, to_regclass('public.plan_version') IS NULL, NOT EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid='public.project'::regclass AND attname='timezone_floor_date'), (SELECT NOT rolcanlogin FROM pg_roles WHERE rolname='cp_ingest'), (SELECT rolconfig::text NOT LIKE '%timeout%' FROM pg_roles WHERE rolname='salt_rotator')"
    )
    assert state == f"{BACKFILL_BASE}\t11\tt\tt\tt\tt\tt", state
    down(pg, BACKFILL_BASE)
    print("cp-migrations: plan_version backfill, unaligned trial_started_at fails closed without partial state PASS")


def backfill_aligned(pg) -> None:
    migrate_partially(pg)
    ids = seed_trial_orgs(pg, {"trial": "date_trunc('hour', now()) - interval '2 days'", "none": "NULL"})
    migrate(pg)
    trial, none = ids["trial"], ids["none"]
    assert pg.run(
        f"SELECT count(*), bool_and(v.version=1 AND v.effective_from=o.trial_started_at AND v.limits_effective_at=o.trial_started_at AND v.plan_id='trial' AND (v.included_events,v.stop_point_pct,v.trusted_stop_pct,v.tolerance,v.staging_limit) IS NOT DISTINCT FROM (p.included_events,p.stop_point_pct,p.trusted_stop_pct,p.tolerance,p.staging_limit)) FROM plan_version v JOIN organization o ON o.id=v.organization_id JOIN plan p ON p.id='trial' WHERE v.organization_id='{trial}'"
    ) == "1\tt"
    assert pg.run(f"SELECT count(*) FROM plan_version WHERE organization_id='{none}'") == "0"
    assert pg.run(
        f"SELECT plan_kind, version, effective_from=ingest_allowed_from FROM organization_plan_view WHERE organization_id='{trial}'", "cp_ingest"
    ) == "trial\t1\tt"
    assert pg.run(
        f"SELECT plan_kind IS NULL, version IS NULL FROM organization_plan_view WHERE organization_id='{none}'", "cp_ingest"
    ) == "t\tt"
    print("cp-migrations: plan_version backfill on a non-empty 202611130011 database PASS")



def quota_upgrade(pg) -> None:
    """Real 2-32 data/ACL -> 2-03 -> down -> up, including an existing view OID."""
    baseline = 202611270001
    migrate_partially(pg, baseline)
    trial_starts = {"active": "date_trunc('hour',now(),'UTC')-interval '2 days'", "expired": "date_trunc('hour',now(),'UTC')-interval '31 days'", "held": "date_trunc('hour',now(),'UTC')"}
    ids = seed_trial_orgs(pg, {label: "NULL" for label in (*trial_starts, "internal")})
    # 2-02 creates the first version on UPDATE of the trial marker. Inserting
    # an already-marked organization would bypass that existing trigger.
    for label, started_at in trial_starts.items():
        organization = ids[label]
        pg.run(f"UPDATE organization SET trial_started_at={started_at} WHERE id='{organization}'", "cp_api")
        assert pg.run(f"SELECT count(*),bool_and(v.version=1 AND v.plan_id='trial' AND v.effective_from=o.trial_started_at AND v.limits_effective_at=o.trial_started_at) FROM plan_version v JOIN organization o ON o.id=v.organization_id WHERE v.organization_id='{organization}'") == "1\tt", f"upgrade fixture lacks the real initial trial version: {label}"
    pg.run(f"INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id) VALUES('{ids['internal']}',1,date_trunc('hour',now(),'UTC'),now(),'internal'); INSERT INTO registry_hold(registry_seq,kind,organization_id) VALUES(93001,'organization','{ids['held']}')")
    old_columns = policy_module.load()[0]["view_grants"]["cp_ingest"]["organization_plan_view"][:-1]
    column_sql = "SELECT attname,format_type(atttypid,atttypmod) FROM pg_attribute WHERE attrelid='public.organization_plan_view'::regclass AND attnum BETWEEN 1 AND 18 ORDER BY attnum"
    acl_sql = "SELECT grantee,column_name,privilege_type FROM information_schema.role_column_grants WHERE table_schema='public' AND table_name='organization_plan_view' AND column_name<>'window_credit' ORDER BY 1,2,3"
    data_sql = "SELECT " + ",".join(old_columns) + " FROM public.organization_plan_view ORDER BY organization_id,version"
    owner_sql = "SELECT pg_get_userbyid(relowner) FROM pg_class WHERE oid='public.organization_plan_view'::regclass"
    count_sql = "SELECT count(*) FROM pg_attribute WHERE attrelid='public.organization_plan_view'::regclass AND attnum>0 AND NOT attisdropped"
    before = (pg.run(column_sql), pg.run(acl_sql), pg.run(owner_sql), pg.run(data_sql, "cp_ingest"), pg.run(data_sql, "cp_api"))
    assert pg.run(count_sql) == "18"
    oid = pg.run("SELECT 'public.organization_plan_view'::regclass::oid")
    migrate(pg)
    assert pg.run("SELECT 'public.organization_plan_view'::regclass::oid") == oid, "upgrade recreated the existing plan view"
    assert pg.run(count_sql) == "19"
    assert (pg.run(column_sql), pg.run(acl_sql), pg.run(owner_sql), pg.run(data_sql, "cp_ingest"), pg.run(data_sql, "cp_api")) == before
    newer = [path for path in sorted((ROOT / "migrations/postgres").glob("*.down.sql"), reverse=True) if version_of(path)>baseline]
    for path in newer:
        pg.run("BEGIN;\n" + path.read_text() + "\nCOMMIT;")
    pg.run(f"DELETE FROM _sqlx_migrations WHERE version>{baseline}")
    assert pg.run(count_sql) == "18", "2-03 DOWN retained an appended view column"
    assert (pg.run(column_sql), pg.run(acl_sql), pg.run(owner_sql), pg.run(data_sql, "cp_ingest"), pg.run(data_sql, "cp_api")) == before, "2-03 DOWN did not restore old plan data/columns/ACL"
    assert pg.run("SELECT to_regclass('public.subscription') IS NULL,to_regclass('public.ledger_restore_gap_operation') IS NULL,to_regtype('public.quota_state_input') IS NULL,NOT EXISTS(SELECT 1 FROM pg_roles WHERE rolname='ledger_writer')") == "t\tt\tt\tt"
    migrate(pg)
    assert pg.run(count_sql) == "19"
    assert (pg.run(column_sql), pg.run(acl_sql), pg.run(owner_sql), pg.run(data_sql, "cp_ingest"), pg.run(data_sql, "cp_api")) == before
    down(pg)
    print("cp-migrations: 2-03 populated upgrade preserves view OID/18 columns/types/ACL/trial/internal/hold; down/up PASS")

def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-only", action="store_true")
    parser.add_argument(
        "--container", help="developer-owned fixture already started by this task"
    )
    args = parser.parse_args()
    review.source_regressions()
    later_grant_errors = later_grants.check_repository(export_schema, restore_schema)
    assert not later_grant_errors, "\n".join(later_grant_errors)
    print("cp-migrations: down/up harness lists cover every later grant to cp_deletion_runner, cp_failover, cp_restore PASS")
    subprocess.run(
        [sys.executable, "-I", str(ROOT / "scripts/ci/cp_policy.py")], check=True
    )
    if args.source_only:
        return
    subprocess.run(
        ["cargo", "build", "--locked", "-p", "metrilark-cli", "--bin", "metrilark"],
        cwd=ROOT,
        env={**os.environ, "SQLX_OFFLINE": "true", "CARGO_BUILD_JOBS": "1"},
        check=True,
    )
    policy, manifest = policy_module.load()
    grants = policy_module.expand(policy, manifest) | policy_module.view_grants(policy)
    with transport.Postgres(args.container) as pg:
        # Existing developer fixture was migrated by the collaborating CLI
        # developer. New CI fixture captures pristine restoration state.
        initial = before_state(pg) if not args.container else None
        migrate(pg)
        sibling("cp_query_privileges").run(pg)
        applied_migration_failures(pg)
        password_failure(pg)
        catalog.check(pg, policy, manifest, grants, ROOT)
        behavior.stubs(pg, policy, manifest)
        behavior.registration(pg)
        behavior.terminal(pg)
        behavior.owners(pg)
        behavior.allocator(pg)
        behavior.evidence_ids(pg)
        behavior.views_and_registry(pg)
        behavior.ingest_plan(pg)
        behavior.backend_key_touch(pg)
        behavior.timezone_purge(pg)
        behavior.collector_grants(pg)
        behavior.goal_funnel_grants(pg)
        behavior.deletion_runner_grants(pg)
        behavior.restore_roles_grants(pg)
        behavior.primary_goal_same_project_fk(pg)
        billing.billing_grants(pg)
        billing.billing_down_up(pg)
        billing.lifecycle_down_up(pg)
        export_schema.export_deletion_down_up(pg)
        export_schema.export_open_down_up(pg)
        export_schema.deletion_runner_down_up(pg)
        export_schema.lifecycle_fence_down_up(pg)
        export_schema.lifecycle_operator_down_up(pg)
        export_schema.lifecycle_advance_down_up(pg)
        restore_schema.operator_event_check_accepts_maintenance_actions(pg)
        restore_schema.restore_expand_down_up(pg)
        restore_schema.restore_roles_down_up(pg)
        ingest_pause_schema.operator_event_check_accepts_4_08_actions(pg)
        ingest_pause_schema.operator_event_4_08_down_up(pg)
        maintenance_notice_schema.operator_event_check_accepts_maintenance_notice(pg)
        maintenance_notice_schema.operator_event_maintenance_notice_down_up(pg)
        org_set_plan_schema.operator_event_org_set_plan_down_up(pg)
        user_identity_schema.user_identity_contract(pg)
        user_identity_schema.user_identity_down_up(pg)
        restore_bodies.run(pg)
        registry_reconcile.run(pg)
        behavior.operator_cli_reprocess_grants(pg)
        behavior.ledger_writer_grants(pg)
        behavior.quota_contract(pg)
        behavior.diagnostics_contract(pg)
        behavior.lifecycle(pg)
        followups_down_up(pg)
        catalog.check(pg, policy, manifest, grants, ROOT)
        down(pg)
        if initial is not None:
            assert (
                before_state(pg) == initial
            ), "DOWN failed to restore database/schema/extension prestate"
        preflight_failure(pg)
        quota_upgrade(pg)
        if initial is not None:
            assert before_state(pg) == initial, "quota DOWN changed prestate"
        # Backfill runs on this owned, empty database between the two full
        # migrations; it ends fully migrated, as the next checks expect.
        backfill_unaligned_fails(pg)
        if initial is not None:
            assert before_state(pg) == initial, "partial DOWN left prestate changes"
        backfill_aligned(pg)
        catalog.check(pg, policy, manifest, grants, ROOT)
    # The custom migration-role/default-ACL fixture is a separate cluster;
    # PostgreSQL roles are cluster-wide. Never run the two fixtures together.
    subprocess.run(
        [sys.executable, "-u", "-I", str(ROOT / "scripts/ci/cp_review_native.py")],
        check=True,
    )
    print(
        "postgres-schema: source + native up/down/up/redrive + real ACL/state/concurrency PASS"
    )


if __name__ == "__main__":
    main()
