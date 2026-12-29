#!/usr/bin/env python3
"""Live checks for the stage 1 major-closure chains restored in 1-10 (F-4).

Each check states the original finding it proves. Only use against
scripts/dev/live_stack.py's disposable owned stack: the module registers one
user (one registration mail), seeds three more through SQL, spends seven real
password attempts and schedules/cancels one organization deletion. Every
data-definition probe runs inside BEGIN … ROLLBACK and leaves no rows.

`run(stack, evidence, support)` follows the scenarios.py calling convention;
`main()` runs the module alone on a fresh stack (its password budget does not
fit after run.py's fixture, which already spends six of the ten attempts).
"""
from __future__ import annotations

import argparse
import json
import re
import runpy
import ssl
import subprocess
import time
import uuid
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
STUB_MARKER = "function implementation is not available in this stage"
INGEST_HOST = "ingest.metrilark.localhost"
LOCAL_HSTS = "max-age=0"
WRONG_PASSWORD = "chain-wrong-password-never-valid"
FAILURE_POLL_TIMEOUT = 10.0
FAILURE_POLL_INTERVAL = 0.05
# failures.rs starts its five-second deadline before spawn, including scheduling
# and pool acquisition. After 5.1 s no new write should start, but a COMMIT
# already sent to PostgreSQL can finish after SQLx cancels its client wait.
FAILURE_STABILITY_WINDOW = 5.1

# Final body of every control-plane function and the ticket whose migration
# owns it (data-model «Владельцы миграций по тикетам», finding G1).
READY_BODIES = {
    "deletion_registry_insert": "1-03",
    "registration_request_expire": "1-03",
    "notification_outbox_terminal_guard": "1-03",
    "property_key_deleted_guard": "1-03",
    "membership_owner_serialize": "1-03",
    "membership_owner_check": "1-03",
    "lifecycle_apply": "1-05",
    "lifecycle_schedule": "1-05",
    "lifecycle_cancel": "1-05",
    "lifecycle_cancel_failed": "1-05",
    "account_delete_request": "1-05",
    "account_delete_core": "1-05",
    "account_delete_guard": "1-05",
    "lifecycle_schedule_effects": "1-05",
    "lifecycle_cancel_effects": "1-05",
    "property_keys_delete_request": "1-06",
}
FUTURE_STUBS: dict[str, str] = {}
# Stage-1 entry points whose fail-closed stub a later stage replaced: the
# migration that carries the ready body and its ticket.
LATER_BODIES = {
    "backend_key_touch": ("202611240001", "2-29"),
    "lifecycle_subscription_resumed": ("202612100002", "4-04"),
    "export_open": ("202612160001", "4-06"),
    "lifecycle_fence": ("202612160003", "4-06"),
    "lifecycle_cancel_from_copy": ("202612160003", "4-06"),
    "lifecycle_cancel_operator": ("202612160004", "4-06"),
    "lifecycle_fence_break_glass": ("202612160004", "4-06"),
    "lifecycle_advance": ("202612160005", "4-06"),
    "salt_restore_check": ("202612160009", "4-07"),
    "export_keys_shred": ("202612160009", "4-07"),
    "account_delete_reapply": ("202612160009", "4-07"),
    "restore_notify": ("202612160009", "4-07"),
    "deletion_registry_restore": ("202612160010", "4-07"),
    "lifecycle_reconcile_apply": ("202612160010", "4-07"),
}
# 1-06 migration 0010 re-created these 1-05 bodies to fix the 1-05 deadlock
# (backlog 1-06 «Итог»: «0010 — закрывает deadlock 1-05»).
DOCUMENTED_REWRITES = {"lifecycle_schedule": "0010", "lifecycle_schedule_effects": "0010", "account_delete_core": "0010"}
# Ready stage-1 bodies a later ticket re-created on top of the owner's body
# (4-04 S4: the system timer refuses an organization with a live subscription).
LATER_REWRITES = {"lifecycle_schedule": ("202612100002", "4-04"),
                  "property_keys_delete_request": ("202612160012", "4-06"),
                  "membership_owner_check": ("202612190003", "R-10"),
                  "account_delete_core": ("202612300001", "ADR-0014")}
