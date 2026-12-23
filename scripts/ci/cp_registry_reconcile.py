"""4-07 S6: the reconcile bodies and the orphan entry on real PostgreSQL.

Each scenario runs in one superuser transaction that is rolled back, with
SET SESSION AUTHORIZATION making cp_failover session_user for the calls.
Sequences are not transactional: the numbers here start above the live
values, so the scenarios only move the sequences forward, as a restore does.
"""
from __future__ import annotations

import hashlib
import re
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/postgres/202612160010_restore_bodies_b"
STUBS = ROOT / "migrations/postgres/202611130002_cp_functions.up.sql"
SIGNATURES = {
    "deletion_registry_restore": "public.deletion_registry_restore(jsonb,bigint)",
    "lifecycle_reconcile_apply": "public.lifecycle_reconcile_apply(text,uuid,uuid,text,bigint,timestamptz,timestamptz)",
}
ORPHAN = "public.registry_orphan_insert(uuid,uuid)"
SENTINEL = "decode(repeat('00',32),'hex')"


def ident() -> str:
    return str(uuid.uuid4())


def rows(output: str) -> list[list[str]]:
    """Result rows tagged with a leading 'r' column; psql command tags are skipped."""
    return [line.split("\t")[1:] for line in output.splitlines() if line.startswith("r\t")]


def failover(sql: str) -> str:
    return f"SET SESSION AUTHORIZATION cp_failover; {sql}; RESET SESSION AUTHORIZATION;"


def rolled_back(pg, sql: str, *, fail: bool = False) -> str:
    return pg.run(f"BEGIN; {sql}; ROLLBACK;", fail=fail)


def next_free(pg, sequence: str) -> int:
    """A number well above the live sequence, so a scenario never collides."""
    return int(pg.run(f"SELECT last_value FROM public.{sequence}")) + 1000 + uuid.uuid4().int % 1000


def organization(org: str, owners: list[str], state: str = "active") -> str:
    people = ",".join(f"('{owner}')" for owner in owners)
    members = ",".join(f"('{org}','{owner}','owner')" for owner in owners)
    return (
        f"INSERT INTO public.\"user\"(id) VALUES {people};"
        f" INSERT INTO public.organization(id,name,created_by,lifecycle_state) VALUES('{org}','Reconcile','{owners[0]}','{state}');"
        f" INSERT INTO public.membership(organization_id,user_id,role) VALUES {members}"
    )


def project(project_id: str, org: str, state: str = "active") -> str:
    environment = ident()
    return (
        f"INSERT INTO public.project(id,organization_id,name,timezone,lifecycle_state) VALUES('{project_id}','{org}','Site','UTC','{state}');"
        f" INSERT INTO public.environment(id,project_id,kind,hostname_filter_enabled) VALUES('{environment}','{project_id}','production',true);"
        f" INSERT INTO public.backend_key(id,environment_id,name,prefix,secret_hash,display_suffix)"
        f" VALUES('{ident()}','{environment}','Key','mlk_prod_sk_',decode(md5('{environment}')||md5('{project_id}'),'hex'),'abcd')"
    )


def scheduled_job(job: str, org: str, project_id: str, seq: int, purge: str = "now()+interval '7 days'") -> str:
    return (
        f"INSERT INTO public.deletion_job(id,kind,organization_id,project_id,state,lifecycle_seq,purge_after)"
        f" VALUES('{job}','project','{org}','{project_id}','deleting.scheduled',{seq},{purge});"
        f" INSERT INTO public.lifecycle_event(lifecycle_seq,target_kind,target_id,deletion_job_id,event)"
        f" VALUES({seq},'project','{project_id}','{job}','scheduled')"
    )


def apply(project_id: str, job: str, event: str, seq: int, at: str = "now()", purge: str = "NULL") -> str:
    return failover(
        f"SELECT public.lifecycle_reconcile_apply('project','{project_id}','{job}','{event}',{seq},{at},{purge})"
    )


def state_of(project_id: str, job: str) -> str:
    return (
        f"SELECT 'r',p.lifecycle_state,j.state,j.lifecycle_seq,"
        f" (SELECT bool_and(k.suspended_at IS NOT NULL) FROM public.backend_key k JOIN public.environment e ON e.id=k.environment_id WHERE e.project_id=p.id)"
        f" FROM public.project p LEFT JOIN public.deletion_job j ON j.id='{job}' WHERE p.id='{project_id}'"
    )


