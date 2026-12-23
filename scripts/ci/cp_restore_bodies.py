"""4-07 S5: the ready restore bodies on real PostgreSQL.

salt_restore_check, export_keys_shred, account_delete_reapply and
restore_notify act on the whole control plane, so each scenario runs in one
superuser transaction that is rolled back: SET SESSION AUTHORIZATION makes the
restore role session_user for the call, and the shared fixtures of the other
checks stay as they were.
"""
from __future__ import annotations

import hashlib
import re
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/postgres/202612160009_restore_bodies_a"
STUBS = ROOT / "migrations/postgres/202611130002_cp_functions.up.sql"
SIGNATURES = {
    "salt_restore_check": "public.salt_restore_check(timestamptz)",
    "export_keys_shred": "public.export_keys_shred(boolean)",
    "account_delete_reapply": "public.account_delete_reapply(uuid)",
    "restore_notify": "public.restore_notify(timestamptz)",
}
CALLERS = {
    "salt_restore_check": {"cp_failover", "cp_restore"},
    "export_keys_shred": {"cp_failover"},
    "account_delete_reapply": {"cp_failover"},
    "restore_notify": {"cp_failover"},
}
STUB_CALLS = {
    "salt_restore_check": ("cp_failover", "SELECT public.salt_restore_check()"),
    "export_keys_shred": ("cp_failover", "SELECT public.export_keys_shred(true)"),
    "account_delete_reapply": ("cp_failover", "SELECT public.account_delete_reapply(NULL::uuid)"),
    "restore_notify": ("cp_failover", "SELECT public.restore_notify(now())"),
}
KEY = "'\\x01'::bytea"
REQUEST = '{"environment":"production","from":"2026-12-01","to":"2026-12-02","datasets":%s%s}'


def ident() -> str:
    return str(uuid.uuid4())


def rows(output: str) -> list[list[str]]:
    """Result rows tagged with a leading 'r' column; psql command tags are skipped."""
    return [line.split("\t")[1:] for line in output.splitlines() if line.startswith("r\t")]


def as_role(role: str, sql: str) -> str:
    return f"SET SESSION AUTHORIZATION {role}; {sql}; RESET SESSION AUTHORIZATION;"


def rolled_back(pg, sql: str, *, fail: bool = False) -> str:
    return pg.run(f"BEGIN; {sql}; ROLLBACK;", fail=fail)


def salt_check(pg, setup: str, role: str = "cp_failover", argument: str = "") -> str:
    """'' when the check passes, else the salt_check reason it raised."""
    call = as_role(role, f"SELECT 'r', public.salt_restore_check({argument})")
    sql = f"DELETE FROM public.visitor_salt; {setup}; {call}"
    try:
        rolled_back(pg, sql)
        return ""
    except AssertionError as error:
        found = re.search(r"salt_check (\w+)", str(error))
        assert found, error
        return found[1]


def salt_restore_check_detects_pg_stats_and_attstattarget(pg) -> None:
    for role in ("cp_failover", "cp_restore"):
        assert salt_check(pg, "SELECT 1", role) == "", role
    insert = "INSERT INTO public.visitor_salt(timezone,local_date) SELECT 'Etc/GMT+'||n, current_date FROM generate_series(1,9) n"
    assert salt_check(pg, insert) == "visitor_salt_not_empty"
    analyzed = (
        f"ALTER TABLE public.visitor_salt ALTER COLUMN salt SET STATISTICS 100; {insert}; ANALYZE public.visitor_salt;"
        " ALTER TABLE public.visitor_salt ALTER COLUMN salt SET STATISTICS 0; DELETE FROM public.visitor_salt;"
        " DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_stats WHERE tablename='visitor_salt' AND attname='salt')"
        " THEN RAISE EXCEPTION 'fixture: no salt statistics'; END IF; END $$"
    )
    assert salt_check(pg, analyzed) == "salt_statistics_present"
    for target in ("10", "-1"):
        setup = f"ALTER TABLE public.visitor_salt ALTER COLUMN salt SET STATISTICS {target}"
        assert salt_check(pg, setup) == "statistics_target_not_zero", target
    assert salt_check(pg, "ALTER TABLE public.visitor_salt SET LOGGED") == "visitor_salt_logged"
    print("cp-restore-bodies: 4-07 S5 salt_restore_check_detects_pg_stats_and_attstattarget (empty, pg_stats, attstattarget 10/default, logged) PASS")