PSQL_TAGS = re.compile(r"^(BEGIN|ROLLBACK|COMMIT|SAVEPOINT|RELEASE|SET|UPDATE \d+|INSERT \d+ \d+|DELETE \d+)$")


def rows(output: str) -> list[list[str]]:
    """psql -At output without command tags; one list of fields per row."""
    return [line.split("|") for line in output.splitlines() if line and not PSQL_TAGS.match(line)]


def quoted(values: list[str] | set[str]) -> str:
    return ",".join(f"'{value}'" for value in sorted(values))


def function_ownership(stack: Any) -> str:
    """G1: final live bodies match the owner table; future entry points stay fail-closed."""
    names = set(READY_BODIES) | set(FUTURE_STUBS) | set(LATER_BODIES)
    found = rows(stack.sql(f"""SELECT p.proname, p.prosrc LIKE '%{STUB_MARKER}%', pg_get_userbyid(p.proowner)
      FROM pg_proc p JOIN pg_namespace n ON n.oid=p.pronamespace
      WHERE n.nspname='public' AND p.proname IN ({quoted(names)}) ORDER BY 1;"""))
    seen = {name: (stub == "t", owner) for name, stub, owner in found}
    assert set(seen) == names and len(found) == len(names), f"function inventory differs: missing={sorted(names - set(seen))}"
    assert all(owner == "cp_owner" for _, owner in seen.values()), "every entry point keeps cp_owner (1-03 ACL/session_user path)"
    ready_stubs = sorted(name for name in set(READY_BODIES) | set(LATER_BODIES) if seen[name][0])
    future_ready = sorted(name for name in FUTURE_STUBS if not seen[name][0])
    assert not ready_stubs, f"owners left fail-closed stubs: {ready_stubs}"
    assert not future_ready, f"future-owner functions have ready bodies too early: {future_ready}"
    table_owner = stack.sql("SELECT pg_get_userbyid(relowner) FROM pg_class WHERE oid='public.email_suppression'::regclass;")
    assert table_owner == "cp_owner", "1-04 suppression table exists under cp_owner"
    return (f"{len(READY_BODIES)} owner-ready bodies, {len(LATER_BODIES)} ready since a later stage, "
            f"{len(FUTURE_STUBS)} future stubs fail-closed, all owned by cp_owner; email_suppression present")


def seed_user(stack: Any, support: dict[str, Any], source: Any, label: str, tag: str, streak: int = 0) -> tuple[Any, str]:
    """A user with the source's password hash, without a registration mail."""
    client = support["Client"](stack)
    client.email = f"chain-{label}-{tag}@example.test"
    source_id = support["fixture_uuid"](source.user_id)
    user = stack.sql(f"""WITH new_user AS (
      INSERT INTO public."user"(email,email_canonical,failed_streak) VALUES ('{client.email}','{client.email}',{streak}) RETURNING id
    ), new_password AS (
      INSERT INTO public.authenticator(user_id,kind,secret,pepper_kid)
      SELECT n.id,a.kind,a.secret,a.pepper_kid FROM new_user n CROSS JOIN public.authenticator a
      WHERE a.user_id='{source_id}' AND a.kind='password' RETURNING user_id
    ) SELECT user_id FROM new_password;""")
    assert re.fullmatch(r"[0-9a-f-]{36}", user), f"seeded {label} user"
    return client, user


def make_fixture(stack: Any, support: dict[str, Any]) -> dict[str, Any]:
    tag = str(time.time_ns())
    owner = support["person"](stack, "chain-owner", tag)
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": f"Gate org A {tag}"})["id"]
    support["REDACTOR"].remember_fixture_markers([f"Gate org A {tag}", f"Gate project A {tag}", f"Gate key A {tag}"])
    return {"tag": tag, "owner": owner, "org": org, "org_uuid": support["fixture_uuid"](org),
            "owner_uuid": support["fixture_uuid"](owner.user_id), "base": f"/api/v1/orgs/{org}"}