def reconcile_cycle_picks_event_by_lifecycle_seq(pg) -> None:
    owner, org, site, job = ident(), ident(), ident(), ident()
    base = next_free(pg, "lifecycle_seq")
    fixture = (
        f"{organization(org, [owner])}; {project(site, org, 'deleting.scheduled')};"
        f" UPDATE public.backend_key SET suspended_at=now() WHERE environment_id IN (SELECT id FROM public.environment WHERE project_id='{site}');"
        f" {scheduled_job(job, org, site, base + 10)}"
    )
    # Older by number, newer by time: never applied.
    stale = apply(site, job, "cancelled", base + 5, "now()+interval '1 day'")
    # Newer by number, older by time: wins.
    newer = apply(site, job, "cancelled", base + 20, "now()-interval '30 days'")
    result = rows(rolled_back(pg, f"{fixture}; {stale}; {state_of(site, job)}; {newer}; {state_of(site, job)}; {newer};"
                              f" {state_of(site, job)}; SELECT 'r',count(*) FROM public.lifecycle_event WHERE deletion_job_id='{job}'"))
    assert result[0] == ["deleting.scheduled", "deleting.scheduled", str(base + 10), "t"], result[0]
    assert result[1] == ["active", "cancelled", str(base + 20), "f"], result[1]
    assert result[2] == result[1], "a repeated event must change nothing"
    assert result[3] == ["3"], result[3]
    error = rolled_back(pg, f"{fixture}; {newer}; {apply(site, job, 'deleted', base + 20)}", fail=True)
    assert "lifecycle_seq taken by another event" in error, error
    assert int(pg.run("SELECT last_value FROM public.lifecycle_seq")) >= base + 20, "the copy's numbers stay spent"
    print("cp-registry-reconcile: 4-07 S6 reconcile_cycle_picks_event_by_lifecycle_seq (number not time, no downgrade, repeat no-op, 23505 on conflict) PASS")


def restore_lost_registry_record_returns_to_scheduled_plus_72h(pg) -> None:
    owner, second, org, site, job = ident(), ident(), ident(), ident(), ident()
    seq = next_free(pg, "lifecycle_seq")
    fixture = f"{organization(org, [owner, second])}; {project(site, org)}"
    lost = apply(site, job, "scheduled", seq, "now()-interval '6 days'", "now()+interval '1 day'")
    check = (
        f"{state_of(site, job)}; SELECT 'r',j.purge_after=now()+interval '72 hours',"
        f" (SELECT string_agg(kind,',') FROM public.notification_outbox WHERE deletion_job_id='{job}'),"
        f" (SELECT count(DISTINCT user_id) FROM public.notification_outbox WHERE deletion_job_id='{job}' AND recipient IS NULL)"
        f" FROM public.deletion_job j WHERE j.id='{job}'"
    )
    result = rows(rolled_back(pg, f"{fixture}; {lost}; {check}; {lost}; {check}"))
    assert result[0] == ["deleting.scheduled", "deleting.scheduled", str(seq), "t"], result[0]
    assert result[1] == ["t", "project.deletion_rescheduled,project.deletion_rescheduled", "2"], result[1]
    assert result[2:] == result[:2], "a repeat adds no letter and keeps the window"
    later = ident()
    window = scheduled_job(later, org, site, seq, "now()+interval '10 days'")
    repeat = apply(site, later, "scheduled", seq, "now()", "now()+interval '7 days'")
    kept = rows(rolled_back(pg, f"{organization(org, [owner])}; {project(site, org, 'deleting.scheduled')}; {window}; {repeat};"
                                f" SELECT 'r',purge_after=now()+interval '10 days' FROM public.deletion_job WHERE id='{later}'"))
    assert kept == [["t"]], "a later purge_after stays: max(purge_after, now + 72 h)"
    print("cp-registry-reconcile: 4-07 S6 restore_lost_registry_record_returns_to_scheduled_plus_72h (job back, keys paused, one letter per owner) PASS")