def verify_fails_on_salt_older_than_step_3a(pg) -> None:
    salt = "INSERT INTO public.visitor_salt(timezone,local_date,created_at) VALUES('UTC',current_date,now()-interval '1 hour')"
    assert salt_check(pg, salt, argument="now()-interval '30 minutes'") == "salt_older_than_step_3a"
    for role in ("cp_failover", "cp_restore"):
        assert salt_check(pg, salt, role, "now()-interval '2 hours'") == "", role
    assert salt_check(pg, "SELECT 1", argument="now()") == ""
    print("cp-restore-bodies: 4-07 S5 verify_fails_on_salt_older_than_step_3a (DB part) PASS")


def owned_organization(org: str, owner: str, state: str = "active") -> str:
    return (
        f"INSERT INTO public.organization(id,name,created_by,lifecycle_state) VALUES('{org}','Restore','{owner}','{state}');"
        f" INSERT INTO public.membership(organization_id,user_id,role) VALUES('{org}','{owner}','owner')"
    )


def export_row(export: str, org: str, project: str, user: str, state: str, request: str) -> str:
    keyed = KEY if state == "ready" else "NULL"
    expires = "now()+interval '1 day'" if state == "ready" else "NULL"
    return (
        "INSERT INTO public.export(id,organization_id,project_id,generation,requested_by,state,request,enc_identity,expires_at)"
        f" VALUES('{export}','{org}','{project}',1,'{user}','{state}','{request}',{keyed},{expires})"
    )


def shred_fixture() -> tuple[str, dict[str, tuple[str, str, str]]]:
    """SQL plus export id -> (label, expected state, expected error_code)."""
    owner, gone_user, org, gone_org = ident(), ident(), ident(), ident()
    projects = {name: ident() for name in ("live", "scheduled", "fenced", "registry", "held", "key", "held_key", "gone_org")}
    seq = 990_000_000 + uuid.uuid4().int % 1_000_000
    sql = [
        f"INSERT INTO public.\"user\"(id) VALUES('{owner}'),('{gone_user}')",
        owned_organization(org, owner),
        owned_organization(gone_org, owner),
    ]
    states = {"scheduled": "deleting.scheduled", "fenced": "deleting.fenced"}
    for name, project in projects.items():
        parent = gone_org if name == "gone_org" else org
        sql.append(
            f"INSERT INTO public.project(id,organization_id,name,timezone,lifecycle_state)"
            f" VALUES('{project}','{parent}','{name}','UTC','{states.get(name, 'active')}')"
        )
    sql += [
        f"INSERT INTO public.deletion_registry(registry_seq,kind,organization_id,project_id,id) VALUES({seq},'project','{org}','{projects['registry']}','{ident()}')",
        f"INSERT INTO public.deletion_registry(registry_seq,kind,user_id,id) VALUES({seq + 1},'user','{gone_user}','{ident()}')",
        f"INSERT INTO public.deletion_registry(registry_seq,kind,organization_id,project_id,key_name,id) VALUES({seq + 2},'property_key','{org}','{projects['key']}','plan','{ident()}')",
        f"INSERT INTO public.deletion_registry(registry_seq,kind,organization_id,id) VALUES({seq + 3},'organization','{gone_org}','{ident()}')",
        f"INSERT INTO public.registry_hold(registry_seq,kind,organization_id,project_id) VALUES({seq + 4},'project','{org}','{projects['held']}')",
        f"INSERT INTO public.registry_hold(registry_seq,kind,organization_id,project_id,key_name) VALUES({seq + 5},'property_key','{org}','{projects['held_key']}','plan')",
    ]
    overview = REQUEST % ('["overview"]', "")
    breakdowns = REQUEST % ('["breakdowns"]', "")
    plan_filter = REQUEST % ('["overview"]', ',"filters":["prop:plan:pro"]')
    other_filter = REQUEST % ('["overview"]', ',"filters":["prop:tier:gold"]')
    cases = [
        ("live_ready", "live", owner, "ready", overview, ("ready", "")),
        ("live_queued", "live", owner, "queued", overview, ("queued", "")),
        ("scheduled_ready", "scheduled", owner, "ready", overview, ("ready", "")),
        ("fenced_ready", "fenced", owner, "ready", overview, ("expired", "")),
        ("fenced_running", "fenced", owner, "running", overview, ("failed", "entity_deleted")),
        ("registry_project", "registry", owner, "ready", overview, ("expired", "")),
        ("held_project", "held", owner, "ready", overview, ("ready", "")),
        ("registry_user", "live", gone_user, "ready", overview, ("expired", "")),
        ("key_breakdowns", "key", owner, "ready", breakdowns, ("expired", "")),
        ("key_filter", "key", owner, "ready", plan_filter, ("expired", "")),
        ("key_other_filter", "key", owner, "ready", other_filter, ("ready", "")),
        ("held_key_breakdowns", "held_key", owner, "ready", breakdowns, ("ready", "")),
        ("registry_organization", "gone_org", owner, "ready", overview, ("expired", "")),
    ]
    expected = {}
    for label, project, user, state, request, outcome in cases:
        export = ident()
        parent = gone_org if project == "gone_org" else org
        sql.append(export_row(export, parent, projects[project], user, state, request))
        expected[export] = (label, *outcome)
    expired = ident()
    sql.append(export_row(expired, org, projects["live"], owner, "ready", overview))
    sql.append(f"UPDATE public.export SET expires_at=now()-interval '1 minute' WHERE id='{expired}'")
    expected[expired] = ("expired_by_time", "expired", "")
    return "; ".join(sql), expected