def deletion_needs_stepup(stack: Any, fixture: dict[str, Any], support: dict[str, Any]) -> str:
    """G-18 (owner takeover → deletion): a session without fresh step-up cannot schedule deletion."""
    owner = fixture["owner"]
    response = owner.send("POST", fixture["base"] + "/deletion")
    support["assert_equal"](response.status, 403, "requestOrganizationDeletion without step-up")
    support["assert_equal"](support["code"](response), "reauth_required", "step-up error code")
    state = stack.sql(f"SELECT lifecycle_state FROM public.organization WHERE id='{fixture['org_uuid']}';")
    support["assert_equal"](state, "active", "organization untouched by refused deletion")
    jobs = stack.sql(f"SELECT count(*) FROM public.deletion_job WHERE organization_id='{fixture['org_uuid']}';")
    support["assert_equal"](jobs, "0", "no deletion job from refused request")
    return "fresh registration session (reauth_at epoch) → 403 reauth_required; organization active, no deletion_job"


def dashboard_headers(stack: Any, support: dict[str, Any]) -> str:
    """G-18 (XSS row): nonce CSP, frame denial and HSTS reach the browser through Caddy."""
    nonces = []
    for _ in range(2):
        response = support["next_response"](support["Client"](stack), "/login", {"Accept": "text/html"})
        support["assert_equal"](response.status, 200, "public login page")
        policies = support["headers_all"](response, "content-security-policy")
        assert len(policies) == 1, "exactly one CSP header on the HTML page"
        directives = {part.strip().split(" ", 1)[0]: part.strip() for part in policies[0].split(";") if part.strip()}
        for name, value in {"default-src": "default-src 'none'", "object-src": "object-src 'none'",
                            "base-uri": "base-uri 'none'", "frame-ancestors": "frame-ancestors 'none'"}.items():
            support["assert_equal"](directives.get(name), value, f"CSP {name}")
        script = directives.get("script-src", "")
        nonce = re.search(r"'nonce-([A-Za-z0-9+/=]{20,})'", script)
        assert nonce and "'strict-dynamic'" in script and "'unsafe-inline'" not in script and "'unsafe-eval'" not in script, "script-src nonce + strict-dynamic, no unsafe"
        nonces.append(nonce.group(1))
        support["assert_equal"](support["headers_all"](response, "x-frame-options"), ("DENY",), "X-Frame-Options")
        support["assert_equal"](support["headers_all"](response, "strict-transport-security"), (LOCAL_HSTS,), "local-mode HSTS")
    assert nonces[0] != nonces[1], "CSP nonce differs per request"
    return "two /login responses: default/object/base/frame-ancestors 'none', script-src nonce+strict-dynamic, distinct nonces, XFO DENY, HSTS max-age=0 (local)"


def key_anonymization(stack: Any, fixture: dict[str, Any], support: dict[str, Any]) -> str:
    """N3-10/N-20: the stage 1 schema lets 4-06 purge clear name/created_by while the key row stays revoked."""
    key = fixture["key_uuid"]
    nullable = stack.sql("""SELECT string_agg(column_name||'='||is_nullable, ',' ORDER BY column_name) FROM information_schema.columns
      WHERE table_schema='public' AND table_name='backend_key' AND column_name IN ('name','created_by');""")
    support["assert_equal"](nullable, "created_by=YES,name=YES", "backend_key name/created_by nullable")
    public_columns = stack.sql("""SELECT count(*) FROM information_schema.columns WHERE table_schema='public'
      AND table_name='public_identifier' AND column_name IN ('name','created_by');""")
    support["assert_equal"](public_columns, "0", "public_identifier keeps neither name nor author")
    probe = rows(stack.sql(f"""BEGIN;
      WITH purged AS (UPDATE public.backend_key SET name=NULL, created_by=NULL, revoked_at=now(), revoke_reason='project_deletion'
        WHERE id='{key}' RETURNING name IS NULL, created_by IS NULL, secret_hash IS NOT NULL, display_suffix IS NOT NULL, revoked_at IS NOT NULL)
      SELECT * FROM purged;
      ROLLBACK;"""))
    support["assert_equal"](probe, [["t", "t", "t", "t", "t"]], "anonymized revoked key row satisfies every constraint")
    restored = stack.sql(f"SELECT name IS NOT NULL AND created_by IS NOT NULL AND revoked_at IS NULL FROM public.backend_key WHERE id='{key}';")
    support["assert_equal"](restored, "t", "probe rolled back")
    # 4-06 S3 activated the purge role: column UPDATE of the anonymized fields only.
    runner = stack.sql("""SELECT rolcanlogin::text||','||has_table_privilege('cp_deletion_runner','public.backend_key','UPDATE')::text
      ||','||has_column_privilege('cp_deletion_runner','public.backend_key','name','UPDATE')::text
      ||','||has_column_privilege('cp_deletion_runner','public.backend_key','created_by','UPDATE')::text
      ||','||has_column_privilege('cp_deletion_runner','public.backend_key','secret_hash','SELECT')::text
      FROM pg_roles WHERE rolname='cp_deletion_runner';""")
    support["assert_equal"](runner, "true,false,true,true,false", "purge role: LOGIN, U(name, created_by) only, no secret_hash read")
    return "name/created_by nullable; revoked row with both NULL keeps hash/suffix (rolled back); public_identifier has no such columns; cp_deletion_runner U(name, created_by) without a general UPDATE"


