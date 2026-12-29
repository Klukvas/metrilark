"""The org.set_plan expand migration on real PostgreSQL.

`operator_event.action` gains `org.set_plan`: `metrilark org set-plan` journals
the plan an operator gives an existing organization. The migration widens only
the CHECK and changes no grant. The down gives back the exact earlier CHECK and
refuses while an `org.set_plan` row exists; a second up gives back this shape.
"""
from __future__ import annotations

import re
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/postgres/202612290002_operator_event_org_set_plan"
ACTION = "org.set_plan"
SHAPE = (
    "SELECT convalidated,pg_get_constraintdef(oid) FROM pg_constraint"
    " WHERE conrelid='public.operator_event'::regclass AND conname='operator_event_action_check'"
)
OPERATOR_GRANTS = (
    "SELECT table_name,privilege_type,count(*) FROM information_schema.role_column_grants"
    " WHERE grantee='cp_operator_cli' GROUP BY 1,2 ORDER BY 1,2"
)


def insert(pg, *, fail: bool = False) -> str:
    event_id = str(uuid.uuid4())
    result = pg.run(
        "INSERT INTO public.operator_event(id,actor_kind,target_type,target_id,action,details)"
        " VALUES(:'id','operator','organization',:'id',:'action','{}')",
        fail=fail,
        variables={"id": event_id, "action": ACTION},
    )
    return result if fail else event_id


def operator_event_org_set_plan_down_up(pg) -> None:
    up_shape = pg.run(SHAPE)
    up_grants = pg.run(OPERATOR_GRANTS)
    assert up_shape.startswith("t\t"), "the widened CHECK must be validated"
    down_sql = "BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;"
    kept = insert(pg)
    try:
        error = pg.run(down_sql, fail=True)
        assert "operator_event_action_check" in error, error
        assert pg.run(SHAPE) == up_shape, "a refused down must leave the CHECK in place"
    finally:
        pg.run("DELETE FROM public.operator_event WHERE id=:'id'", variables={"id": kept})
    pg.run(down_sql)
    try:
        # The same list in the same order, less the one action appended here.
        assert pg.run(SHAPE) == re.sub(rf", '{re.escape(ACTION)}'::text", "", up_shape)
        error = insert(pg, fail=True)
        assert "operator_event_action_check" in error, error
        assert pg.run(OPERATOR_GRANTS) == up_grants, "the migration changes no grant"
    finally:
        pg.run("BEGIN;\n" + MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(SHAPE) == up_shape, "the second up differs from the first"
    assert pg.run(OPERATOR_GRANTS) == up_grants, "the migration changes no grant"
    print("cp-migrations: org.set_plan operator_event expand up -> down (refused while a row exists) -> up PASS")
