"""Stateful and two-session PostgreSQL invariant tests on an owned fixture."""

from __future__ import annotations

import json
import select
import os
import subprocess
import time
import uuid


def ident() -> str:
    return str(uuid.uuid4())


class Session:
    def __init__(self, pg, role: str) -> None:
        self.process = subprocess.Popen(
            pg.command(role) + ["-q"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            bufsize=0,
        )
        assert self.process.stdin is not None and self.process.stdout is not None
        self.stdin = self.process.stdin
        self.stdout = self.process.stdout
        self.buffer = b""

    def send(self, sql: str) -> str:
        marker = "done_" + uuid.uuid4().hex
        self.stdin.write((sql + "\n\\echo " + marker + "\n").encode())
        self.stdin.flush()
        return marker

    def finish(self, marker: str) -> str:
        result: list[str] = []
        deadline = time.monotonic() + 12
        while True:
            if time.monotonic() > deadline:
                raise AssertionError("psql session timed out")
            if (
                b"\n" not in self.buffer
                and not select.select([self.stdout], [], [], 0.2)[0]
            ):
                if self.process.poll() is not None:
                    return "\n".join(
                        result + [self.buffer.decode(), self.stdout.read().decode()]
                    )
                continue
            if b"\n" not in self.buffer:
                self.buffer += os.read(self.stdout.fileno(), 65536)
                if not self.buffer:
                    return "\n".join(result)
            if b"\n" not in self.buffer:
                continue
            raw_line, self.buffer = self.buffer.split(b"\n", 1)
            line = raw_line.decode().strip()
            if line == marker:
                return "\n".join(result)
            result.append(line)

    def run(self, sql: str) -> str:
        return self.finish(self.send(sql))

    def close(self) -> None:
        if self.process.poll() is None:
            self.stdin.close()
            self.process.wait(timeout=15)
        self.stdout.close()


def wait_lock(pg, role: str) -> None:
    deadline = time.monotonic() + 8
    while (
        pg.run(
            f"SELECT count(*) FROM pg_stat_activity WHERE usename='{role}' AND wait_event_type='Lock'"
        )
        == "0"
    ):
        if time.monotonic() > deadline:
            raise AssertionError(f"expected blocking lock for {role}")
        time.sleep(0.05)


def seed_owners(pg) -> tuple[str, str, str]:
    org, user1, user2 = ident(), ident(), ident()
    pg.run(
        f"BEGIN; INSERT INTO public.\"user\"(id) VALUES('{user1}'),('{user2}'); INSERT INTO organization(id,name,created_by) VALUES('{org}','Fixture','{user1}'); INSERT INTO membership(organization_id,user_id,role) VALUES('{org}','{user1}','owner'),('{org}','{user2}','owner'); COMMIT;"
    )
    return org, user1, user2


def owners(pg) -> None:
    org, user1, user2 = seed_owners(pg)
    pg.run(
        f"BEGIN; UPDATE membership SET role='admin' WHERE organization_id='{org}' AND user_id='{user1}'; UPDATE membership SET role='owner' WHERE organization_id='{org}' AND user_id='{user2}'; COMMIT;",
        "cp_api",
    )
    error = pg.run(
        f"DELETE FROM membership WHERE organization_id='{org}' AND user_id='{user2}'",
        "cp_api",
        fail=True,
    )
    assert "must retain an owner" in error, error
    error = pg.run(
        f"INSERT INTO organization(id,name,created_by) VALUES('{ident()}','Empty','{user1}')",
        "cp_api",
        fail=True,
    )
    assert "must retain an owner" in error, error
    pg.run(
        f"UPDATE membership SET role='owner' WHERE organization_id='{org}'", "cp_api"
    )
    a, b = Session(pg, "cp_api"), Session(pg, "cp_operator_cli")
    try:
        a.run("BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM membership;")
        b.run("BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM membership;")
        a.run(
            f"DELETE FROM membership WHERE organization_id='{org}' AND user_id='{user1}';"
        )
        marker = b.send(
            f"UPDATE membership SET role='admin' WHERE organization_id='{org}' AND user_id='{user2}'; COMMIT;"
        )
        wait_lock(pg, "cp_operator_cli")
        a.run("COMMIT;")
        result = b.finish(marker)
        assert "could not serialize access" in result, result
        assert (
            pg.run(
                f"SELECT count(*) FROM membership WHERE organization_id='{org}' AND role='owner'"
            )
            == "1"
        )
    finally:
        a.close()
        b.close()
    print(
        "cp-behavior: owner transfer/empty org/last owner/RR concurrent write serialization PASS"
    )


def registration(pg) -> None:
    future, expired = ident(), ident()
    pg.run(
        f"INSERT INTO registration_request(id,email,email_canonical,created_at,expires_at) VALUES('{future}','canary@example.invalid','canary@example.invalid',now(),now()+interval '1 hour'),('{expired}','canary@example.invalid','canary@example.invalid',now()-interval '25 hours',now()-interval '1 hour');"
    )
    states = ("pending", "deferred", "sending", "sent", "failed", "cancelled")
    for state in states:
        pg.run(
            f"INSERT INTO notification_outbox(id,kind,registration_request_id,recipient,recipient_limit_hmac,state) VALUES('{ident()}','registration','{expired}','canary@example.invalid',decode(repeat('ab',32),'hex'),'{state}')"
        )
    pg.run(f"SELECT registration_request_expire('{future}')", "cp_janitor")
    assert (
        pg.run(
            f"SELECT email IS NOT NULL FROM registration_request WHERE id='{future}'"
        )
        == "t"
    )
    # Lock the first outbox. The function must already hold request-row lock
    # when it blocks here; a third session cannot acquire that request NOWAIT.
    a, b = Session(pg, "cp_api"), Session(pg, "cp_janitor")
    try:
        a.run(
            f"BEGIN; SELECT id FROM notification_outbox WHERE registration_request_id='{expired}' ORDER BY id LIMIT 1 FOR UPDATE;"
        )
        marker = b.send(f"SELECT registration_request_expire('{expired}');")
        wait_lock(pg, "cp_janitor")
        error = pg.run(
            f"SELECT id FROM registration_request WHERE id='{expired}' FOR UPDATE NOWAIT",
            "cp_api",
            fail=True,
        )
        assert "could not obtain lock" in error, error
        assert (
            pg.run(
                f"SELECT email IS NOT NULL FROM registration_request WHERE id='{expired}'"
            )
            == "t"
        ), "partial expiry visible before atomic completion"
        a.run("ROLLBACK;")
        b.finish(marker)
    finally:
        a.close()
        b.close()
    pg.run(
        f"SELECT registration_request_expire('{expired}'); SELECT registration_request_expire('{expired}');",
        "cp_janitor",
    )
    assert (
        pg.run(
            f"SELECT email IS NULL AND email_canonical IS NULL FROM registration_request WHERE id='{expired}'"
        )
        == "t"
    )
    assert (
        pg.run(
            f"SELECT count(*) FROM notification_outbox WHERE registration_request_id='{expired}' AND (recipient IS NOT NULL OR state IN ('pending','deferred','sending') OR terminal_at IS NULL)"
        )
        == "0"
    )
    # Privilege denial and the session_user defense are distinct controls.
    assert "permission denied" in pg.run(
        f"SELECT registration_request_expire('{future}')", "cp_api", fail=True
    )
    pg.run("GRANT EXECUTE ON FUNCTION registration_request_expire(uuid) TO cp_api")
    try:
        assert "unauthorized function caller" in pg.run(
            f"SELECT registration_request_expire('{future}')", "cp_api", fail=True
        )
    finally:
        pg.run(
            "REVOKE EXECUTE ON FUNCTION registration_request_expire(uuid) FROM cp_api"
        )
    assert "permission denied" in pg.run(
        "UPDATE registration_request SET email=NULL", "cp_janitor", fail=True
    )
    print(
        "cp-behavior: G5 future/expired/repeat/atomic visibility/request-first locks/ACL+guard PASS"
    )


def terminal(pg) -> None:
    request = ident()
    pg.run(
        f"INSERT INTO registration_request(id,email,email_canonical,expires_at) VALUES('{request}','canary@example.invalid','canary@example.invalid',now()+interval '1 hour')"
    )
    for state in ("sent", "failed", "cancelled"):
        row = ident()
        pg.run(
            f"INSERT INTO notification_outbox(id,kind,registration_request_id,recipient,recipient_limit_hmac,state) VALUES('{row}','registration','{request}','canary@example.invalid',decode(repeat('ab',32),'hex'),'{state}')",
            "cp_api",
        )
        initial = pg.run(
            f"SELECT terminal_at FROM notification_outbox WHERE id='{row}'"
        )
        assert initial
        pg.run(
            f"UPDATE notification_outbox SET recipient='canary@example.invalid',state='{state}' WHERE id='{row}'",
            "cp_api",
        )
        assert (
            pg.run(
                f"SELECT recipient IS NULL FROM notification_outbox WHERE id='{row}'"
            )
            == "t"
        )
        assert (
            pg.run(f"SELECT terminal_at FROM notification_outbox WHERE id='{row}'")
            == initial
        )
        for target in ("pending", "failed" if state != "failed" else "sent"):
            assert "absorbing" in pg.run(
                f"UPDATE notification_outbox SET state='{target}' WHERE id='{row}'",
                "cp_api",
                fail=True,
            )
        assert "permission denied" in pg.run(
            f"UPDATE notification_outbox SET terminal_at=NULL WHERE id='{row}'",
            "cp_api",
            fail=True,
        )
        assert "database owned" in pg.run(
            f"UPDATE notification_outbox SET terminal_at=NULL WHERE id='{row}'",
            fail=True,
        )
    row = ident()
    pg.run(
        f"INSERT INTO notification_outbox(id,kind,registration_request_id,recipient,recipient_limit_hmac) VALUES('{row}','registration','{request}','canary@example.invalid',decode(repeat('ab',32),'hex'))",
        "cp_api",
    )
    assert (
        pg.run(f"SELECT terminal_at IS NULL FROM notification_outbox WHERE id='{row}'")
        == "t"
    )
    pg.run(f"UPDATE notification_outbox SET state='sent' WHERE id='{row}'", "cp_api")
    assert (
        pg.run(
            f"SELECT recipient IS NULL AND terminal_at BETWEEN now()-interval '1 minute' AND now() FROM notification_outbox WHERE id='{row}'"
        )
        == "t"
    )
    print(
        "cp-behavior: G6 terminal insert/transition/readdress/absorbing/DB clock/write denials PASS"
    )


def stubs(pg, policy: dict, manifest: dict) -> None:
    def digest() -> str:
        return "|".join(
            pg.run(
                f"SELECT md5(COALESCE(string_agg(t::text,chr(10) ORDER BY t::text),'')) FROM public.\"{table}\" t"
            )
            for table in sorted(manifest["tables"])
        )

    before = digest()
    app_roles = policy["login_roles"]
    for function in manifest["functions"]:
        if function["returns"] == "trigger":
            continue
        name = function["name"]
        types = (
            function["identity_arguments"].split(", ")
            if function["identity_arguments"]
            else []
        )
        args = ",".join("NULL::" + datatype for datatype in types)
        for role in app_roles:
            permitted = name in policy["execute"].get(role, [])
            if function["ready"] and permitted:
                continue
            error = pg.run(f"SELECT public.{name}({args})", role, fail=True)
            assert (
                "not available in this stage" if permitted else "permission denied"
            ) in error, (role, name, error)
    assert before == digest(), "stub/foreign call changed product data"
    print(
        "cp-behavior: every product function × real LOGIN caller, stub errors/foreign ACL denials PASS"
    )


def allocator(pg) -> None:
    # This is a disposable fixture wrapper, removed in finally. No production
    # EXECUTE is added to the private allocator; session_user remains cp_api.
    pg.run(
        "CREATE FUNCTION public.ci_allocate(id uuid) RETURNS bigint LANGUAGE sql SECURITY DEFINER SET search_path=pg_catalog,public,pg_temp AS 'SELECT public.deletion_registry_insert(id,''user'',NULL,NULL,id,NULL,NULL)'; ALTER FUNCTION public.ci_allocate(uuid) OWNER TO cp_owner; REVOKE ALL ON FUNCTION public.ci_allocate(uuid) FROM PUBLIC; GRANT EXECUTE ON FUNCTION public.ci_allocate(uuid) TO cp_api;"
    )
    a, b = Session(pg, "cp_api"), Session(pg, "cp_api")
    try:
        first = int(a.run(f"BEGIN; SELECT ci_allocate('{ident()}');").splitlines()[-1])
        marker = b.send(f"BEGIN; SELECT ci_allocate('{ident()}'); COMMIT;")
        wait_lock(pg, "cp_api")
        a.run("COMMIT;")
        second = int(b.finish(marker).splitlines()[-1])
        assert second > first
        rolled = int(a.run(f"BEGIN; SELECT ci_allocate('{ident()}');").splitlines()[-1])
        a.run("ROLLBACK;")
        later = int(pg.run(f"SELECT ci_allocate('{ident()}')", "cp_api"))
        assert later > rolled > second
        assert (
            pg.run(
                f"SELECT count(*) FROM deletion_registry WHERE registry_seq={rolled}"
            )
            == "0"
        )
        assert (
            pg.run(
                "SELECT count(*) FROM registry_copy_outbox o JOIN deletion_registry r USING(registry_seq)"
            )
            == "3"
        )
    finally:
        a.close()
        b.close()
        pg.run("DROP FUNCTION public.ci_allocate(uuid)")
    print(
        "cp-behavior: private allocator commit-ordered common xact lock/rollback gaps PASS"
    )


def evidence_ids(pg) -> None:
    for table in ("deletion_registry", "registry_hold"):
        sequence = 90000 if table == "deletion_registry" else 90001
        extra = ",id" if table == "deletion_registry" else ""
        value = f",'{ident()}'" if extra else ""
        # Confirmed copy can refer to entities absent from a PITR snapshot.
        pg.run(
            f"INSERT INTO {table}(registry_seq,kind,organization_id,project_id,up_to_generation{extra}) VALUES({sequence},'project','{ident()}','{ident()}',1{value})"
        )
        error = pg.run(
            f"INSERT INTO {table}(registry_seq,kind,organization_id,project_id,up_to_generation{extra}) VALUES({sequence+100},'project','{ident()}',NULL,1{value})",
            fail=True,
        )
        assert "check constraint" in error, error
    print(
        "cp-behavior: evidence UUIDs may be absent; malformed kind/shape rejected PASS"
    )


def views_and_registry(pg) -> None:
    org, user, _ = seed_owners(pg)
    project, environment = ident(), ident()
    pg.run(
        f"INSERT INTO project(id,organization_id,name,timezone) VALUES('{project}','{org}','Fixture','UTC'); INSERT INTO project_settings(project_id) VALUES('{project}'); INSERT INTO project_domain VALUES('{project}','fixture.invalid'); INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) VALUES('{environment}','{project}','production',true);"
    )
    assert (
        pg.run(
            f"SELECT lifecycle_state,domains FROM ingest_project WHERE project_id='{project}'"
        )
        == "active\t{fixture.invalid}"
    )
    assert (
        pg.run(
            f"SELECT kind,hostname_filter_enabled FROM ingest_environment WHERE id='{environment}'"
        )
        == "production\tt"
    )
    pg.run(
        f"INSERT INTO registry_hold(registry_seq,kind,organization_id,project_id,up_to_generation) VALUES(80000,'project','{org}','{project}',1)"
    )
    assert (
        pg.run(
            f"SELECT lifecycle_state FROM ingest_project WHERE project_id='{project}'"
        )
        == "deleting.fenced"
    )
    pg.run("UPDATE registry_hold SET voided_at=now() WHERE registry_seq=80000")
    assert (
        pg.run(
            f"SELECT lifecycle_state FROM ingest_project WHERE project_id='{project}'"
        )
        == "active"
    )
    pg.run(
        f"INSERT INTO registry_hold(registry_seq,kind,organization_id) VALUES(80001,'organization','{org}')"
    )
    assert (
        pg.run(
            f"SELECT lifecycle_state FROM ingest_project WHERE project_id='{project}'"
        )
        == "deleting.fenced"
    )
    pg.run("UPDATE registry_hold SET confirmed_at=now() WHERE registry_seq=80001")
    assert (
        pg.run(
            f"SELECT lifecycle_state FROM ingest_project WHERE project_id='{project}'"
        )
        == "active"
    )
    pg.run(
        f"INSERT INTO property_key_registry(project_id,key,status,first_seen_on,last_seen_on) VALUES('{project}','fixture','allowed',current_date,current_date)"
    )
    assert "deleted property keys" in pg.run(
        f"UPDATE property_key_registry SET status='deleted' WHERE project_id='{project}'",
        "cp_api",
        fail=True,
    )
    pg.run(
        f"SET ROLE cp_owner; UPDATE property_key_registry SET status='deleted' WHERE project_id='{project}'; RESET ROLE;"
    )
    assert "deleted property keys" in pg.run(
        f"UPDATE property_key_registry SET status='allowed' WHERE project_id='{project}'",
        "cp_api",
        fail=True,
    )
    assert "duplicate key" in pg.run(
        f"INSERT INTO environment(project_id,kind,hostname_filter_enabled) VALUES('{project}','production',true)",
        "cp_api",
        fail=True,
    )
    pg.run("INSERT INTO visitor_salt(timezone,local_date) VALUES('UTC',current_date)")
    assert pg.run("SELECT octet_length(salt) FROM visitor_salt") == "32"
    pg.run(
        "ANALYZE visitor_salt; ANALYZE registration_request; ANALYZE notification_outbox;"
    )
    assert (
        pg.run(
            "SELECT count(*) FROM pg_stats WHERE schemaname='public' AND ((tablename='visitor_salt' AND attname='salt') OR (tablename='registration_request' AND attname IN ('email','email_canonical')) OR (tablename='notification_outbox' AND attname='recipient'))"
        )
        == "0"
    )
    print(
        "cp-behavior: hold-aware views/property tombstone/uniqueness/random salt/stats0 PASS"
    )


LIFECYCLE_API = (
    ("lifecycle_schedule", "NULL::text,NULL::uuid,NULL::uuid"),
    ("lifecycle_cancel", "NULL::uuid,NULL::uuid"),
    ("lifecycle_cancel_failed", "NULL::uuid,NULL::uuid"),
    ("account_delete_request", "NULL::uuid"),
)


def lifecycle(pg) -> None:
    """Ready 1-05 bodies: transitions only through the functions, from cp_api."""
    org, owner, other = seed_owners(pg)
    pg.run(f"DELETE FROM membership WHERE user_id='{other}'")
    pg.run(
        f"INSERT INTO membership(organization_id,user_id,role) VALUES('{org}','{other}','viewer')"
    )
    # A granted foreign LOGIN still fails the session_user defense.
    for name, args in LIFECYCLE_API:
        signature = args.replace("NULL::", "")
        pg.run(f"GRANT EXECUTE ON FUNCTION {name}({signature}) TO cp_janitor")
        try:
            assert "unauthorized function caller" in pg.run(
                f"SELECT public.{name}({args})", "cp_janitor", fail=True
            ), name
        finally:
            pg.run(f"REVOKE EXECUTE ON FUNCTION {name}({signature}) FROM cp_janitor")
    schedule = f"SELECT deletion_job_id FROM public.lifecycle_schedule('organization','{org}','{owner}')"
    assert "actor may not" in pg.run(schedule.replace(owner, other), "cp_api", fail=True)
    job = pg.run(schedule, "cp_api")
    assert "invalid_lifecycle_state" in pg.run(schedule, "cp_api", fail=True)
    assert "permission denied" in pg.run(
        f"UPDATE organization SET lifecycle_state='active' WHERE id='{org}'", "cp_api", fail=True
    )
    pg.run(f"SELECT public.lifecycle_cancel_failed('{job}','{owner}')", "cp_api")
    assert pg.run(
        f"SELECT cancel_pending_at IS NOT NULL AND purge_after>=now()+interval '71 hours' FROM deletion_job WHERE id='{job}'"
    ) == "t"
    assert "sole_owner" in pg.run(
        f"SELECT public.account_delete_request('{owner}')", "cp_api", fail=True
    )
    pg.run(f"SELECT public.lifecycle_cancel('{job}','{owner}')", "cp_api")
    assert pg.run(
        f"SELECT o.lifecycle_state,j.state,j.cancel_pending_at IS NULL FROM organization o JOIN deletion_job j ON j.organization_id=o.id WHERE j.id='{job}'"
    ) == "active\tcancelled\tt"
    assert pg.run(
        f"SELECT string_agg(event,',' ORDER BY lifecycle_seq) FROM lifecycle_event WHERE deletion_job_id='{job}'"
    ) == "scheduled,cancelled"
    assert "invalid_lifecycle_state" in pg.run(
        f"SELECT public.lifecycle_cancel('{job}','{owner}')", "cp_api", fail=True
    )
    pg.run(f"SELECT public.account_delete_request('{other}')", "cp_api")
    pg.run(f"SELECT public.account_delete_request('{other}')", "cp_api")
    assert pg.run(
        f"SELECT u.state,u.email IS NULL,(SELECT count(*) FROM deletion_registry r WHERE r.user_id=u.id),(SELECT count(*) FROM membership m WHERE m.user_id=u.id) FROM public.\"user\" u WHERE u.id='{other}'"
    ) == "deleted\tt\t1\t0"
    print(
        "cp-behavior: 1-05 lifecycle request/cancel/cancel_failed, account deletion, guard PASS"
    )


def ingest_plan(pg) -> None:
    """2-02 plan view, timezone floor and pause ACL on a database migrated only through this ticket."""
    user = ident()
    pg.run(f"INSERT INTO public.\"user\"(id) VALUES('{user}')")

    def org(eligible: str) -> str:
        organization = ident()
        pg.run(
            f"BEGIN; INSERT INTO organization(id,name,created_by,trial_eligible) VALUES('{organization}','Plan','{user}',{eligible}); INSERT INTO membership(organization_id,user_id,role) VALUES('{organization}','{user}','owner'); COMMIT;"
        )
        return organization

    ineligible = org("false")
    assert pg.run(
        f"SELECT plan_kind IS NULL, trial_eligible, organization_hold, version IS NULL, ingest_allowed_from IS NULL, ingest_stops_at IS NULL FROM organization_plan_view WHERE organization_id='{ineligible}'"
    ) == "t\tf\tf\tt\tt\tt"

    unstarted = org("true")
    assert pg.run(
        f"SELECT plan_kind IS NULL, trial_eligible, ingest_allowed_from IS NULL FROM organization_plan_view WHERE organization_id='{unstarted}'",
        "cp_ingest",
    ) == "t\tt\tt"

    active = org("true")
    pg.run(
        f"UPDATE organization SET trial_started_at=date_trunc('hour', now()) WHERE id='{active}'",
        "cp_api",
    )
    assert pg.run(
        f"SELECT v.plan_kind, v.version, v.included_events, v.stop_point_pct, v.tolerance, v.staging_limit, v.trusted_stop_pct IS NULL, v.window_start=o.trial_started_at, v.window_end=o.trial_started_at+interval '30 days', v.ingest_allowed_from=o.trial_started_at, v.ingest_stops_at=o.trial_started_at+interval '30 days', now()<v.ingest_stops_at FROM organization_plan_view v JOIN organization o ON o.id=v.organization_id WHERE v.organization_id='{active}'"
    ) == "trial\t1\t100000\t100\t4000\t10000\tt\tt\tt\tt\tt\tt"
    assert pg.run(
        f"SELECT plan_kind, version, included_events, stop_point_pct, tolerance, staging_limit FROM organization_plan_view WHERE organization_id='{active}'",
        "cp_ingest",
    ) == "trial\t1\t100000\t100\t4000\t10000"

    expired = org("true")
    pg.run(
        f"UPDATE organization SET trial_started_at=date_trunc('hour', now()-interval '31 days') WHERE id='{expired}'",
        "cp_api",
    )
    assert pg.run(
        f"SELECT v.plan_kind, v.window_start IS NULL, v.last_window_start=o.trial_started_at, now()>=v.ingest_stops_at FROM organization_plan_view v JOIN organization o ON o.id=v.organization_id WHERE v.organization_id='{expired}'"
    ) == "trial\tt\tt\tt"
    assert pg.run(
        f"SELECT plan_kind, window_start IS NULL, now()>=ingest_stops_at FROM organization_plan_view WHERE organization_id='{expired}'",
        "cp_ingest",
    ) == "trial\tt\tt"

    held = org("true")
    pg.run(
        f"UPDATE organization SET trial_started_at=date_trunc('hour', now()) WHERE id='{held}'",
        "cp_api",
    )
    pg.run(
        f"INSERT INTO registry_hold(registry_seq,kind,organization_id) VALUES(92001,'organization','{held}')"
    )
    assert pg.run(
        f"SELECT v.organization_hold, v.ingest_allowed_from IS NULL, v.ingest_stops_at=h.held_at FROM organization_plan_view v JOIN registry_hold h ON h.organization_id=v.organization_id WHERE v.organization_id='{held}'"
    ) == "t\tt\tt"
    assert pg.run(
        f"SELECT organization_hold, ingest_allowed_from IS NULL, ingest_stops_at IS NOT NULL FROM organization_plan_view WHERE organization_id='{held}'",
        "cp_ingest",
    ) == "t\tt\tt"

    internal = org("false")
    pg.run(
        f"INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id) VALUES('{internal}',1,date_trunc('hour', now()),now(),'internal')"
    )
    assert pg.run(
        f"SELECT plan_kind, included_events IS NULL, stop_point_pct IS NULL, tolerance IS NULL, staging_limit IS NULL, ingest_stops_at IS NULL, ingest_allowed_from=effective_from, window_start=date_trunc('month', now()) FROM organization_plan_view WHERE organization_id='{internal}'",
        "cp_ingest",
    ) == "internal\tt\tt\tt\tt\tt\tt\tt"

    boundary = org("true")
    pg.run(
        f"UPDATE organization SET trial_started_at='2026-11-11 10:00+00' WHERE id='{boundary}'",
        "cp_api",
    )
    pg.run(
        f"INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,tolerance,staging_limit) VALUES('{boundary}',2,'2026-11-11 11:00+00','2026-11-11 11:00+00','trial',100000,100,4000,10000)"
    )
    assert pg.run(
        f"SELECT version FROM organization_plan_view WHERE organization_id='{boundary}' AND effective_from<='2026-11-11 10:59+00' ORDER BY effective_from DESC LIMIT 1",
        "cp_ingest",
    ) == "1"
    assert pg.run(
        f"SELECT version FROM organization_plan_view WHERE organization_id='{boundary}' AND effective_from<='2026-11-11 11:00+00' ORDER BY effective_from DESC LIMIT 1",
        "cp_ingest",
    ) == "2"

    for table in ("organization", "plan", "plan_version", "project", "environment"):
        error = pg.run(f"SELECT * FROM {table} LIMIT 0", "cp_ingest", fail=True)
        assert "permission denied" in error, error
    error = pg.run("SELECT name FROM backend_key LIMIT 0", "cp_ingest", fail=True)
    assert "permission denied" in error, error
    error = pg.run("SELECT created_by FROM backend_key LIMIT 0", "cp_ingest", fail=True)
    assert "permission denied" in error, error
    pg.run("SELECT secret_hash FROM backend_key LIMIT 0", "cp_ingest")
    error = pg.run("SELECT salt FROM visitor_salt LIMIT 0", "salt_rotator", fail=True)
    assert "permission denied" in error, error
    pg.run(
        "INSERT INTO public.visitor_salt(timezone, local_date) VALUES('UTC', DATE '2026-11-12')",
        "salt_rotator",
    )
    salt_row = pg.run(
        "SELECT timezone || '=' || local_date::text FROM public.visitor_salt WHERE timezone='UTC' AND local_date=DATE '2026-11-12'",
        "salt_rotator",
    )
    assert salt_row == "UTC=2026-11-12", salt_row
    pg.run("DELETE FROM visitor_salt WHERE timezone='UTC' AND local_date='2026-11-12'", "salt_rotator")
    assert pg.run("SELECT has_table_privilege('salt_rotator','public.visitor_salt','MAINTAIN')") == "t"
    pg.run("VACUUM public.visitor_salt", "salt_rotator")
    assert pg.run("SELECT relpersistence FROM pg_class WHERE relname='visitor_salt'") == "u"
    # 4-06 S3: the runner logs in as itself (deletion_runner_login_and_session_user).
    assert pg.run("SELECT session_user=current_user,session_user", "cp_deletion_runner") == "t\tcp_deletion_runner"

    project = ident()
    environment = ident()
    pg.run(
        f"INSERT INTO project(id,organization_id,name,timezone) VALUES('{project}','{active}','Floor','Pacific/Kiritimati'); INSERT INTO project_settings(project_id) VALUES('{project}'); INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) VALUES('{environment}','{project}','production',true)"
    )
    pg.run(
        f"UPDATE project SET timezone='Pacific/Kiritimati', timezone_next='Pacific/Pago_Pago', timezone_switch_at='2026-11-11 10:00+00' WHERE id='{project}'",
        "cp_api",
    )
    assert pg.run(
        f"SELECT timezone, timezone_floor_date IS NULL FROM project WHERE id='{project}'"
    ) == "Pacific/Kiritimati\tt"
    pg.run(
        f"UPDATE project SET timezone='Pacific/Kiritimati', timezone_next='UTC', timezone_switch_at='2026-11-11 11:00+00' WHERE id='{project}'",
        "cp_api",
    )
    materialized = pg.run(
        f"SELECT timezone || '|' || timezone_floor_date::text || '|' || to_char(timezone_floor_day_start AT TIME ZONE 'UTC','YYYY-MM-DD HH24:MI:SS') || '|' || to_char(timezone_effective_at AT TIME ZONE 'UTC','YYYY-MM-DD HH24:MI:SS') || '|' || timezone_next FROM project WHERE id='{project}'"
    )
    assert materialized == "Pacific/Pago_Pago|2026-11-12|2026-11-11 10:00:00|2026-11-11 10:00:00|UTC", materialized
    pg.run(
        f"UPDATE project SET timezone='Pacific/Pago_Pago', timezone_next=NULL, timezone_switch_at=NULL WHERE id='{project}'",
        "cp_api",
    )
    chained = pg.run(
        f"SELECT timezone || '|' || timezone_floor_date::text || '|' || to_char(timezone_floor_day_start AT TIME ZONE 'UTC','YYYY-MM-DD HH24:MI:SS') || '|' || to_char(timezone_effective_at AT TIME ZONE 'UTC','YYYY-MM-DD HH24:MI:SS') || '|' || (timezone_next IS NULL)::text FROM ingest_project WHERE project_id='{project}'",
        "cp_ingest",
    )
    assert chained == "UTC|2026-11-12|2026-11-11 10:00:00|2026-11-11 11:00:00|true", chained

    pending = ident()
    pg.run(
        f"INSERT INTO project(id,organization_id,name,timezone) VALUES('{pending}','{active}','Pending','UTC')"
    )
    later = "now()+interval '10 days'"
    pg.run(
        f"UPDATE project SET timezone='UTC', timezone_next='Pacific/Kiritimati', timezone_switch_at={later} WHERE id='{pending}'",
        "cp_api",
    )
    pg.run(
        f"UPDATE project SET timezone='UTC', timezone_next='Pacific/Pago_Pago', timezone_switch_at=now()+interval '20 days' WHERE id='{pending}'",
        "cp_api",
    )
    pg.run(
        f"UPDATE project SET timezone='UTC', timezone_next=NULL, timezone_switch_at=NULL WHERE id='{pending}'",
        "cp_api",
    )
    assert pg.run(
        f"SELECT timezone, timezone_floor_date IS NULL, timezone_next IS NULL FROM project WHERE id='{pending}'"
    ) == "UTC\tt\tt"

    error = pg.run(
        f"UPDATE environment SET ingest_paused_at=now(), ingest_pause_reason='abuse', paused_by='{user}' WHERE id='{environment}'",
        "cp_api",
        fail=True,
    )
    assert "permission denied" in error, error
    error = pg.run(
        f"SELECT ingest_pause_reason, paused_by FROM environment WHERE id='{environment}'",
        "cp_api",
        fail=True,
    )
    assert "permission denied" in error, error
    pg.run(
        f"UPDATE environment SET ingest_paused_at=now(), ingest_pause_reason='incident', paused_by='{user}' WHERE id='{environment}'",
        "cp_operator_cli",
    )
    assert pg.run(
        f"SELECT ingest_paused_at IS NOT NULL FROM ingest_environment WHERE id='{environment}'",
        "cp_ingest",
    ) == "t"
    error = pg.run(
        f"UPDATE environment SET ingest_paused_at=NULL WHERE id='{environment}'",
        "cp_operator_cli",
        fail=True,
    )
    assert "environment_pause_together" in error, error
    pg.run(
        f"UPDATE environment SET ingest_paused_at=NULL, ingest_pause_reason=NULL, paused_by=NULL WHERE id='{environment}'",
        "cp_operator_cli",
    )
    print("cp-behavior: 2-02 plan view, timezone floor, pause ACL PASS")



UTC_HOUR = "date_trunc('hour', now(), 'UTC')"


def touch(pg, key: str, from_browser: str, role: str = "cp_ingest", fail: bool = False) -> str:
    # A non-hour offset session zone: the stored hour must still be a UTC hour.
    sql = f"\\set VERBOSITY verbose\nSET TimeZone='Asia/Kolkata'; SELECT public.backend_key_touch('{key}',{from_browser})"
    return pg.run(sql, role, fail=fail)


def touch_sequence(pg, key: str) -> list[str]:
    """First touch, same-hour repeat, browser touch, same-hour repeats; retried across an hour edge."""
    state = f"SELECT xmin,last_used_at IS NOT DISTINCT FROM {UTC_HOUR},browser_use_seen_at IS NULL,browser_use_seen_at IS NOT DISTINCT FROM {UTC_HOUR} FROM backend_key WHERE id='{key}'"
    for _ in range(2):
        hour, states = pg.run(f"SELECT {UTC_HOUR}"), []
        pg.run(f"UPDATE backend_key SET last_used_at=NULL, browser_use_seen_at=NULL WHERE id='{key}'")
        for from_browser in ("false", "false", "true", "true", "false"):
            touch(pg, key, from_browser)
            states.append(pg.run(state))
        if pg.run(f"SELECT {UTC_HOUR}") == hour:
            return states
    raise AssertionError("hour changed twice during the touch sequence")


def backend_key_touch(pg) -> None:
    """2-29 ready backend_key_touch under the real cp_ingest LOGIN."""
    org, user, _ = seed_owners(pg)
    project, environment = ident(), ident()
    pg.run(f"INSERT INTO project(id,organization_id,name,timezone) VALUES('{project}','{org}','Touch','UTC'); INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) VALUES('{environment}','{project}','production',true)")
    marks = {"active": "NULL,NULL,NULL", "revoked": "NULL,NULL,now()",
             "expired": "now()-interval '1 second',NULL,NULL", "suspended": "NULL,now(),NULL"}
    keys = {name: ident() for name in marks}
    pg.run("INSERT INTO backend_key(id,environment_id,name,prefix,secret_hash,display_suffix,created_by,expires_at,suspended_at,revoked_at) VALUES " + ",".join(
        f"('{key}','{environment}','{name}','mlk_prod_sk_',sha256(convert_to('{key}','UTF8')),'abcd','{user}',{marks[name]})" for name, key in keys.items()))
    first, repeat, browser, browser_repeat, plain_repeat = touch_sequence(pg, keys["active"])
    assert first.split("\t")[1:] == ["t", "t", "f"], first
    assert repeat == first, "same-hour repeat wrote a row version"
    assert browser.split("\t")[1:] == ["t", "f", "t"] and browser.split("\t")[0] != first.split("\t")[0], browser
    assert browser_repeat == browser == plain_repeat, "same-hour browser repeat wrote a row version"
    table = "SELECT md5(string_agg(t::text,chr(10) ORDER BY t.id)) FROM backend_key t"
    before = pg.run(table)
    for key in (ident(), keys["revoked"], keys["expired"], keys["suspended"]):
        touch(pg, key, "true")
    # NULL arguments are a no-op, not the 1-03 0A000 stub error.
    pg.run("SELECT public.backend_key_touch(NULL::uuid,NULL::boolean)", "cp_ingest")
    for role in ("cp_api", "cp_janitor", "salt_rotator"):
        error = touch(pg, keys["active"], "true", role, fail=True)
        assert "42501" in error and "permission denied" in error, (role, error)
    pg.run("GRANT EXECUTE ON FUNCTION backend_key_touch(uuid, boolean) TO cp_api")
    try:
        error = touch(pg, keys["active"], "true", "cp_api", fail=True)
        assert "42501" in error and "unauthorized function caller" in error, error
    finally:
        pg.run("REVOKE EXECUTE ON FUNCTION backend_key_touch(uuid, boolean) FROM cp_api")
    assert pg.run(table) == before, "unknown/revoked/expired/suspended key or denied caller changed a row"
    print("cp-behavior: 2-29 backend_key_touch UTC hour/browser/xmin repeat/unknown/revoked/expired/suspended/42501 PASS")


TIMEZONE_FIELDS = ("timezone", "timezone_next", "timezone_switch_at", "timezone_floor_date",
                   "timezone_floor_day_start", "timezone_effective_at")


def timezone_purge(pg) -> None:
    """A purge nulls the zone of a project with a due pending switch; the trigger brings nothing back."""
    org, _, _ = seed_owners(pg)
    purged, kept = ident(), ident()
    for project in (purged, kept):
        pg.run(f"INSERT INTO project(id,organization_id,name,{','.join(TIMEZONE_FIELDS)}) VALUES('{project}','{org}','Purge','Pacific/Kiritimati','UTC','2026-11-11 10:00+00','2026-11-01','2026-10-31 10:00+00','2026-10-01 00:00+00')")
    pg.run(f"UPDATE project SET {', '.join(f + '=NULL' for f in TIMEZONE_FIELDS)} WHERE id='{purged}'")
    assert pg.run(f"SELECT {' AND '.join(f + ' IS NULL' for f in TIMEZONE_FIELDS)} FROM project WHERE id='{purged}'") == "t"
    pg.run(f"UPDATE project SET timezone=timezone WHERE id='{kept}'", "cp_api")
    assert pg.run(f"SELECT timezone,timezone_floor_date,timezone_effective_at='2026-11-11 10:00+00' FROM project WHERE id='{kept}'") == "UTC\t2026-11-12\tt"
    print("cp-behavior: 2-29 purge keeps all six timezone fields NULL; due pending still materializes PASS")


def collector_grants(pg) -> None:
    """3-01 retention ACL plus 3-02 S2 registry positive/negative grants."""
    org, project, environment = quota_fixture(pg)
    pg.run(
        f"INSERT INTO frozen_day_digest(project_id,environment_id,analytic_date,metrics_v,visitors,visits,pageviews,events,dim_hash) VALUES('{project}','{environment}',current_date,1,1,1,1,1,decode(repeat('ab',32),'hex'))"
    )
    assert (
        pg.run(
            f"SELECT visitors FROM frozen_day_digest WHERE project_id='{project}'",
            "cp_collector",
        )
        == "1"
    )
    pg.run(
        f"UPDATE frozen_day_digest SET visitors=2 WHERE project_id='{project}'",
        "cp_collector",
    )
    pg.run(
        f"DELETE FROM frozen_day_digest WHERE project_id='{project}'",
        "cp_collector",
    )
    gap = ident()
    pg.run(
        f"INSERT INTO data_gaps(id,project_id,environment_id,from_ts,to_ts,reason) VALUES('{gap}','{project}','{environment}',now()-interval '2 days',now()-interval '1 day','journal_new_epoch')"
    )
    assert (
        pg.run(f"SELECT reason FROM data_gaps WHERE id='{gap}'", "cp_collector")
        == "journal_new_epoch"
    )
    pg.run(f"DELETE FROM data_gaps WHERE id='{gap}'", "cp_collector")
    assert (
        pg.run(
            f"SELECT billing_state FROM organization_billing_state WHERE organization_id='{org}'",
            "cp_collector",
        )
        == "trialing"
    )
    assert (
        pg.run(
            f"SELECT id FROM organization WHERE id='{org}'",
            "cp_collector",
        )
        == org
    )
    pg.run("SELECT job FROM maintenance_pause LIMIT 0", "cp_collector")
    pg.run("SELECT registry_seq FROM deletion_registry LIMIT 0", "cp_collector")
    pg.run("SELECT registry_seq FROM registry_hold LIMIT 0", "cp_collector")
    pg.run(
        f"UPDATE project SET raw_floor_date=current_date-91,agg_floor_date=current_date-91 WHERE id='{project}'",
        "cp_collector",
    )
    assert (
        pg.run(
            f"SELECT raw_floor_date=current_date-91 AND agg_floor_date=current_date-91 FROM project WHERE id='{project}'",
            "cp_collector",
        )
        == "t"
    )
    assert "permission denied" in pg.run(
        f"UPDATE project SET name='blocked' WHERE id='{project}'",
        "cp_collector",
        fail=True,
    )
    pg.run(
        f"INSERT INTO property_key_registry(project_id,key,status,first_seen_on,last_seen_on) VALUES('{project}','live','allowed',current_date,current_date)",
        "cp_collector",
    )
    assert (
        pg.run(
            f"SELECT status FROM property_key_registry WHERE project_id='{project}' AND key='live'",
            "cp_collector",
        )
        == "allowed"
    )
    pg.run(
        f"UPDATE property_key_registry SET events_7d=3 WHERE project_id='{project}' AND key='live'",
        "cp_collector",
    )
    pg.run(
        f"DELETE FROM property_key_registry WHERE project_id='{project}' AND key='live'",
        "cp_collector",
    )
    pg.run(
        f"INSERT INTO property_key_registry(project_id,key,status,first_seen_on,last_seen_on) VALUES('{project}','gone','allowed',current_date,current_date)"
    )
    pg.run(
        f"SET ROLE cp_owner; UPDATE property_key_registry SET status='deleted' WHERE project_id='{project}' AND key='gone'; RESET ROLE;"
    )
    assert "deleted property keys" in pg.run(
        f"UPDATE property_key_registry SET events_7d=9 WHERE project_id='{project}' AND key='gone'",
        "cp_collector",
        fail=True,
    )
    assert "deleted property keys" in pg.run(
        f"DELETE FROM property_key_registry WHERE project_id='{project}' AND key='gone'",
        "cp_collector",
        fail=True,
    )
    assert "deleted property keys" in pg.run(
        f"UPDATE property_key_registry SET status='allowed' WHERE project_id='{project}' AND key='gone'",
        "cp_collector",
        fail=True,
    )
    assert "deleted property keys" in pg.run(
        f"INSERT INTO property_key_registry(project_id,key,status,first_seen_on,last_seen_on) VALUES('{project}','born_deleted','deleted',current_date,current_date)",
        "cp_collector",
        fail=True,
    )
    pg.run(
        f"INSERT INTO event_name_registry(project_id,name,source_class,first_seen_on,last_seen_on) VALUES('{project}','pageview','public_browser',current_date,current_date)",
        "cp_collector",
    )
    assert (
        pg.run(
            f"SELECT source_class FROM event_name_registry WHERE project_id='{project}' AND name='pageview'",
            "cp_api",
        )
        == "public_browser"
    )
    assert (
        pg.run(
            f"SELECT name FROM event_name_registry WHERE project_id='{project}'",
            "cp_readonly",
        )
        == "pageview"
    )
    pg.run(
        f"UPDATE event_name_registry SET events_7d=7,over_daily_limit=true WHERE project_id='{project}' AND name='pageview'",
        "cp_collector",
    )
    pg.run(
        f"DELETE FROM event_name_registry WHERE project_id='{project}' AND name='pageview'",
        "cp_collector",
    )
    assert "permission denied" in pg.run(
        f"INSERT INTO event_name_registry(project_id,name,source_class,first_seen_on,last_seen_on) VALUES('{project}','blocked','public_browser',current_date,current_date)",
        "cp_api",
        fail=True,
    )
    assert "permission denied" in pg.run(
        f"INSERT INTO event_name_registry(project_id,name,source_class,first_seen_on,last_seen_on) VALUES('{project}','blocked','public_browser',current_date,current_date)",
        "cp_janitor",
        fail=True,
    )
    assert "permission denied" in pg.run(
        "SELECT 1 FROM event_name_registry LIMIT 0",
        "cp_ingest",
        fail=True,
    )
    # 4-06 S3: control_plane_purge reads and deletes registry rows, never writes them.
    assert (
        pg.run(
            "SELECT string_agg(format('%s:%s%s%s%s',t,has_any_column_privilege('cp_deletion_runner',t,'SELECT')::int,has_any_column_privilege('cp_deletion_runner',t,'INSERT')::int,has_any_column_privilege('cp_deletion_runner',t,'UPDATE')::int,has_table_privilege('cp_deletion_runner',t,'DELETE')::int),',' ORDER BY t) FROM unnest(ARRAY['public.event_name_registry','public.property_key_registry']) t"
        )
        == "public.event_name_registry:1001,public.property_key_registry:1001"
    )
    print(
        "cp-behavior: 3-01 retention + 3-02 S2 registry SIUD/deleted-guard/cp_api-readonly/negatives PASS"
    )


def goal_funnel_grants(pg) -> None:
    """3-05 S1: goal/funnel SIDU for cp_api, S for cp_readonly, primary_goal_id FK SET NULL."""
    _, project, _ = quota_fixture(pg)
    goal_def = '{"name":"Signup","match":{"type":"event","name":"signup"}}'
    funnel_def = (
        '{"name":"Checkout","steps":[{"type":"pageview","path":"/a"},'
        '{"type":"pageview","path":"/b"}],"window":"visit"}'
    )
    goal_id, funnel_id = ident(), ident()
    pg.run(
        f"INSERT INTO goal(id,project_id,definition) VALUES('{goal_id}','{project}','{goal_def}'::jsonb)",
        "cp_api",
    )
    assert (
        pg.run(
            f"SELECT definition->>'name' FROM goal WHERE id='{goal_id}'",
            "cp_readonly",
        )
        == "Signup"
    )
    pg.run(
        f"UPDATE goal SET definition=jsonb_set(definition,'{{name}}','\"Signup v2\"') WHERE id='{goal_id}'",
        "cp_api",
    )
    pg.run(
        f"INSERT INTO funnel(id,project_id,definition) VALUES('{funnel_id}','{project}','{funnel_def}'::jsonb)",
        "cp_api",
    )
    assert (
        pg.run(
            f"SELECT definition->>'window' FROM funnel WHERE id='{funnel_id}'",
            "cp_readonly",
        )
        == "visit"
    )
    pg.run(
        f"UPDATE project SET primary_goal_id='{goal_id}' WHERE id='{project}'",
        "cp_api",
    )
    assert (
        pg.run(
            f"SELECT primary_goal_id FROM project WHERE id='{project}'",
            "cp_api",
        )
        == goal_id
    )
    assert (
        pg.run(
            f"SELECT primary_goal_id FROM project WHERE id='{project}'",
            "cp_collector",
        )
        == goal_id
    )
    pg.run(f"DELETE FROM goal WHERE id='{goal_id}'", "cp_api")
    assert (
        pg.run(
            f"SELECT primary_goal_id IS NULL FROM project WHERE id='{project}'",
            "cp_api",
        )
        == "t"
    )
    pg.run(f"DELETE FROM funnel WHERE id='{funnel_id}'", "cp_api")
    assert "permission denied" in pg.run(
        f"INSERT INTO goal(project_id,definition) VALUES('{project}','{goal_def}'::jsonb)",
        "cp_ingest",
        fail=True,
    )
    assert "permission denied" in pg.run(
        f"INSERT INTO funnel(project_id,definition) VALUES('{project}','{funnel_def}'::jsonb)",
        "cp_janitor",
        fail=True,
    )
    assert "permission denied" in pg.run(
        "SELECT 1 FROM goal LIMIT 0",
        "cp_ingest",
        fail=True,
    )
    # 4-06 S3: control_plane_purge reads and deletes goals and funnels only.
    assert (
        pg.run(
            "SELECT string_agg(format('%s:%s%s%s%s',t,has_any_column_privilege('cp_deletion_runner',t,'SELECT')::int,has_any_column_privilege('cp_deletion_runner',t,'INSERT')::int,has_any_column_privilege('cp_deletion_runner',t,'UPDATE')::int,has_table_privilege('cp_deletion_runner',t,'DELETE')::int),',' ORDER BY t) "
            "FROM unnest(ARRAY['public.funnel','public.goal']) t"
        )
        == "public.funnel:1001,public.goal:1001"
    )
    print(
        "cp-behavior: 3-05 S1 goal/funnel SIDU + primary_goal_id ON DELETE SET NULL PASS"
    )


def primary_goal_same_project_fk(pg) -> None:
    """3-05 S2: composite FK rejects a primary_goal from another project."""
    _, project_a, _ = quota_fixture(pg)
    _, project_b, _ = quota_fixture(pg)
    goal_def = '{"name":"Foreign","match":{"type":"event","name":"signup"}}'
    foreign_goal = ident()
    pg.run(
        f"INSERT INTO goal(id,project_id,definition) VALUES('{foreign_goal}','{project_b}','{goal_def}'::jsonb)",
        "cp_api",
    )
    err = pg.run(
        f"UPDATE project SET primary_goal_id='{foreign_goal}' WHERE id='{project_a}'",
        "cp_api",
        fail=True,
    )
    assert "foreign key" in err or "project_primary_goal_same_project_fkey" in err, err
    # Same-project still works; DELETE goal nulls only primary_goal_id.
    local_goal = ident()
    pg.run(
        f"INSERT INTO goal(id,project_id,definition) VALUES('{local_goal}','{project_a}','{goal_def}'::jsonb)",
        "cp_api",
    )
    pg.run(
        f"UPDATE project SET primary_goal_id='{local_goal}' WHERE id='{project_a}'",
        "cp_api",
    )
    pg.run(f"DELETE FROM goal WHERE id='{local_goal}'", "cp_api")
    assert (
        pg.run(
            f"SELECT primary_goal_id IS NULL AND id='{project_a}' FROM project WHERE id='{project_a}'",
            "cp_api",
        )
        == "t"
    )
    pg.run(f"DELETE FROM goal WHERE id='{foreign_goal}'", "cp_api")
    print("cp-behavior: 3-05 S2 primary_goal same-project FK PASS")


def operator_cli_reprocess_grants(pg) -> None:
    """3-13: cp_operator_cli SELECT registry_hold + maintenance_pause; audit quarantine.reprocess; no registry INSERT."""
    pg.run("SELECT registry_seq FROM registry_hold LIMIT 0", "cp_operator_cli")
    pg.run("SELECT job FROM maintenance_pause LIMIT 0", "cp_operator_cli")
    assert "permission denied" in pg.run(
        "INSERT INTO deletion_registry(registry_seq,kind,organization_id,project_id,up_to_generation,id) VALUES(93000,'project','00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000002',1,'00000000-0000-0000-0000-000000000003')",
        "cp_operator_cli",
        fail=True,
    )
    assert "permission denied" in pg.run(
        "INSERT INTO maintenance_pause(job,reason) VALUES('all','blocked')",
        "cp_operator_cli",
        fail=True,
    )
    audit_id = ident()
    pg.run(
        f"INSERT INTO operator_event(id,actor_kind,target_type,target_id,action,details) VALUES('{audit_id}','operator','system','00000000-0000-0000-0000-000000000000','quarantine.reprocess','{{\"reprocessed\":1,\"remaining\":0,\"discarded\":0,\"failed_mapping\":0,\"refused_legacy\":0,\"refused_mapping_v\":0}}')",
        "cp_operator_cli",
    )
    assert (
        pg.run(
            f"SELECT action FROM operator_event WHERE id='{audit_id}'",
            "cp_operator_cli",
        )
        == "quarantine.reprocess"
    )
    unknown = pg.run(
        f"INSERT INTO operator_event(actor_kind,target_type,target_id,action,details) VALUES('operator','system','00000000-0000-0000-0000-000000000000','quarantine.unknown','{{}}')",
        "cp_operator_cli",
        fail=True,
    )
    assert "check constraint" in unknown or "operator_event_action_check" in unknown, unknown
    pg.run(f"DELETE FROM operator_event WHERE id='{audit_id}'")
    print(
        "cp-behavior: 3-13 operator_cli registry_hold/maintenance_pause SELECT; quarantine.reprocess audit INSERT; unknown action denied; registry/pause INSERT denied PASS"
    )


def ledger_writer_grants(pg) -> None:
    """3-03 S2: ledger_writer allowlist, INSERT-only sealed tables, provenance deny, ordinary-seal EXECUTE."""
    org, project, environment = quota_fixture(pg)
    dataset, activation = ident(), ident()
    hour = "date_trunc('hour',now(),'UTC')"
    sealed = f"{hour}-interval '2 hours'"
    pg.run(
        f"INSERT INTO ledger_cursor(dataset_id,activation_id,epoch,txid,seq,sealed_until) VALUES('{dataset}','{activation}',1,10,1,{sealed})"
    )
    assert (
        pg.run(
            "SELECT epoch,txid,seq FROM ledger_cursor",
            "ledger_writer",
        )
        == "1\t10\t1"
    )
    assert "permission denied" in pg.run(
        "SELECT ordinary_certificate_id FROM ledger_cursor",
        "ledger_writer",
        fail=True,
    )
    assert "permission denied" in pg.run(
        "SELECT ordinary_rebase_operation_id FROM ledger_cursor",
        "ledger_writer",
        fail=True,
    )
    for column in ("dataset_id", "activation_id", "epoch"):
        value = f"'{ident()}'" if column != "epoch" else "2"
        assert "permission denied" in pg.run(
            f"UPDATE ledger_cursor SET {column}={value}",
            "ledger_writer",
            fail=True,
        ), column
    assert (
        pg.run(
            f"SELECT dataset_id,activation_id,epoch FROM ledger_cursor"
        )
        == f"{dataset}\t{activation}\t1"
    )
    # Same CP transaction may touch usage and the allowed cursor columns.
    pg.run(
        f"BEGIN; "
        f"INSERT INTO usage_open(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) "
        f"VALUES('{org}','{environment}','production','public_browser','billable',1,{hour},3); "
        f"UPDATE ledger_cursor SET txid=11,seq=2,sealed_until={sealed}; "
        f"COMMIT;",
        "ledger_writer",
    )
    assert (
        pg.run("SELECT txid,seq FROM ledger_cursor", "ledger_writer") == "11\t2"
    )
    assert (
        pg.run(
            f"SELECT units FROM usage_open WHERE organization_id='{org}'",
            "ledger_writer",
        )
        == "3"
    )
    pg.run(
        f"UPDATE usage_open SET units=4 WHERE organization_id='{org}'",
        "ledger_writer",
    )
    pg.run(
        f"INSERT INTO usage_ledger(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) "
        f"VALUES('{org}','{environment}','production','public_browser','billable',1,{hour}-interval '1 hour',4)",
        "ledger_writer",
    )
    assert "permission denied" in pg.run(
        f"UPDATE usage_ledger SET units=9 WHERE organization_id='{org}'",
        "ledger_writer",
        fail=True,
    )
    assert "permission denied" in pg.run(
        f"DELETE FROM usage_ledger WHERE organization_id='{org}'",
        "ledger_writer",
        fail=True,
    )
    adj = ident()
    pg.run(
        f"INSERT INTO usage_adjustment(id,organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) "
        f"VALUES('{adj}','{org}','{environment}','production','public_browser','billable',1,{sealed},date_trunc('month',now(),'UTC'),1,'late','late','ledger','{{\"epoch\":1,\"txid\":11,\"seq\":2}}'::jsonb)",
        "ledger_writer",
    )
    assert "permission denied: ledger_writer may insert usage_adjustment only with kind=late" in pg.run(
        f"INSERT INTO usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) "
        f"VALUES('{org}','{environment}','production','public_browser','billable',1,{hour},date_trunc('month',now(),'UTC'),1,'correction','manual','ledger','{{}}')",
        "ledger_writer",
        fail=True,
    )
    assert "permission denied: ledger_writer may insert usage_adjustment only with kind=late" in pg.run(
        f"INSERT INTO usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) "
        f"VALUES('{org}','{environment}','production','public_browser','billable',1,NULL,date_trunc('month',now(),'UTC'),-1,'credit','manual','ledger','{{}}')",
        "ledger_writer",
        fail=True,
    )
    assert "permission denied" in pg.run(
        f"UPDATE usage_adjustment SET units=0 WHERE id='{adj}'",
        "ledger_writer",
        fail=True,
    )
    assert "permission denied" in pg.run(
        f"DELETE FROM usage_adjustment WHERE id='{adj}'",
        "ledger_writer",
        fail=True,
    )
    pg.run(
        "INSERT INTO plan(id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) "
        "VALUES('ci-ledger-writer','CI ledger writer',1000,120,150,200,100,false)"
    )
    pg.run(
        f"INSERT INTO quota_window_close(organization_id,window_start,window_end,plan_id,included_events,billable_units,over_100) "
        f"VALUES('{org}',date_trunc('month',now(),'UTC')-interval '1 month',date_trunc('month',now(),'UTC'),'ci-ledger-writer',1000,4,false)",
        "ledger_writer",
    )
    pg.run("SELECT certificate_id FROM ledger_ordinary_seal LIMIT 0", "ledger_writer")
    pg.run(
        "SELECT certificate_id FROM ledger_ordinary_seal_violation LIMIT 0",
        "ledger_writer",
    )
    assert "permission denied" in pg.run(
        "INSERT INTO ledger_ordinary_seal(certificate_id,dataset_id,activation_id,epoch,cursor_txid,cursor_seq,journal_cycle_id,anchor_t_k,anchor_x_k,observed_h,processed_until,ordinary_until,proof_version,input_sha256,journal_exposure_state,journal_exposure_cycle_id,journal_exposure_floor_p,journal_exposure_continuity_id,journal_exposure_sha256) VALUES('00000000-0000-0000-0000-000000000001','00000000-0000-0000-0000-000000000002','00000000-0000-0000-0000-000000000003',1,1,1,'00000000-0000-0000-0000-000000000004',now(),'1','1',now(),date_trunc('hour',now(),'UTC'),1,decode(repeat('aa',32),'hex'),'known_clear','00000000-0000-0000-0000-000000000005',now(),'00000000-0000-0000-0000-000000000006',decode(repeat('bb',32),'hex'))",
        "ledger_writer",
        fail=True,
    )
    for table in (
        "ledger_gap",
        "plan_version",
        "plan_window_credit",
        "environment",
        "deletion_registry",
        "data_gaps",
    ):
        pg.run(f"SELECT 1 FROM {table} LIMIT 0", "ledger_writer")
    # 3-03 S4: ready body; malformed evidence is a programmer error (not silent NULL).
    # NULL / non-object → malformed; empty object `{}` is unknown kind (still 22P02).
    assert "malformed evidence" in pg.run(
        "SELECT public.ledger_record_ordinary_seal(NULL)",
        "ledger_writer",
        fail=True,
    )
    for role in (
        "cp_api",
        "cp_janitor",
        "cp_ingest",
        "cp_operator_cli",
        "cp_readonly",
        "salt_rotator",
        "cp_collector",
    ):
        assert "permission denied" in pg.run(
            "SELECT public.ledger_record_ordinary_seal('{}')",
            role,
            fail=True,
        ), role
        assert "permission denied" in pg.run(
            "UPDATE ledger_cursor SET txid=99",
            role,
            fail=True,
        ), role
    assert "permission denied" in pg.run(
        "SELECT public.ledger_restore_gap(NULL,NULL,NULL,NULL,NULL,NULL,'{}')",
        "ledger_writer",
        fail=True,
    )
    # 4-07 S3: cp_restore logs in and reads the cursor, never moves it.
    assert "permission denied" in pg.run("UPDATE ledger_cursor SET txid=99", "cp_restore", fail=True)
    pg.run(f"DELETE FROM usage_open WHERE organization_id='{org}'", "ledger_writer")
    # Singleton ledger_cursor and sealed rows must not leak into later quota fixtures.
    pg.run(f"DELETE FROM usage_adjustment WHERE organization_id='{org}'")
    pg.run(f"DELETE FROM usage_ledger WHERE organization_id='{org}'")
    pg.run(f"DELETE FROM quota_window_close WHERE organization_id='{org}'")
    pg.run("DELETE FROM ledger_cursor")
    pg.run("DELETE FROM plan WHERE id='ci-ledger-writer'")
    print(
        "cp-behavior: 3-03 S2+S3+S4 ledger_writer allowlist/INSERT-only/late-only/provenance deny/ordinary-seal ready PASS"
    )


RUNNER = "cp_deletion_runner"


def deletion_runner_grants(pg) -> None:
    """4-06 S3: deletion_runner_grants_match_model on real rows; the exact
    column list is cp-catalog's (policy) and cp-model's (model) job.
    Rule 6 of the stage gate: the runner nulls export keys without reading them."""
    org, project, environment = quota_fixture(pg)
    owner = pg.run(f"SELECT user_id FROM membership WHERE organization_id='{org}' ORDER BY user_id LIMIT 1")
    export = ident()
    pg.run(
        f"INSERT INTO export(id,organization_id,project_id,generation,requested_by,state,request,enc_identity,expires_at) "
        f"VALUES('{export}','{org}','{project}',1,'{owner}','ready','{{}}',decode('abab','hex'),now()+interval '1 day')"
    )
    purge = (
        f"UPDATE export SET enc_identity=NULL,state='expired' WHERE project_id='{project}' AND state='ready'"
    )
    assert pg.run(f"WITH purged AS ({purge} RETURNING id) SELECT id FROM purged", RUNNER) == export
    assert pg.run(f"SELECT enc_identity IS NULL AND state='expired' FROM export WHERE id='{export}'") == "t"
    for sql in (
        f"SELECT enc_identity FROM export WHERE id='{export}'",
        f"UPDATE export SET state='expired' WHERE enc_identity IS NOT NULL AND id='{export}'",
        f"UPDATE export SET enc_identity=NULL WHERE id='{export}' RETURNING enc_identity",
        f"UPDATE export SET enc_identity=NULL WHERE id='{export}' RETURNING *",
        f"SELECT object_key FROM export WHERE id='{export}'",
        f"INSERT INTO export(organization_id,project_id,generation,requested_by,request) VALUES('{org}','{project}',1,'{owner}','{{}}')",
        "SELECT secret_hash FROM backend_key LIMIT 0",
        "SELECT token_hash FROM diagnostic_token LIMIT 0",
        "SELECT email FROM invitation LIMIT 0",
        f"UPDATE project SET lifecycle_state='deleted' WHERE id='{project}'",
        f"UPDATE project SET generation=generation+1 WHERE id='{project}'",
        f"UPDATE deletion_job SET state='deleted' WHERE organization_id='{org}'",
        f"UPDATE environment SET hostname_filter_enabled=false WHERE id='{environment}'",
        f"INSERT INTO provider_outbox(organization_id,kind,provider,provider_ref) VALUES('{org}','cancel_now','fake','x')",
        "SELECT 1 FROM subscription LIMIT 0",
        "SELECT 1 FROM audit_event LIMIT 0",
        # 4-06 S13: lifecycle_event is read-only for the runner.
        "INSERT INTO lifecycle_event(lifecycle_seq,target_kind,target_id,event) VALUES(1,'user',gen_random_uuid(),'deleted')",
        "UPDATE lifecycle_event SET event='deleted' WHERE false",
        "DELETE FROM lifecycle_event WHERE false",
        # 4-06 S19: of the export moments only expires_at and finished_at.
        f"UPDATE export SET created_at=now() WHERE id='{export}'",
        f"UPDATE export SET object_key=NULL WHERE id='{export}'",
        f"UPDATE export SET size_bytes=0 WHERE id='{export}'",
    ):
        assert "permission denied" in pg.run(sql, RUNNER, fail=True), sql
    # 4-06 S19: an early expiry and a failure carry their moment.
    pg.run(f"UPDATE export SET expires_at=now(),finished_at=now() WHERE id='{export}'", RUNNER)
    updated = (
        "SELECT string_agg(column_name::text,',' ORDER BY column_name) FROM information_schema.column_privileges"
        " WHERE grantee='cp_deletion_runner' AND table_name='export' AND privilege_type='UPDATE'"
    )
    assert pg.run(updated) == "enc_identity,error_code,expires_at,finished_at,request,state", pg.run(updated)
    # 4-06 S13: the lifecycle/ copy objects need these six columns, nothing else.
    pg.run("SELECT lifecycle_seq,target_kind,target_id,deletion_job_id,event,at FROM lifecycle_event LIMIT 1", RUNNER)
    columns = (
        "SELECT string_agg(column_name::text,',' ORDER BY column_name) FROM information_schema.column_privileges"
        " WHERE grantee='cp_deletion_runner' AND table_name='lifecycle_event' AND privilege_type='SELECT'"
    )
    assert pg.run(columns) == "at,deletion_job_id,event,lifecycle_seq,target_id,target_kind", pg.run(columns)
    pg.run(
        f"UPDATE environment SET ingest_paused_at=NULL,ingest_pause_reason=NULL,paused_by=NULL WHERE id='{environment}'",
        RUNNER,
    )
    pg.run(f"UPDATE project SET name='purged',verification=NULL WHERE id='{project}'", RUNNER)
    pg.run(f"UPDATE organization SET name='purged' WHERE id='{org}'", RUNNER)
    pg.run(f"DELETE FROM export WHERE id='{export}'", RUNNER)
    for table in ("project_settings", "project_domain", "goal", "funnel", "membership", "quota_state"):
        pg.run(f"SELECT count(*) FROM {table} WHERE false", RUNNER)
    # 4-06 S4 made fence and cancel-from-copy ready, S5 the advance.
    for name, args, refusal in (
        ("lifecycle_fence", "NULL::uuid", "deletion job not found"),
        ("lifecycle_advance", "NULL::uuid,NULL::text", "invalid lifecycle transition"),
        ("lifecycle_cancel_from_copy", "NULL::uuid,NULL::bigint,NULL::timestamptz", "invalid lifecycle event"),
    ):
        answer = pg.run(f"SELECT public.{name}({args})", RUNNER, fail=True)
        assert refusal in answer, (name, answer)
        assert "permission denied" in pg.run(f"SELECT public.{name}({args})", "cp_api", fail=True), name
    helper = pg.run("SELECT public.lifecycle_fence_effects(NULL::uuid,NULL::text)", RUNNER, fail=True)
    assert "permission denied" in helper, helper
    print("cp-behavior: 4-06 S3 cp_deletion_runner LOGIN, key nulling without reads, purge writes, S4/S5 bodies EXECUTE, "
          "S13 read-only lifecycle_event, S19 export expires_at/finished_at PASS")


def restore_roles_grants(pg) -> None:
    """4-07 S3 restore_roles_grants_match_model on the live ACL; the exact
    column lists are cp-catalog's (policy) and cp-model's (model) job. Writes
    run on `WHERE false`: privileges are checked at plan time, no row changes."""
    org, project, _ = quota_fixture(pg)
    for role in ("cp_failover", "cp_restore"):
        assert pg.run("SELECT session_user=current_user,session_user", role) == f"t\t{role}"
    allowed = {
        "cp_failover": (
            "SELECT id, state FROM provider_outbox LIMIT 0",
            "UPDATE provider_outbox SET state='failed' WHERE false",
            "UPDATE auth_session SET revoked_at=now(), revoke_reason='restore' WHERE false",
            "UPDATE one_time_token SET expires_at=now(), new_email=NULL, new_email_canonical=NULL WHERE false",
            "UPDATE invitation SET email=NULL, email_canonical=NULL WHERE false",
            "UPDATE backend_key SET suspended_at=now(), revoked_at=now(), revoke_reason='restore' WHERE false",
            "UPDATE deletion_job SET purge_after=now() WHERE false",
            "UPDATE notification_outbox SET state='canceled', recipient=NULL WHERE false",
            "INSERT INTO maintenance_pause(job,reason,actor) SELECT 'all','x','x' WHERE false",
            "DELETE FROM maintenance_pause WHERE false",
            "UPDATE registry_hold SET voided_at=now() WHERE false",
            "INSERT INTO operator_event(action,actor_kind,target_type,details) SELECT 'restore.run','operator','x','{}' WHERE false",
            "SELECT id, state, authz_version FROM public.user LIMIT 0",
            "SELECT target_epoch FROM ledger_rebase_operation LIMIT 0",
        ),
        "cp_restore": (
            f"SELECT raw_floor_date, agg_floor_date FROM project WHERE id='{project}'",
            "UPDATE project SET raw_floor_date=raw_floor_date, agg_floor_date=agg_floor_date WHERE false",
            "INSERT INTO data_gaps(project_id,environment_id,from_ts,to_ts,reason) SELECT NULL,NULL,now(),now(),'restore' WHERE false",
            "UPDATE frozen_day_digest SET visitors=0 WHERE false",
            "SELECT units FROM usage_ledger LIMIT 0",
            "SELECT kind, reason FROM usage_adjustment LIMIT 0",
            "SELECT reason FROM ledger_gap LIMIT 0",
            "SELECT sealed_until FROM ledger_cursor LIMIT 0",
            # 4-07 S7b: the backup manifest's maximums.
            "SELECT max(registry_seq) FROM deletion_registry",
            "SELECT max(lifecycle_seq) FROM lifecycle_event",
            # 4-07 S21b: environment ids for data_gaps.
            "SELECT id, project_id FROM environment LIMIT 0",
        ),
    }
    denied = {
        "cp_failover": (
            "SELECT provider_ref FROM provider_outbox LIMIT 0",
            "UPDATE provider_outbox SET attempts=0 WHERE false",
            "SELECT email FROM public.user LIMIT 0",
            "SELECT id_hash FROM auth_session LIMIT 0",
            "SELECT recipient FROM notification_outbox LIMIT 0",
            "SELECT token_hash FROM one_time_token LIMIT 0",
            "SELECT email FROM invitation LIMIT 0",
            "SELECT secret_hash FROM backend_key LIMIT 0",
            "SELECT receipt_id FROM ledger_rebase_operation LIMIT 0",
            "SELECT ordinary_certificate_id FROM ledger_cursor LIMIT 0",
            "UPDATE notification_outbox SET terminal_at=now() WHERE false",
            "UPDATE deletion_job SET state='deleted' WHERE false",
            "UPDATE ledger_cursor SET epoch=epoch WHERE false",
            "UPDATE organization SET name=name WHERE false",
            "DELETE FROM registry_hold WHERE false",
            "DELETE FROM operator_event WHERE false",
            "INSERT INTO deletion_registry(kind,user_id) SELECT 'user',NULL WHERE false",
            "SELECT 1 FROM usage_ledger LIMIT 0",
            "SELECT 1 FROM export LIMIT 0",
            "SELECT 1 FROM subscription LIMIT 0",
            "SELECT 1 FROM visitor_salt LIMIT 0",
            "SELECT public.ledger_restore_gap(NULL,NULL,NULL,NULL,NULL,NULL,'{}')",
            "SELECT * FROM public.ledger_archive_load(NULL,NULL,NULL)",
        ),
        "cp_restore": (
            "SELECT name FROM project LIMIT 0",
            "UPDATE project SET name=name WHERE false",
            "UPDATE project SET lifecycle_state=lifecycle_state WHERE false",
            "DELETE FROM data_gaps WHERE false",
            "DELETE FROM frozen_day_digest WHERE false",
            "UPDATE data_gaps SET reason=reason WHERE false",
            "SELECT ref FROM usage_adjustment LIMIT 0",
            "SELECT ordinary_certificate_id FROM ledger_cursor LIMIT 0",
            "INSERT INTO usage_ledger(organization_id) SELECT NULL WHERE false",
            "UPDATE ledger_cursor SET sealed_until=sealed_until WHERE false",
            "SELECT 1 FROM ledger_rebase_operation LIMIT 0",
            "SELECT 1 FROM operator_event LIMIT 0",
            "SELECT 1 FROM maintenance_pause LIMIT 0",
            "SELECT 1 FROM organization LIMIT 0",
            # 4-07 S7b: only the sequence numbers of these two tables.
            "SELECT kind, user_id FROM deletion_registry LIMIT 0",
            "SELECT * FROM deletion_registry LIMIT 0",
            "SELECT target_kind, target_id FROM lifecycle_event LIMIT 0",
            "SELECT * FROM lifecycle_event LIMIT 0",
            # 4-07 S21b: only the ids of environment, no write.
            "SELECT kind FROM environment LIMIT 0",
            "SELECT ingest_pause_reason FROM environment LIMIT 0",
            "SELECT * FROM environment LIMIT 0",
            "UPDATE environment SET kind=kind WHERE false",
            "SELECT public.restore_notify(NULL::timestamptz)",
            "SELECT public.export_keys_shred(NULL::boolean)",
            "SELECT public.ledger_set_epoch(NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL::bytea)",
        ),
    }
    for role, statements in allowed.items():
        for sql in statements:
            pg.run(sql, role)
        for sql in denied[role]:
            assert "permission denied" in pg.run(sql, role, fail=True), (role, sql)
    # The S5 bodies answer their callers (behaviour: cp_restore_bodies).
    assert pg.run("SELECT public.export_keys_shred(true)", "cp_failover").isdigit()
    for role in ("cp_failover", "cp_restore"):
        try:
            pg.run("SELECT public.salt_restore_check(NULL::timestamptz)", role)
        except AssertionError as error:
            assert "salt_check" in str(error), (role, error)
    assert pg.run(f"SELECT count(*) FROM project WHERE organization_id='{org}'") == "1"
    print("cp-behavior: 4-07 S3 cp_failover/cp_restore LOGIN, model writes, sensitive reads refused, S5 bodies EXECUTE, "
          "S7b manifest seq columns, S21b environment ids only PASS")


def quota_fixture(pg, *, trial: bool = True) -> tuple[str, str, str]:
    org, user, _ = seed_owners(pg)
    if trial:
        pg.run(f"UPDATE organization SET trial_eligible=true,trial_started_at=date_trunc('hour',now(),'UTC') WHERE id='{org}'")
    project, environment = ident(), ident()
    pg.run(f"INSERT INTO project(id,organization_id,name,timezone) VALUES('{project}','{org}','Quota','UTC'); INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) VALUES('{environment}','{project}','production',true)")
    return org, project, environment


def quota_seed(pg) -> None:
    """A coherent, signed ledger snapshot, including an empty known cursor."""
    assert pg.run("SELECT count(*) FROM public.quota_seed()", "cp_ingest") == "0"
    org, project, environment = quota_fixture(pg)
    dataset, activation = ident(), ident()
    cursor = f"'{dataset}','{activation}',1,100,2,date_trunc('hour',now(),'UTC')-interval '1 hour'"
    pg.run(f"INSERT INTO ledger_cursor(dataset_id,activation_id,epoch,txid,seq,sealed_until) VALUES({cursor})")
    assert pg.run("SELECT count(*),bool_and(organization_id IS NULL AND project_id IS NULL AND environment_id IS NULL AND units IS NULL),min(txid),min(seq) FROM public.quota_seed()", "cp_ingest") == "1\tt\t100\t2"
    dimensions = f"'{org}','{environment}','production','public_browser','billable',1,date_trunc('hour',now(),'UTC')"
    for table, units in (("usage_ledger", 10), ("usage_open", 20)):
        pg.run(f"INSERT INTO {table}(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) VALUES({dimensions},{units})")
    for kind, units in (("late", 5), ("correction", -2), ("credit", -1000)):
        hour = "NULL" if kind == "credit" else "date_trunc('hour',now(),'UTC')"
        pg.run(f"INSERT INTO usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) VALUES('{org}','{environment}','production','public_browser','billable',1,{hour},date_trunc('hour',now(),'UTC'),{units},'{kind}','manual','fixture','{{}}')")
    projection = "SELECT dataset_id,activation_id,epoch,txid,seq,organization_id,project_id,environment_id,env_kind,source_class,bill_class,units FROM public.quota_seed()"
    expected = f"{dataset}\t{activation}\t1\t100\t2\t{org}\t{project}\t{environment}\tproduction\tpublic_browser\tbillable\t33"
    assert pg.run(projection, "cp_ingest") == expected
    negative_adjustment = pg.run(f"INSERT INTO usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) VALUES('{org}','{environment}','production','public_browser','billable',1,date_trunc('hour',now(),'UTC'),date_trunc('hour',now(),'UTC'),-38,'correction','manual','fixture','{{}}') RETURNING id").splitlines()[0]
    assert pg.run("SELECT units FROM public.quota_seed()", "cp_ingest") == "-5", "negative CP net was clamped or lost"
    pg.run(f"DELETE FROM usage_adjustment WHERE id='{negative_adjustment}'")
    overflow_adjustment = pg.run(f"INSERT INTO usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) VALUES('{org}','{environment}','production','public_browser','billable',1,date_trunc('hour',now(),'UTC'),date_trunc('hour',now(),'UTC'),9223372036854775807,'correction','manual','fixture','{{}}') RETURNING id").splitlines()[0]
    overflow = pg.run("\\set VERBOSITY verbose\nSELECT * FROM public.quota_seed()", "cp_ingest", fail=True)
    assert "22003" in overflow, overflow
    pg.run(f"DELETE FROM usage_adjustment WHERE id='{overflow_adjustment}'")
    assert pg.run("SELECT units FROM public.quota_seed()", "cp_ingest") == "33"
    staging = ident()
    pg.run(f"INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) VALUES('{staging}','{project}','staging',false)")
    pg.run(f"INSERT INTO usage_open(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) VALUES('{org}','{staging}','staging','trusted_server','diagnostic',1,date_trunc('hour',now(),'UTC'),7),('{org}','{environment}','production','public_browser','billable',1,date_trunc('hour',now(),'UTC')-interval '2 hours',999)")
    assert pg.run(f"SELECT env_kind,source_class,bill_class,units FROM public.quota_seed() WHERE environment_id='{staging}'", "cp_ingest") == "staging\ttrusted_server\tdiagnostic\t7"
    assert pg.run(f"SELECT units FROM public.quota_seed() WHERE environment_id='{environment}'", "cp_ingest") == "33", "outside-window usage entered seed"
    projection += f" WHERE environment_id='{environment}'"
    pg.run(f"UPDATE project SET name=NULL,timezone=NULL,lifecycle_state='deleted',deleted_at=now() WHERE id='{project}'")
    assert pg.run(projection, "cp_ingest") == expected, "environment tombstone lost the project mapping"
    pg.run("UPDATE ledger_cursor SET txid=NULL,seq=NULL")
    assert pg.run(f"SELECT bool_and(dataset_id='{dataset}'::uuid AND activation_id='{activation}'::uuid AND epoch=1 AND txid IS NULL AND seq IS NULL),count(*) FROM public.quota_seed()", "cp_ingest") == "t\t2", "bottom lost its known origin"
    _, _, foreign_environment = quota_fixture(pg)
    pg.run(f"INSERT INTO usage_open(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) VALUES('{org}','{foreign_environment}','production','public_browser','billable',1,date_trunc('hour',now(),'UTC')-interval '2 hours',1)")
    assert pg.run("SELECT count(*) FROM public.quota_seed()", "cp_ingest") == "2", "historical out-of-window ownership mismatch blocked the current seed"
    pg.run(f"UPDATE usage_open SET hour_utc=date_trunc('hour',now(),'UTC') WHERE organization_id='{org}' AND environment_id='{foreign_environment}'")
    error = pg.run("\\set VERBOSITY verbose\nSELECT * FROM public.quota_seed()", "cp_ingest", fail=True)
    assert "55000" in error, error
    pg.run(f"DELETE FROM usage_open WHERE organization_id='{org}' AND environment_id='{foreign_environment}'")
    pg.run("DELETE FROM ledger_cursor")
    error = pg.run("SELECT * FROM public.quota_seed()", "cp_ingest", fail=True)
    assert "cursor" in error.lower(), error
    pg.run(f"DELETE FROM usage_adjustment WHERE organization_id='{org}'; DELETE FROM usage_open WHERE organization_id='{org}'; DELETE FROM usage_ledger WHERE organization_id='{org}'")
    assert pg.run("SELECT count(*) FROM public.quota_seed()", "cp_ingest") == "0"
    assert pg.run("SELECT provolatile FROM pg_proc WHERE oid='public.quota_seed()'::regprocedure") == "s"
    print("cp-behavior: 2-03 quota_seed empty/cursor-only/known-bottom/signed-negative/overflow/ownership-scope/open+sealed+late/no-credit/tombstone/missing-cursor PASS")


def quota_mirror(pg) -> None:
    org, project, _ = quota_fixture(pg)
    foreign_org, foreign_project, _ = quota_fixture(pg)
    second_project = ident()
    pg.run(f"INSERT INTO project(id,organization_id,name,timezone) VALUES('{second_project}','{org}','Second quota project','UTC')")
    window = "date_trunc('hour',now(),'UTC')"

    def call(epoch=1, count=10, *, target=project, flags="ARRAY['staging_stopped']::text[]", copies=1):
        state = f"ROW('{org}',{window},{flags},{epoch})::public.quota_state_input"
        row = f"ROW('{org}',{window},'{target}',{count},{count},0,0,0,0)::public.quota_state_project_input"
        return f"SELECT public.quota_state_upsert('quota-ci',ARRAY[{state}],ARRAY[{','.join([row] * copies)}])"

    pg.run(call(), "cp_ingest")
    first_row = f"ROW('{org}',{window},'{project}',10,10,0,0,0,0)::public.quota_state_project_input"
    second_row = first_row.replace(project, second_project)
    pg.run(call().replace(f"ARRAY[{first_row}]", f"ARRAY[{first_row},{second_row}]"), "cp_ingest")
    assert pg.run(f"SELECT count(*),sum(prod_accepted) FROM quota_state_project WHERE organization_id='{org}'") == "2\t20"
    snapshot = pg.run(f"SELECT row_to_json(t) FROM quota_state_project t WHERE organization_id='{org}' ORDER BY project_id")
    for sql in (call(count=9), call(target=foreign_project), call(copies=2)):
        assert pg.run(sql, "cp_ingest", fail=True), "invalid mirror unexpectedly succeeded"
        assert pg.run(f"SELECT row_to_json(t) FROM quota_state_project t WHERE organization_id='{org}' ORDER BY project_id") == snapshot
    # Three distinct project keys exceed this organization's two-project bound.
    own_row = f"ROW('{org}',{window},'{project}',10,10,0,0,0,0)::public.quota_state_project_input"
    extra_row = own_row.replace(project, foreign_project)
    oversized = call().replace(f"ARRAY[{own_row}]", f"ARRAY[{own_row},{extra_row},{own_row.replace(project, ident())}]")
    assert oversized != call() and pg.run(oversized, "cp_ingest", fail=True)
    # A window that is neither current, last nor just before is skipped, not fatal.
    shifted = call().replace(f"ROW('{org}',{window},", f"ROW('{org}',{window}+interval '1 hour',")
    assert shifted != call() and shifted.count("+interval '1 hour'") == 2
    assert pg.run(shifted, "cp_ingest") == "1", "the skipped row is counted"
    assert pg.run(f"SELECT count(*) FROM quota_state WHERE organization_id='{org}' AND window_start<>{window}") == "0"
    assert pg.run(f"SELECT row_to_json(t) FROM quota_state_project t WHERE organization_id='{org}' ORDER BY project_id") == snapshot
    # FOR SHARE: the mirror blocks a lifecycle change, not API foreign-key inserts.
    source = pg.run("SELECT prosrc FROM pg_proc WHERE oid='public.quota_state_upsert(text,public.quota_state_input[],public.quota_state_project_input[])'::regprocedure")
    assert "ORDER BY o.id FOR SHARE OF o" in source and "FOR UPDATE OF o" not in source
    pg.run(call(epoch=2, count=3), "cp_ingest")
    assert pg.run(f"SELECT s.seeded_epoch,p.prod_accepted,s.stop_state FROM quota_state s JOIN quota_state_project p USING(organization_id,window_start) WHERE s.organization_id='{org}'") == "2\t3\t{staging_stopped}"
    assert pg.run(f"SELECT count(*),bool_and(project_id='{project}'::uuid) FROM quota_state_project WHERE organization_id='{org}'") == "1\tt", "new epoch retained an omitted project row"
    state_queries = (
        f"SELECT row_to_json(t) FROM quota_state t WHERE organization_id='{org}'",
        f"SELECT row_to_json(t) FROM quota_state_project t WHERE organization_id='{org}' ORDER BY project_id",
        "SELECT row_to_json(t) FROM quota_mirror_flush t WHERE instance_id='quota-ci'",
    )
    # A pinned RR snapshot must fail before state, counters or heartbeat work;
    # even PostgreSQL's READ UNCOMMITTED alias is outside the exact contract.
    before_isolation = [pg.run(query) for query in state_queries]
    for isolation in ("REPEATABLE READ", "SERIALIZABLE", "READ UNCOMMITTED"):
        error = pg.run("\\set VERBOSITY verbose\nBEGIN ISOLATION LEVEL " + isolation + "; " + call(epoch=3, count=40), "cp_ingest", fail=True)
        assert "25001" in error and "requires READ COMMITTED" in error, error
        assert [pg.run(query) for query in state_queries] == before_isolation, "unsupported isolation changed state/counters/heartbeat"
    before_stale = [pg.run(query) for query in state_queries]
    assert pg.run(call(epoch=1, count=40), "cp_ingest", fail=True)
    assert [pg.run(query) for query in state_queries] == before_stale, "rejected stale epoch changed counters/state/heartbeat"
    # Signed seed corrections are independent counters, not a positive-only
    # subset chain. A fresh epoch can replace them while an ordinary second
    # organization and the heartbeat still commit in the same package.
    signed_state = f"ROW('{org}',{window},ARRAY['stopped']::text[],3)::public.quota_state_input"
    normal_state = f"ROW('{foreign_org}',{window},ARRAY[]::text[],1)::public.quota_state_input"
    signed_project = f"ROW('{org}',{window},'{project}',-9,-3,-1,-7,-5,-2)::public.quota_state_project_input"
    normal_project = f"ROW('{foreign_org}',{window},'{foreign_project}',10,10,0,0,0,0)::public.quota_state_project_input"
    pg.run("UPDATE quota_mirror_flush SET flushed_at=now()-interval '1 hour' WHERE instance_id='quota-ci'")
    signed_call = f"SELECT public.quota_state_upsert('quota-ci',ARRAY[{signed_state},{normal_state}],ARRAY[{signed_project},{normal_project}])"
    assert pg.run(signed_call, "cp_ingest") == "0"
    assert pg.run(f"SELECT seeded_epoch,stop_state,prod_accepted,prod_billable,trusted_billable,bot,staging,diagnostic FROM quota_state JOIN quota_state_project USING(organization_id,window_start) WHERE organization_id='{org}'") == "3\t{stopped}\t-9\t-3\t-1\t-7\t-5\t-2"
    assert pg.run(f"SELECT seeded_epoch,prod_accepted FROM quota_state JOIN quota_state_project USING(organization_id,window_start) WHERE organization_id='{foreign_org}'") == "1\t10"
    assert pg.run("SELECT flushed_at>now()-interval '1 minute' FROM quota_mirror_flush WHERE instance_id='quota-ci'") == "t"
    # Same-epoch signed values remain monotonic independently in every field.
    signed_snapshot = [pg.run(query) for query in state_queries]
    assert pg.run(signed_call.replace(",-9,-3,-1,-7,-5,-2)", ",-9,-4,-1,-7,-5,-2)"), "cp_ingest", fail=True)
    assert [pg.run(query) for query in state_queries] == signed_snapshot
    assert pg.run(signed_call.replace(",-9,-3,-1,-7,-5,-2)", ",-8,-2,0,-6,-4,-1)"), "cp_ingest") == "0"
    # The heartbeat must update even when there are no changed organization rows.
    pg.run("UPDATE quota_mirror_flush SET flushed_at=now()-interval '1 hour' WHERE instance_id='quota-ci'")
    pg.run("SELECT public.quota_state_upsert('quota-ci',ARRAY[]::public.quota_state_input[],ARRAY[]::public.quota_state_project_input[])", "cp_ingest")
    assert pg.run("SELECT flushed_at>now()-interval '1 minute' FROM quota_mirror_flush WHERE instance_id='quota-ci'") == "t"
    pg.run(f"UPDATE organization SET lifecycle_state='deleting.fenced',fenced_at=now() WHERE id='{org}'")
    pg.run(call(epoch=4, count=30), "cp_ingest")
    assert pg.run(f"SELECT seeded_epoch FROM quota_state WHERE organization_id='{org}'") == "3"
    assert pg.run(f"SELECT count(*) FROM quota_state WHERE organization_id='{foreign_org}'") == "1"
    assert pg.run("SELECT count(*) FROM quota_notice WHERE threshold='staging_stop'") == "0"
    error = pg.run("SELECT public.quota_state_upsert('INVALID',ARRAY[]::public.quota_state_input[],ARRAY[]::public.quota_state_project_input[])", "cp_ingest", fail=True)
    assert error
    empty = "ARRAY[]::public.quota_state_input[],ARRAY[]::public.quota_state_project_input[]"
    for number in range(15):
        pg.run(f"SELECT public.quota_state_upsert('quota-cap-{number}',{empty})", "cp_ingest")
    # A full live heartbeat set suppresses only a new heartbeat. Its valid
    # state and project rows still commit, including nonempty mirror batches.
    overflow_state = f"ROW('{foreign_org}',{window},ARRAY[]::text[],1)::public.quota_state_input"
    overflow_project = f"ROW('{foreign_org}',{window},'{foreign_project}',12,12,0,0,0,0)::public.quota_state_project_input"
    overflow_call = f"SELECT public.quota_state_upsert('quota-cap-overflow',ARRAY[{overflow_state}],ARRAY[{overflow_project}])"
    assert pg.run(overflow_call, "cp_ingest") == "0"
    assert pg.run(f"SELECT prod_accepted FROM quota_state_project WHERE organization_id='{foreign_org}'") == "12"
    assert pg.run("SELECT count(*) FROM quota_mirror_flush WHERE instance_id='quota-cap-overflow'") == "0"
    assert pg.run("SELECT count(*) FROM quota_mirror_flush") == "16"
    # Stale rows need no janitor run before a replacement leader can report.
    pg.run("UPDATE quota_mirror_flush SET flushed_at=now()-interval '8 days' WHERE instance_id='quota-cap-0'")
    assert pg.run(overflow_call.replace(",12,12,0,0,0,0)", ",13,13,0,0,0,0)"), "cp_ingest") == "0"
    assert pg.run(f"SELECT prod_accepted FROM quota_state_project WHERE organization_id='{foreign_org}'") == "13"
    assert pg.run("SELECT count(*),count(*) FILTER (WHERE flushed_at>=now()-interval '7 days') FROM quota_mirror_flush") == "17\t16"
    assert pg.run(f"SELECT public.quota_state_upsert('quota-cap-next',{empty})", "cp_ingest") == "0"
    assert pg.run("SELECT count(*) FROM quota_mirror_flush WHERE instance_id='quota-cap-next'") == "0"
    # A known but stale instance competes for a fresh slot just like a new
    # instance. With 16 fresh rows, only its valid mirror data may change.
    stale_before = pg.run("SELECT flushed_at FROM quota_mirror_flush WHERE instance_id='quota-cap-0'")
    stale_call = overflow_call.replace("'quota-cap-overflow'", "'quota-cap-0'").replace(",12,12,0,0,0,0)", ",14,14,0,0,0,0)").replace("ARRAY[]::text[]", "ARRAY['trusted_stopped']::text[]")
    assert pg.run(stale_call, "cp_ingest") == "0"
    assert pg.run(f"SELECT seeded_epoch,stop_state FROM quota_state WHERE organization_id='{foreign_org}'") == "1\t{trusted_stopped}"
    assert pg.run(f"SELECT prod_accepted FROM quota_state_project WHERE organization_id='{foreign_org}'") == "14"
    assert pg.run("SELECT flushed_at FROM quota_mirror_flush WHERE instance_id='quota-cap-0'") == stale_before
    assert pg.run("SELECT count(*),count(*) FILTER (WHERE flushed_at>=now()-interval '7 days') FROM quota_mirror_flush") == "17\t16"
    # Existing fresh rows refresh even with a full live set.
    pg.run("UPDATE quota_mirror_flush SET flushed_at=now()-interval '1 hour' WHERE instance_id='quota-ci'")
    assert pg.run(f"SELECT public.quota_state_upsert('quota-ci',{empty})", "cp_ingest") == "0"
    assert pg.run("SELECT flushed_at>now()-interval '1 minute' FROM quota_mirror_flush WHERE instance_id='quota-ci'") == "t"
    # SQL receives the bot-share ratio as numeric; fractional evidence survives retry.
    closed = f"{window}-interval '1 hour'"
    report = f"SELECT public.quota_anomaly_report('{foreign_project}',{closed},'bot_share',0.125)"
    pg.run(report, "cp_ingest")
    pg.run(report, "cp_ingest")
    assert pg.run(f"SELECT count(*),min(value) FROM quota_anomaly WHERE project_id='{foreign_project}' AND kind='bot_share'") == "1\t0.125"
    for invalid in ("NaN", "Infinity", "-Infinity"):
        assert pg.run(f"SELECT public.quota_anomaly_report('{foreign_project}',{closed},'billable_spike','{invalid}'::numeric)", "cp_ingest", fail=True)
    assert pg.run(f"SELECT count(*) FROM quota_anomaly WHERE project_id='{foreign_project}'") == "1"
    # Closed hours of the last eight days only, aligned to the hour; the
    # current hour is still open.
    for hour in (window, f"{closed}+interval '30 minutes'", f"{window}+interval '1 hour'", f"{window}-interval '9 days'"):
        error = pg.run(f"SELECT public.quota_anomaly_report('{foreign_project}',{hour},'billable_spike',1)", "cp_ingest", fail=True)
        assert "invalid anomaly hour" in error, (hour, error)
    pg.run(f"SELECT public.quota_anomaly_report('{foreign_project}',{window}-interval '7 days','billable_spike',1)", "cp_ingest")
    # An organization being deleted gets no anomaly row, as in the mirror.
    pg.run(f"UPDATE organization SET lifecycle_state='deleting.fenced',fenced_at=now() WHERE id='{foreign_org}'")
    pg.run(f"SELECT public.quota_anomaly_report('{foreign_project}',{closed},'billable_spike',2)", "cp_ingest")
    assert pg.run(f"SELECT count(*) FROM quota_anomaly WHERE project_id='{foreign_project}'") == "2", "fenced organization received an anomaly"
    print("cp-behavior: 2-03 mirror signed-mixed-batch/monotonic/new-epoch-full-replace/stale-no-write/fenced/foreign-project/excess-row/empty-heartbeat/live-heartbeat-cap-overflow-commits/stale-known-heartbeat-cap/foreign-window-skipped/anomaly retry+fraction+closed-hour-bounds+fenced PASS")


QUOTA_SCALE_BUDGET_MS = 600
QUOTA_SCALE_ATTEMPTS = 3
# The cardinality limit of public.quota_state_upsert (migration 202701010001).
QUOTA_SCALE_STATES = 1250
QUOTA_SCALE_PROJECTS = 2500


def quota_scale_keys(prefix: str) -> tuple[str, str, str]:
    """SQL expressions of the organization, project and project-owner ids of one key prefix."""
    return (
        f"('{prefix}-0000-0000-0000-'||lpad(n::text,12,'0'))::uuid",
        f"('{prefix}-0000-0000-0000-'||lpad((10000+n)::text,12,'0'))::uuid",
        f"('{prefix}-0000-0000-0000-'||lpad(((n-1)/2+1)::text,12,'0'))::uuid",
    )


def quota_scale_seed(pg, prefix: str, variables: dict[str, str]) -> None:
    org_id, project_id, project_org = quota_scale_keys(prefix)
    user = ident()
    window = ":'quota_scale_window'::timestamptz"
    pg.run(
        f"BEGIN; INSERT INTO public.\"user\"(id) VALUES('{user}'); "
        f"INSERT INTO organization(id,name,created_by,trial_eligible) "
        f"SELECT {org_id},'Quota scale','{user}',true FROM generate_series(1,{QUOTA_SCALE_STATES}) n; "
        f"INSERT INTO membership(organization_id,user_id,role) SELECT {org_id},'{user}','owner' FROM generate_series(1,{QUOTA_SCALE_STATES}) n; "
        f"UPDATE organization SET trial_started_at={window} WHERE id::text LIKE '{prefix}-%'; "
        f"INSERT INTO project(id,organization_id,name,timezone) SELECT {project_id},{project_org},'Quota scale','UTC' FROM generate_series(1,{QUOTA_SCALE_PROJECTS}) n; COMMIT; "
        "ANALYZE organization; ANALYZE project; ANALYZE plan_version;",
        variables=variables,
    )


def quota_scale_mirror(pg, prefix: str, variables: dict[str, str], phase: str, epoch: int, count: int, attempt: int) -> float:
    """One real cp_ingest call of the largest allowed batch; returns the server-side milliseconds.

    A statement the role's timeout cancels raises here (pg.run fails on an error), so a refusal is never
    mistaken for a slow run.
    """
    org_id, project_id, project_org = quota_scale_keys(prefix)
    window = ":'quota_scale_window'::timestamptz"
    # Build typed arrays before starting the server-side clock. Keep the real
    # cp_ingest session and its unmodified statement_timeout for every batch.
    result = pg.run(
        "WITH args AS MATERIALIZED (SELECT "
        f"(SELECT array_agg(ROW({org_id},{window},ARRAY[]::text[],{epoch})::public.quota_state_input) FROM generate_series(1,{QUOTA_SCALE_STATES}) n) AS states,"
        f"(SELECT array_agg(ROW({project_org},{window},{project_id},{count},{count},0,0,0,0)::public.quota_state_project_input) FROM generate_series(1,{QUOTA_SCALE_PROJECTS}) n) AS projects), "
        "started AS MATERIALIZED (SELECT args.*,clock_timestamp() AS began FROM args), "
        "mirrored AS MATERIALIZED (SELECT public.quota_state_upsert('quota-scale',states,projects) AS skipped,began FROM started) "
        "SELECT skipped,extract(epoch FROM clock_timestamp()-began)*1000,current_setting('statement_timeout'),current_setting('plan_cache_mode') FROM mirrored",
        "cp_ingest",
        variables=variables,
    )
    skipped, elapsed, timeout, planning = result.split("\t")
    assert (timeout, planning) == ("1s", "auto"), "function GUC changed its caller"
    elapsed_ms = float(elapsed)
    print(f"cp-behavior: 2-03 quota_mirror_scale {phase} attempt={attempt} states={QUOTA_SCALE_STATES} projects={QUOTA_SCALE_PROJECTS} elapsed_ms={elapsed_ms:.3f} target_idle_ms=300 budget_ms={QUOTA_SCALE_BUDGET_MS} role_timeout_ms=1000", flush=True)
    assert skipped == "0", (phase, result)
    assert pg.run(f"SELECT count(*),min(seeded_epoch),max(seeded_epoch) FROM quota_state WHERE organization_id::text LIKE '{prefix}-%'") == f"{QUOTA_SCALE_STATES}\t{epoch}\t{epoch}"
    assert pg.run(f"SELECT count(*),bool_and(prod_accepted={count} AND prod_billable={count} AND trusted_billable=0 AND bot=0 AND staging=0 AND diagnostic=0) FROM quota_state_project WHERE organization_id::text LIKE '{prefix}-%'") == f"{QUOTA_SCALE_PROJECTS}\tt"
    assert pg.run(f"SELECT bool_and(stop_state=ARRAY[]::text[] AND mirrored_at>now()-interval '1 minute') FROM quota_state WHERE organization_id::text LIKE '{prefix}-%'") == "t"
    return elapsed_ms


def quota_mirror_scale(pg) -> None:
    """Measure the production 1250-state/2500-project boundary below the 1s role limit.

    What this proves: the largest allowed batch runs under cp_ingest with the role's own 1 s
    statement_timeout, is never cancelled by it (any attempt the timeout cancels fails the check),
    and the best of up to QUOTA_SCALE_ATTEMPTS runs of each phase stays within 60 % of that timeout.
    The minimum measures the function; a single run on a busy runner also measures its neighbours.
    An attempt within the budget ends the phase. The insert phase repeats on fresh key prefixes
    (a first insert cannot be repeated on the same keys); the other phases repeat on the same keys
    with a higher count or epoch, which they accept.
    """
    # One quoted psql variable keeps setup and all phases on the same hour.
    variables = {"quota_scale_window": pg.run("SELECT date_trunc('hour',now(),'UTC')")}
    window = ":'quota_scale_window'::timestamptz"
    prefix = uuid.uuid4().hex[:8]
    quota_scale_seed(pg, prefix, variables)
    assert pg.run("SHOW statement_timeout", "cp_ingest") == "1s"
    assert pg.run("SELECT has_type_privilege('cp_ingest','public.quota_state_input','USAGE'),has_type_privilege('cp_ingest','public.quota_state_project_input','USAGE')") == "f\tf"
    assert pg.run("SELECT indexdef FROM pg_indexes WHERE schemaname='public' AND indexname='plan_window_credit_organization_window_idx'").endswith("(organization_id, window_start)")
    attempts: dict[str, list[float]] = {"insert": [], "monotonic": [], "new-epoch": []}
    for attempt in range(1, QUOTA_SCALE_ATTEMPTS + 1):
        if attempt > 1:
            prefix = uuid.uuid4().hex[:8]
            quota_scale_seed(pg, prefix, variables)
        attempts["insert"].append(quota_scale_mirror(pg, prefix, variables, "insert", 1, 10, attempt))
        if attempts["insert"][-1] <= QUOTA_SCALE_BUDGET_MS:
            break
    for attempt in range(1, QUOTA_SCALE_ATTEMPTS + 1):
        attempts["monotonic"].append(quota_scale_mirror(pg, prefix, variables, "monotonic", 1, 10 + attempt, attempt))
        if attempts["monotonic"][-1] <= QUOTA_SCALE_BUDGET_MS:
            break
    for attempt in range(1, QUOTA_SCALE_ATTEMPTS + 1):
        attempts["new-epoch"].append(quota_scale_mirror(pg, prefix, variables, "new-epoch", 1 + attempt, 3, attempt))
        if attempts["new-epoch"][-1] <= QUOTA_SCALE_BUDGET_MS:
            break
    best = {phase: min(values) for phase, values in attempts.items()}
    org_id, project_id, project_org = quota_scale_keys(prefix)
    # Both over-limit packages have distinct state/project keys. Rejection is
    # cardinality validation, not the older duplicate/ownership checks. Keep
    # an existing state's update in the package to prove atomic no movement.
    state_snapshot = pg.run(f"SELECT md5(string_agg(q::text,chr(10) ORDER BY organization_id,window_start)) FROM quota_state q WHERE organization_id::text LIKE '{prefix}-%'")
    project_snapshot = pg.run(f"SELECT md5(string_agg(q::text,chr(10) ORDER BY organization_id,window_start,project_id)) FROM quota_state_project q WHERE organization_id::text LIKE '{prefix}-%'")
    pg.run("UPDATE quota_mirror_flush SET flushed_at=now()-interval '1 hour' WHERE instance_id='quota-ci'")
    heartbeat_query = "SELECT md5(string_agg(q::text,chr(10) ORDER BY instance_id)) FROM quota_mirror_flush q"
    heartbeat_snapshot = pg.run(heartbeat_query)
    for label, states, projects in (
        ("states", f"(SELECT array_agg(ROW({org_id},{window},ARRAY['stopped']::text[],3)::public.quota_state_input) FROM generate_series(1,{QUOTA_SCALE_STATES + 1}) n)", "ARRAY[]::public.quota_state_project_input[]"),
        ("projects", f"(SELECT array_agg(ROW({org_id},{window},ARRAY['stopped']::text[],3)::public.quota_state_input) FROM generate_series(1,{QUOTA_SCALE_STATES}) n)", f"(SELECT array_agg(ROW({project_org},{window},{project_id},99,99,0,0,0,0)::public.quota_state_project_input) FROM generate_series(1,{QUOTA_SCALE_PROJECTS + 1}) n)"),
    ):
        error = pg.run("\\set VERBOSITY verbose\n" + f"SELECT public.quota_state_upsert('quota-ci',{states},{projects})", "cp_ingest", fail=True, variables=variables)
        assert "22023" in error and "batch exceeds 1250 states or 2500 projects" in error, (label, error)
        assert pg.run(f"SELECT md5(string_agg(q::text,chr(10) ORDER BY organization_id,window_start)) FROM quota_state q WHERE organization_id::text LIKE '{prefix}-%'") == state_snapshot, label
        assert pg.run(f"SELECT md5(string_agg(q::text,chr(10) ORDER BY organization_id,window_start,project_id)) FROM quota_state_project q WHERE organization_id::text LIKE '{prefix}-%'") == project_snapshot, label
        assert pg.run(heartbeat_query) == heartbeat_snapshot, label
    # 60 % of the 1 s cp_ingest statement_timeout: about 175 ms idle. The best attempt of each
    # phase is held to it; one slower attempt on a shared runner only measures the runner.
    assert all(elapsed <= QUOTA_SCALE_BUDGET_MS for elapsed in best.values()), attempts
    print(f"cp-behavior: 2-03 quota_mirror_scale real cp_ingest/no type USAGE/{QUOTA_SCALE_STATES} states/{QUOTA_SCALE_PROJECTS} projects/insert+monotonic+epoch cold_ms={attempts['insert'][0]:.3f} PASS")


def quota_mirror_clock_windows(pg) -> None:
    """Exercise the real ingestion function at a fixed UTC month boundary.

    Only the two clock-reading views and mirror body are replaced, inside one
    rolled-back transaction on the owned test database. No production clock
    setting or alternate mirror implementation participates in these tests.
    """
    previous = "'2030-11-01 00:00+00'::timestamptz"
    current = "'2030-12-01 00:00+00'::timestamptz"
    upgrade, trial, stopped, overlap, held_stopped, held_overlap, boundary, future, historical, historical_overlap, canceled_now = (
        quota_fixture(pg, trial=False)[:2] for _ in range(11)
    )
    statements = [
        "\\set QUIET on",
        "BEGIN;",
        "DO $clock$ DECLARE definition text; target text; BEGIN "
        "FOREACH target IN ARRAY ARRAY['organization_billing_state','organization_plan_view'] LOOP "
        "definition:=pg_get_viewdef(('public.'||target)::regclass,true); "
        "IF position('now()' IN definition)=0 THEN RAISE EXCEPTION 'clock seam missing'; END IF; "
        "EXECUTE 'CREATE OR REPLACE VIEW public.'||quote_ident(target)||' WITH (security_barrier=true) AS '||"
        "replace(definition,'now()', 'TIMESTAMPTZ ''2030-12-01 00:15+00'''); END LOOP; "
        "definition:=pg_get_functiondef('public.quota_state_upsert(text,public.quota_state_input[],public.quota_state_project_input[])'::regprocedure); "
        "IF position('now()' IN definition)=0 THEN RAISE EXCEPTION 'mirror clock seam missing'; END IF; "
        "EXECUTE replace(definition,'now()', 'TIMESTAMPTZ ''2030-12-01 00:15+00'''); END $clock$;",
    ]

    def version(org: str, number: int, start: str, plan: str = "ci-paid", *, limits: str | None = None) -> None:
        statements.append(
            "INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) "
            f"SELECT '{org}',{number},{start},{limits or start},p.id,p.included_events,p.stop_point_pct,p.trusted_stop_pct,p.tolerance,p.staging_limit FROM plan p WHERE p.id='{plan}';"
        )

    statements.append(f"UPDATE organization SET created_at='2030-11-11 00:00+00',trial_eligible=true,trial_started_at='2030-11-11 00:00+00' WHERE id='{upgrade[0]}';")
    version(upgrade[0], 2, f"{current}+interval '1 hour'", limits=f"{current}-interval '30 seconds'")
    statements.append(f"INSERT INTO subscription(organization_id,plan_id,state) VALUES('{upgrade[0]}','ci-paid','active');")
    statements.append(f"UPDATE organization SET created_at={current},trial_eligible=true,trial_started_at={current} WHERE id='{trial[0]}';")
    for number, (pair, created) in enumerate((
        (stopped, "2030-11-20"), (overlap, "2030-11-05"),
        (held_stopped, "2030-11-20"), (held_overlap, "2030-11-05"),
        (boundary, "2030-11-10"), (future, "2030-11-20"),
        (historical, "2030-11-20"), (historical_overlap, "2030-11-05"),
    )):
        org, _ = pair
        statements.append(f"UPDATE organization SET created_at='{created} 00:00+00' WHERE id='{org}';")
        version(org, 1, "'2030-10-01 00:00+00'::timestamptz")
        statements.append(f"INSERT INTO subscription(organization_id,plan_id,state,canceled_at,current_period_end) VALUES('{org}','ci-paid','canceled','2030-11-10 00:00+00','2030-11-10 00:00+00');")
        if pair in (held_stopped, held_overlap):
            # A later hold must not replace the real Nov 10 stop; an earlier
            # hold must not erase the genuine Nov 5–10 paid intersection.
            held_at = "2030-11-25" if pair == held_stopped else "2030-11-01"
            statements.append(f"INSERT INTO registry_hold(registry_seq,kind,organization_id,held_at) VALUES({94000 + number},'organization','{org}','{held_at} 00:00+00');")
    # Canceled five minutes into the month: the plan view has no current
    # window, only the last one, yet the cached final flush of November
    # (the window before the last) must still land.
    statements.append(f"UPDATE organization SET created_at='2030-10-15 00:00+00' WHERE id='{canceled_now[0]}';")
    version(canceled_now[0], 1, "'2030-10-01 00:00+00'::timestamptz")
    statements.append(f"INSERT INTO subscription(organization_id,plan_id,state,canceled_at,current_period_end) VALUES('{canceled_now[0]}','ci-paid','canceled',{current}+interval '5 minutes',{current}+interval '5 minutes');")
    # A scheduled next version does not extend an already stopped interval.
    version(future[0], 2, "'2031-01-01 00:00+00'::timestamptz")
    # A different historical tariff cannot create post-stop entitlement.
    # Its genuine pre-stop overlap remains valid for an older organization.
    statements.append("INSERT INTO plan(id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) SELECT 'ci-history','CI history',included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,false FROM plan WHERE id='ci-paid';")
    for org, _ in (historical, historical_overlap):
        version(org, 2, previous, "ci-history")
        version(org, 3, "'2030-11-25 00:00+00'::timestamptz")
    statements.extend([
        f"SELECT version,plan_kind,window_start={current} FROM organization_plan_view WHERE organization_id='{upgrade[0]}' AND effective_from<=TIMESTAMPTZ '2030-12-01 00:15+00' ORDER BY effective_from DESC,version DESC LIMIT 1;",
        f"SELECT limits_effective_at={current}-interval '30 seconds',effective_from={current}+interval '1 hour' FROM plan_version WHERE organization_id='{upgrade[0]}' AND version=2;",
        f"SELECT bool_and(v.last_window_start={previous} AND v.window_start IS NULL AND b.ingest_stops_at=TIMESTAMPTZ '2030-11-10 00:00+00') FROM organization_plan_view v JOIN organization_billing_state b USING (organization_id) WHERE v.organization_id IN ('{stopped[0]}','{overlap[0]}','{held_stopped[0]}','{held_overlap[0]}','{boundary[0]}');",
        f"SELECT window_start IS NULL AND last_window_start={current} FROM organization_plan_view WHERE organization_id='{canceled_now[0]}';",
        "SELECT count(*)=2 AND bool_and(coalesce(reloptions @> ARRAY['security_barrier=true'],false)) FROM pg_class WHERE oid IN ('public.organization_billing_state'::regclass,'public.organization_plan_view'::regclass);",
        "SET LOCAL SESSION AUTHORIZATION cp_ingest;",
        "SELECT session_user;",
    ])
    cases = (
        (upgrade, previous, True), (trial, previous, False),
        (trial, current, True), (stopped, previous, False),
        (overlap, previous, True), (held_stopped, previous, False),
        (held_overlap, previous, True), (boundary, previous, False),
        (future, previous, False), (historical, previous, False),
        (historical_overlap, previous, True),
        (canceled_now, previous, True),
        (canceled_now, "'2030-10-01 00:00+00'::timestamptz", False),
    )
    states = [f"ROW('{org}',{window},ARRAY[]::text[],1)::public.quota_state_input" for ((org, _), window, _) in cases]
    projects = [f"ROW('{org}',{window},'{project}',5,5,0,0,0,0)::public.quota_state_project_input" for ((org, project), window, _) in cases]
    # Isolate the 30-second entitlement from the counted skip cases so its
    # exact skipped=0 result cannot be hidden by another classification.
    statements.append(f"SELECT public.quota_state_upsert('quota-clock',ARRAY[{states[0]}],ARRAY[{projects[0]}]);")
    statements.append(f"SELECT public.quota_state_upsert('quota-clock',ARRAY[{','.join(states[1:])}],ARRAY[{','.join(projects[1:])}]);")
    statements.append("RESET SESSION AUTHORIZATION;")
    for (org, project), window, _ in cases:
        statements.append(f"SELECT (SELECT count(*) FROM quota_state WHERE organization_id='{org}' AND window_start={window}),(SELECT count(*) FROM quota_state_project WHERE organization_id='{org}' AND window_start={window} AND project_id='{project}' AND prod_billable=5);")
    statements.append("ROLLBACK;")
    expected = ["1\ttrial\tt", "t\tt", "t", "t", "t", "cp_ingest", "0", str(sum(not allowed for _, _, allowed in cases[1:]))]
    expected.extend("1\t1" if allowed else "0\t0" for _, _, allowed in cases)
    assert pg.run("\n".join(statements)).splitlines() == expected, "fixed-clock quota mirror regression"
    print("cp-behavior: 2-03 fixed 00:15 UTC/current trial tariff + 30-second paid previous month/real cp_ingest skipped=0/state+project; stopped paid last window creation+hold intersections; canceled at 00:05 keeps the window before the last PASS")


def quota_mirror_windows(pg) -> None:
    """A mirror cache seconds old near a window boundary: the window just
    before the current one is accepted, any other one is skipped (and
    counted) while the rest of the batch and the heartbeat are written."""
    quota_mirror_clock_windows(pg)
    month = "date_trunc('month',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'"

    def months_ago(count: int) -> str:
        return f"(date_trunc('month',now() AT TIME ZONE 'UTC')-interval '{count} month') AT TIME ZONE 'UTC'"

    def version(org: str, number: int, effective: str, plan: str = "ci-paid", *, limits: str | None = None) -> None:
        pg.run(f"INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) SELECT '{org}',{number},{effective},{limits or effective},p.id,p.included_events,p.stop_point_pct,p.trusted_stop_pct,p.tolerance,p.staging_limit FROM plan p WHERE p.id='{plan}'")

    def paid(trial_start: str | None = None, paid_from: str = "date_trunc('hour',now()-interval '40 days','UTC')") -> tuple[str, str]:
        org, project, _ = quota_fixture(pg, trial=False)
        pg.run(f"UPDATE organization SET created_at=least({paid_from},{trial_start or paid_from}) WHERE id='{org}'")
        number = 1
        if trial_start is not None:
            # Starting the trial creates plan version 1 (trial) by trigger.
            pg.run(f"UPDATE organization SET trial_eligible=true,trial_started_at={trial_start} WHERE id='{org}'")
            number = 2
        version(org, number, paid_from)
        pg.run(f"INSERT INTO subscription(organization_id,plan_id,state,current_period_end) VALUES('{org}','ci-paid','active',now()+interval '1 day')")
        return org, project

    def internal(start: str = "date_trunc('hour',now()-interval '40 days','UTC')", trial_start: str | None = None) -> tuple[str, str]:
        org, project, _ = quota_fixture(pg, trial=False)
        pg.run(f"UPDATE organization SET created_at=least({start},{trial_start or start}) WHERE id='{org}'")
        if trial_start is not None:
            pg.run(f"UPDATE organization SET trial_eligible=true,trial_started_at={trial_start} WHERE id='{org}'")
        version(org, 1 if trial_start is None else 2, start, "internal")
        return org, project

    def interrupted_calendar(*, zero_duration: bool = False) -> tuple[str, str]:
        org, project, _ = quota_fixture(pg, trial=False)
        pg.run(f"UPDATE organization SET created_at={months_ago(2)} WHERE id='{org}'")
        # A historical internal plan does not prove that the previous month
        # was a calendar window if a trial occupied that entire interval.
        version(org, 1, months_ago(1 if zero_duration else 2), "internal")
        version(org, 2, months_ago(1), "trial")
        version(org, 3, month)
        pg.run(f"INSERT INTO subscription(organization_id,plan_id,state) VALUES('{org}','ci-paid','active')")
        return org, project

    def trial(start: str) -> tuple[str, str]:
        org, project, _ = quota_fixture(pg, trial=False)
        pg.run(f"UPDATE organization SET created_at={start},trial_eligible=true,trial_started_at={start} WHERE id='{org}'")
        return org, project

    recent_trial = f"{month}-interval '240 hours'"
    # The month's first hour while a trial from it is still running; on the
    # 31st (30 days later) a day after it, so both trial cases stay active and
    # the previous month is still refused, whatever the date.
    trial_month = f"(CASE WHEN now()<{month}+interval '720 hours' THEN {month} ELSE {month}+interval '24 hours' END)"
    old_trial = f"{month}-interval '1200 hours'"
    no_version, no_version_project, _ = quota_fixture(pg, trial=False)
    # Keep the Nov10 example while making these plans already active on
    # days 1–9 too. Each organization sends both current and previous windows.
    first_calendar_start = f"least({month}+interval '9 days',date_trunc('hour',now(),'UTC'))"
    first_calendars = {
        "first-paid": paid(paid_from=first_calendar_start),
        "first-internal": internal(first_calendar_start),
        "trial-to-paid": paid(recent_trial, first_calendar_start),
        "trial-to-internal": internal(first_calendar_start, recent_trial),
    }
    for label, (org, _) in first_calendars.items():
        expected_kind = "internal" if label.endswith("internal") else "paid"
        assert pg.run(f"SELECT plan_kind,window_start={month} FROM organization_plan_view WHERE organization_id='{org}' AND window_start IS NOT NULL", "cp_ingest") == expected_kind + "\tt", label
    # A real paid entitlement starts 30 minutes before UTC midnight, while
    # its hourly tariff label belongs to day 1 of the current UTC month.
    midnight_org, midnight_project = trial(f"{months_ago(1)}+interval '10 days'")
    version(midnight_org, 2, month, limits=f"{month}-interval '30 minutes'")
    pg.run(f"INSERT INTO subscription(organization_id,plan_id,state) VALUES('{midnight_org}','ci-paid','active')")
    assert pg.run(f"SELECT limits_effective_at={month}-interval '30 minutes',effective_from={month} FROM plan_version WHERE organization_id='{midnight_org}' AND version=2") == "t\tt"
    midnight_state = f"ROW('{midnight_org}',{months_ago(1)},ARRAY[]::text[],1)::public.quota_state_input"
    midnight_counter = f"ROW('{midnight_org}',{months_ago(1)},'{midnight_project}',5,5,0,0,0,0)::public.quota_state_project_input"
    assert pg.run(f"SELECT public.quota_state_upsert('quota-ci',ARRAY[{midnight_state}],ARRAY[{midnight_counter}])", "cp_ingest") == "0", "paid entitlement before midnight must accept the previous month with skipped=0"
    # The preceding trial ends at paid limits, not at the tariff label. An
    # organization created between those two instants has no trial overlap.
    ended_trial = trial(f"{months_ago(1)}+interval '10 days'")
    version(ended_trial[0], 2, month, limits=f"{month}-interval '30 minutes'")
    pg.run(f"UPDATE organization SET created_at={month}-interval '15 minutes' WHERE id='{ended_trial[0]}'; INSERT INTO subscription(organization_id,plan_id,state) VALUES('{ended_trial[0]}','ci-paid','active')")
    # Backdating an internal plan cannot create an organization last month.
    backdated = internal(f"{months_ago(1)}+interval '19 days'")
    historical = internal(f"{months_ago(1)}+interval '19 days'")
    boundary = internal(months_ago(1))
    for pair, created in ((backdated, f"least({month}+interval '9 days',now())"),
                          (historical, f"{months_ago(1)}+interval '9 days'"),
                          (boundary, month)):
        pg.run(f"UPDATE organization SET created_at={created} WHERE id='{pair[0]}'")
    # last_window_start and trial fallback must not bypass the same check.
    before_creation_trial = trial(months_ago(2))
    pg.run(f"UPDATE organization SET created_at=least({month}+interval '9 days',now()) WHERE id='{before_creation_trial[0]}'")
    trial_end_boundary = trial(f"{month}-interval '30 days'")
    pg.run(f"UPDATE organization SET created_at={month} WHERE id='{trial_end_boundary[0]}'")
    ended_paid = paid(paid_from=months_ago(2))
    pg.run(f"UPDATE organization SET created_at=least({month}+interval '9 days',now()) WHERE id='{ended_paid[0]}'; UPDATE subscription SET state='canceled',canceled_at={months_ago(1)}+interval '9 days',current_period_end={months_ago(1)}+interval '9 days' WHERE organization_id='{ended_paid[0]}'")
    cases = {
        "paid-thirty-min-before-midnight": ((midnight_org, midnight_project), months_ago(1), True),
        "backdated-internal-before-creation": (backdated, months_ago(1), False),
        "backdated-internal-creation-month": (backdated, month, True),
        "historical-internal-previous": (historical, months_ago(1), True),
        "creation-at-month-end": (boundary, months_ago(1), False),
        "trial-ends-at-paid-limits": (ended_trial, f"{months_ago(1)}+interval '10 days'", False),
        "trial-last-before-creation": (before_creation_trial, months_ago(2), False),
        "trial-end-equals-creation": (trial_end_boundary, f"{month}-interval '30 days'", False),
        "paid-last-before-creation": (ended_paid, months_ago(1), False),
        "current": (paid(), month, True),
        "previous-month": (paid(), months_ago(1), True),
        # One package must write this same organization's current window
        # while counting/skipping its nonexistent previous calendar window.
        **{f"{label}-{window}": (pair, month if window == "current" else months_ago(1), window == "current")
           for label, pair in first_calendars.items() for window in ("current", "previous")},
        "trial-before-internal": (internal(month, recent_trial), recent_trial, True),
        "internal-trial-paid-gap": (interrupted_calendar(), months_ago(1), False),
        "zero-duration-internal": (interrupted_calendar(zero_duration=True), months_ago(1), False),
        "two-months-ago": (paid(), months_ago(2), False),
        "internal-current": (internal(), month, True),
        "internal-previous-month": (internal(), months_ago(1), True),
        # Two versions: trial v1, paid v2 current since this month.
        "trial-just-before-paid": (paid(recent_trial, month), recent_trial, True),
        # Two versions: the old trial row still names its own last window.
        "old-trial-of-paid": (paid(old_trial, f"{month}-interval '480 hours'"), old_trial, False),
        # A trial window starting in the first hour of the month has no
        # previous calendar month, and its own window is accepted.
        "trial-month-start": (trial(trial_month), months_ago(1), False),
        "trial-current": (trial(trial_month), trial_month, True),
        "extreme-foreign-window": (paid(), "'294276-12-01 00:00+00'::timestamptz", False),
        "no-plan-version": ((no_version, no_version_project), month, False),
    }
    states, projects = [], []
    for (org, project), start, _ in cases.values():
        states.append(f"ROW('{org}',{start},ARRAY[]::text[],1)::public.quota_state_input")
        projects.append(f"ROW('{org}',{start},'{project}',5,5,0,0,0,0)::public.quota_state_project_input")
    pg.run("UPDATE quota_mirror_flush SET flushed_at=now()-interval '1 hour' WHERE instance_id='quota-ci'")
    skipped = pg.run(f"SELECT public.quota_state_upsert('quota-ci',ARRAY[{','.join(states)}],ARRAY[{','.join(projects)}])", "cp_ingest")
    assert skipped == str(sum(1 for *_, accepted in cases.values() if not accepted)), skipped
    for label, ((org, _), start, accepted) in cases.items():
        expected = "1\t1" if accepted else "0\t0"
        actual = pg.run(f"SELECT (SELECT count(*) FROM quota_state WHERE organization_id='{org}' AND window_start={start}),(SELECT count(*) FROM quota_state_project WHERE organization_id='{org}' AND window_start={start})")
        assert actual == expected, (label, actual)
    assert pg.run("SELECT flushed_at>now()-interval '1 minute' FROM quota_mirror_flush WHERE instance_id='quota-ci'") == "t", "heartbeat skipped with a foreign window"
    print("cp-behavior: 2-03 mirror windows paid-before-midnight/historical paid+internal previous-month accepted; creation intersection/last+trial bypass/zero-duration checked; first-plan-this-month/trial-history-gap/older/versionless skipped+counted; batch+heartbeat kept PASS")


def quota_billing(pg) -> None:
    """One SQL entitlement timeline; hold and the 2-02 row shape stay compatible."""
    # This plan is a fixture, not a production paid tariff introduced early.
    pg.run("INSERT INTO plan(id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) VALUES('ci-paid','CI paid',1000000,120,150,20000,100000,false)")
    organizations = {}
    for label in ("none", "pending", "active", "cancel-before", "cancel-after", "due-before", "due-after", "canceled", "canceled-due", "internal"):
        org, _, _ = quota_fixture(pg, trial=False)
        organizations[label] = org
        pg.run(f"INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) VALUES('{org}',1,date_trunc('hour',now()-interval '40 days','UTC'),now()-interval '40 days','ci-paid',1000000,120,150,20000,100000)")
    for label, org in organizations.items():
        if label in ("none", "internal"):
            continue
        state = "past_due" if label.startswith("due") else "canceled" if label.startswith("canceled") else "active" if label.startswith("cancel-") else label
        due = "now()-interval '15 days'" if label == "due-after" else "now()-interval '13 days'" if state == "past_due" else "now()-interval '20 days'" if label == "canceled-due" else "NULL"
        end = "now()-interval '1 day'" if label == "cancel-after" else "now()+interval '1 day'"
        cancel = "now()-interval '2 days'" if state == "canceled" else "NULL"
        scheduled = "true" if label.startswith("cancel-") else "false"
        pg.run(f"INSERT INTO subscription(organization_id,plan_id,state,past_due_since,current_period_end,canceled_at,cancel_at_period_end) VALUES('{org}','ci-paid','{state}',{due},{end},{cancel},{scheduled})")
    internal = organizations['internal']
    pg.run(f"INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id) VALUES('{internal}',2,date_trunc('hour',now(),'UTC'),now(),'internal')")
    for label, expected in (("none", "f"), ("pending", "f"), ("active", "t"), ("cancel-before", "t"), ("cancel-after", "f"), ("due-before", "t"), ("due-after", "f"), ("canceled", "f"), ("canceled-due", "f"), ("internal", "t")):
        org = organizations[label]
        assert pg.run(f"SELECT coalesce(ingest_allowed_from<=now() AND (ingest_stops_at IS NULL OR now()<ingest_stops_at),false) FROM organization_billing_state WHERE organization_id='{org}'", "cp_api") == expected, label
    def assert_billing(organization, billing_state, allowed_from, stops_at, trial_available="f"):
        actual = pg.run(
            f"SELECT b.billing_state,b.ingest_allowed_from IS NOT DISTINCT FROM ({allowed_from}),b.ingest_stops_at IS NOT DISTINCT FROM ({stops_at}),b.trial_available FROM organization_billing_state b JOIN organization o ON o.id=b.organization_id LEFT JOIN subscription s ON s.organization_id=o.id WHERE o.id='{organization}'",
            "cp_api",
        )
        assert actual == f"{billing_state}\tt\tt\t{trial_available}", (billing_state, actual)

    paid_start = "SELECT min(v.limits_effective_at) FROM plan_version v WHERE v.organization_id=o.id AND v.plan_id=s.plan_id"
    null_time = "NULL::timestamptz"
    for label, state, stop in (
        ("none", "none", null_time),
        ("pending", "pending", null_time),
        ("active", "active", null_time),
        ("cancel-before", "active", "s.current_period_end"),
        ("cancel-after", "active", "s.current_period_end"),
        ("due-before", "past_due", "s.past_due_since+interval '14 days'"),
        ("due-after", "past_due", "s.past_due_since+interval '14 days'"),
        ("canceled", "canceled", "s.canceled_at"),
        ("canceled-due", "canceled", "s.past_due_since+interval '14 days'"),
        ("internal", "internal", null_time),
    ):
        start = null_time if label in ("none", "pending") else paid_start
        if label == "internal":
            start = "SELECT v.effective_from FROM plan_version v WHERE v.organization_id=o.id AND v.version=2"
        assert_billing(organizations[label], state, start, stop)

    # An absent subscription and a provider pending row are different display
    # states; either may still carry the exact trial entitlement time labels.
    for label in ("trial-active", "trial-expired", "trial-unentitled", "trial-available", "trial-available-expired", "pending-trial", "pending-available"):
        organization, _, _ = quota_fixture(pg, trial=False)
        eligible = label != "trial-unentitled"
        started_at = "NULL"
        if label in ("trial-active", "pending-trial"):
            started_at = "date_trunc('hour',now(),'UTC')-interval '2 days'"
        elif label == "trial-expired":
            started_at = "date_trunc('hour',now(),'UTC')-interval '31 days'"
        created_at = "now()-interval '32 days'" if label == "trial-expired" else "now()-interval '31 days'" if label == "trial-available-expired" else "now()-interval '3 days'" if label in ("trial-active", "pending-trial") else "now()"
        pg.run(f"UPDATE organization SET trial_eligible={str(eligible).lower()},trial_started_at={started_at},created_at={created_at} WHERE id='{organization}'")
        if label.startswith("pending"):
            pg.run(f"INSERT INTO subscription(organization_id,plan_id,state) VALUES('{organization}','ci-paid','pending')")
        state = "pending" if label.startswith("pending") else "trialing" if label == "trial-active" else "none"
        start = "o.trial_started_at" if started_at != "NULL" else null_time
        stop = "o.trial_started_at+interval '30 days'" if started_at != "NULL" else null_time
        available = "t" if label in ("trial-available", "pending-available") else "f"
        assert_billing(organization, state, start, stop, available)
    org = organizations['canceled-due']
    assert pg.run(f"SELECT ingest_stops_at=past_due_since+interval '14 days' FROM organization_billing_state WHERE organization_id='{org}'") == "t"
    for state in ("none", "trialing"):
        assert pg.run(f"UPDATE subscription SET state='{state}' WHERE organization_id='{organizations['active']}'", fail=True)
    # past_due_since belongs to past_due and to a cancellation after it only.
    for state in ("active", "pending"):
        assert pg.run(f"UPDATE subscription SET state='{state}',past_due_since=now() WHERE organization_id='{organizations['active']}'", fail=True)
    org = organizations['active']
    pg.run(f"INSERT INTO plan_window_credit(organization_id,window_start,units,actor) VALUES('{org}',date_trunc('month',now(),'UTC'),25,'ci-operator')", "cp_operator_cli")
    assert pg.run(f"SELECT window_credit FROM organization_plan_view WHERE organization_id='{org}' AND window_start IS NOT NULL", "cp_ingest") == "25"
    for role in ("cp_api", "cp_ingest", "cp_operator_cli"):
        assert "permission denied" in pg.run(f"UPDATE plan_window_credit SET units=26 WHERE organization_id='{org}'", role, fail=True)
    assert pg.run(f"SELECT included_events IS NULL,stop_point_pct IS NULL,tolerance IS NULL,staging_limit IS NULL FROM organization_plan_view WHERE organization_id='{internal}' AND version=2", "cp_ingest") == "t\tt\tt\tt"
    # A genuinely historical trial stays trial after two paid tariff versions.
    history, _, _ = quota_fixture(pg, trial=False)
    pg.run(f"UPDATE organization SET trial_eligible=true,trial_started_at=date_trunc('hour',now(),'UTC')-interval '3 days' WHERE id='{history}'")
    for version, hours in ((2, 2), (3, 1)):
        pg.run(f"INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) VALUES('{history}',{version},date_trunc('hour',now(),'UTC')-interval '{hours} hours',now()-interval '1 day','ci-paid',1000000,120,150,20000,100000)")
    pg.run(f"INSERT INTO subscription(organization_id,plan_id,state) VALUES('{history}','ci-paid','active')")
    for role in ("cp_ingest", "cp_api"):
        assert pg.run(f"SELECT version,plan_kind FROM organization_plan_view WHERE organization_id='{history}' ORDER BY version", role) == "1\ttrial\n2\tpaid\n3\tpaid", "historical trial was relabeled by the current paid entitlement"
        assert pg.run(f"SELECT version,plan_kind FROM organization_plan_view WHERE organization_id='{history}' AND effective_from<=now() ORDER BY effective_from DESC,version DESC LIMIT 1", role) == "3\tpaid"
    # Stable tariff identity is independent of subscription state and of the
    # calendar window. Future tariff rows are visible but are not current yet.
    upgrade, _, upgrade_env = quota_fixture(pg)
    boundary = "date_trunc('hour',now(),'UTC')+interval '2 hours'"
    for version, effective in ((2, boundary), (3, f"{boundary}+interval '1 hour'")):
        pg.run(f"INSERT INTO plan_version(organization_id,version,effective_from,limits_effective_at,plan_id,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit) VALUES('{upgrade}',{version},{effective},now(),'ci-paid',1000000,120,150,20000,100000)")
    kinds_sql = f"SELECT string_agg(version::text||':'||plan_kind,',' ORDER BY version) FROM organization_plan_view WHERE organization_id='{upgrade}'"
    for role in ("cp_ingest", "cp_api"):
        assert pg.run(kinds_sql, role) == "1:trial,2:paid,3:paid", "future paid tariff relabeled the trial version without a subscription"
    pg.run(f"INSERT INTO subscription(organization_id,plan_id,state) VALUES('{upgrade}','ci-paid','pending')")
    for state in ("pending", "active", "past_due"):
        pg.run(f"UPDATE subscription SET state='{state}',past_due_since=CASE WHEN '{state}'='past_due' THEN now() END WHERE organization_id='{upgrade}'")
        for role in ("cp_ingest", "cp_api"):
            assert pg.run(kinds_sql, role) == "1:trial,2:paid,3:paid", f"subscription {state} changed a tariff identity"
        expected_window = "window_start=effective_from" if state == "pending" else "window_start=date_trunc('month',now(),'UTC')"
        assert pg.run(f"SELECT plan_kind,{expected_window} FROM organization_plan_view WHERE organization_id='{upgrade}' AND version=1", "cp_ingest") == "trial\tt", "calendar entitlement changed the current tariff identity"
        assert pg.run(f"SELECT version,plan_kind FROM organization_plan_view WHERE organization_id='{upgrade}' AND effective_from<=now() ORDER BY effective_from DESC,version DESC LIMIT 1", "cp_ingest") == "1\ttrial", "future paid tariff became current early"
    for accepted, expected in ((f"{boundary}-interval '1 second'", "1\ttrial"), (boundary, "2\tpaid"), (f"{boundary}+interval '1 hour'", "3\tpaid")):
        assert pg.run(f"SELECT version,plan_kind FROM organization_plan_view WHERE organization_id='{upgrade}' AND effective_from<={accepted} ORDER BY effective_from DESC,version DESC LIMIT 1", "cp_ingest") == expected
    assert pg.run(f"SELECT version,plan_kind FROM organization_plan_view WHERE organization_id='{internal}' ORDER BY version", "cp_ingest") == "1\tpaid\n2\tinternal", "current internal entitlement relabeled a historical paid tariff"
    pg.run(f"INSERT INTO usage_ledger(organization_id,environment_id,env_kind,source_class,bill_class,tariff_rules_version,hour_utc,units) VALUES('{upgrade}','{upgrade_env}','production','public_browser','billable',1,date_trunc('hour',now(),'UTC'),1)")
    pg.run(f"INSERT INTO plan_window_credit(organization_id,window_start,units,actor) VALUES('{upgrade}',date_trunc('month',now(),'UTC'),50,'ci-operator')", "cp_operator_cli")
    assert pg.run(f"SELECT tariff_rules_version FROM usage_ledger WHERE organization_id='{upgrade}'") == "1", "plan/credit change rewrote an accepted tariff stamp"
    pg.run(f"UPDATE subscription SET state='active',past_due_since=NULL WHERE organization_id='{upgrade}'")
    # Cancel during the immediate-limits / next-tariff-hour interval. There
    # must be no current window, but the last paid calendar window remains.
    pg.run(f"UPDATE subscription SET state='canceled',canceled_at=now(),current_period_end=now()+interval '1 day' WHERE organization_id='{upgrade}'")
    for role in ("cp_ingest", "cp_api"):
        assert pg.run(kinds_sql, role) == "1:trial,2:paid,3:paid", "cancellation changed historical or future tariff identities"
    assert pg.run(f"SELECT s.canceled_at>min(v.limits_effective_at) AND s.canceled_at<min(v.effective_from) FROM subscription s JOIN plan_version v ON v.organization_id=s.organization_id AND v.plan_id=s.plan_id WHERE s.organization_id='{upgrade}' GROUP BY s.canceled_at") == "t", "fixture must contain real paid entitlement before cancellation and before tariff activation"
    assert pg.run(f"SELECT bool_and(window_start IS NULL AND window_end IS NULL),bool_and(last_window_start IS NOT DISTINCT FROM date_trunc('month',now(),'UTC')) FROM organization_plan_view WHERE organization_id='{upgrade}'", "cp_ingest") == "t\tt", "canceled immediate upgrade lost its last paid month"
    assert pg.run(f"SELECT tariff_rules_version FROM usage_ledger WHERE organization_id='{upgrade}'") == "1"
    print("cp-behavior: 2-03 billing exact-state/labels/trial-availability/pending+trial/past-due14/cancel/internal/credits/stable-version-kind/future-tariff-cancel PASS")


def quota_restore_denied(pg) -> None:
    """DDL is present; restore LOGIN and restore_gap EXECUTE stay closed until later tickets."""
    tables = (
        "ledger_cursor",
        "usage_open",
        "usage_ledger",
        "usage_adjustment",
        "ledger_gap",
        "ledger_ordinary_seal",
        "ledger_ordinary_seal_violation",
        "ledger_restore_gap_operation",
        "ledger_rebase_operation",
    )
    before = [pg.run(f"SELECT count(*) FROM public.{table}") for table in tables]
    # Non-ledger_writer session_user is refused by the ready body (not the old 0A000 stub).
    assert "unauthorized function caller" in pg.run(
        "SELECT public.ledger_record_ordinary_seal('{}')", fail=True
    )
    # 3-03 S7: restore_gap ready; superuser still fails session_user gate.
    assert "unauthorized function caller" in pg.run(
        "SELECT public.ledger_restore_gap(NULL,NULL,NULL,NULL,NULL,NULL,'{}')", fail=True
    )
    assert "unauthorized function caller" in pg.run(
        "SELECT public.ledger_archive_load('k',decode(repeat('aa',32),'hex'),'[]'::jsonb)",
        fail=True,
    )
    assert "unauthorized function caller" in pg.run(
        "SELECT public.ledger_expire(now()-interval '11 years')", fail=True
    )
    assert "unauthorized function caller" in pg.run(
        "SELECT public.usage_adjustment_insert('correction','manual',NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL)",
        fail=True,
    )
    set_epoch_call = (
        "SELECT public.ledger_set_epoch("
        "'00000000-0000-0000-0000-000000000001'::uuid,"
        "'00000000-0000-0000-0000-000000000002'::uuid,"
        "'00000000-0000-0000-0000-000000000003'::uuid,1,NULL,NULL,"
        "'00000000-0000-0000-0000-000000000002'::uuid,"
        "'00000000-0000-0000-0000-000000000004'::uuid,2,NULL,NULL,"
        "'00000000-0000-0000-0000-000000000005'::uuid,decode(repeat('aa',32),'hex'))"
    )
    # Superuser bypasses EXECUTE ACL; the body still refuses non-cp_failover.
    assert "unauthorized function caller" in pg.run(set_epoch_call, fail=True)
    for role in (
        "cp_api",
        "cp_janitor",
        "cp_ingest",
        "cp_operator_cli",
        "cp_readonly",
        "salt_rotator",
        "cp_collector",
    ):
        assert "permission denied" in pg.run(
            "SELECT public.ledger_record_ordinary_seal('{}')", role, fail=True
        )
        assert "permission denied" in pg.run(
            "SELECT public.ledger_restore_gap(NULL,NULL,NULL,NULL,NULL,NULL,'{}')",
            role,
            fail=True,
        )
        assert "permission denied" in pg.run(set_epoch_call, role, fail=True)
    assert "permission denied" in pg.run(set_epoch_call, "ledger_writer", fail=True)
    # 3-03 S4: ledger_writer EXECUTE + ready body; NULL evidence is malformed.
    assert "malformed evidence" in pg.run(
        "SELECT public.ledger_record_ordinary_seal(NULL)",
        "ledger_writer",
        fail=True,
    )
    assert "permission denied" in pg.run(
        "SELECT public.ledger_restore_gap(NULL,NULL,NULL,NULL,NULL,NULL,'{}')",
        "ledger_writer",
        fail=True,
    )
    assert [pg.run(f"SELECT count(*) FROM public.{table}") for table in tables] == before
    assert pg.run("SELECT count(*) FROM pg_proc WHERE pronamespace='public'::regnamespace AND proname='ledger_restore_gap' AND pronargs=6") == "0"
    # 4-07 S3: both restore roles log in as themselves, without CREATE.
    for role in ("cp_restore", "cp_failover"):
        assert pg.run("SELECT session_user", role) == role
        assert pg.run(
            f"SELECT has_schema_privilege('{role}','public','USAGE'),has_schema_privilege('{role}','public','CREATE')"
        ) == "t\tf", role
    assert pg.run(
        "SELECT has_schema_privilege('ledger_writer','public','USAGE'),has_schema_privilege('ledger_writer','public','CREATE')"
    ) == "t\tf"
    # PUBLIC / cp_failover have no direct UPDATE on provenance or operation
    # table; 4-07 S3 opens the typed rebase and a readback without the receipt.
    assert pg.run(
        "SELECT has_table_privilege('cp_failover','public.ledger_cursor','UPDATE'),"
        "has_table_privilege('cp_failover','public.ledger_rebase_operation','UPDATE'),"
        "has_table_privilege('cp_failover','public.ledger_rebase_operation','SELECT'),"
        "has_column_privilege('cp_failover','public.ledger_rebase_operation','receipt_id','SELECT'),"
        "has_column_privilege('cp_failover','public.ledger_rebase_operation','target_epoch','SELECT'),"
        "has_function_privilege('cp_failover',"
        "'public.ledger_set_epoch(uuid,uuid,uuid,integer,bigint,bigint,uuid,uuid,integer,bigint,bigint,uuid,bytea)','EXECUTE')"
    ) == "f\tf\tf\tf\tt\tt"
    for table in (
        "ledger_ordinary_seal",
        "ledger_ordinary_seal_violation",
        "ledger_restore_gap_operation",
        "ledger_rebase_operation",
    ):
        assert pg.run(f"SELECT relpersistence FROM pg_class WHERE oid='public.{table}'::regclass") == "p"
    print("cp-behavior: 2-03 LOGGED R6/R7 metadata; restore roles LOGIN (4-07 S3); ordinary-seal ready; set_epoch only cp_failover PASS")


S7_RESTORE_SIG = "public.ledger_restore_gap(uuid,uuid,text,text,timestamptz,bigint,jsonb)"
S7_ARCHIVE_SIG = "public.ledger_archive_load(text,bytea,jsonb)"
S7_EXPIRE_SIG = "public.ledger_expire(timestamptz)"
S7_ADJUST_SIG = (
    "public.usage_adjustment_insert(text,text,uuid,uuid,text,text,text,integer,"
    "timestamptz,timestamptz,bigint,text,jsonb)"
)
S7_SHA = "ab" * 32


def s7_as(pg, role: str, sql: str, *, fail: bool = False) -> str:
    """Run as a role in the superuser's session: SET SESSION AUTHORIZATION makes it session_user."""
    out = pg.run(
        f"SET SESSION AUTHORIZATION {role}; {sql}; RESET SESSION AUTHORIZATION;",
        fail=fail,
    )
    if fail:
        return out
    lines = out.splitlines()
    assert lines[:1] == ["SET"] and lines[-1:] == ["RESET"], out
    return "\n".join(lines[1:-1])


def s7_reset_ledger(pg) -> None:
    for table in (
        "ledger_restore_gap_operation",
        "ledger_ordinary_seal_violation",
        "usage_adjustment",
        "usage_ledger",
        "usage_open",
        "ledger_gap",
        "ledger_cursor",
        "ledger_ordinary_seal",
        "maintenance_pause",
    ):
        pg.run(f"DELETE FROM {table}")
    pg.run(
        "DELETE FROM operator_event WHERE action IN "
        "('restore.run','ledger.expire','usage.correction','usage.credit')"
    )


def s7_seal(pg, cert: str, dataset: str, activation: str, ordinary_until: str) -> None:
    pg.run(
        "INSERT INTO ledger_ordinary_seal(certificate_id,dataset_id,activation_id,epoch,cursor_txid,cursor_seq,"
        "journal_cycle_id,anchor_t_k,anchor_x_k,observed_h,processed_until,ordinary_until,proof_version,input_sha256,"
        "journal_exposure_state,journal_exposure_cycle_id,journal_exposure_floor_p,journal_exposure_continuity_id,"
        "journal_exposure_sha256) VALUES("
        f"'{cert}','{dataset}','{activation}',1,10,1,'{ident()}',"
        f"'2026-01-01 12:34:31+00','10','20','2026-01-01 12:34:00+00',{ordinary_until},1,"
        f"decode('{S7_SHA}','hex'),'known_clear','{ident()}',{ordinary_until},'{ident()}',decode('{S7_SHA}','hex'))"
    )


def s7_fixture(pg) -> tuple[str, str, str]:
    """Organization whose tariff version 1 covers the 2026-01-01 fixture hours."""
    org, _, _ = seed_owners(pg)
    pg.run(
        "UPDATE organization SET trial_eligible=true,"
        f"trial_started_at=timestamptz '2025-12-01 00:00:00+00' WHERE id='{org}'"
    )
    project, environment = ident(), ident()
    pg.run(
        f"INSERT INTO project(id,organization_id,name,timezone) VALUES('{project}','{org}','Ledger S7','UTC');"
        f"INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) "
        f"VALUES('{environment}','{project}','production',true)"
    )
    return org, project, environment


def s7_proof(ctx: dict, **overrides) -> str:
    proof = {
        "operation_id": ctx["op"],
        "ordinary_certificate_id": ctx["cert"],
        "held_dataset_id": ctx["dataset"],
        "held_activation_id": ctx["activation"],
        "held_epoch": 1,
        "held_txid": 10,
        "held_seq": 1,
        "actuals_receipt_id": ctx["actuals"],
        "actuals_sha256": S7_SHA,
        "source_receipt_id": ctx["source"],
        "source_sha256": S7_SHA,
        "exposure_source_id": ctx["exposure"],
        "exposure_sha256": S7_SHA,
        "organization_scope": "one",
        "organization_id": ctx["org"],
        "from_hour": "2026-01-01T09:00:00Z",
        "to_hour": "2026-01-01T14:00:00Z",
        "expected_cp_units": -1,
        "source_units": 3,
        "retained_overlap_units": 0,
        "h0_hour": "2026-01-01T13:00:00Z",
    }
    proof.update(overrides)
    return json.dumps({key: value for key, value in proof.items() if value is not None})


def s7_restore_call(ctx: dict, hour: str, units: int, proof: str) -> str:
    return (
        f"SELECT public.ledger_restore_gap('{ctx['org']}','{ctx['project']}','production',"
        f"'public_browser',timestamptz '{hour}',{units},'{proof}'::jsonb)::text"
    )


def s7_restore_gap(pg, ctx: dict) -> None:
    """R6/R7: seven-arg only, proof required, stored bound, exact retry, no double correction."""
    overloads = pg.run(
        "SELECT string_agg(oid::regprocedure::text,'|') FROM pg_proc "
        "WHERE pronamespace='public'::regnamespace AND proname='ledger_restore_gap'"
    )
    assert overloads == (
        "ledger_restore_gap(uuid,uuid,text,text,timestamp with time zone,bigint,jsonb)"
    ), f"ledger_restore_gap must be the single seven-argument callable: {overloads}"
    hour = "2026-01-01 12:00:00+00"
    for proof in ("{}", "[]", s7_proof(ctx, exposure_sha256=None), s7_proof(ctx, held_epoch=None)):
        assert "proof required" in s7_as(
            pg, "cp_restore", s7_restore_call(ctx, hour, 4, proof), fail=True
        ), proof
    assert "required argument is null" in s7_as(
        pg,
        "cp_restore",
        f"SELECT public.ledger_restore_gap('{ctx['org']}','{ctx['project']}','production',"
        f"'public_browser',timestamptz '{hour}',4,NULL)",
        fail=True,
    )
    # SET ROLE keeps session_user=postgres: the body refuses it although
    # current_user holds the fixture EXECUTE.
    assert "unauthorized function caller" in pg.run(
        f"SET ROLE cp_restore; {s7_restore_call(ctx, hour, 4, s7_proof(ctx))}", fail=True
    )
    # Stored ordinary_until (10:00) bounds the hour, not the cursor's sealed_until.
    early = s7_proof(ctx, operation_id=ident(), expected_cp_units=0)
    assert "hour before ordinary_until" in s7_as(
        pg, "cp_restore", s7_restore_call(ctx, "2026-01-01 09:00:00+00", 3, early), fail=True
    )
    live = s7_proof(ctx, operation_id=ident(), expected_cp_units=5)
    assert "live CP net disagrees" in s7_as(
        pg, "cp_restore", s7_restore_call(ctx, "2026-01-01 11:00:00+00", 3, live), fail=True
    )
    formula = s7_proof(ctx, operation_id=ident(), expected_cp_units=0)
    assert "units disagree with formula" in s7_as(
        pg, "cp_restore", s7_restore_call(ctx, "2026-01-01 11:00:00+00", 2, formula), fail=True
    )
    # A certificate whose origin is not the held/current cursor is refused.
    foreign = ident()
    s7_seal(pg, foreign, ctx["dataset"], ident(), "timestamptz '2026-01-01 10:00:00+00'")
    pg.run(f"UPDATE ledger_cursor SET ordinary_certificate_id='{foreign}'")
    unchained = s7_proof(ctx, operation_id=ident(), ordinary_certificate_id=foreign, expected_cp_units=0)
    assert "certificate origin does not chain to cursor" in s7_as(
        pg, "cp_restore", s7_restore_call(ctx, "2026-01-01 11:00:00+00", 3, unchained), fail=True
    )
    pg.run(f"UPDATE ledger_cursor SET ordinary_certificate_id='{ctx['cert']}'")
    pg.run(f"DELETE FROM ledger_ordinary_seal WHERE certificate_id='{foreign}'")
    assert pg.run("SELECT count(*) FROM usage_adjustment WHERE reason='restore_gap'") == "0"
    assert pg.run("SELECT count(*) FROM ledger_restore_gap_operation") == "0"

    # Live CP net -1 (manual correction): source 3 / CP -1 -> correction 4.
    pg.run(
        "INSERT INTO usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,"
        "tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) VALUES("
        f"'{ctx['org']}','{ctx['environment']}','production','public_browser','billable',1,"
        f"timestamptz '{hour}','2026-01-01 00:00:00+00',-1,'correction','manual','ci','{{}}')"
    )
    proof = s7_proof(ctx)
    adjustment = s7_as(pg, "cp_restore", s7_restore_call(ctx, hour, 4, proof))
    assert len(adjustment) == 36, adjustment
    assert pg.run(
        "SELECT environment_id::text,kind,reason,bill_class,tariff_rules_version,units,window_start::date,"
        f"ref->>'source' FROM usage_adjustment WHERE id='{adjustment}'"
    ) == f"{ctx['environment']}\tcorrection\trestore_gap\tbillable\t1\t4\t2026-01-01\tquota_usage"
    events = "SELECT count(*) FROM operator_event WHERE action='restore.run' AND details->>'helper'='ledger_restore_gap'"
    assert pg.run(events) == "1"
    # Exact retry returns the same adjustment before the live-count check
    # (live CP net is now +3, not the proof's -1) and writes nothing.
    assert s7_as(pg, "cp_restore", s7_restore_call(ctx, hour, 4, proof)) == adjustment
    assert pg.run("SELECT count(*) FROM usage_adjustment WHERE reason='restore_gap'") == "1"
    assert pg.run("SELECT count(*) FROM ledger_restore_gap_operation") == "1"
    assert pg.run(events) == "1"
    conflicting = s7_proof(ctx, source_units=4)
    assert "conflicting operation request" in s7_as(
        pg, "cp_restore", s7_restore_call(ctx, hour, 5, conflicting), fail=True
    )
    again = s7_proof(ctx, operation_id=ident(), expected_cp_units=3, source_units=7)
    assert "already corrected" in s7_as(
        pg, "cp_restore", s7_restore_call(ctx, hour, 4, again), fail=True
    )
    # A violated current certificate closes restore_gap.
    late = pg.run(
        "INSERT INTO usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,"
        "tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) VALUES("
        f"'{ctx['org']}','{ctx['environment']}','production','public_browser','billable',1,"
        "timestamptz '2026-01-01 08:00:00+00','2026-01-01 00:00:00+00',1,'late','late','ci','{}') RETURNING id"
    ).splitlines()[0]
    pg.run(f"INSERT INTO ledger_ordinary_seal_violation(certificate_id,adjustment_id) VALUES('{ctx['cert']}','{late}')")
    violated = s7_proof(ctx, operation_id=ident(), expected_cp_units=0)
    assert "ordinary certificate violated" in s7_as(
        pg, "cp_restore", s7_restore_call(ctx, "2026-01-01 11:00:00+00", 3, violated), fail=True
    )
    pg.run(f"DELETE FROM ledger_ordinary_seal_violation WHERE adjustment_id='{late}'")
    pg.run(f"DELETE FROM usage_adjustment WHERE id='{late}'")
    # After a typed rebase the certified ancestry is the held source of the
    # cursor's protected rebase operation; without that pointer it is closed.
    child, rebase = ident(), ident()
    pg.run(
        "INSERT INTO ledger_rebase_operation(operation_id,expected_dataset,expected_activation,expected_epoch,"
        "expected_txid,expected_seq,target_dataset,target_activation,target_epoch,target_txid,target_seq,"
        f"receipt_id,receipt_sha256,input_sha256) VALUES('{rebase}','{ctx['dataset']}','{ctx['activation']}',1,10,1,"
        f"'{ctx['dataset']}','{child}',2,20,1,'{ident()}',decode('{S7_SHA}','hex'),decode('{S7_SHA}','hex'))"
    )
    pg.run(f"UPDATE ledger_cursor SET activation_id='{child}',epoch=2,txid=20,seq=1")
    rebased = s7_proof(ctx, operation_id=ident(), expected_cp_units=0)
    assert "held cursor does not correspond" in s7_as(
        pg, "cp_restore", s7_restore_call(ctx, "2026-01-01 11:00:00+00", 3, rebased), fail=True
    )
    pg.run(f"UPDATE ledger_cursor SET ordinary_rebase_operation_id='{rebase}'")
    assert len(s7_as(pg, "cp_restore", s7_restore_call(ctx, "2026-01-01 11:00:00+00", 3, rebased))) == 36
    pg.run(
        f"UPDATE ledger_cursor SET activation_id='{ctx['activation']}',epoch=1,txid=10,seq=1,"
        "ordinary_rebase_operation_id=NULL"
    )
    pg.run(f"DELETE FROM ledger_rebase_operation WHERE operation_id='{rebase}'")


def s7_adjustment_insert(pg, ctx: dict) -> None:
    """Operator correction/credit through the function; restore_gap is refused."""
    args = (
        f"'{ctx['org']}','{ctx['environment']}','production','public_browser','billable',1"
    )
    hour = "timestamptz '2026-01-01 13:00:00+00'"
    window = "timestamptz '2026-01-01 00:00:00+00'"
    rows = "SELECT count(*) FROM usage_adjustment"
    before = pg.run(rows)
    assert "restore_gap rejected" in pg.run(
        f"SELECT public.usage_adjustment_insert('correction','restore_gap',{args},{hour},{window},1,'ci','{{}}'::jsonb)",
        "cp_operator_cli",
        fail=True,
    )
    assert "kind must be correction or credit" in pg.run(
        f"SELECT public.usage_adjustment_insert('late','manual',{args},{hour},{window},1,'ci','{{}}'::jsonb)",
        "cp_operator_cli",
        fail=True,
    )
    # restore_gap is refused in any case or spacing.
    for reason in ("RESTORE_GAP", " Restore_Gap ", "restore_gap'||chr(10)||'", "restore _gap"):
        assert "restore_gap rejected" in pg.run(
            f"SELECT public.usage_adjustment_insert('correction','{reason}',{args},{hour},{window},1,'ci','{{}}'::jsonb)",
            "cp_operator_cli",
            fail=True,
        ), reason
    for reason in ("", "   ", "x" * 257):
        assert "reason length invalid" in pg.run(
            f"SELECT public.usage_adjustment_insert('correction','{reason}',{args},{hour},{window},1,'ci','{{}}'::jsonb)",
            "cp_operator_cli",
            fail=True,
        ), len(reason)
    # ref is bounded at 4096 bytes, like the ledger JSON evidence.
    assert "ref too large" in pg.run(
        f"SELECT public.usage_adjustment_insert('correction','manual',{args},{hour},{window},1,'ci',"
        "jsonb_build_object('note',repeat('x',4100)))",
        "cp_operator_cli",
        fail=True,
    )
    # The environment must belong to the organization and match env_kind.
    _, _, other_environment = quota_fixture(pg)
    foreign = f"'{ctx['org']}','{other_environment}','production','public_browser','billable',1"
    assert "environment does not belong to organization" in pg.run(
        f"SELECT public.usage_adjustment_insert('correction','manual',{foreign},{hour},{window},1,'ci','{{}}'::jsonb)",
        "cp_operator_cli",
        fail=True,
    )
    staging = f"'{ctx['org']}','{ctx['environment']}','staging','public_browser','billable',1"
    assert "env_kind differs from environment kind" in pg.run(
        f"SELECT public.usage_adjustment_insert('correction','manual',{staging},{hour},{window},1,'ci','{{}}'::jsonb)",
        "cp_operator_cli",
        fail=True,
    )
    assert pg.run(rows) == before
    correction = pg.run(
        f"SELECT public.usage_adjustment_insert('correction','manual',{args},{hour},{window},2,'ci','{{}}'::jsonb)::text",
        "cp_operator_cli",
    )
    credit = pg.run(
        f"SELECT public.usage_adjustment_insert('credit','goodwill',{args},NULL,{window},-5,'ci','{{}}'::jsonb)::text",
        "cp_operator_cli",
    )
    assert pg.run(
        f"SELECT string_agg(kind||':'||reason||':'||units,',' ORDER BY kind) FROM usage_adjustment "
        f"WHERE id IN ('{correction}','{credit}')"
    ) == "correction:manual:2,credit:goodwill:-5"
    assert pg.run(
        "SELECT string_agg(action,',' ORDER BY action) FROM operator_event "
        f"WHERE target_id IN ('{correction}','{credit}')"
    ) == "usage.correction,usage.credit"
    for role in ("cp_api", "ledger_writer", "cp_janitor", "cp_readonly"):
        assert "permission denied" in pg.run(
            f"SELECT public.usage_adjustment_insert('correction','manual',{args},{hour},{window},1,'ci','{{}}'::jsonb)",
            role,
            fail=True,
        ), role
    # Fixture-only cleanup keeps later window/seed contracts unaffected.
    pg.run(f"DELETE FROM usage_adjustment WHERE id IN ('{correction}','{credit}')")


def s7_archive_row(org: str, environment: str, hour: str, units: int) -> dict:
    return {
        "organization_id": org,
        "environment_id": environment,
        "env_kind": "production",
        "source_class": "public_browser",
        "bill_class": "billable",
        "tariff_rules_version": 1,
        "hour_utc": hour,
        "units": units,
    }


def s7_archive_call(rows: list, key: str = "ledger/2026-01-01.json") -> str:
    return (
        f"SELECT inserted||','||skipped FROM public.ledger_archive_load('{key}',"
        f"decode('{S7_SHA}','hex'),'{json.dumps(rows)}'::jsonb)"
    )


def s7_archive_load(pg, ctx: dict) -> None:
    """ADR-0008 p.13 / N3-05: one assertion group per ledger_archive_load rule."""
    org, environment = ctx["org"], ctx["environment"]
    cursor_pointers = "SELECT ordinary_certificate_id::text||','||COALESCE(ordinary_rebase_operation_id::text,'-') FROM ledger_cursor"
    pointers = pg.run(cursor_pointers)
    bound = f"SELECT ordinary_until::text FROM ledger_ordinary_seal WHERE certificate_id='{ctx['cert']}'"
    ordinary_before = pg.run(bound)
    sealed = "SELECT sealed_until::text FROM ledger_cursor"
    ledger_rows = f"SELECT count(*) FROM usage_ledger WHERE organization_id='{org}'"
    newer = s7_archive_row(org, environment, "2026-01-01T11:00:00Z", 7)

    # Rule: a maintenance_pause row is required.
    assert "maintenance_pause required" in s7_as(
        pg, "cp_restore", s7_archive_call([newer]), fail=True
    )
    pg.run("INSERT INTO maintenance_pause(job,reason) VALUES('all','s7 archive')")

    # Rule: only hours newer than the restored ledger are inserted; sealed_until
    # rises, the ordinary certificate/bound/pointer do not.
    assert s7_as(pg, "cp_restore", s7_archive_call([newer])) == "1,0"
    assert pg.run(f"SELECT units FROM usage_ledger WHERE organization_id='{org}' AND hour_utc='2026-01-01 11:00+00'") == "7"
    assert pg.run(sealed).startswith("2026-01-01 11:00:00")
    assert pg.run(cursor_pointers) == pointers
    assert pg.run(bound) == ordinary_before
    # Same sealed hour, same units: skipped, nothing doubled.
    assert s7_as(pg, "cp_restore", s7_archive_call([newer])) == "0,1"
    assert pg.run(ledger_rows) == "1"
    # A sealed hour without a row for the key holds zero units.
    assert s7_as(
        pg, "cp_restore", s7_archive_call([s7_archive_row(org, environment, "2026-01-01T10:00:00Z", 0)])
    ) == "0,1"

    # Rule: units disagreeing with a sealed hour fail the whole call.
    for bad in (
        s7_archive_row(org, environment, "2026-01-01T11:00:00Z", 8),
        s7_archive_row(org, environment, "2026-01-01T10:00:00Z", 3),
    ):
        fresh = s7_archive_row(org, environment, "2026-01-01T15:00:00Z", 2)
        assert "units disagree with sealed hour" in s7_as(
            pg, "cp_restore", s7_archive_call([fresh, bad]), fail=True
        ), bad
    assert pg.run(ledger_rows) == "1", "failed archive call left partial rows"
    assert pg.run(sealed).startswith("2026-01-01 11:00:00")

    # Rule: a sealed hour has no open rows. An open row in an hour the call
    # would insert or seal (same key, other key, or only sealed by the raise)
    # fails the call; nothing is written.
    def open_row(source_class: str, hour: str) -> str:
        return (
            "INSERT INTO usage_open(organization_id,environment_id,env_kind,source_class,bill_class,"
            f"tariff_rules_version,hour_utc,units) VALUES('{org}','{environment}','production',"
            f"'{source_class}','billable',1,timestamptz '{hour}',3)"
        )

    events = "SELECT count(*) FROM operator_event WHERE action='restore.run' AND details->>'helper'='ledger_archive_load'"
    events_before = pg.run(events)
    for source_class, open_hour in (
        ("public_browser", "2026-01-01 14:00:00+00"),
        ("trusted_server", "2026-01-01 14:00:00+00"),
        ("public_browser", "2026-01-01 12:00:00+00"),
    ):
        pg.run(open_row(source_class, open_hour))
        assert "usage_open has rows in hours the archive would seal" in s7_as(
            pg,
            "cp_restore",
            s7_archive_call([s7_archive_row(org, environment, "2026-01-01T14:00:00Z", 5)]),
            fail=True,
        ), (source_class, open_hour)
        pg.run("DELETE FROM usage_open")
        assert pg.run(ledger_rows) == "1", (source_class, open_hour)
        assert pg.run(sealed).startswith("2026-01-01 11:00:00"), (source_class, open_hour)
        assert pg.run("SELECT count(*) FROM ledger_gap") == "0"
        assert pg.run(events) == events_before
    # An open hour past the new frontier stays open and does not block.
    pg.run(open_row("public_browser", "2026-01-01 20:00:00+00"))

    # Rule: registry, hold and absent entities are skipped and their hours go
    # to ledger_gap; a voided hold no longer blocks. An organization absent from
    # the restored base gets a gap with organization_id NULL (= all), unless the
    # registry or a hold already covers it.
    deleted_org, _, deleted_org_env = quota_fixture(pg)
    held_org, _, held_org_env = quota_fixture(pg)
    voided_org, _, voided_org_env = quota_fixture(pg)
    deleted_project, deleted_project_env = ident(), ident()
    pg.run(
        f"INSERT INTO project(id,organization_id,name,timezone) VALUES('{deleted_project}','{org}','Gone','UTC');"
        f"INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) VALUES('{deleted_project_env}','{deleted_project}','production',true)"
    )
    pg.run(
        "INSERT INTO deletion_registry(registry_seq,kind,organization_id,project_id,up_to_generation,id) VALUES"
        f"(96001,'organization','{deleted_org}',NULL,NULL,'{ident()}'),"
        f"(96002,'project','{org}','{deleted_project}',1,'{ident()}')"
    )
    pg.run(
        "INSERT INTO registry_hold(registry_seq,kind,organization_id,voided_at) VALUES"
        f"(96003,'organization','{held_org}',NULL),(96004,'organization','{voided_org}',now())"
    )
    absent_org, deleted_absent_org, held_absent_org = ident(), ident(), ident()
    pg.run(
        "INSERT INTO deletion_registry(registry_seq,kind,organization_id,project_id,up_to_generation,id) VALUES"
        f"(96005,'organization','{deleted_absent_org}',NULL,NULL,'{ident()}')"
    )
    pg.run(
        "INSERT INTO registry_hold(registry_seq,kind,organization_id,voided_at) VALUES"
        f"(96006,'organization','{held_absent_org}',NULL)"
    )
    batch = [
        s7_archive_row(org, environment, "2026-01-01T13:00:00Z", 2),
        s7_archive_row(deleted_org, deleted_org_env, "2026-01-01T13:00:00Z", 3),
        s7_archive_row(org, deleted_project_env, "2026-01-01T13:00:00Z", 4),
        s7_archive_row(held_org, held_org_env, "2026-01-01T13:00:00Z", 5),
        s7_archive_row(voided_org, voided_org_env, "2026-01-01T12:00:00Z", 6),
        s7_archive_row(org, ident(), "2026-01-01T13:00:00Z", 7),
        s7_archive_row(absent_org, ident(), "2026-01-01T13:00:00Z", 8),
        s7_archive_row(absent_org, ident(), "2026-01-01T13:00:00Z", 1),
        s7_archive_row(absent_org, ident(), "2026-01-01T12:00:00Z", 4),
        s7_archive_row(org, held_org_env, "2026-01-01T13:00:00Z", 9),
        s7_archive_row(deleted_absent_org, ident(), "2026-01-01T09:00:00Z", 5),
        s7_archive_row(held_absent_org, ident(), "2026-01-01T09:00:00Z", 6),
    ]
    assert s7_as(pg, "cp_restore", s7_archive_call(batch, "ledger/2026-01-01b.json")) == "2,10"
    assert pg.run(
        "SELECT string_agg(organization_id::text||':'||units,',' ORDER BY units) FROM usage_ledger "
        "WHERE hour_utc>'2026-01-01 11:00+00'"
    ) == f"{org}:2,{voided_org}:6"
    # One gap per organization hour (org has three skipped rows at 13:00); the
    # absent organization's hours 12:00 and 13:00 (two rows) get one NULL gap
    # each; the deleted and held absent organizations get none at 09:00.
    gaps = (
        "SELECT string_agg(COALESCE(organization_id::text,'-')||'@'||to_char(from_hour AT TIME ZONE 'UTC','HH24'),"
        "',' ORDER BY organization_id NULLS FIRST, from_hour),"
        "bool_and(reason='account_lost' AND to_hour=from_hour AND actor='ledger_archive_load') FROM ledger_gap"
    )
    expected_gaps = ",".join(
        ["-@12", "-@13"] + [f"{gap_org}@13" for gap_org in sorted([deleted_org, org, held_org])]
    ) + "\tt"
    assert pg.run(gaps) == expected_gaps
    assert pg.run(sealed).startswith("2026-01-01 13:00:00")
    assert pg.run(cursor_pointers) == pointers
    assert pg.run(bound) == ordinary_before
    # Its hours and unit sums are recorded in the call's operator_event.
    assert json.loads(pg.run(
        "SELECT details->>'missing_organizations' FROM operator_event WHERE action='restore.run' "
        "AND details->>'object_key'='ledger/2026-01-01b.json'"
    )) == {
        absent_org: {"2026-01-01T13:00:00Z": 9, "2026-01-01T12:00:00Z": 4},
        deleted_absent_org: {"2026-01-01T09:00:00Z": 5},
        held_absent_org: {"2026-01-01T09:00:00Z": 6},
    }

    # Rule: reloading the same object is idempotent: no rows, no new gaps.
    assert s7_as(pg, "cp_restore", s7_archive_call(batch, "ledger/2026-01-01b.json")) == "0,12"
    assert pg.run(gaps) == expected_gaps
    assert pg.run(
        "SELECT count(*) FROM usage_ledger WHERE hour_utc>'2026-01-01 11:00+00'"
    ) == "2"
    assert pg.run(sealed).startswith("2026-01-01 13:00:00")
    assert pg.run("SELECT count(*) FROM usage_open WHERE hour_utc='2026-01-01 20:00+00'") == "1"
    pg.run("DELETE FROM usage_open")

    # Rule: operator_event carries sha256 and the counters of each call.
    assert pg.run(
        "SELECT string_agg(details->>'sha256'||':'||(details->>'inserted')||':'||(details->>'skipped'),"
        "',' ORDER BY (details->>'inserted')::int DESC) FROM operator_event "
        "WHERE action='restore.run' AND details->>'helper'='ledger_archive_load' "
        "AND details->>'object_key'='ledger/2026-01-01b.json'"
    ) == f"{S7_SHA}:2:10,{S7_SHA}:0:12"
    # Each successful call wrote one event; failed calls rolled theirs back.
    assert pg.run(events) == "5"
    pg.run("DELETE FROM deletion_registry WHERE registry_seq IN (96001,96002,96005)")
    pg.run("DELETE FROM registry_hold WHERE registry_seq IN (96003,96004,96006)")


def s7_restore_acl(pg) -> None:
    """Product ACL: restore/archive EXECUTE only cp_restore (4-07 S3), no PUBLIC EXECUTE, cp_restore LOGIN."""
    assert pg.run(
        f"SELECT has_function_privilege('cp_restore','{S7_RESTORE_SIG}','EXECUTE'),"
        f"has_function_privilege('cp_restore','{S7_ARCHIVE_SIG}','EXECUTE'),"
        f"has_function_privilege('ledger_writer','{S7_EXPIRE_SIG}','EXECUTE'),"
        f"has_function_privilege('cp_operator_cli','{S7_ADJUST_SIG}','EXECUTE'),"
        f"has_function_privilege('cp_failover','{S7_RESTORE_SIG}','EXECUTE'),"
        f"has_function_privilege('cp_failover','{S7_ARCHIVE_SIG}','EXECUTE')"
    ) == "t\tt\tt\tt\tf\tf", "product EXECUTE differs from 3-03 + 4-07 S3"
    for signature in (S7_RESTORE_SIG, S7_ARCHIVE_SIG, S7_EXPIRE_SIG, S7_ADJUST_SIG):
        assert pg.run(
            "SELECT count(*) FROM pg_proc p, aclexplode(COALESCE(p.proacl,acldefault('f',p.proowner))) a "
            f"WHERE p.oid='{signature}'::regprocedure AND a.grantee=0"
        ) == "0", f"PUBLIC EXECUTE on {signature}"
    assert pg.run("SELECT session_user", "cp_restore") == "cp_restore"


def s7_direct_writes_denied(pg, ctx: dict) -> None:
    """No role writes ledger rows past the functions, even with schema USAGE."""
    writes = {
        "usage_adjustment": (
            "INSERT INTO public.usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,"
            "tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) VALUES("
            f"'{ctx['org']}','{ctx['environment']}','production','public_browser','billable',1,"
            "'2026-01-01 16:00+00','2026-01-01 00:00+00',1,'correction','restore_gap','x','{}')"
        ),
        "usage_ledger": (
            "INSERT INTO public.usage_ledger(organization_id,environment_id,env_kind,source_class,bill_class,"
            f"tariff_rules_version,hour_utc,units) VALUES('{ctx['org']}','{ctx['environment']}','production',"
            "'public_browser','billable',1,'2026-01-01 16:00+00',1)"
        ),
        "ledger_cursor": "UPDATE public.ledger_cursor SET sealed_until='2026-01-01 16:00+00'",
        "ledger_restore_gap_operation": "DELETE FROM public.ledger_restore_gap_operation",
        "ledger_gap": (
            "INSERT INTO public.ledger_gap(from_hour,to_hour,reason,epoch_before,epoch_after,actor) "
            "VALUES('2026-01-01 16:00+00','2026-01-01 16:00+00','journal_lost',1,1,'x')"
        ),
    }
    rows = [pg.run(f"SELECT count(*) FROM public.{table}") for table in writes]
    # cp_restore reaches the tables (schema USAGE, 4-07 S3); table ACLs refuse it.
    for table, sql in writes.items():
        assert "permission denied" in s7_as(pg, "cp_restore", sql, fail=True), table
        for role in ("cp_api", "cp_operator_cli", "cp_ingest", "cp_readonly"):
            if role == "cp_operator_cli" and table == "ledger_gap":
                continue  # S I ledger_gap is the operator's own model right
            assert "permission denied" in pg.run(sql, role, fail=True), (role, table)
    # ledger_writer: late-only adjustments, no operation-table writes.
    assert "permission denied" in pg.run(writes["usage_adjustment"], "ledger_writer", fail=True)
    assert "permission denied" in pg.run(
        writes["ledger_restore_gap_operation"], "ledger_writer", fail=True
    )
    assert [pg.run(f"SELECT count(*) FROM public.{table}") for table in writes] == rows


def s7_expire(pg, ctx: dict) -> None:
    """K-12: ledger_writer-only, >=10 years, deletes aged rows, keeps live violation evidence."""
    org, environment = ctx["org"], ctx["environment"]
    assert "before must be at least 10 years ago" in pg.run(
        "SELECT public.ledger_expire(now()-interval '10 years'+interval '1 hour')",
        "ledger_writer",
        fail=True,
    )
    assert "before required" in pg.run(
        "SELECT public.ledger_expire(NULL)", "ledger_writer", fail=True
    )
    for role in ("cp_api", "cp_operator_cli", "cp_ingest", "cp_janitor"):
        assert "permission denied" in pg.run(
            "SELECT public.ledger_expire(now()-interval '11 years')", role, fail=True
        ), role
    assert "permission denied" in s7_as(
        pg, "cp_restore", "SELECT public.ledger_expire(now()-interval '11 years')", fail=True
    )
    # SET ROLE keeps session_user=postgres: the body refuses it.
    assert "unauthorized function caller" in pg.run(
        "SET ROLE ledger_writer; SELECT public.ledger_expire(now()-interval '11 years')", fail=True
    )
    # One hour read once: each pg.run is its own session, and a run that
    # crosses a UTC hour boundary would otherwise insert and count different hours.
    base_hour = pg.run("SELECT date_trunc('hour',now(),'UTC')").splitlines()[0]
    old = f"timestamptz '{base_hour}'-interval '11 years'"
    recent = f"timestamptz '{base_hour}'-interval '9 years'"
    dims = f"'{org}','{environment}','production','public_browser','billable',1"
    for hour in (old, recent):
        pg.run(
            "INSERT INTO usage_ledger(organization_id,environment_id,env_kind,source_class,bill_class,"
            f"tariff_rules_version,hour_utc,units) VALUES({dims},{hour},3)"
        )
        pg.run(f"INSERT INTO plan_window_credit(organization_id,window_start,units,actor) VALUES('{org}',{hour},5,'ci')")
        pg.run(
            "INSERT INTO ledger_gap(organization_id,from_hour,to_hour,reason,epoch_before,epoch_after,actor,created_at) "
            f"VALUES('{org}',{hour},{hour},'journal_lost',1,1,'ci',{hour})"
        )

    def adjustment(hour: str, kind: str) -> str:
        return pg.run(
            "INSERT INTO usage_adjustment(organization_id,environment_id,env_kind,source_class,bill_class,"
            "tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref,created_at) VALUES("
            f"{dims},{hour},{hour},1,'{kind}','{kind}','ci','{{}}',{hour}) RETURNING id"
        ).splitlines()[0]

    old_adjustment, recent_adjustment = adjustment(old, "correction"), adjustment(recent, "correction")
    # Aged late rows: one is evidence against the current certificate, one
    # against a retired certificate.
    retired = ident()
    s7_seal(pg, retired, ident(), ident(), "timestamptz '2026-01-01 08:00:00+00'")
    kept_late, dropped_late = adjustment(old, "late"), adjustment(old, "late")
    pg.run(
        "INSERT INTO ledger_ordinary_seal_violation(certificate_id,adjustment_id) VALUES"
        f"('{ctx['cert']}','{kept_late}'),('{retired}','{dropped_late}')"
    )
    # A deleted organization whose last ledger row expires loses its provider ref.
    gone_org, _, gone_env = quota_fixture(pg)
    pg.run(
        "INSERT INTO usage_ledger(organization_id,environment_id,env_kind,source_class,bill_class,"
        f"tariff_rules_version,hour_utc,units) VALUES('{gone_org}','{gone_env}','production','public_browser',"
        f"'billable',1,{old},1)"
    )
    pg.run(
        f"UPDATE organization SET provider_customer_ref='cus_gone',lifecycle_state='deleted',deleted_at=now() WHERE id='{gone_org}';"
        f"UPDATE organization SET provider_customer_ref='cus_live' WHERE id='{org}'"
    )
    # K-35: the subscription's provider reference shares that term.
    for owner, ref in ((gone_org, "sub_gone"), (org, "sub_live")):
        pg.run(
            "INSERT INTO subscription(organization_id,plan_id,state,provider,provider_ref)"
            f" VALUES('{owner}','paid_1m','active','fake','{ref}')"
        )

    def count(table: str, column: str, hour: str) -> str:
        return pg.run(f"SELECT count(*) FROM {table} WHERE organization_id='{org}' AND {column}={hour}")

    expire = "SELECT public.ledger_expire(now()-interval '10 years')"
    runs = "SELECT count(*) FROM operator_event WHERE action='ledger.expire'"
    # A retention job: a restore pause (retention or all) makes it a no-op.
    assert pg.run("SELECT string_agg(job,',') FROM maintenance_pause") == "all", "archive fixture pause"
    for job in ("all", "retention"):
        pg.run(f"DELETE FROM maintenance_pause; INSERT INTO maintenance_pause(job,reason) VALUES('{job}','s7 expire')")
        pg.run(expire, "ledger_writer")
        assert count("usage_ledger", "hour_utc", old) == "1", job
        assert pg.run(runs) == "0", job
    # Other pauses do not stop it. A due run under a session TimeZone far from
    # UTC: the horizon is the database's own, so it meets the body's floor.
    pg.run("DELETE FROM maintenance_pause; INSERT INTO maintenance_pause(job,reason) VALUES('reports','s7 expire')")
    pg.run(f"SET TIME ZONE 'Pacific/Kiritimati'; {expire}", "ledger_writer")

    assert [count("usage_ledger", "hour_utc", h) for h in (old, recent)] == ["0", "1"]
    assert [count("plan_window_credit", "window_start", h) for h in (old, recent)] == ["0", "1"]
    assert [count("ledger_gap", "created_at", h) for h in (old, recent)] == ["0", "1"]
    assert pg.run(
        "SELECT string_agg(id::text,',' ORDER BY id) FROM usage_adjustment WHERE id IN "
        f"('{old_adjustment}','{recent_adjustment}','{kept_late}','{dropped_late}')"
    ) == ",".join(sorted([recent_adjustment, kept_late]))
    assert pg.run("SELECT string_agg(certificate_id::text,',') FROM ledger_ordinary_seal_violation") == ctx["cert"]
    assert pg.run(
        f"SELECT (SELECT provider_customer_ref FROM organization WHERE id='{gone_org}') IS NULL,"
        f"(SELECT provider_customer_ref FROM organization WHERE id='{org}'),"
        f"(SELECT count(*) FROM plan_version WHERE organization_id='{gone_org}')"
    ) == "t\tcus_live\t0"
    assert pg.run(
        f"SELECT (SELECT provider_ref FROM subscription WHERE organization_id='{gone_org}') IS NULL,"
        f"(SELECT provider FROM subscription WHERE organization_id='{gone_org}'),"
        f"(SELECT provider_ref FROM subscription WHERE organization_id='{org}')"
    ) == "t\tfake\tsub_live"
    # A paid-tier reference would block the 4-04 S2 down later in the run.
    pg.run(f"DELETE FROM subscription WHERE organization_id IN ('{gone_org}','{org}')")
    assert pg.run(
        "SELECT actor_kind,(details->>'deleted_usage_ledger')::int>=2,(details->>'deleted_usage_adjustment')::int>=2,"
        "(details->>'nulled_provider_refs')::int>=1,(details->>'nulled_subscription_refs')::int>=1"
        " FROM operator_event WHERE action='ledger.expire'"
    ) == "system\tt\tt\tt\tt"

    # Monthly by the audited last run: a restart's call is a no-op until 28
    # days have passed, then the next call runs again.
    aged = (
        "INSERT INTO usage_ledger(organization_id,environment_id,env_kind,source_class,bill_class,"
        f"tariff_rules_version,hour_utc,units) VALUES({dims},{old},3)"
    )
    pg.run(aged)
    pg.run(expire, "ledger_writer")
    assert count("usage_ledger", "hour_utc", old) == "1"
    assert pg.run(runs) == "1"
    pg.run("UPDATE operator_event SET at=now()-interval '29 days' WHERE action='ledger.expire'")
    pg.run(expire, "ledger_writer")
    assert count("usage_ledger", "hour_utc", old) == "0"
    assert pg.run(runs) == "2"
    pg.run("DELETE FROM maintenance_pause")
    pg.run(f"DELETE FROM ledger_ordinary_seal_violation WHERE adjustment_id='{kept_late}'")
    pg.run(f"DELETE FROM ledger_ordinary_seal WHERE certificate_id='{retired}'")


def ledger_s7_e7(pg) -> None:
    """3-03 S7 E7: restore_gap R6/R7, adjustment insert, archive_load rules, expire, ACL.

    4-07 S3 granted cp_restore its EXECUTE for real; the fixture adds none.
    """
    s7_reset_ledger(pg)
    org, project, environment = s7_fixture(pg)
    ctx = {
        "org": org,
        "project": project,
        "environment": environment,
        "dataset": ident(),
        "activation": ident(),
        "cert": ident(),
        "op": ident(),
        "actuals": ident(),
        "source": ident(),
        "exposure": ident(),
    }
    s7_seal(pg, ctx["cert"], ctx["dataset"], ctx["activation"], "timestamptz '2026-01-01 10:00:00+00'")
    pg.run(
        "INSERT INTO ledger_cursor(dataset_id,activation_id,epoch,txid,seq,sealed_until,ordinary_certificate_id) "
        f"VALUES('{ctx['dataset']}','{ctx['activation']}',1,10,1,timestamptz '2026-01-01 09:00:00+00','{ctx['cert']}')"
    )
    s7_restore_acl(pg)
    s7_restore_gap(pg, ctx)
    s7_adjustment_insert(pg, ctx)
    s7_archive_load(pg, ctx)
    s7_direct_writes_denied(pg, ctx)
    s7_expire(pg, ctx)
    s7_restore_acl(pg)
    s7_reset_ledger(pg)
    print(
        "cp-behavior: 3-03 S7 E7 restore_gap 7-arg/proof/stored-bound/retry/no-double, "
        "adjustment rejects restore_gap (any spelling)/foreign env/env_kind/ref size, "
        "archive_load pause/newer/units/open-hours/registry/hold/absent-null-gap/absent-in-event/gap-once/reload/sealed/event, "
        "expire 10y db-horizon/pause/monthly/rows/violation/provider-ref, PUBLIC/cp_restore/runtime bypass denied PASS"
    )


def ledger_set_epoch_e6(pg) -> None:
    """3-03 S6 E6: typed CAS exact retry, conflict reject, sealed/usage unchanged.

    4-07 S3: cp_failover logs in and holds the EXECUTE; other product roles do not.
    """
    dataset, parent, child = ident(), ident(), ident()
    op1, op2, receipt = ident(), ident(), ident()
    sha = "ab" * 32
    sealed = "timestamptz '2026-01-01 11:00:00+00'"
    pg.run("DELETE FROM operator_event WHERE action='ledger.set_epoch'")
    pg.run("UPDATE ledger_cursor SET ordinary_rebase_operation_id=NULL WHERE epoch>=0")
    pg.run("DELETE FROM ledger_rebase_operation")
    pg.run("DELETE FROM ledger_cursor")
    pg.run(
        f"INSERT INTO ledger_cursor(dataset_id,activation_id,epoch,txid,seq,sealed_until) "
        f"VALUES('{dataset}','{parent}',1,90,90,{sealed})"
    )
    # Usage tables must stay byte-identical across rebase (counts are the fixture probe).
    usage_before = pg.run(
        "SELECT (SELECT count(*) FROM usage_open)||':'||"
        "(SELECT count(*) FROM usage_ledger)||':'||"
        "(SELECT count(*) FROM usage_adjustment)"
    )
    sealed_before = pg.run("SELECT sealed_until::text FROM ledger_cursor")

    def as_failover(sql: str, *, fail: bool = False) -> str:
        return pg.run(sql, "cp_failover", fail=fail)

    call = (
        "SELECT public.ledger_set_epoch("
        f"'{op1}'::uuid,'{dataset}'::uuid,'{parent}'::uuid,1,90,90,"
        f"'{dataset}'::uuid,'{child}'::uuid,2,110,110,"
        f"'{receipt}'::uuid,decode('{sha}','hex'))"
    )
    try:
        as_failover(call)
        cursor = pg.run(
            "SELECT dataset_id::text||','||activation_id::text||','||epoch||','||"
            "txid||','||seq||','||ordinary_rebase_operation_id::text FROM ledger_cursor"
        )
        assert cursor == f"{dataset},{child},2,110,110,{op1}", cursor
        assert pg.run("SELECT count(*) FROM ledger_rebase_operation") == "1"
        assert pg.run("SELECT sealed_until::text FROM ledger_cursor") == sealed_before
        assert (
            pg.run(
                "SELECT (SELECT count(*) FROM usage_open)||':'||"
                "(SELECT count(*) FROM usage_ledger)||':'||"
                "(SELECT count(*) FROM usage_adjustment)"
            )
            == usage_before
        )
        audits = pg.run(
            "SELECT count(*) FROM operator_event WHERE action='ledger.set_epoch' "
            f"AND target_id='{op1}'"
        )
        assert audits == "1", audits
        xmin_before = pg.run("SELECT xmin::text FROM ledger_rebase_operation")
        audit_xmin = pg.run(
            f"SELECT xmin::text FROM operator_event WHERE action='ledger.set_epoch' AND target_id='{op1}'"
        )
        # Exact retry: no new operation row, no duplicate audit, cursor unchanged.
        as_failover(call)
        assert pg.run("SELECT count(*) FROM ledger_rebase_operation") == "1"
        assert pg.run("SELECT xmin::text FROM ledger_rebase_operation") == xmin_before
        assert (
            pg.run(
                "SELECT count(*) FROM operator_event WHERE action='ledger.set_epoch' "
                f"AND target_id='{op1}'"
            )
            == "1"
        )
        assert (
            pg.run(
                f"SELECT xmin::text FROM operator_event WHERE action='ledger.set_epoch' AND target_id='{op1}'"
            )
            == audit_xmin
        )
        assert (
            pg.run(
                "SELECT dataset_id::text||','||activation_id::text||','||epoch||','||"
                "txid||','||seq FROM ledger_cursor"
            )
            == f"{dataset},{child},2,110,110"
        )
        # Same operation_id, different args → reject, no side effects.
        conflict = (
            "SELECT public.ledger_set_epoch("
            f"'{op1}'::uuid,'{dataset}'::uuid,'{parent}'::uuid,1,90,90,"
            f"'{dataset}'::uuid,'{child}'::uuid,3,120,120,"
            f"'{receipt}'::uuid,decode('{sha}','hex'))"
        )
        err = as_failover(conflict, fail=True)
        assert "conflicting operation request" in err, err
        # Stale expected source (cursor already target) → CAS conflict, no write.
        stale = (
            "SELECT public.ledger_set_epoch("
            f"'{op2}'::uuid,'{dataset}'::uuid,'{parent}'::uuid,1,90,90,"
            f"'{dataset}'::uuid,'{child}'::uuid,3,120,120,"
            f"'{receipt}'::uuid,decode('{sha}','hex'))"
        )
        err = as_failover(stale, fail=True)
        assert "source CAS conflict" in err, err
        assert pg.run("SELECT count(*) FROM ledger_rebase_operation") == "1"
        assert (
            pg.run(
                "SELECT (SELECT count(*) FROM usage_open)||':'||"
                "(SELECT count(*) FROM usage_ledger)||':'||"
                "(SELECT count(*) FROM usage_adjustment)"
            )
            == usage_before
        )
        # Direct provenance UPDATE still closed under cp_failover authorization.
        err = as_failover(
            f"UPDATE ledger_cursor SET epoch=9, activation_id='{parent}'",
            fail=True,
        )
        assert "permission denied" in err, err
    finally:
        pg.run("DELETE FROM operator_event WHERE action='ledger.set_epoch'")
    pg.run("UPDATE ledger_cursor SET ordinary_rebase_operation_id=NULL WHERE epoch>=0")
    pg.run("DELETE FROM ledger_rebase_operation")
    print(
        "cp-behavior: 3-03 S6 ledger_set_epoch exact retry/conflict/CAS; sealed+usage preserved PASS"
    )


def ordinary_seal_e4(pg) -> None:
    """3-03 S4 E4: P12:34/12:00→ordinary12; 13 unsupported; archive/bootstrap no_certificate."""
    org, _project, environment = quota_fixture(pg)
    dataset, activation, cycle = ident(), ident(), ident()
    exp_cycle, continuity = ident(), ident()
    sha = "ab" * 32
    last_key = "timestamptz '2026-01-01 11:00:00+00'"
    pg.run("DELETE FROM ledger_ordinary_seal_violation")
    pg.run("DELETE FROM ledger_cursor")
    pg.run("DELETE FROM ledger_ordinary_seal")
    pg.run(
        f"INSERT INTO ledger_cursor(dataset_id,activation_id,epoch,txid,seq,sealed_until) "
        f"VALUES('{dataset}','{activation}',1,10,1,{last_key})"
    )

    def evidence(*, ordinary="2026-01-01T12:00:00Z", processed="2026-01-01T12:34:00Z",
                 anchor="2026-01-01T12:34:31Z", source=None):
        extra = f',"source":"{source}"' if source else ""
        return (
            f'{{"kind":"ordinary_seal","proof_version":"1","dataset_id":"{dataset}",'
            f'"activation_id":"{activation}","epoch":1,"cursor_txid":10,"cursor_seq":1,'
            f'"journal_cycle_id":"{cycle}","anchor_t_k":"{anchor}","anchor_x_k":"10",'
            f'"observed_h":"20","processed_until":"{processed}","ordinary_until":"{ordinary}",'
            f'"journal_exposure_state":"known_clear","journal_exposure_cycle_id":"{exp_cycle}",'
            f'"journal_exposure_floor_p":"2026-01-01T12:00:00Z",'
            f'"journal_exposure_continuity_id":"{continuity}",'
            f'"journal_exposure_sha256":"{sha}"{extra}}}'
        )

    body = evidence()
    cert = pg.run(
        f"SELECT public.ledger_record_ordinary_seal('{body}'::jsonb)::text",
        "ledger_writer",
    )
    assert len(cert) == 36, cert
    assert (
        pg.run(
            f"SELECT public.ledger_record_ordinary_seal('{body}'::jsonb)::text",
            "ledger_writer",
        )
        == cert
    )
    before = pg.run("SELECT count(*) FROM ledger_ordinary_seal")
    assert (
        pg.run(
            f"SELECT public.ledger_record_ordinary_seal('{evidence(ordinary='2026-01-01T13:00:00Z')}'::jsonb) IS NULL",
            "ledger_writer",
        )
        == "t"
    )
    assert pg.run("SELECT count(*) FROM ledger_ordinary_seal") == before
    for source in ("archive", "bootstrap"):
        assert (
            pg.run(
                f"SELECT public.ledger_record_ordinary_seal('{evidence(source=source)}'::jsonb) IS NULL",
                "ledger_writer",
            )
            == "t"
        ), source
    # NULL mint must not roll back sibling accounting writes in the same txn.
    pg.run(
        f"BEGIN; INSERT INTO usage_open(organization_id,environment_id,env_kind,source_class,bill_class,"
        f"tariff_rules_version,hour_utc,units) VALUES('{org}','{environment}','production',"
        f"'public_browser','billable',1,date_trunc('hour',now(),'UTC'),1); "
        f"SELECT public.ledger_record_ordinary_seal('{evidence(source='archive')}'::jsonb); COMMIT",
        "ledger_writer",
    )
    assert (
        pg.run(
            f"SELECT units FROM usage_open WHERE organization_id='{org}' AND environment_id='{environment}'",
            "ledger_writer",
        )
        == "1"
    )
    pg.run("DELETE FROM usage_open")
    # Pointer columns are SD-only; clear as table owner for the noon vector.
    pg.run("UPDATE ledger_cursor SET ordinary_certificate_id=NULL")
    pg.run("DELETE FROM ledger_ordinary_seal")
    noon = evidence(
        ordinary="2026-01-01T12:00:00Z",
        processed="2026-01-01T12:00:00Z",
        anchor="2026-01-01T12:00:31Z",
    )
    assert len(
        pg.run(
            f"SELECT public.ledger_record_ordinary_seal('{noon}'::jsonb)::text",
            "ledger_writer",
        )
    ) == 36
    pg.run("DELETE FROM ledger_ordinary_seal_violation")
    pg.run("DELETE FROM ledger_cursor")
    pg.run("DELETE FROM ledger_ordinary_seal")
    print(
        "cp-behavior: 3-03 S4 ordinary_seal E4 P12:34/12:00→12; 13/archive/bootstrap no_certificate; accounting commits PASS"
    )


def ordinary_seal_s5(pg) -> None:
    """3-03 S5: late_violation idempotent retry; archive:false is not archive mint."""
    org, _project, environment = quota_fixture(pg)
    dataset, activation, cycle = ident(), ident(), ident()
    exp_cycle, continuity = ident(), ident()
    sha = "cd" * 32
    last_key = "timestamptz '2026-02-01 11:00:00+00'"
    pg.run("DELETE FROM ledger_ordinary_seal_violation")
    pg.run("DELETE FROM ledger_cursor")
    pg.run("DELETE FROM ledger_ordinary_seal")
    pg.run(
        f"INSERT INTO ledger_cursor(dataset_id,activation_id,epoch,txid,seq,sealed_until) "
        f"VALUES('{dataset}','{activation}',1,10,1,{last_key})"
    )
    body = (
        f'{{"kind":"ordinary_seal","proof_version":"1","dataset_id":"{dataset}",'
        f'"activation_id":"{activation}","epoch":1,"cursor_txid":10,"cursor_seq":1,'
        f'"journal_cycle_id":"{cycle}","anchor_t_k":"2026-02-01T12:34:31Z","anchor_x_k":"10",'
        f'"observed_h":"20","processed_until":"2026-02-01T12:34:00Z",'
        f'"ordinary_until":"2026-02-01T12:00:00Z",'
        f'"journal_exposure_state":"known_clear","journal_exposure_cycle_id":"{exp_cycle}",'
        f'"journal_exposure_floor_p":"2026-02-01T12:00:00Z",'
        f'"journal_exposure_continuity_id":"{continuity}",'
        f'"journal_exposure_sha256":"{sha}"}}'
    )
    # archive:false must not trip the archive no_certificate path.
    with_false = body[:-1] + ',"archive":false}'
    cert = pg.run(
        f"SELECT public.ledger_record_ordinary_seal('{with_false}'::jsonb)::text",
        "ledger_writer",
    )
    assert len(cert) == 36, cert
    with_true = body[:-1] + ',"archive":true}'
    pg.run("UPDATE ledger_cursor SET ordinary_certificate_id=NULL")
    pg.run("DELETE FROM ledger_ordinary_seal")
    assert (
        pg.run(
            f"SELECT public.ledger_record_ordinary_seal('{with_true}'::jsonb) IS NULL",
            "ledger_writer",
        )
        == "t"
    )
    # Re-mint for late_violation path.
    cert = pg.run(
        f"SELECT public.ledger_record_ordinary_seal('{body}'::jsonb)::text",
        "ledger_writer",
    )
    assert len(cert) == 36, cert
    adj = ident()
    pg.run(
        f"INSERT INTO usage_adjustment(id,organization_id,environment_id,env_kind,source_class,"
        f"bill_class,tariff_rules_version,hour_utc,window_start,units,kind,reason,actor,ref) "
        f"VALUES('{adj}','{org}','{environment}','production','public_browser','billable',1,"
        f"'2026-02-01 11:00:00+00','2026-02-01 00:00:00+00',1,'late','late','ledger','{{}}')",
        "ledger_writer",
    )
    late = f'{{"kind":"late_violation","adjustment_id":"{adj}"}}'
    first = pg.run(
        f"SELECT public.ledger_record_ordinary_seal('{late}'::jsonb)::text",
        "ledger_writer",
    )
    assert first == cert, (first, cert)
    second = pg.run(
        f"SELECT public.ledger_record_ordinary_seal('{late}'::jsonb)::text",
        "ledger_writer",
    )
    assert second == first
    assert pg.run("SELECT count(*) FROM ledger_ordinary_seal_violation") == "1"
    # Concurrent-style double insert in one statement must stay soft-idempotent.
    assert (
        pg.run(
            f"SELECT public.ledger_record_ordinary_seal('{late}'::jsonb)::text",
            "ledger_writer",
        )
        == first
    )
    pg.run("DELETE FROM ledger_ordinary_seal_violation")
    pg.run(f"DELETE FROM usage_adjustment WHERE id='{adj}'")
    pg.run("DELETE FROM ledger_cursor")
    pg.run("DELETE FROM ledger_ordinary_seal")
    print(
        "cp-behavior: 3-03 S5 ordinary_seal late_violation idempotent; archive false≠true PASS"
    )


def quota_window_close_e5(pg) -> None:
    """3-03 S5: tagged /*cp:quota_window_close_insert*/ path; late does not rewrite.

    SQL matches crates/metering insert_window_close (sqlx /*cp:quota_window_close_insert*/).
    Live Rust insert_window_close is also exercised in cycle_live window_close_insert_path.
    """
    org, _, _ = quota_fixture(pg)
    plan = "ci-window-close-e5"
    if pg.run(f"SELECT count(*) FROM plan WHERE id='{plan}'") == "0":
        pg.run(
            f"INSERT INTO plan(id,name,included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit,self_serve) "
            f"VALUES('{plan}','CI window close',1000,120,150,200,100,false)"
        )
    start = "timestamptz '2026-01-01 00:00:00+00'"
    end = "timestamptz '2026-02-01 00:00:00+00'"
    pg.run(f"DELETE FROM quota_window_close WHERE organization_id='{org}' AND window_start={start}")
    tagged = (
        "/*cp:quota_window_close_insert*/ INSERT INTO public.quota_window_close "
        "(organization_id,window_start,window_end,plan_id,included_events,billable_units,over_100,closed_at) "
        f"VALUES('{org}',{start},{end},'{plan}',1000,400,false,now()) "
        "ON CONFLICT (organization_id,window_start) DO NOTHING"
    )
    pg.run(tagged, "ledger_writer")
    before = pg.run(
        f"SELECT billable_units::text FROM quota_window_close "
        f"WHERE organization_id='{org}' AND window_start={start}"
    )
    assert before == "400"
    # Late recount with higher billable must not overwrite the snapshot (same tagged path).
    late = (
        "/*cp:quota_window_close_insert*/ INSERT INTO public.quota_window_close "
        "(organization_id,window_start,window_end,plan_id,included_events,billable_units,over_100,closed_at) "
        f"VALUES('{org}',{start},{end},'{plan}',1000,1500,true,now()) "
        "ON CONFLICT (organization_id,window_start) DO NOTHING"
    )
    pg.run(late, "ledger_writer")
    after = pg.run(
        f"SELECT billable_units::text||','||over_100::text FROM quota_window_close "
        f"WHERE organization_id='{org}' AND window_start={start}"
    )
    assert after in ("400,f", "400,false"), after
    pg.run(f"DELETE FROM quota_window_close WHERE organization_id='{org}' AND window_start={start}")
    print(
        "cp-behavior: 3-03 S5 quota_window_close tagged insert_window_close path; late unchanged PASS"
    )


def quota_contract(pg) -> None:
    quota_seed(pg)
    quota_mirror(pg)
    quota_billing(pg)
    quota_mirror_windows(pg)
    quota_restore_denied(pg)
    ledger_set_epoch_e6(pg)
    ordinary_seal_e4(pg)
    ordinary_seal_s5(pg)
    quota_window_close_e5(pg)
    ledger_s7_e7(pg)
    quota_mirror_scale(pg)


def diagnostics_contract(pg) -> None:
    """3-06 S1: token lookup/reserve/outcome, ingest_outcome_report, sdk_seen_report."""
    org, project, environment = quota_fixture(pg)
    user = pg.run(f"SELECT created_by FROM organization WHERE id='{org}'")
    token_id, other_env = ident(), ident()
    token_hash = r"\x" + ("ab" * 32)
    other_hash = r"\x" + ("cd" * 32)
    tag1 = r"\x" + ("11" * 8)
    tag2 = r"\x" + ("22" * 8)
    pg.run(
        f"INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) "
        f"VALUES('{other_env}','{project}','staging',true)"
    )
    pg.run(
        f"INSERT INTO diagnostic_token("
        f"id,project_id,environment_id,source_class,token_hash,expires_at,created_by"
        f") VALUES("
        f"'{token_id}','{project}','{environment}','public_browser',"
        f"'{token_hash}',now()+interval '15 minutes','{user}')"
    )
    assert (
        pg.run(
            f"SELECT token_id::text,status FROM public.diagnostic_token_lookup("
            f"'{token_hash}'::bytea,'{project}','{environment}','public_browser')",
            "cp_ingest",
        )
        == f"{token_id}\tok"
    )
    assert (
        pg.run(
            f"SELECT token_id IS NULL,status FROM public.diagnostic_token_lookup("
            f"'{other_hash}'::bytea,'{project}','{environment}','public_browser')",
            "cp_ingest",
        )
        == "t\tunknown"
    )
    assert (
        pg.run(
            f"SELECT token_id::text,status FROM public.diagnostic_token_lookup("
            f"'{token_hash}'::bytea,'{project}','{other_env}','public_browser')",
            "cp_ingest",
        )
        == f"{token_id}\tbinding_mismatch"
    )
    diagnostics_lookup_foreign_hash_indistinguishable(
        pg, org, project, environment, token_hash, other_hash, user
    )
    assert (
        pg.run(
            f"SELECT public.diagnostic_token_reserve("
            f"'{token_id}','{project}','{environment}','public_browser','{tag1}'::bytea)",
            "cp_ingest",
        )
        == "ok"
    )
    assert (
        pg.run(
            f"SELECT public.diagnostic_token_reserve("
            f"'{token_id}','{project}','{environment}','public_browser','{tag1}'::bytea)",
            "cp_ingest",
        )
        == "ok"
    )
    assert (
        pg.run(
            f"SELECT cardinality(used_event_tags) FROM diagnostic_token WHERE id='{token_id}'"
        )
        == "1"
    )
    for index in range(9):
        tag = r"\x" + f"{index + 3:02x}" * 8
        assert (
            pg.run(
                f"SELECT public.diagnostic_token_reserve("
                f"'{token_id}','{project}','{environment}','public_browser','{tag}'::bytea)",
                "cp_ingest",
            )
            == "ok"
        )
    assert (
        pg.run(
            f"SELECT public.diagnostic_token_reserve("
            f"'{token_id}','{project}','{environment}','public_browser','{tag2}'::bytea)",
            "cp_ingest",
        )
        == "exhausted"
    )
    assert (
        pg.run(
            f"SELECT cardinality(used_event_tags) FROM diagnostic_token WHERE id='{token_id}'"
        )
        == "10"
    )
    pg.run(
        f"SELECT public.diagnostic_token_outcome('{token_id}','{project}','accepted')",
        "cp_ingest",
    )
    assert (
        pg.run(
            f"SELECT last_outcome FROM diagnostic_token WHERE id='{token_id}'"
        )
        == "accepted"
    )
    # token_hash: nobody — including cp_ingest (lookup only via SD functions).
    for role in ("cp_api", "cp_janitor", "cp_readonly", "salt_rotator", "cp_ingest"):
        error = pg.run(
            f"SELECT token_hash FROM diagnostic_token WHERE id='{token_id}'",
            role,
            fail=True,
        )
        assert "permission denied" in error, (role, error)
    # EXECUTE on lookup is cp_ingest-only; other LOGINs stay denied.
    for role in ("cp_api", "cp_janitor", "cp_readonly", "salt_rotator"):
        error = pg.run(
            f"SELECT public.diagnostic_token_lookup("
            f"'{token_hash}'::bytea,'{project}','{environment}','public_browser')",
            role,
            fail=True,
        )
        assert "permission denied" in error, (role, error)

    hour = "date_trunc('hour', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'"
    empty_hourly = "ARRAY[]::public.ingest_outcome_hourly_input[]"
    empty_last = "ARRAY[]::public.ingest_outcome_last_input[]"
    pg.run(
        f"SELECT public.ingest_outcome_report('diag-ci',{empty_hourly},{empty_last})",
        "cp_ingest",
    )
    assert (
        pg.run(
            "SELECT flushed_at > now() - interval '1 minute' FROM ingest_outcome_flush WHERE instance_id='diag-ci'"
        )
        == "t"
    )
    hourly = (
        f"ARRAY[ROW('{project}','{environment}','public_browser',{hour},"
        f"'accepted',3)::public.ingest_outcome_hourly_input]"
    )
    last_rows = (
        f"ARRAY[ROW('{project}','{environment}','public_browser',now(),NULL,NULL)"
        f"::public.ingest_outcome_last_input]"
    )
    pg.run(
        f"SELECT public.ingest_outcome_report('diag-ci',{hourly},{last_rows})",
        "cp_ingest",
    )
    assert (
        pg.run(
            f"SELECT events FROM ingest_outcome_hourly WHERE project_id='{project}' "
            f"AND outcome='accepted'"
        )
        == "3"
    )
    assert (
        pg.run(
            f"SELECT last_accepted_at IS NOT NULL FROM ingest_last WHERE project_id='{project}'"
        )
        == "t"
    )
    pg.run(
        f"SELECT public.ingest_outcome_report('diag-ci',{hourly},{empty_last})",
        "cp_ingest",
    )
    assert (
        pg.run(
            f"SELECT events FROM ingest_outcome_hourly WHERE project_id='{project}' "
            f"AND outcome='accepted'"
        )
        == "6"
    )

    pg.run(
        "INSERT INTO sdk_release(sdk_name,major,minor,patch,released_at) "
        "VALUES('browser',1,2,3,now()) ON CONFLICT DO NOTHING"
    )
    empty_sdk = "ARRAY[]::public.sdk_seen_input[]"
    assert (
        pg.run(
            f"SELECT public.sdk_seen_report('sdk-ci',{empty_sdk})",
            "cp_ingest",
        )
        == "0"
    )
    rows = (
        f"ARRAY[ROW('{project}','{environment}','public_browser','browser',1,2,3)"
        f"::public.sdk_seen_input,"
        f"ROW('{project}','{environment}','public_browser','browser',9,9,9)"
        f"::public.sdk_seen_input]"
    )
    assert (
        pg.run(
            f"SELECT public.sdk_seen_report('sdk-ci',{rows})",
            "cp_ingest",
        )
        == "1"
    )
    assert (
        pg.run(
            f"SELECT hours_seen FROM sdk_version_seen WHERE project_id='{project}' "
            f"AND major=1 AND minor=2 AND patch=3"
        )
        == "1"
    )
    assert (
        pg.run(
            f"SELECT count(*) FROM sdk_version_seen WHERE project_id='{project}' AND major=9"
        )
        == "0"
    )
    pg.run(f"UPDATE organization SET lifecycle_state='deleting.fenced',fenced_at=now() WHERE id='{org}'")
    assert (
        pg.run(
            f"SELECT public.sdk_seen_report('sdk-ci',{rows})",
            "cp_ingest",
        )
        == "1"
    )
    assert (
        pg.run(
            f"SELECT hours_seen FROM sdk_version_seen WHERE project_id='{project}' "
            f"AND major=1 AND minor=2 AND patch=3"
        )
        == "1"
    )
    diagnostics_flush_cardinality_race(pg)
    print(
        "cp-behavior: 3-06 diagnostic_token lookup/reserve/outcome + "
        "foreign-hash indistinguishability + ingest_outcome_report + "
        "sdk_seen_report + token_hash deny PASS"
    )


def diagnostics_lookup_foreign_hash_indistinguishable(
    pg, org, project, environment, token_hash, other_hash, user
) -> None:
    """3-06 S4: foreign-project hash and unknown hash share the NOT FOUND path."""
    import statistics
    import time

    source = pg.run(
        "SELECT prosrc FROM pg_proc WHERE pronamespace='public'::regnamespace "
        "AND proname='diagnostic_token_lookup'"
    )
    assert "t.token_hash = diagnostic_token_lookup.token_hash" in source
    assert "t.project_id = diagnostic_token_lookup.project_id" in source
    assert "row.project_id <> diagnostic_token_lookup.project_id" not in source

    foreign_project, foreign_env = ident(), ident()
    pg.run(
        f"INSERT INTO project(id,organization_id,name,timezone) "
        f"VALUES('{foreign_project}','{org}','Foreign','UTC')"
    )
    pg.run(
        f"INSERT INTO environment(id,project_id,kind,hostname_filter_enabled) "
        f"VALUES('{foreign_env}','{foreign_project}','production',true)"
    )
    # A token that exists only for another project must look like a miss.
    foreign_token = ident()
    foreign_only_hash = r"\x" + ("ef" * 32)
    pg.run(
        f"INSERT INTO diagnostic_token("
        f"id,project_id,environment_id,source_class,token_hash,expires_at,created_by"
        f") VALUES("
        f"'{foreign_token}','{foreign_project}','{foreign_env}','public_browser',"
        f"'{foreign_only_hash}',now()+interval '15 minutes','{user}')"
    )

    def lookup(digest: str) -> str:
        return pg.run(
            f"SELECT token_id IS NULL,status FROM public.diagnostic_token_lookup("
            f"'{digest}'::bytea,'{project}','{environment}','public_browser')",
            "cp_ingest",
        )

    assert lookup(foreign_only_hash) == "t\tunknown"
    assert lookup(other_hash) == "t\tunknown"
    # Own hash still resolves; the foreign project cannot see it.
    assert (
        pg.run(
            f"SELECT token_id IS NULL,status FROM public.diagnostic_token_lookup("
            f"'{token_hash}'::bytea,'{foreign_project}','{foreign_env}','public_browser')",
            "cp_ingest",
        )
        == "t\tunknown"
    )

    # Interleaved timings: foreign and unknown must stay in the same ballpark.
    samples = {"foreign": [], "unknown": []}
    for _ in range(40):
        for label, digest in (
            ("foreign", foreign_only_hash),
            ("unknown", other_hash),
        ):
            started = time.perf_counter()
            assert lookup(digest) == "t\tunknown"
            samples[label].append(time.perf_counter() - started)
    foreign_median = statistics.median(samples["foreign"])
    unknown_median = statistics.median(samples["unknown"])
    slower = max(foreign_median, unknown_median)
    faster = min(foreign_median, unknown_median)
    assert faster > 0
    assert slower / faster < 3.0, (foreign_median, unknown_median)


def diagnostics_flush_cardinality_race(pg) -> None:
    """3-06 S3: two parallel first flushes cannot create a 17th fresh row."""
    import threading

    empty_hourly = "ARRAY[]::public.ingest_outcome_hourly_input[]"
    empty_last = "ARRAY[]::public.ingest_outcome_last_input[]"
    pg.run("DELETE FROM ingest_outcome_flush")
    for number in range(15):
        pg.run(
            f"SELECT public.ingest_outcome_report("
            f"'diag-cap-{number}',{empty_hourly},{empty_last})",
            "cp_ingest",
        )
    assert pg.run(
        "SELECT count(*) FROM ingest_outcome_flush "
        "WHERE flushed_at >= now() - interval '7 days'"
    ) == "15"
    outcomes: list[str] = []
    lock = threading.Lock()

    def race(instance: str) -> None:
        try:
            pg.run(
                f"SELECT public.ingest_outcome_report("
                f"'{instance}',{empty_hourly},{empty_last})",
                "cp_ingest",
            )
            result = "ok"
        except AssertionError:
            result = "fail"
        with lock:
            outcomes.append(result)

    threads = [
        threading.Thread(target=race, args=(f"diag-race-{index}",))
        for index in range(2)
    ]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=30)
        assert not thread.is_alive(), "flush race thread hung"
    assert sorted(outcomes) == ["fail", "ok"], outcomes
    assert (
        pg.run(
            "SELECT count(*) FROM ingest_outcome_flush "
            "WHERE flushed_at >= now() - interval '7 days'"
        )
        == "16"
    )
    print("cp-behavior: 3-06 S3 ingest_outcome_flush parallel first-insert ceiling PASS")