def deleted_letter_recipients(stack: Any, fixture: dict[str, Any], support: dict[str, Any]) -> str:
    """N3-14: deletion letters address users by user_id, independent of memberships; stage 1 does not snapshot early."""
    owner, org = fixture["owner"], fixture["org_uuid"]
    owner.seed_stepup()
    result = owner.request("POST", fixture["base"] + "/deletion", 202, "requestOrganizationDeletion")
    support["assert_equal"](result["state"], "deleting.scheduled", "organization scheduled")
    job = rows(stack.sql(f"""SELECT id, (notify_user_ids IS NULL)::text, (target_name IS NULL)::text,
      (purge_after >= requested_at + interval '7 days' - interval '1 minute')::text
      FROM public.deletion_job WHERE kind='organization' AND organization_id='{org}' AND state='deleting.scheduled';"""))
    assert len(job) == 1, "exactly one scheduled organization job"
    job_id, no_recipients, no_name, window = job[0]
    support["assert_equal"]((no_recipients, no_name, window), ("true", "true", "true"), "no recipient snapshot before the 4-06 fence; 7-day window")
    letters = stack.sql(f"""SELECT count(*) FILTER (WHERE user_id='{fixture['owner_uuid']}' AND recipient IS NULL)::text||','||count(*)::text
      FROM public.notification_outbox WHERE organization_id='{org}' AND kind='organization.deletion_scheduled';""")
    support["assert_equal"](letters, "1,1", "scheduled letter keyed by owner user_id without stored address")
    outsider = fixture["outsider_uuid"]
    membership = stack.sql(f"SELECT count(*) FROM public.membership WHERE user_id='{outsider}';")
    support["assert_equal"](membership, "0", "probe recipient has no membership")
    baseline = stack.sql(f"SELECT count(*) FROM public.notification_outbox WHERE deletion_job_id='{job_id}';")
    probe = rows(stack.sql(f"""BEGIN;
      UPDATE public.deletion_job SET notify_user_ids=ARRAY['{outsider}'::uuid], target_name='chain probe' WHERE id='{job_id}';
      INSERT INTO public.notification_outbox(kind,user_id,organization_id,deletion_job_id,recipient_limit_hmac)
        VALUES ('organization.deleted','{outsider}','{org}','{job_id}',decode(repeat('00',32),'hex'));
      SELECT (SELECT count(*) FROM public.notification_outbox WHERE deletion_job_id='{job_id}' AND user_id='{outsider}' AND recipient IS NULL)::text;
      ROLLBACK;"""))
    support["assert_equal"](probe, [["1"]], "deleted-letter row for a non-member user_id is valid DDL")
    try:
        stack.sql(f"""BEGIN;
          INSERT INTO public.notification_outbox(kind,user_id,organization_id,deletion_job_id,recipient,recipient_limit_hmac)
            VALUES ('organization.deleted','{outsider}','{org}','{job_id}','chain-probe@example.test',decode(repeat('00',32),'hex'));
          ROLLBACK;""")
    except subprocess.CalledProcessError as error:
        assert "notification_outbox" in (error.stderr or "") and "check" in (error.stderr or "").lower(), "stored address refused by CHECK"
    else:
        raise AssertionError("organization.deleted row with a stored address was accepted")
    left = stack.sql(f"SELECT count(*) FROM public.notification_outbox WHERE deletion_job_id='{job_id}';")
    support["assert_equal"](left, baseline, "probes rolled back")
    return "scheduled job: notify_user_ids/target_name NULL, purge_after = +7 d; scheduled letter by user_id, recipient NULL; non-member user_id deleted-letter row valid, stored address refused (both rolled back)"