def entry(seq: int, entry_id: str, kind: str, **columns: str) -> str:
    fields = {"organization_id": None, "project_id": None, "user_id": None, "up_to_generation": None, "key_name": None}
    fields.update(columns)
    body = ",".join(f'"{key}":' + ("null" if value is None else f'"{value}"') for key, value in fields.items())
    return f'{{"registry_seq":{seq},"id":"{entry_id}","kind":"{kind}",{body},"fenced_at":"2026-12-01T00:00:00Z"}}'


def restore(document: str, lower_bound: int) -> str:
    return failover(f"SELECT public.deletion_registry_restore('{document}'::jsonb,{lower_bound})")


def registry_seq_above_copy_max(pg) -> None:
    owner, peer, org, site, keyed, job = ident(), ident(), ident(), ident(), ident(), ident()
    seq, lifecycle = next_free(pg, "deletion_registry_seq"), next_free(pg, "lifecycle_seq")
    bound = max(seq, lifecycle) + 100
    fixture = (
        f"{organization(org, [owner, peer])}; {project(site, org, 'deleting.scheduled')}; {project(keyed, org)};"
        f" {scheduled_job(job, org, site, lifecycle)};"
        f" INSERT INTO public.project_settings(project_id) VALUES('{keyed}') ON CONFLICT DO NOTHING"
    )
    site_entry = entry(seq, job, "project", organization_id=org, project_id=site)
    calls = (
        f"{restore(site_entry, bound)}; {restore(site_entry, bound)};"
        f" {restore(entry(seq + 1, ident(), 'user', user_id=peer), bound)};"
        f" {restore(entry(seq + 2, ident(), 'property_key', organization_id=org, project_id=keyed, key_name='plan'), bound)}"
    )
    check = (
        f"{state_of(site, job)}; SELECT 'r',(SELECT count(*) FROM public.deletion_registry WHERE registry_seq BETWEEN {seq} AND {seq + 2}),"
        f" (SELECT count(*) FROM public.registry_copy_outbox WHERE registry_seq BETWEEN {seq} AND {seq + 2}),"
        f" (SELECT bool_and(revoked_at IS NOT NULL AND revoke_reason='project_deletion') FROM public.backend_key k JOIN public.environment e ON e.id=k.environment_id WHERE e.project_id='{site}'),"
        f" (SELECT state FROM public.\"user\" WHERE id='{peer}'),"
        f" (SELECT string_agg(state,',') FROM public.deletion_job WHERE kind='property_keys' AND project_id='{keyed}'),"
        f" (SELECT 'plan'=ANY(deleted_property_keys) FROM public.project_settings WHERE project_id='{keyed}'),"
        f" (SELECT count(*) FROM public.operator_event WHERE action='registry.reconcile' AND target_id='{job}'),"
        f" nextval('public.deletion_registry_seq')>={bound}, nextval('public.lifecycle_seq')>={bound}"
    )
    result = rows(rolled_back(pg, f"{fixture}; {calls}; {check}"))
    assert result[0][:3] == ["deleting.fenced", "deleting.fenced", str(lifecycle)], result[0]
    assert result[1] == ["3", "0", "t", "deleted", "deleting.fenced", "t", "2", "t", "t"], result[1]
    taken = rolled_back(pg, f"{fixture}; {restore(site_entry, bound)}; {restore(entry(seq, ident(), 'project', organization_id=org, project_id=site), bound)}", fail=True)
    assert "registry_seq taken by another entry" in taken, taken
    invalid = rolled_back(pg, restore('{"registry_seq":1,"id":"' + ident() + '","kind":"project","extra":1,"fenced_at":"2026-12-01T00:00:00Z"}', 1), fail=True)
    assert "invalid registry entry" in invalid, invalid
    print("cp-registry-reconcile: 4-07 S6 registry_seq_above_copy_max (original seq, both sequences >= lower_bound, fence, user reapply, key job, repeat no-op, 23505) PASS")


