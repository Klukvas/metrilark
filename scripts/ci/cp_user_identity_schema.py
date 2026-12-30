"""The Google link expand migration (ADR-0014) on real PostgreSQL.

`user_identity` binds an account to one provider subject. The migration also
widens `account_event.action`, lets a recovery drop the link by trigger, so the
rule holds for the previous binary too, and makes `account_delete_core` drop it.
The down gives back the earlier CHECK and function body and refuses while a
`google.*` event exists; a second up gives back this shape.
"""
from __future__ import annotations

import re
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/postgres/202612300001_user_identity"
ACTIONS = ("google.linked", "google.unlinked")
SHAPE = (
    "SELECT convalidated,pg_get_constraintdef(oid) FROM pg_constraint"
    " WHERE conrelid='public.account_event'::regclass AND conname='account_event_action_check'"
)
DELETE_CORE = "SELECT md5(prosrc),proacl::text FROM pg_proc WHERE proname='account_delete_core'"
DELETE_CORE_LINKS = "SELECT position('user_identity' in prosrc)>0 FROM pg_proc WHERE proname='account_delete_core'"
API_GRANTS = (
    "SELECT table_name,privilege_type,count(*) FROM information_schema.role_column_grants"
    " WHERE grantee IN ('cp_api','cp_failover','cp_operator_cli') AND table_name<>'user_identity' GROUP BY 1,2 ORDER BY 1,2"
)


def create_user(pg, subject: str | None) -> str:
    user = str(uuid.uuid4())
    address = f"link-{user}@example.test"
    pg.run(
        "INSERT INTO public.user(id,email,email_canonical) VALUES(:'id',:'email',:'email')",
        variables={"id": user, "email": address},
    )
    if subject is not None:
        link(pg, user, subject)
    return user


def link(pg, user: str, subject: str, *, fail: bool = False) -> str:
    return pg.run(
        "INSERT INTO public.user_identity(user_id,provider,subject) VALUES(:'id','google',:'subject')",
        "cp_api",
        fail=fail,
        variables={"id": user, "subject": subject},
    )


def links(pg, user: str) -> str:
    return pg.run("SELECT count(*) FROM public.user_identity WHERE user_id=:'id'", variables={"id": user})


def record(pg, user: str, action: str, role: str = "cp_api") -> None:
    pg.run(
        "INSERT INTO public.account_event(user_id,action,hour_utc) VALUES(:'id',:'action',date_trunc('hour',now(),'UTC'))",
        role,
        variables={"id": user, "action": action},
    )


def forget(pg, *users: str) -> None:
    for table, column in (("account_event", "user_id"), ("user_identity", "user_id"), ("user", "id")):
        pg.run(
            f"DELETE FROM public.{table} WHERE {column} = ANY(:'ids'::uuid[])",
            variables={"ids": "{" + ",".join(users) + "}"},
        )


def user_identity_contract(pg) -> None:
    subject = "subject-" + uuid.uuid4().hex
    first, second = create_user(pg, subject), create_user(pg, None)
    try:
        assert "user_identity_provider_subject_key" in link(pg, second, subject, fail=True), "one account per subject"
        assert "user_identity_pkey" in link(pg, first, subject + "x", fail=True), "one link per account"
        assert "user_identity_subject_check" in link(pg, second, "", fail=True), "an empty subject is refused"
        assert "user_identity_subject_check" in link(pg, second, "x" * 256, fail=True), "a long subject is refused"
        for role in ("cp_janitor", "cp_ingest"):
            assert "permission denied" in pg.run("SELECT user_id FROM public.user_identity", role, fail=True), role
        assert "permission denied" in pg.run("SELECT subject FROM public.user_identity", "cp_operator_cli", fail=True)
        for role in ("cp_api", "cp_operator_cli"):
            assert "permission denied" in pg.run("UPDATE public.user_identity SET subject='x'", role, fail=True), role
        link(pg, second, subject + "y")
        for action in ("login.succeeded", "password.changed", "google.linked"):
            record(pg, first, action)
        assert links(pg, first) == "1", "only a recovery drops the link"
        # The statement an earlier API runs in its recovery: it knows no links.
        record(pg, first, "recovery.completed")
        assert (links(pg, first), links(pg, second)) == ("0", "1"), "a recovery drops its own user's link only"
        pg.run(f"SELECT public.account_delete_request('{second}')", "cp_api")
        assert links(pg, second) == "0", "account deletion drops the link"
    finally:
        forget(pg, first)
    print("cp-migrations: ADR-0014 link uniqueness, role denials, recovery trigger and account deletion PASS")


def user_identity_down_up(pg) -> None:
    up = (pg.run(SHAPE), pg.run(DELETE_CORE), pg.run(API_GRANTS))
    assert up[0].startswith("t\t"), "the widened CHECK must be validated"
    down_sql = "BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;"
    user = create_user(pg, None)
    try:
        for action in ACTIONS:
            record(pg, user, action)
            error = pg.run(down_sql, fail=True)
            assert "account_event_action_check" in error, (action, error)
            assert pg.run(SHAPE) == up[0], "a refused down must leave the CHECK in place"
            pg.run("DELETE FROM public.account_event WHERE user_id=:'id'", variables={"id": user})
        pg.run(down_sql)
        try:
            narrowed = up[0]
            for action in ACTIONS:
                narrowed = re.sub(rf", '{re.escape(action)}'::text", "", narrowed)
            assert pg.run(SHAPE) == narrowed, "the down differs from the earlier CHECK"
            assert pg.run(DELETE_CORE_LINKS) == "f", "the down gives back the earlier deletion body"
            assert pg.run(DELETE_CORE).split("\t")[1] == up[1].split("\t")[1], "the deletion function keeps its ACL"
            assert pg.run("SELECT to_regclass('public.user_identity') IS NULL") == "t"
            assert pg.run("SELECT count(*) FROM pg_proc WHERE proname='user_identity_recovery_unlink'") == "0"
            assert pg.run(API_GRANTS) == up[2], "the migration changes no grant of an existing table"
            record(pg, user, "recovery.completed")
        finally:
            pg.run("BEGIN;\n" + MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    finally:
        forget(pg, user)
    assert (pg.run(SHAPE), pg.run(DELETE_CORE), pg.run(API_GRANTS)) == up, "the second up differs from the first"
    print("cp-migrations: ADR-0014 user_identity up -> down (refused while google.* rows exist) -> up PASS")