def cancel_without_stepup(stack: Any, fixture: dict[str, Any], support: dict[str, Any]) -> str:
    """G-18: cancellation is a protective action and needs no step-up (threat model row «Захват аккаунта owner»)."""
    owner = fixture["owner"]
    # SEEDED staleness equal to a brand-new session (reauth_at epoch).
    stack.sql(f"UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE user_id='{fixture['owner_uuid']}' AND revoked_at IS NULL;")
    result = owner.request("DELETE", fixture["base"] + "/deletion", 200, "cancelOrganizationDeletion")
    support["assert_equal"](result["state"], "active", "cancel returns active")
    state = stack.sql(f"SELECT lifecycle_state FROM public.organization WHERE id='{fixture['org_uuid']}';")
    support["assert_equal"](state, "active", "organization active again")
    return "stale-session DELETE …/deletion → 200 active"


def login(client: Any, email: str, password: str, expected: int) -> Any:
    """Counts against Stack.password_attempts like every fixture login."""
    return client.request("POST", "/api/auth/login", expected, "login", {"email": email, "password": password}, authenticated=False)


def count_state_text(value: Any) -> str:
    """Diagnostics admit only counts/states, never a security-events payload."""
    if isinstance(value, (tuple, list)):
        return "[" + ", ".join(count_state_text(item) for item in value) + "]"
    if isinstance(value, (int, bool)):
        return str(value)
    if isinstance(value, str) and re.fullmatch(r"(?:true|false|[0-9]+)(?:,(?:true|false|[0-9]+))*", value):
        return value
    return "<invalid count/state>"


def await_count_state(label: str, observe: Any, expected: Any, *, stable: bool = False) -> None:
    """Await a background result, or reject any change throughout its write deadline."""
    window = FAILURE_STABILITY_WINDOW if stable else FAILURE_POLL_TIMEOUT
    deadline = time.monotonic() + window
    while True:
        actual = observe()
        remaining = deadline - time.monotonic()
        if stable and remaining <= 0 and actual == expected:
            # A multi-query sample can straddle the deadline. Start one complete
            # final sample after it, so an early component cannot hide a late write.
            actual = observe()
        if stable and actual != expected:
            raise AssertionError(f"{label}: stability violation; expected {count_state_text(expected)}; last observed {count_state_text(actual)}")
        if (not stable and actual == expected) or (stable and remaining <= 0):
            return
        if remaining <= 0:
            raise AssertionError(f"{label}: timeout after {window:g}s; expected {count_state_text(expected)}; last observed {count_state_text(actual)}")
        # Observe again after the final sleep too: a late forbidden write fails,
        # rather than passing on an early matching sample or resetting the window.
        time.sleep(min(FAILURE_POLL_INTERVAL, remaining))


def await_failure_backends(stack: Any) -> None:
    """Drain in-flight cp_api work after its scheduling deadline, before final counts."""
    try:
        visible = stack.sql("""SELECT (rolsuper OR pg_has_role(current_user, 'pg_read_all_stats', 'USAGE'))::text
          FROM pg_roles WHERE rolname=current_user;""")
    except (subprocess.SubprocessError, OSError):
        raise AssertionError("G-17 backend barrier: statistics capability check failed") from None
    if visible != "true":
        raise AssertionError("G-17 backend barrier: statistics visibility requires superuser or pg_read_all_stats")

    def non_idle_count() -> str:
        try:
            # Stack.sql uses a new psql session per call: each poll gets fresh
            # statistics. NULL/unknown/transaction/aborted states are not idle.
            count = stack.sql("""SELECT count(*) FILTER (WHERE state IS DISTINCT FROM 'idle')
              FROM pg_stat_activity WHERE datname=current_database() AND usename='cp_api'
              AND pid<>pg_backend_pid();""")
        except (subprocess.SubprocessError, OSError):
            raise AssertionError("G-17 backend barrier: non-idle count query failed") from None
        if not isinstance(count, str) or not re.fullmatch(r"[0-9]+", count):
            raise AssertionError("G-17 backend barrier: invalid non-idle count")
        return count

    await_count_state("G-17 backend barrier non-idle count", non_idle_count, "0")


