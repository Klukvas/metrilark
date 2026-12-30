"""4-07 S2: the restore expand migration on real PostgreSQL.

`operator_event.action` gains `maintenance.pause` and `maintenance.resume`
(`metrilark maintenance pause|resume` under `cp_failover`, data-model
`operator_event`). The migration only widens the CHECK: `cp_failover` gets its
rights from S3's migration, not this one; the 4-08 actions came with 4-08 S12's
migration (cp_ingest_pause_schema.py) and `email.maintenance_notice` with 4-08
S15b's (cp_maintenance_notice_schema.py), which the down/up here undoes first,
newest first.
The down gives back the exact 3-13 CHECK and refuses while a `maintenance.*`
row exists; a second up gives back the exact 4-07 shape.

4-07 S3: the restore roles migration goes back to two NOLOGIN roles without a
grant and returns them with the model's grants.
"""
from __future__ import annotations

import re
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/postgres/202612160007_restore_expand"
ROLES_MIGRATION = ROOT / "migrations/postgres/202612160008_restore_roles"
# 4-07 S6 grants cp_failover EXECUTE on its new registry_orphan_insert: a real
# rollback undoes it first.
BODIES_B_MIGRATION = ROOT / "migrations/postgres/202612160010_restore_bodies_b"
# `org.set_plan` widens the operator_event CHECK last.
ORG_SET_PLAN_MIGRATION = ROOT / "migrations/postgres/202612290002_operator_event_org_set_plan"
READ_TOKEN_MIGRATION = ROOT / "migrations/postgres/202612290001_api_read_token"
USER_IDENTITY_MIGRATION = ROOT / "migrations/postgres/202612300001_user_identity"
# 4-07 S7b and S21b add cp_restore column grants the S3 down does not name:
# a real rollback undoes them first, newest first.
LATER_GRANT_MIGRATIONS = (
    # ADR-0014 grants cp_failover the removal of user_identity rows.
    USER_IDENTITY_MIGRATION,
    # ADR-0013 grants cp_failover the revocation of api_read_token.
    READ_TOKEN_MIGRATION,
    # 4-07 R-16 grants cp_failover EXECUTE on deletion_registry_seq_floor.
    ROOT / "migrations/postgres/202612190010_registry_seq_floor",
    ROOT / "migrations/postgres/202612170002_restore_environment_ids",
    ROOT / "migrations/postgres/202612160013_restore_manifest_seq",
    BODIES_B_MIGRATION,
)
# 4-08 S12 and S15b widen the same CHECK later: a real rollback undoes them
# first, newest first.
LATER_CHECK_MIGRATIONS = (
    ORG_SET_PLAN_MIGRATION,
    # ADR-0013 widens the audit_event CHECK that 4-08 S12 rewrites.
    READ_TOKEN_MIGRATION,
    ROOT / "migrations/postgres/202612170003_operator_event_maintenance_notice",
    ROOT / "migrations/postgres/202612170001_operator_event_4_08",
)
# scripts/ci/cp_later_grants.py fails offline (cp_schema.py --source-only) when a
# migration after ROLES_MIGRATION grants a table, column or routine right to
# either role and is missing from LATER_GRANT_MIGRATIONS.
# Migrations the scan reports that leave no grant behind: {stem: reason}.
RESTORE_GRANT_ALLOW: dict[str, str] = {}
RESTORE_ROLES = ("cp_failover", "cp_restore")
MAINTENANCE_ACTIONS = ("maintenance.pause", "maintenance.resume")
STILL_REFUSED = ("maintenance.unknown", "restore.unknown")
SHAPE = (
    "SELECT convalidated,pg_get_constraintdef(oid) FROM pg_constraint"
    " WHERE conrelid='public.operator_event'::regclass AND conname='operator_event_action_check'"
)
SYSTEM_TARGET = "00000000-0000-0000-0000-000000000000"


def actions(shape: str) -> set[str]:
    return set(re.findall(r"'([^']+)'::text", shape))


def insert(pg, action: str, *, fail: bool = False) -> str:
    event_id = str(uuid.uuid4())
    result = pg.run(
        "INSERT INTO public.operator_event(id,actor_kind,target_type,target_id,action,details)"
        " VALUES(:'id','operator','system',:'target',:'action','{}')",
        fail=fail,
        variables={"id": event_id, "target": SYSTEM_TARGET, "action": action},
    )
    return result if fail else event_id