def export_keys_shred_spares_hold_and_scheduled(pg) -> None:
    fixture, expected = shred_fixture()
    ids = ",".join(f"'{export}'" for export in expected)
    calls = as_role(
        "cp_failover",
        "SELECT 'r','before',public.export_keys_shred(true); SELECT 'r','shred',public.export_keys_shred();"
        " SELECT 'r','after',public.export_keys_shred(true); SELECT 'r','again',public.export_keys_shred()",
    )
    state = (
        f"SELECT 'r',id,state,enc_identity IS NULL,coalesce(error_code,''),finished_at IS NOT NULL"
        f" FROM public.export WHERE id IN ({ids})"
    )
    result = rows(rolled_back(pg, f"{fixture}; {calls}; {state}"))
    counts = {row[0]: int(row[1]) for row in result if row[0] in ("before", "shred", "after", "again")}
    doomed = sum(1 for _, after, _ in expected.values() if after in ("expired", "failed"))
    assert counts["before"] == counts["shred"] >= doomed, counts
    assert counts["after"] == 0 and counts["again"] == 0, counts
    for export, after, keyless, error_code, finished in (row for row in result if len(row) == 5):
        label, want, want_code = expected[export]
        assert (after, error_code) == (want, want_code), (label, after, error_code)
        assert (keyless == "t") == (want != "ready"), (label, keyless)
        assert want != "failed" or finished == "t", label
    print("cp-restore-bodies: 4-07 S5 export_keys_shred_spares_hold_and_scheduled + dry_run zero after shred (DB part) PASS")