def seeded_thousandth_failure(stack: Any, client: Any, user: str, support: dict[str, Any]) -> None:
    """SEEDED 999 historical failures + one real HTTP failure; never 1000 HTTP requests."""
    stack.sql(f"""UPDATE public.account_event SET count=999 WHERE user_id='{user}'
      AND action='login.failed' AND hour_utc=date_trunc('hour',now());""")
    login(client, client.email, WRONG_PASSWORD, 401)
    await_count_state("SEEDED 999 + HTTP failure", lambda: stack.sql(f"""SELECT count(*)::text||','||sum(count)::text FROM public.account_event
      WHERE user_id='{user}' AND action='login.failed';"""), "1,1000")


def failed_login_audit(stack: Any, fixture: dict[str, Any], support: dict[str, Any]) -> str:
    """G-17: failures aggregate per hour, stop at the 100-failure disable, never reach organization audit."""
    owner, org = fixture["owner"], fixture["org_uuid"]
    member, member_id = seed_user(stack, support, owner, "member", fixture["tag"])
    disabled, disabled_id = seed_user(stack, support, owner, "streak", fixture["tag"], streak=99)
    for user in (member_id, disabled_id):
        stack.sql(f"INSERT INTO public.membership(organization_id,user_id,role) VALUES ('{org}','{user}','viewer');")
    audit_path = fixture["base"] + "/audit?limit=100"
    audit_before = owner.request("GET", audit_path, 200, "listAuditEvents")
    audit_rows_before = stack.sql("SELECT count(*) FROM public.audit_event;")
    login(member, member.email, support["PASSWORD"], 200)
    anonymous = support["Client"](stack)
    first = login(anonymous, member.email, WRONG_PASSWORD, 401)
    login(anonymous, member.email, WRONG_PASSWORD, 401)
    def security_counts() -> tuple[list[Any], bool]:
        events = member.request("GET", "/api/me/security-events?limit=100", 200, "listMySecurityEvents")["items"]
        return ([event.get("count") for event in events if event["kind"] == "login.failed"],
                any(event["kind"] == "login.succeeded" for event in events))
    await_count_state("own security-events failure aggregate", security_counts, ([2], True))
    support["assert_equal"](owner.request("GET", audit_path, 200, "listAuditEvents"), audit_before, "owner audit unchanged by member logins")
    await_count_state("one aggregated failure row", lambda: stack.sql(f"SELECT count(*)::text||','||sum(count)::text FROM public.account_event WHERE user_id='{member_id}' AND action='login.failed';"), "1,2")
    seeded_thousandth_failure(stack, member, member_id, support)
    hundredth = login(anonymous, disabled.email, WRONG_PASSWORD, 401)
    await_count_state("100th failure disables the password", lambda: stack.sql(f"""SELECT (a.disabled_at IS NOT NULL)::text||','||u.failed_streak::text FROM public.authenticator a
      JOIN public."user" u ON u.id=a.user_id WHERE a.user_id='{disabled_id}' AND a.kind='password';"""), "true,100")
    def disabled_effects() -> tuple[str, str]:
        return (stack.sql(f"""SELECT count(*)::text||','||coalesce(sum(count),0)::text FROM public.account_event
          WHERE user_id='{disabled_id}' AND action='login.failed';"""),
                stack.sql(f"SELECT count(*) FROM public.notification_outbox WHERE user_id='{disabled_id}' AND kind='password.disabled';"))
    await_count_state("100th failure row and one disabled notice", disabled_effects, ("1,1", "1"))
    after = login(anonymous, disabled.email, WRONG_PASSWORD, 401)
    unknown_before = stack.sql("SELECT count(*)::text||','||coalesce(sum(count),0)::text FROM public.account_event;")
    unknown = login(anonymous, f"chain-unknown-{fixture['tag']}@example.test", WRONG_PASSWORD, 401)
    def negative_counts() -> tuple[str, str, str, str]:
        return (*disabled_effects(), stack.sql("SELECT count(*)::text||','||coalesce(sum(count),0)::text FROM public.account_event;"),
                stack.sql("SELECT count(*) FROM public.audit_event;"))
    expected = ("1,1", "1", unknown_before, audit_rows_before)
    # Both negative requests have returned. Observe beyond the product deadline;
    # a single immediate read could miss their forbidden background effects.
    await_count_state("disabled/unknown failures write nothing; one notice; no organization audit",
                      negative_counts, expected, stable=True)
    # Cancelling SQLx's tx.commit().await does not cancel an already sent COMMIT.
    # Wait for PostgreSQL backends to become idle, then reread the entire tuple
    # so a commit that finishes after the stability window cannot produce PASS.
    await_failure_backends(stack)
    actual = negative_counts()
    assert actual == expected, f"G-17 final counts: expected {count_state_text(expected)}; last observed {count_state_text(actual)}"
    support["assert_equal"]({first["code"], hundredth["code"], after["code"], unknown["code"]}, {first["code"]}, "one 401 code for every failure")
    support["assert_equal"](stack.sql("SELECT count(*) FROM public.audit_event;"), audit_rows_before, "no organization audit row from any login")
    return "member: 2 HTTP failures → 1 row count 2 visible only in own security-events; SEEDED count 999 + one actual HTTP failure → 1 row count 1000 (not 1000 HTTP requests); streak 99 + 1 failure → disabled, 101st writes nothing, 1 notice; unknown address → 0 rows; org audit unchanged"