def operator_event_check_accepts_maintenance_actions(pg) -> None:
    validated, _ = pg.run(SHAPE).split("\t")
    assert validated == "t", "the widened CHECK must be validated"
    ids = [insert(pg, action) for action in MAINTENANCE_ACTIONS]
    try:
        stored = pg.run(
            "SELECT string_agg(action, ',' ORDER BY action) FROM public.operator_event WHERE id = ANY(:'ids'::uuid[])",
            variables={"ids": "{" + ",".join(ids) + "}"},
        )
        assert stored == ",".join(sorted(MAINTENANCE_ACTIONS)), stored
    finally:
        pg.run("DELETE FROM public.operator_event WHERE id = ANY(:'ids'::uuid[])", variables={"ids": "{" + ",".join(ids) + "}"})
    for action in STILL_REFUSED:
        error = insert(pg, action, fail=True)
        assert "operator_event_action_check" in error, (action, error)
    # The pause and resume events are cp_failover's: S I operator_event from S3.
    rights = pg.run(
        "SELECT rolcanlogin, has_any_column_privilege('cp_failover','public.operator_event','INSERT'),"
        " has_any_column_privilege('cp_failover','public.operator_event','SELECT'),"
        " has_any_column_privilege('cp_failover','public.operator_event','UPDATE')"
        " FROM pg_roles WHERE rolname='cp_failover'"
    )
    assert rights == "t\tt\tt\tf", f"cp_failover writes operator events, never rewrites them: {rights}"
    print("cp-migrations: 4-07 S2 operator_event CHECK accepts maintenance.pause/resume; unknown actions refused; cp_failover S I only PASS")


def restore_expand_down_up(pg) -> None:
    head_shape = pg.run(SHAPE)
    for migration in LATER_CHECK_MIGRATIONS:
        pg.run("BEGIN;\n" + migration.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        expand_down_up(pg)
    finally:
        for migration in reversed(LATER_CHECK_MIGRATIONS):
            pg.run("BEGIN;\n" + migration.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(SHAPE) == head_shape, "4-08 expand ups after the 4-07 down/up differ from head"


def expand_down_up(pg) -> None:
    up_shape = pg.run(SHAPE)
    assert set(MAINTENANCE_ACTIONS) <= actions(up_shape), up_shape
    down_sql = "BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;"
    kept = insert(pg, "maintenance.pause")
    try:
        error = pg.run(down_sql, fail=True)
        assert "operator_event_action_check" in error, error
        assert pg.run(SHAPE) == up_shape, "a refused down must leave the 4-07 CHECK in place"
    finally:
        pg.run("DELETE FROM public.operator_event WHERE id=:'id'", variables={"id": kept})
    pg.run(down_sql)
    try:
        validated, definition = pg.run(SHAPE).split("\t")
        assert validated == "t", "down must give back a validated CHECK"
        assert actions(definition) == actions(up_shape) - set(MAINTENANCE_ACTIONS), definition
        assert "quarantine.reprocess" in actions(definition), definition
    finally:
        pg.run("BEGIN;\n" + MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(SHAPE) == up_shape, "restore expand up after down differs from the first up"
    print("cp-migrations: 4-07 S2 restore expand up -> down (3-13 CHECK, refused while maintenance rows exist) -> up PASS")


def restore_roles_down_up(pg) -> None:
    """The S3 down leaves both roles NOLOGIN without a grant; up restores them.

    Runs after the billing and lifecycle down/ups, which re-create
    provider_outbox and organization.autodelete_warned_at without the
    cp_failover column grants (4-04 predates the role); this up re-grants them,
    as the real ordered migration does.
    """
    def state(role: str) -> list[str]:
        return pg.run(
            f"SELECT rolcanlogin,has_schema_privilege('{role}','public','USAGE'),"
            f" (SELECT count(*) FROM information_schema.role_column_grants WHERE grantee='{role}'),"
            f" (SELECT count(*) FROM information_schema.role_table_grants WHERE grantee='{role}'),"
            # Product routines only: pgcrypto's members keep their PUBLIC EXECUTE.
            " (SELECT count(*) FROM pg_proc p WHERE p.pronamespace='public'::regnamespace"
            "  AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid='pg_proc'::regclass AND d.objid=p.oid AND d.deptype='e')"
            f"  AND has_function_privilege('{role}',p.oid,'EXECUTE'))"
            f" FROM pg_roles WHERE rolname='{role}'"
        ).split("\t")

    for migration in LATER_GRANT_MIGRATIONS:
        pg.run("BEGIN;\n" + migration.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    pg.run("BEGIN;\n" + ROLES_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        for role in RESTORE_ROLES:
            assert state(role) == ["f", "f", "0", "0", "0"], (role, state(role))
            error = pg.run("SELECT 1", role, fail=True)
            assert "not permitted to log in" in error, error
    finally:
        pg.run("BEGIN;\n" + ROLES_MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
        for migration in reversed(LATER_GRANT_MIGRATIONS):
            pg.run("BEGIN;\n" + migration.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    for role, functions in zip(RESTORE_ROLES, ("9", "3")):
        login, usage, columns, tables, execute = state(role)
        assert [login, usage, execute] == ["t", "t", functions], (role, state(role))
        assert int(columns) > 0, (role, columns)
        assert pg.run("SELECT session_user", role) == role
    print("cp-migrations: 4-07 S3 restore roles up -> down (NOLOGIN, no grants, no EXECUTE) -> up PASS")