def orphan_after_reconcile_becomes_registry_record_after_7_days(pg) -> None:
    owner, org, known, orphan = ident(), ident(), ident(), ident()
    reconciled = "INSERT INTO public.operator_event(actor_kind,target_type,action,at) VALUES('operator','deletion_registry','registry.reconcile',now()-interval '{}')"
    insert = failover(f"SELECT 'r',public.registry_orphan_insert('{orphan}','{org}')")
    # Each case owns the reconcile history inside its rolled-back transaction.
    too_soon = rolled_back(pg, f"DELETE FROM public.operator_event WHERE action='registry.reconcile'; {reconciled.format('1 day')}; {insert}", fail=True)
    assert "orphan_not_due" in too_soon, too_soon
    never = rolled_back(pg, f"DELETE FROM public.operator_event WHERE action='registry.reconcile'; {insert}", fail=True)
    assert "orphan_not_due" in never, never
    due = (
        f"DELETE FROM public.operator_event WHERE action='registry.reconcile'; {reconciled.format('8 days')}; {organization(org, [owner])};"
        f" {insert}; {insert}; SELECT 'r',kind,organization_id,project_id,"
        f" (SELECT count(*) FROM public.registry_copy_outbox o WHERE o.registry_seq=r.registry_seq)"
        f" FROM public.deletion_registry r WHERE project_id='{orphan}'"
    )
    first, second, stored = rows(rolled_back(pg, due))
    assert first == second, "a repeat returns the same entry"
    assert stored == ["project", org, orphan, "1"], stored
    known_project = rolled_back(
        pg,
        f"DELETE FROM public.operator_event WHERE action='registry.reconcile'; {reconciled.format('8 days')};"
        f" {organization(org, [owner])}; {project(known, org)};"
        + failover(f"SELECT public.registry_orphan_insert('{known}','{org}')"),
        fail=True,
    )
    assert "not_an_orphan" in known_project, known_project
    holders = pg.run(
        "SELECT string_agg(rolname,',' ORDER BY rolname) FROM pg_roles WHERE NOT rolsuper AND rolname NOT LIKE 'pg\\_%'"
        f" AND rolname<>'cp_owner' AND has_function_privilege(oid,'{ORPHAN}','EXECUTE')"
    )
    assert holders == "cp_failover", holders
    print("cp-registry-reconcile: 4-07 S6 orphan_after_reconcile_becomes_registry_record_after_7_days (not due, due, repeat, known, EXECUTE cp_failover only) PASS")


def restore_bodies_b_down_up(pg) -> None:
    """The down restores both 1-03 stubs byte for byte and drops the orphan function."""
    sources = "SELECT " + ",".join(
        f"(SELECT md5(prosrc) FROM pg_proc WHERE oid='{signature}'::regprocedure)" for signature in SIGNATURES.values()
    )
    stubs = []
    for name in SIGNATURES:
        stub = re.search(rf"CREATE FUNCTION public\.{name}\(.*?AS \$function\$(.*?)\$function\$;", STUBS.read_text(), re.S)
        assert stub, f"1-03 {name} stub not found"
        stubs.append(hashlib.md5(stub[1].encode()).hexdigest())
    orphan = f"SELECT to_regprocedure('{ORPHAN}') IS NOT NULL"
    live = pg.run(sources)
    pg.run("BEGIN;\n" + MIGRATION.with_suffix(".down.sql").read_text() + "\nCOMMIT;")
    try:
        assert pg.run(sources).split("\t") == stubs, "down did not restore the 1-03 stubs"
        assert pg.run(orphan) == "f", "down left registry_orphan_insert"
        error = pg.run("SELECT public.deletion_registry_restore('{}'::jsonb,1)", "cp_failover", fail=True)
        assert "not available in this stage" in error, error
    finally:
        pg.run("BEGIN;\n" + MIGRATION.with_suffix(".up.sql").read_text() + "\nCOMMIT;")
    assert pg.run(sources) == live, "restore bodies b up after down differ from the first up"
    assert pg.run(f"SELECT has_function_privilege('cp_failover','{ORPHAN}','EXECUTE')") == "t"
    print("cp-migrations: 4-07 S6 restore bodies b up -> down (1-03 stubs, no orphan function) -> up PASS")


def run(pg) -> None:
    reconcile_cycle_picks_event_by_lifecycle_seq(pg)
    restore_lost_registry_record_returns_to_scheduled_plus_72h(pg)
    registry_seq_above_copy_max(pg)
    orphan_after_reconcile_becomes_registry_record_after_7_days(pg)
    restore_bodies_b_down_up(pg)