def preflight(stack: Any, support: dict[str, Any], headers: dict[str, str]) -> tuple[int, dict[str, list[str]], bytes]:
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE  # Fixture Caddy internal CA, loopback only.
    connection = support["LIVE"]["LoopbackTLS"](INGEST_HOST, stack.base.port, timeout=10, context=context)
    try:
        connection.request("OPTIONS", "/v1/events", headers=headers)
        response = connection.getresponse()
        body = response.read()
        received: dict[str, list[str]] = {}
        for key, value in response.getheaders():
            received.setdefault(key.lower(), []).append(value)
        return response.status, received, body
    finally:
        connection.close()


def ingest_preflight(stack: Any, support: dict[str, Any]) -> str:
    """G-19: the ingest preflight never allows credentials, whatever the browser sends."""
    origin = f"https://chain-{uuid.uuid4().hex}.example"
    cases = [
        {"Origin": origin, "Access-Control-Request-Method": "POST",
         "Access-Control-Request-Headers": "content-type, x-metrilark-project", "Cookie": "mlk_probe=1"},
        {"Origin": "null", "Access-Control-Request-Method": "POST", "Access-Control-Request-Headers": "content-type"},
    ]
    for headers in cases:
        status, received, body = preflight(stack, support, headers)
        support["assert_equal"]((status, body), (204, b""), "preflight 204 without body")
        assert "access-control-allow-credentials" not in received, f"preflight allows credentials: {received.get('access-control-allow-credentials')}"
        assert "set-cookie" not in received and "vary" not in received, "preflight sets no cookie and no Vary"
        support["assert_equal"](received.get("access-control-allow-origin"), ["*"], "wildcard origin, never echoed")
        support["assert_equal"](received.get("access-control-allow-methods"), ["POST"], "methods")
        support["assert_equal"](received.get("access-control-allow-headers"), ["Content-Type, X-Metrilark-Project"], "headers")
        support["assert_equal"](received.get("access-control-max-age"), ["7200"], "Max-Age")
        assert origin not in json.dumps(received), "Origin not echoed"
    return "OPTIONS /v1/events with credentials hint and with Origin null: 204, ACAO *, no Access-Control-Allow-Credentials/Set-Cookie/Vary"