def export_keys_shred_before_open_and_dry_run_zero(pg) -> None:
    """After the shred, export_open answers export_expired for the creator."""
    owner, org, project, export = ident(), ident(), ident(), ident()
    fixture = (
        f"INSERT INTO public.\"user\"(id) VALUES('{owner}'); {owned_organization(org, owner, 'deleting.fenced')};"
        f" INSERT INTO public.project(id,organization_id,name,timezone) VALUES('{project}','{org}','Open','UTC');"
        f" {export_row(export, org, project, owner, 'ready', REQUEST % ('[\"overview\"]', ''))}"
    )
    shred = as_role("cp_failover", "SELECT public.export_keys_shred()")
    opened = as_role("cp_api", f"SELECT public.export_open('{export}','{owner}')")
    assert "export_not_ready" not in rolled_back(pg, f"{fixture}; {opened}"), "fixture export must open before the shred"
    error = rolled_back(pg, f"{fixture}; {shred}; {opened}", fail=True)
    assert "export_expired" in error, error
    print("cp-restore-bodies: 4-07 S5 export_keys_shred_before_open_and_dry_run_zero (DB part) PASS")


def account_delete_reapply_idempotent(pg) -> None:
    user, peer, org, project, ready, queued = (ident() for _ in range(6))
    email = f"reapply-{user[:8]}@example.test"
    fixture = (
        f"INSERT INTO public.\"user\"(id,email,email_canonical,name) VALUES('{user}','{email}','{email}','Restored'),('{peer}',NULL,NULL,NULL);"
        f" {owned_organization(org, peer)};"
        f" INSERT INTO public.membership(organization_id,user_id,role) VALUES('{org}','{user}','owner');"
        f" INSERT INTO public.project(id,organization_id,name,timezone) VALUES('{project}','{org}','Reapply','UTC');"
        f" {export_row(ready, org, project, user, 'ready', REQUEST % ('[\"overview\"]', ''))};"
        f" {export_row(queued, org, project, user, 'queued', REQUEST % ('[\"overview\"]', ''))};"
        f" INSERT INTO public.notification_outbox(kind,user_id,recipient_limit_hmac) VALUES('password.changed','{user}',decode(repeat('00',32),'hex'))"
    )
    snapshot = (
        "SELECT 'r',u.state,u.email IS NULL,u.email_canonical IS NULL,u.name IS NULL,u.deleted_at,"
        f" (SELECT count(*) FROM public.membership WHERE user_id='{user}'),"
        f" (SELECT string_agg(state,',' ORDER BY kind) FROM public.notification_outbox WHERE user_id='{user}'),"
        f" (SELECT string_agg(state||'/'||coalesce(error_code,'')||'/'||(enc_identity IS NULL),',' ORDER BY id) FROM public.export WHERE requested_by='{user}'),"
        f" (SELECT count(*) FROM public.deletion_registry WHERE user_id='{user}'),"
        f" (SELECT count(*) FROM public.audit_event WHERE actor_user_id='{user}' AND action='member.removed')"
        f" FROM public.\"user\" u WHERE u.id='{user}'"
    )
    reapply = as_role("cp_failover", f"SELECT public.account_delete_reapply('{user}')")
    result = rows(rolled_back(pg, f"{fixture}; {reapply}; {snapshot}; {reapply}; {snapshot}"))
    assert len(result) == 2 and result[0] == result[1], result
    state, *nulls, _, members, letters, exports, registry, removed = result[0]
    assert state == "deleted" and nulls == ["t", "t", "t"], result[0]
    assert (members, letters, registry, removed) == ("0", "cancelled", "0", "1"), result[0]
    assert sorted(exports.split(",")) == ["expired//true", "failed/account_deleted/true"], exports
    print("cp-restore-bodies: 4-07 S5 account_delete_reapply_idempotent (no registry row, no account.deleted letter) PASS")


