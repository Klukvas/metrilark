"""4-08 S12: the operator-actions expand migration on real PostgreSQL.

`operator_event.action` gains `ingest.pause`, `ingest.resume` and
`org.internal_create`; `audit_event.action` gains `operator.ingest.pause` and
`operator.ingest.resume` (`metrilark ingest pause|resume`, decision 2-24;
finding A-9). The migration widens only the two CHECKs and changes no grant:
`cp_operator_cli` already writes both journals and only the three pause
columns of `environment`. The down gives back the exact 4-07 and 1-16 CHECKs
and refuses while a row of a 4-08 action exists; a second up gives back the
exact 4-08 shape. 4-08 S15b widens the operator_event CHECK later
(cp_maintenance_notice_schema.py): the down/up here undoes it first, as a real
rollback does.
"""
from __future__ import annotations

import re
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/postgres/202612170001_operator_event_4_08"
MAINTENANCE_NOTICE_MIGRATION = ROOT / "migrations/postgres/202612170003_operator_event_maintenance_notice"
# ADR-0013 widens the audit_event CHECK later still: undone first, redone last.
# `org.set_plan` widens the operator_event CHECK last.
ORG_SET_PLAN_MIGRATION = ROOT / "migrations/postgres/202612290002_operator_event_org_set_plan"
READ_TOKEN_MIGRATION = ROOT / "migrations/postgres/202612290001_api_read_token"
LATER_MIGRATIONS = (ORG_SET_PLAN_MIGRATION, READ_TOKEN_MIGRATION, MAINTENANCE_NOTICE_MIGRATION)
OPERATOR_ACTIONS = ("ingest.pause", "ingest.resume", "org.internal_create")
AUDIT_ACTIONS = ("operator.ingest.pause", "operator.ingest.resume")
STILL_REFUSED = ("ingest.unknown", "org.internal_delete")
SHAPES = (
    "SELECT conname,convalidated,pg_get_constraintdef(oid) FROM pg_constraint"
    " WHERE conname IN ('operator_event_action_check','audit_event_action_check')"
    " AND conrelid IN ('public.operator_event'::regclass,'public.audit_event'::regclass)"
    " ORDER BY conname"
)
OPERATOR_GRANTS = (
    "SELECT table_name,privilege_type,count(*) FROM information_schema.role_column_grants"
    " WHERE grantee='cp_operator_cli' GROUP BY 1,2 ORDER BY 1,2"
)
SYSTEM_TARGET = "00000000-0000-0000-0000-000000000000"


def shapes(pg) -> dict[str, tuple[str, set[str]]]:
    rows = [line.split("\t") for line in pg.run(SHAPES).splitlines()]
    return {name: (validated, set(re.findall(r"'([^']+)'::text", definition))) for name, validated, definition in rows}


def insert(pg, action: str, *, fail: bool = False) -> str:
    event_id = str(uuid.uuid4())
    result = pg.run(
        "INSERT INTO public.operator_event(id,actor_kind,target_type,target_id,action,details)"
        " VALUES(:'id','operator','environment',:'target',:'action','{}')",
        fail=fail,
        variables={"id": event_id, "target": SYSTEM_TARGET, "action": action},
    )
    return result if fail else event_id


def delete(pg, ids: list[str]) -> None:
    pg.run(
        "DELETE FROM public.operator_event WHERE id = ANY(:'ids'::uuid[])",
        variables={"ids": "{" + ",".join(ids) + "}"},
    )


def operator_event_check_accepts_4_08_actions(pg) -> None:
    current = shapes(pg)
    assert {name: validated for name, (validated, _) in current.items()} == {
        "audit_event_action_check": "t",
        "operator_event_action_check": "t",
    }, current
    assert set(OPERATOR_ACTIONS) <= current["operator_event_action_check"][1], current
    assert set(AUDIT_ACTIONS) <= current["audit_event_action_check"][1], current
    ids = [insert(pg, action) for action in OPERATOR_ACTIONS]
    delete(pg, ids)
    for action in STILL_REFUSED + AUDIT_ACTIONS:
        error = insert(pg, action, fail=True)
        assert "operator_event_action_check" in error, (action, error)
    # The pause is cp_operator_cli's: S I on both journals, never a rewrite,
    # and of environment only the three pause columns to update.
    rights = pg.run(
        "SELECT has_any_column_privilege('cp_operator_cli','public.operator_event','INSERT'),"
        " has_any_column_privilege('cp_operator_cli','public.audit_event','INSERT'),"
        " has_any_column_privilege('cp_operator_cli','public.operator_event','UPDATE'),"
        " has_any_column_privilege('cp_operator_cli','public.audit_event','UPDATE'),"
        " has_table_privilege('cp_operator_cli','public.operator_event','DELETE'),"
        " has_table_privilege('cp_operator_cli','public.audit_event','DELETE'),"
        " (SELECT string_agg(column_name, ',' ORDER BY column_name) FROM information_schema.role_column_grants"
        "  WHERE grantee='cp_operator_cli' AND table_name='environment' AND privilege_type='UPDATE')"
    )
    assert rights == "t\tt\tf\tf\tf\tf\tingest_pause_reason,ingest_paused_at,paused_by", rights
    print("cp-migrations: 4-08 S12 operator_event/audit_event CHECKs accept the ingest pause and org.internal_create; unknown refused; cp_operator_cli U only the pause columns PASS")


def operator_event_4_08_down_up(pg) -> None:
    head_shapes = pg.run(SHAPES)
    for migration in LATER_MIGRATIONS:
        pg.run("BEGIN;\n" + migration.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        down_up(pg)
    finally:
        for migration in reversed(LATER_MIGRATIONS):
            pg.run("BEGIN;\n" + migration.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(SHAPES) == head_shapes, "the later ups after the S12 down/up differ from head"


def down_up(pg) -> None:
    up_shapes = pg.run(SHAPES)
    up_grants = pg.run(OPERATOR_GRANTS)
    down_sql = "BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;"
    for action in OPERATOR_ACTIONS:
        kept = insert(pg, action)
        try:
            error = pg.run(down_sql, fail=True)
            assert "operator_event_action_check" in error, (action, error)
            assert pg.run(SHAPES) == up_shapes, "a refused down must leave the 4-08 CHECKs in place"
        finally:
            delete(pg, [kept])
    pg.run(down_sql)
    try:
        current = shapes(pg)
        assert {name: validated for name, (validated, _) in current.items()} == {
            "audit_event_action_check": "t",
            "operator_event_action_check": "t",
        }, "down must give back validated CHECKs"
        assert not set(OPERATOR_ACTIONS) & current["operator_event_action_check"][1], current
        assert {"maintenance.pause", "maintenance.resume"} <= current["operator_event_action_check"][1], current
        assert not set(AUDIT_ACTIONS) & current["audit_event_action_check"][1], current
        assert "operator.owner_assigned" in current["audit_event_action_check"][1], current
        assert pg.run(OPERATOR_GRANTS) == up_grants, "the migration changes no grant"
    finally:
        pg.run("BEGIN;\n" + MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(SHAPES) == up_shapes, "4-08 expand up after down differs from the first up"
    assert pg.run(OPERATOR_GRANTS) == up_grants, "the migration changes no grant"
    print("cp-migrations: 4-08 S12 operator-actions expand up -> down (4-07/1-16 CHECKs, refused while 4-08 rows exist) -> up PASS")