def run(stack: Any, evidence: Any, support: dict[str, Any]) -> None:
    def check(scenario: str, expected: str, action: Any, where: str, repro: str) -> None:
        evidence.check(f"chain.{scenario}", expected, action, where, repro)

    check("G1.function-owners", "owner-ready bodies vs future fail-closed stubs match the owner table",
          lambda: function_ownership(stack), "pg_proc; data-model «Владельцы миграций по тикетам»", "SELECT prosrc marker per function")
    check("G-19.ingest-preflight", "no Access-Control-Allow-Credentials on any preflight",
          lambda: ingest_preflight(stack, support), "config/caddy/Caddyfile @preflight; ADR-0010", "OPTIONS https://ingest…/v1/events")
    check("G-18.dashboard-headers", "nonce CSP, XFO DENY and HSTS on HTML",
          lambda: dashboard_headers(stack, support), "frontend/src/lib/security/csp.ts; Caddyfile app_headers", "GET /login twice")
    fixture = make_fixture(stack, support)
    check("G-18.deletion-step-up", "403 reauth_required without fresh step-up",
          lambda: deletion_needs_stepup(stack, fixture, support), "requestOrganizationDeletion x-step-up", "new session → POST …/deletion")
    owner = fixture["owner"]
    owner.seed_stepup()
    project = owner.request("POST", fixture["base"] + "/projects", 201, "createProject",
                            {"name": f"Gate project A {fixture['tag']}", "timezone": "UTC"})["id"]
    key = owner.request("POST", f"{fixture['base']}/projects/{project}/keys", 201, "createBackendKey",
                        {"name": f"Gate key A {fixture['tag']}", "environment": "production"})["key"]["id"]
    fixture["key_uuid"] = support["fixture_uuid"](key)
    fixture["outsider_uuid"] = seed_user(stack, support, owner, "outsider", fixture["tag"])[1]
    check("N3-10.key-anonymization", "revoked key row can lose name/created_by; purge role closed",
          lambda: key_anonymization(stack, fixture, support), "backend_key DDL; 4-06 control_plane_purge", "BEGIN; UPDATE … name=NULL; ROLLBACK")
    check("N3-14.deleted-letter-recipients", "user_id-keyed deletion letters without memberships; no early snapshot",
          lambda: deleted_letter_recipients(stack, fixture, support), "deletion_job.notify_user_ids; notification_outbox", "POST …/deletion; BEGIN; INSERT organization.deleted; ROLLBACK")
    check("G-18.cancel-without-step-up", "cancel needs no step-up",
          lambda: cancel_without_stepup(stack, fixture, support), "cancelOrganizationDeletion", "stale session → DELETE …/deletion")
    check("G-17.failed-login-audit", "hourly aggregate, disable at 100, nothing after, invisible to org audit",
          lambda: failed_login_audit(stack, fixture, support), "account_event; ADR-0003 «Проверка» «Аудит»", "member/streak/unknown wrong-password logins")


def setup_failed(message: str) -> None:
    raise RuntimeError(message)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state-dir", type=Path)
    parser.add_argument("--output-dir", type=Path)
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()
    if args.list:
        print(json.dumps({"checks": ["G1.function-owners", "G-19.ingest-preflight", "G-18.dashboard-headers",
              "G-18.deletion-step-up", "N3-10.key-anonymization", "N3-14.deleted-letter-recipients",
              "G-18.cancel-without-step-up", "G-17.failed-login-audit"],
              "password_attempts": 7, "registration_mails": 1, "fresh_stack_required": True}))
        return 0
    if not args.state_dir or not args.output_dir:
        parser.error("--state-dir and --output-dir are required for execution")
    support = runpy.run_path(str(HERE / "support.py"))
    evidence = support["Evidence"]()
    evidence.begin()
    try:
        run(support["Stack"](args.state_dir), evidence, support)
    except Exception as error:  # Setup failure invalidates the remaining chains; it is recorded, not hidden.
        message = f"{type(error).__name__}: {error}"
        evidence.check("chain.setup", "owned live-stack chain fixture available", lambda: setup_failed(message),
                       "tests/stage1_gate/chains.py", "live_stack up, then chains.py --state-dir", candidate="harness-or-environment")
    return evidence.write(args.output_dir, {"deferred": []})


if __name__ == "__main__":
    raise SystemExit(main())