def restore_notify_one_mail_per_user_no_duplicates_on_retry(pg) -> None:
    owner, admin, deleted, held, loner, org = (ident() for _ in range(6))
    seq = 991_000_000 + uuid.uuid4().int % 1_000_000
    fixture = (
        f"INSERT INTO public.\"user\"(id,state) VALUES('{owner}','active'),('{admin}','active'),('{deleted}','deleted'),('{held}','active'),('{loner}','active');"
        f" {owned_organization(org, owner)};"
        f" INSERT INTO public.membership(organization_id,user_id,role) VALUES('{org}','{admin}','admin'),('{org}','{held}','owner');"
        f" INSERT INTO public.registry_hold(registry_seq,kind,user_id) VALUES({seq},'user','{held}');"
        # A letter of an earlier restore, before this restore point, does not count.
        f" INSERT INTO public.notification_outbox(kind,user_id,recipient_limit_hmac,created_at)"
        f" VALUES('restore.user_notice','{loner}',decode(repeat('00',32),'hex'),now()-interval '2 hours')"
    )
    users = ",".join(f"'{user}'" for user in (owner, admin, deleted, held, loner))
    letters = (
        "SELECT 'r',user_id,string_agg(kind,',' ORDER BY kind) FROM public.notification_outbox"
        f" WHERE user_id IN ({users}) AND created_at>=now()-interval '1 hour' AND kind LIKE 'restore.%' GROUP BY user_id"
    )
    notify = as_role("cp_failover", "SELECT public.restore_notify(now()-interval '1 hour')")
    result = rows(rolled_back(pg, f"{fixture}; {notify}; {letters}; {notify}; {letters}"))
    first, second = result[: len(result) // 2], result[len(result) // 2 :]
    assert first == second, (first, second)
    assert dict(first) == {
        owner: "restore.owner_notice",
        admin: "restore.user_notice",
        loner: "restore.user_notice",
    }, first
    for moment in ("NULL", "now()+interval '1 minute'"):
        error = rolled_back(pg, as_role("cp_failover", f"SELECT public.restore_notify({moment})"), fail=True)
        assert "restored_at must be a past moment" in error, (moment, error)
    print("cp-restore-bodies: 4-07 S5 restore_notify_one_mail_per_user_no_duplicates_on_retry PASS")


def foreign_roles_without_execute(pg) -> None:
    for name, signature in SIGNATURES.items():
        holders = pg.run(
            "SELECT string_agg(rolname,',' ORDER BY rolname) FROM pg_roles"
            f" WHERE NOT rolsuper AND rolname NOT LIKE 'pg\\_%' AND rolname<>'cp_owner'"
            f" AND has_function_privilege(oid,'{signature}','EXECUTE')"
        )
        assert set(holders.split(",")) == CALLERS[name], (name, holders)
    print("cp-restore-bodies: 4-07 S5 EXECUTE only for the model callers (no foreign role) PASS")


def restore_bodies_down_up(pg) -> None:
    """The down restores the four 1-03 stubs byte for byte and keeps EXECUTE."""
    sources = "SELECT " + ",".join(
        f"(SELECT md5(prosrc) FROM pg_proc WHERE oid='{signature}'::regprocedure)" for signature in SIGNATURES.values()
    )
    stubs = []
    for name in SIGNATURES:
        stub = re.search(rf"CREATE FUNCTION public\.{name}\(.*?AS \$function\$(.*?)\$function\$;", STUBS.read_text(), re.S)
        assert stub, f"1-03 {name} stub not found"
        stubs.append(hashlib.md5(stub[1].encode()).hexdigest())
    live = pg.run(sources)
    pg.run("BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        assert pg.run(sources).split("\t") == stubs, "down did not restore the 1-03 stubs"
        for name, (role, call) in STUB_CALLS.items():
            error = pg.run(call, role, fail=True)
            assert "not available in this stage" in error, (name, error)
    finally:
        pg.run("BEGIN;\n" + MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(sources) == live, "restore bodies up after down differ from the first up"
    foreign_roles_without_execute(pg)
    print("cp-migrations: 4-07 S5 restore bodies up -> down (1-03 stubs, EXECUTE kept) -> up PASS")


def run(pg) -> None:
    salt_restore_check_detects_pg_stats_and_attstattarget(pg)
    verify_fails_on_salt_older_than_step_3a(pg)
    export_keys_shred_spares_hold_and_scheduled(pg)
    export_keys_shred_before_open_and_dry_run_zero(pg)
    account_delete_reapply_idempotent(pg)
    restore_notify_one_mail_per_user_no_duplicates_on_retry(pg)
    restore_bodies_down_up(pg)
