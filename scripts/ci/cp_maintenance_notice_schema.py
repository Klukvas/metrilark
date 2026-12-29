"""4-08 S15b: the maintenance-notice expand migration on real PostgreSQL.

`operator_event.action` gains `email.maintenance_notice`: `metrilark email
maintenance-notice` journals every run with details {start} in the
transaction of its letters (decision 4-08 S15 (1)). The migration widens only
the CHECK and changes no grant: `cp_operator_cli` already writes
`operator_event` and the letters. The down gives back the exact 4-08 S12 CHECK
and refuses while an `email.maintenance_notice` row exists; a second up gives
back the exact 4-08 S15b shape.
"""
from __future__ import annotations

import re
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/postgres/202612170003_operator_event_maintenance_notice"
# `org.set_plan` widens the same CHECK later (cp_org_set_plan_schema.py): undone
# first, redone last, as a real rollback does.
ORG_SET_PLAN_MIGRATION = ROOT / "migrations/postgres/202612290002_operator_event_org_set_plan"
ACTION = "email.maintenance_notice"
STILL_REFUSED = ("email.maintenance_unknown", "maintenance.notice")
SHAPE = (
    "SELECT convalidated,pg_get_constraintdef(oid) FROM pg_constraint"
    " WHERE conrelid='public.operator_event'::regclass AND conname='operator_event_action_check'"
)
OPERATOR_GRANTS = (
    "SELECT table_name,privilege_type,count(*) FROM information_schema.role_column_grants"
    " WHERE grantee='cp_operator_cli' GROUP BY 1,2 ORDER BY 1,2"
)
SYSTEM_TARGET = "00000000-0000-0000-0000-000000000000"


def actions(definition: str) -> set[str]:
    return set(re.findall(r"'([^']+)'::text", definition))


def insert(pg, action: str, *, fail: bool = False) -> str:
    event_id = str(uuid.uuid4())
    result = pg.run(
        "INSERT INTO public.operator_event(id,actor_kind,target_type,target_id,action,details)"
        " VALUES(:'id','operator','notification_outbox',:'target',:'action','{}')",
        fail=fail,
        variables={"id": event_id, "target": SYSTEM_TARGET, "action": action},
    )
    return result if fail else event_id


def delete(pg, event_id: str) -> None:
    pg.run("DELETE FROM public.operator_event WHERE id=:'id'", variables={"id": event_id})


def operator_event_check_accepts_maintenance_notice(pg) -> None:
    validated, definition = pg.run(SHAPE).split("\t")
    assert validated == "t", "the widened CHECK must be validated"
    assert ACTION in actions(definition), definition
    delete(pg, insert(pg, ACTION))
    for action in STILL_REFUSED:
        error = insert(pg, action, fail=True)
        assert "operator_event_action_check" in error, (action, error)
    # The notice is cp_operator_cli's: S I on the journal, never a rewrite,
    # and the letters through its existing INSERT on notification_outbox.
    rights = pg.run(
        "SELECT has_any_column_privilege('cp_operator_cli','public.operator_event','INSERT'),"
        " has_any_column_privilege('cp_operator_cli','public.operator_event','SELECT'),"
        " has_any_column_privilege('cp_operator_cli','public.operator_event','UPDATE'),"
        " has_table_privilege('cp_operator_cli','public.operator_event','DELETE'),"
        " has_any_column_privilege('cp_operator_cli','public.notification_outbox','INSERT')"
    )
    assert rights == "t\tt\tf\tf\tt", rights
    print("cp-migrations: 4-08 S15b operator_event CHECK accepts email.maintenance_notice; unknown refused; cp_operator_cli S I only PASS")


def operator_event_maintenance_notice_down_up(pg) -> None:
    head_shape = pg.run(SHAPE)
    pg.run("BEGIN;\n" + ORG_SET_PLAN_MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        down_up(pg)
    finally:
        pg.run("BEGIN;\n" + ORG_SET_PLAN_MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(SHAPE) == head_shape, "the later up after the S15b down/up differs from head"


def down_up(pg) -> None:
    up_shape = pg.run(SHAPE)
    up_grants = pg.run(OPERATOR_GRANTS)
    down_sql = "BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;"
    kept = insert(pg, ACTION)
    try:
        error = pg.run(down_sql, fail=True)
        assert "operator_event_action_check" in error, error
        assert pg.run(SHAPE) == up_shape, "a refused down must leave the 4-08 S15b CHECK in place"
    finally:
        delete(pg, kept)
    pg.run(down_sql)
    try:
        validated, definition = pg.run(SHAPE).split("\t")
        assert validated == "t", "down must give back a validated CHECK"
        # The exact 4-08 S12 CHECK: the same list in the same order, less the
        # one action this migration appended.
        assert definition == up_shape.split("\t")[1].replace(f", '{ACTION}'::text", ""), definition
        assert {"ingest.pause", "ingest.resume", "org.internal_create"} <= actions(definition), definition
        error = insert(pg, ACTION, fail=True)
        assert "operator_event_action_check" in error, error
        assert pg.run(OPERATOR_GRANTS) == up_grants, "the migration changes no grant"
    finally:
        pg.run("BEGIN;\n" + MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(SHAPE) == up_shape, "4-08 S15b expand up after down differs from the first up"
    assert pg.run(OPERATOR_GRANTS) == up_grants, "the migration changes no grant"
    print("cp-migrations: 4-08 S15b maintenance-notice expand up -> down (4-08 S12 CHECK, refused while notice rows exist) -> up PASS")
