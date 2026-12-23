"""Revocation, SSR/session boundaries and live control-plane lookup probes."""
from __future__ import annotations

import json
import re
import runpy
from pathlib import Path
import time
import urllib.parse
from typing import Any

LIFECYCLE = runpy.run_path(str(Path(__file__).with_name("lifecycle.py")))

# Effective cp_ingest grants after 2-02 (docs/backlog/stage-2.md#2-02-ingestion-api
# «Права ролей») plus the intentional quota appendices: SELECT (window_credit) on
# organization_plan_view (202611300001_quota_billing) and EXECUTE on quota_seed /
# quota_state_upsert / quota_anomaly_report (202611300003_quota_functions).
# LOGIN, schema USAGE, column reads of the ingest views and key tables, visitor
# salt, and nothing else at table/sequence scope.
CP_INGEST_GRANTS = {
    "login": True,
    "memberships": 0,
    "schema": True,
    "tables": [],
    "sequences": [],
    "columns": {
        "backend_key:SELECT": sorted([
            "id", "environment_id", "prefix", "secret_hash", "scopes", "display_suffix", "created_at", "expires_at",
            "last_used_at", "browser_use_seen_at", "suspended_at", "revoked_at", "revoke_reason"]),
        "ingest_environment:SELECT": sorted(["id", "project_id", "kind", "hostname_filter_enabled", "ingest_paused_at"]),
        "ingest_project:SELECT": sorted([
            "project_id", "organization_id", "generation", "lifecycle_state", "timezone", "timezone_next",
            "timezone_switch_at", "config_version", "path_templates", "property_policy", "property_denylist",
            "property_allowlist", "deleted_property_keys", "blocked_event_names", "domains", "timezone_floor_date",
            "timezone_floor_day_start", "timezone_effective_at", "environment_pauses"]),
        "organization_plan_view:SELECT": sorted([
            "organization_id", "plan_kind", "trial_eligible", "organization_hold", "version", "effective_from",
            "limits_effective_at", "included_events", "stop_point_pct", "trusted_stop_pct", "tolerance",
            "staging_limit", "window_start", "window_end", "last_window_start", "ingest_allowed_from",
            "ingest_stops_at", "domains", "window_credit"]),
        "public_identifier:SELECT": sorted([
            "id", "environment_id", "value", "created_at", "rotated_at", "valid_until", "suspended_at", "revoked_at",
            "revoke_reason"]),
        "visitor_salt:INSERT": ["local_date", "timezone"],
        "visitor_salt:SELECT": ["created_at", "local_date", "salt", "timezone"],
    },
    "functions": sorted([
        "backend_key_touch",
        "quota_anomaly_report",
        "quota_seed",
        "quota_state_upsert",
        # 3-06 diagnostics (migration 202612080301_diagnostics_functions).
        "diagnostic_token_lookup",
        "diagnostic_token_outcome",
        "diagnostic_token_reserve",
        "ingest_outcome_report",
        "sdk_seen_report",
    ]),
}
# Effective rights, not only the role's own ACL entries: a grant to PUBLIC or
# through a membership widens cp_ingest just as much. Functions that belong to
# an extension (pgcrypto) are not product routines and are left out.
CP_INGEST_GRANTS_SQL = """SELECT json_build_object(
  'login', (SELECT rolcanlogin AND NOT (rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication OR rolbypassrls)
            FROM pg_roles WHERE rolname='cp_ingest'),
  'memberships', (SELECT count(*) FROM pg_auth_members WHERE member='cp_ingest'::regrole),
  'schema', has_schema_privilege('cp_ingest','public','USAGE') AND NOT has_schema_privilege('cp_ingest','public','CREATE'),
  'tables', (SELECT coalesce(json_agg(c.relname || ':' || p.name ORDER BY c.relname, p.name), '[]')
             FROM pg_class c CROSS JOIN (VALUES ('SELECT'),('INSERT'),('UPDATE'),('DELETE'),('TRUNCATE'),('REFERENCES'),('TRIGGER')) p(name)
             WHERE c.relnamespace='public'::regnamespace
               AND CASE WHEN c.relkind IN ('r','p','v','m','f') THEN has_table_privilege('cp_ingest', c.oid, p.name) END),
  'sequences', (SELECT coalesce(json_agg(c.relname ORDER BY c.relname), '[]') FROM pg_class c
                WHERE c.relnamespace='public'::regnamespace
                  AND CASE WHEN c.relkind='S' THEN has_sequence_privilege('cp_ingest', c.oid, 'USAGE,SELECT,UPDATE') END),
  'columns', (SELECT coalesce(json_object_agg(grant_key, columns), '{}') FROM (
                SELECT c.relname || ':' || p.name AS grant_key, json_agg(a.attname ORDER BY a.attname) AS columns
                FROM pg_class c JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped
                CROSS JOIN (VALUES ('SELECT'),('INSERT'),('UPDATE'),('REFERENCES')) p(name)
                WHERE c.relnamespace='public'::regnamespace
                  AND CASE WHEN c.relkind IN ('r','p','v','m','f') THEN has_column_privilege('cp_ingest', c.oid, a.attnum, p.name) END
                GROUP BY 1) granted),
  'functions', (SELECT coalesce(json_agg(p.proname ORDER BY p.proname), '[]') FROM pg_proc p
                WHERE p.pronamespace='public'::regnamespace AND has_function_privilege('cp_ingest', p.oid, 'EXECUTE')
                  AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid='pg_proc'::regclass AND d.objid=p.oid AND d.deptype='e')));"""

def revocation(stack: Any, fixture: dict[str, Any], evidence: Any, support: dict[str, Any]) -> None:
    owner, admin = fixture["users"]["owner"], fixture["users"]["admin"]
    org = fixture["a"]["org_id"]
    user = fixture["uid"](admin.user_id)
    member = f"/api/v1/orgs/{org}/members/{admin.user_id}"
    keys = f"/api/v1/orgs/{org}/projects/{fixture['a']['project_id']}/keys"

    def changed(remove: bool) -> str:
        before = int(stack.sql(f'SELECT authz_version FROM public."user" WHERE id=\'{user}\';'))
        if not remove:
            owner.reauth()  # Actual challenge after c expired reauth_at.
        warm_path = f"/api/v1/orgs/{org}/projects" if remove else keys
        support["assert_equal"](admin.send("GET", warm_path).status, 200, "pre-revocation permitted request")
        started = time.monotonic()
        if remove:
            owner.request("DELETE", member, 204, "removeMember")
        else:
            owner.request("PATCH", member, 200, "updateMemberRole", {"role": "viewer"})
        result = admin.send("GET", keys)
        elapsed = time.monotonic() - started
        support["assert_equal"]((result.status, support["code"](result)),
                                (403, "not_member" if remove else "insufficient_role"))
        assert elapsed <= 60, f"revocation observed after {elapsed:.3f}s"
        after = int(stack.sql(f'SELECT authz_version FROM public."user" WHERE id=\'{user}\';'))
        assert after > before, "authz_version did not increase"
        return f"HTTP 403 on next request, {elapsed:.3f}s <=60s, authz_version increased"

    for remove, name in ((False, "downgrade"), (True, "revoke")):
        evidence.check(f"d.{name}", "next request 403 <=60s and authz_version grows", lambda r=remove: changed(r),
                       "updateMemberRole/removeMember; authz_version", f"owner {name} admin → same session GET keys")


def next_boundary_pages(inventory: dict[str, Any]) -> list[dict[str, Any]]:
    # Auth, account, home and creation pages also carry the browser session.
    return inventory["pages"]


def next_request_variants() -> tuple[tuple[str, dict[str, str]], ...]:
    return (("ssr", {}), ("rsc", {"RSC": "1"}),
            ("prefetch", {"RSC": "1", "Next-Router-Prefetch": "1", "Purpose": "prefetch"}))


def validate_next_headers(response: Any, fragment: bool, support: dict[str, Any]) -> None:
    directives = support["cache_directives"](response)
    assert {"private", "no-store"} <= directives, "session Next response requires private and no-store directives"
    assert not {"public", "s-maxage"} & directives, "Next response has contradictory shared cache directives"
    assert not any(re.search(r"(?:^|[\n,])\s*__Host-mlk_session\s*=", value, re.IGNORECASE)
                   for value in support["headers_all"](response, "set-cookie")), "Next forwarded session Set-Cookie"
    if fragment:
        support["assert_equal"](response.headers.get("referrer-policy"), "no-referrer", "fragment referrer policy")


def assert_no_foreign_markers(response: Any, path: str, foreign: dict[str, Any]) -> None:
    ids = {value for key, value in foreign.items() if key.endswith("_id") and isinstance(value, str)}
    segments = {urllib.parse.unquote(segment) for segment in urllib.parse.urlsplit(path).path.split("/")}
    for marker in foreign["markers"]:
        if marker in ids and marker in segments:
            continue
        representations = {marker, urllib.parse.quote(marker, safe="")}
        assert not any(item.encode() in response.raw for item in representations), "SSR boundary difference: candidate foreign tenant marker exposure"


def session_and_ssr(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any],
                    evidence: Any, support: dict[str, Any]) -> None:
    owner = fixture["users"]["owner"]
    for path, operation in (("/api/session", "getSession"), ("/api/me", "getMe"), ("/api/me/sessions", "listMySessions")):
        def cache_probe(p: str = path) -> str:
            result = owner.send("GET", p)
            support["assert_equal"](result.status, 200)
            support["validate_api_cache"](result)
            return "HTTP 200; no-store (API contract; private is not required in addition)"
        evidence.check(f"e.session-cache.{operation}", "no-store; shared/private caches cannot store session", cache_probe,
                       "crates/api/src/http.rs policy; OpenAPI response headers", f"GET {path} with session")
    for page in next_boundary_pages(inventory):
        route = page["path"].replace("[org]", fixture["b"]["org_id"]).replace("[project]", fixture["b"]["project_id"])
        for variant, headers in next_request_variants():
            def probe(p: str = route, fragment: bool = page["fragment_token"], scoped: bool = "[org]" in page["path"], h: dict[str, str] = headers, v: str = variant) -> str:
                result = support["next_response"](owner, p, h)
                assert result.status in (200, 303, 307, 308, 403, 404), f"Next returned HTTP {result.status}"
                validate_next_headers(result, fragment and v == "ssr", support)
                if scoped:
                    assert_no_foreign_markers(result, result.request_path or p, fixture["b"])
                return f"HTTP {result.status}; {v}; content-type={result.headers.get('content-type', 'absent')}; private,no-store; no session Set-Cookie; context boundary checked"
            document_rule = "; fragment HTML no-referrer" if page["fragment_token"] and variant == "ssr" else ""
            evidence.check(f"e.{variant}.{page['path']}", "private + no-store; no session Set-Cookie; scoped tenant markers" + document_rule, probe,
                           page["source"], f"A session GET {page['path']}; request variant={variant}; headers={headers}; B ids on org routes")

    repeated_login(fixture, evidence, support)


def repeated_login(fixture: dict[str, Any], evidence: Any, support: dict[str, Any]) -> None:
    # Reuse a fixture actor: no extra registration, mail or login budget. The
    # owner's mutation authority must survive this deliberately stale probe.
    actor = fixture["users"]["outsider"]
    old_cookie, old_token = actor.cookie, actor.csrf
    logged_in = False

    def cookie_probe() -> Any:
        nonlocal logged_in, old_cookie, old_token
        actor.request("GET", "/api/session", 200, "getSession")
        old_cookie, old_token = actor.cookie, actor.csrf
        actor.request("POST", "/api/auth/login", 200, "login",
                      {"email": actor.email, "password": support["PASSWORD"]})
        logged_in = True
        result = support["clone_client"](actor).send("GET", "/api/session", headers={"Cookie": old_cookie})
        support["assert_equal"]((result.status, support["code"](result)), (401, "unauthorized"),
                                "ADR-0003 §4: login must revoke the presented active cookie (fix source: 1-18)")
        support["validate_api_cache"](result)
        support["assert_equal"](actor.send("GET", "/api/session").status, 200, "new login session works")
        return "presented old cookie → 401 unauthorized; new session → 200"

    evidence.check("b.repeated-login-active-session", "ADR-0003 §4: old cookie 401; new session 200", cookie_probe,
                   "ADR-0003 §4; fix source: ticket 1-18; login/getSession", "active Cookie + its valid CSRF → login → old Cookie GET /api/session")
    if logged_in:
        def stale_probe() -> str:
            try:
                actor.request("GET", "/api/session", 200, "getSession")
                result = support["clone_client"](actor).send("PATCH", "/api/me", {"name": "Gate"}, {"X-CSRF-Token": old_token})
                support["assert_equal"]((result.status, support["code"](result)), (403, "csrf_invalid"))
                support["validate_api_cache"](result)
                return "New active session rejects previous-session CSRF: HTTP 403 csrf_invalid"
            except Exception as error:
                error.http_observations = evidence.observations()
                raise
            finally:
                actor.request("GET", "/api/session", 200, "getSession")
        evidence.check("b.previous-session-csrf", "403 csrf_invalid on new session with old token", stale_probe,
                       "ADR-0003 CSRF; updateMe", "new Cookie + previous-session X-CSRF-Token PATCH /api/me")


def control_plane(stack: Any, fixture: dict[str, Any], evidence: Any, support: dict[str, Any]) -> None:
    """Execute available control-plane SQL; cp_ingest holds exactly its contracted grants."""
    owner = fixture["users"]["owner"]
    project = fixture["a"]["project_id"]
    pid, kid = map(fixture["uid"], (project, fixture["a"]["key_id"]))
    org = fixture["a"]["org_id"]
    base = f"/api/v1/orgs/{org}/projects/{project}"

    key_hash = stack.sql(f"SELECT encode(secret_hash,'hex') FROM public.backend_key WHERE id='{kid}';")
    def ingest_grants() -> str:
        actual = json.loads(stack.sql(CP_INGEST_GRANTS_SQL))
        support["assert_equal"](actual, CP_INGEST_GRANTS, "cp_ingest holds exactly its contracted grants")
        return ("cp_ingest: LOGIN without memberships or attributes, USAGE on public, column rights on the three ingest "
                "views (incl. window_credit), backend_key, public_identifier and visitor_salt, EXECUTE "
                "backend_key_touch, quota_* and the 3-06 diagnostics functions; no table-wide, sequence or PUBLIC-derived right")
    evidence.check("f.control-plane.cp_ingest-grants", "cp_ingest holds exactly its contracted grants", ingest_grants,
                   "control-plane role grants; docs/backlog/stage-2.md#2-02-ingestion-api + quota migrations",
                   "pg_roles, pg_auth_members and has_{table,column,sequence,function}_privilege(cp_ingest) over schema public")

    def lookup(expected: tuple[str, bool, bool]) -> str:
        # The stage-1 API role can observe these actual current records. Its
        # runtime admission is tested separately, as is the ingestion lookup (2-26).
        raw = stack.sql(f"""BEGIN; SET LOCAL ROLE cp_api;
          SELECT json_build_array(p.lifecycle_state,k.suspended_at IS NOT NULL,k.revoked_at IS NOT NULL)
          FROM public.backend_key k JOIN public.environment e ON e.id=k.environment_id
          JOIN public.project p ON p.id=e.project_id WHERE k.id='{kid}';
          ROLLBACK;""")
        rows = [line for line in raw.splitlines() if line.startswith("[")]
        support["assert_equal"](len(rows), 1, "cp_api backend-key lookup rows")
        support["assert_equal"](tuple(json.loads(rows[0])), expected, "cp_api lifecycle/key lookup")
        public = stack.sql(f"""BEGIN; SET LOCAL ROLE cp_api;
          SELECT count(*) FROM public.public_identifier i JOIN public.environment e ON e.id=i.environment_id
          WHERE e.project_id='{pid}' AND (i.suspended_at IS NOT NULL)={'true' if expected[1] else 'false'}
            AND (i.revoked_at IS NOT NULL)={'true' if expected[2] else 'false'};
          ROLLBACK;""")
        counts = [line for line in public.splitlines() if line.isdigit()]
        assert counts and int(counts[0]) == 2, "cp_api public-identifier state lookup differs"
        current_hash = stack.sql(f"SELECT encode(secret_hash,'hex') FROM public.backend_key WHERE id='{kid}';")
        assert current_hash == key_hash, "key hash changed during suspension/cancellation"
        reason = stack.sql(f"SELECT coalesce(revoke_reason,'none') FROM public.backend_key WHERE id='{kid}';")
        support["assert_equal"](reason, "none", "suspension must not revoke")
        return f"cp_api lookup {expected}; both public identifiers match; hash preserved, no revoke_reason"

    evidence.check("f.control-plane.active", "active, unsuspended, unrevoked", lambda: lookup(("active", False, False)),
                   "public.project/backend_key/public_identifier", "SET ROLE cp_api; SELECT fixture key and public ids")
    with LIFECYCLE["deletion_fixture"](stack, owner, "project", fixture["a"], pid):
        evidence.check("f.control-plane.deleting", "deleting.scheduled, suspended, unrevoked", lambda: lookup(("deleting.scheduled", True, False)),
                       "lifecycle_schedule + cp_api lookup SQL", "requestProjectDeletion → cp_api lookup")
    owner.request("DELETE", base + "/keys/" + fixture["a"]["key_id"], 204, "revokeBackendKey")
    # Public identifiers remain live after a backend key's ordinary revocation.
    def revoked() -> str:
        raw = stack.sql(f"BEGIN; SET LOCAL ROLE cp_api; SELECT revoked_at IS NOT NULL AND suspended_at IS NULL FROM public.backend_key WHERE id='{kid}'; ROLLBACK;")
        assert "t" in raw.splitlines(), "revoked backend key missing from control-plane lookup"
        assert stack.sql(f"SELECT encode(secret_hash,'hex') FROM public.backend_key WHERE id='{kid}';") == key_hash, "revocation changed key hash"
        support["assert_equal"](stack.sql(f"SELECT revoke_reason FROM public.backend_key WHERE id='{kid}';"), "user", "ordinary revocation reason")
        return "cp_api observed revoked=true, suspended=false, reason=user, hash preserved; ingestion HTTP 410/401 deferred to 2-02"
    evidence.check("f.control-plane.revoked", "revoked state visible to cp_api; no ingestion claim", revoked,
                   "public.backend_key", "revokeBackendKey → SET ROLE cp_api SELECT revoked_at")

    # The stage-1 control plane stores both ordinary and deletion revocations.
    # Runner transitions are owned by 4-06: explicitly seed terminal rows here,
    # then execute the current API-role lookup, without claiming runner evidence.
    with LIFECYCLE["saved_lifecycle"](stack, "project", pid):
        for reason in ("project_deletion", "organization_deletion"):
            stack.sql(f"UPDATE public.backend_key SET suspended_at=now(),revoked_at=now(),revoke_reason='{reason}' WHERE id='{kid}';")
            def deletion_revoked(expected_reason: str = reason) -> str:
                raw = stack.sql(f"BEGIN; SET LOCAL ROLE cp_api; SELECT json_build_array(suspended_at IS NOT NULL,revoked_at IS NOT NULL,revoke_reason) FROM public.backend_key WHERE id='{kid}'; ROLLBACK;")
                rows = [line for line in raw.splitlines() if line.startswith("[")]
                support["assert_equal"](json.loads(rows[0]), [True, True, expected_reason], "seeded deletion-revoked lookup")
                assert stack.sql(f"SELECT encode(secret_hash,'hex') FROM public.backend_key WHERE id='{kid}';") == key_hash, "deletion revocation changed key hash"
                return f"SEEDED terminal key: suspended+revoked, reason={expected_reason}, hash preserved; runner4-06/HTTP2-02 deferred"
            evidence.check(f"f.control-plane.seeded.{reason}", "deletion reason distinct from user revocation; retained hash", deletion_revoked,
                           "public.backend_key terminal fixture (seeded, not a runner transition)", f"seed fixture revoke_reason={reason}; SET ROLE cp_api SELECT status; compare retained hash")


def child_lifecycle(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
                    support: dict[str, Any], fixtures: dict[str, Any], scenario: dict[str, Any]) -> None:
    owner = fixture["users"]["owner"]
    pid = fixture["uid"](fixture["a"]["project_id"])
    operations = [op for op in inventory["operations"] if op["implemented"] and "project_id" in op["path_ids"]]
    with LIFECYCLE["deletion_fixture"](stack, owner, "project", fixture["a"], pid):
        for state in LIFECYCLE["STATES"]:
            LIFECYCLE["seed_state"](stack, "project", pid, state)
            for operation in operations:
                target = fixtures["path"](operation, fixture["a"])
                name = operation["operationId"]
                if name in {"getProjectDeletion", "requestProjectDeletion", "cancelProjectDeletion"} and state != "deleted":
                    if name == "cancelProjectDeletion":
                        if state == "deleting.scheduled":
                            continue  # Actual cancellation happens in finally.
                        status, error = 409, "deletion_not_cancellable"
                    else:
                        evidence.check(f"a.child-lifecycle.{state}.{name}", f"200 SEEDED resource state={state}",
                            lambda op=operation, p=target, st=state: scenario["deletion_resource"](owner.send(op["method"], p), st, op, support),
                            operation["route_evidence"], f"SEEDED coherent project/job={state}; {operation['method']} deletion resource")
                        continue
                else:
                    status, error = (404, "not_found") if state == "deleted" else (409, "project_deleting")
                evidence.check(f"a.child-lifecycle.{state}.{name}", f"{status} {error}",
                    lambda op=operation, p=target, st=status, e=error: scenario["expected_response"](
                        owner.send(op["method"], p, fixtures["body"](op, fixture)), st, e, op, support),
                    operation["route_evidence"], f"SEEDED project/job={state}; own org {operation['method']} {operation['path']}")


def session_idor(inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
                 support: dict[str, Any], scenario: dict[str, Any]) -> None:
    operation = next(op for op in inventory["operations"] if op["operationId"] == "revokeMySession")
    owner, foreign = fixture["users"]["owner"], fixture["b"]["session_id"]
    evidence.check("a.session-id", "404 not_found for B session; B session remains valid",
        lambda: session_foreign(owner, fixture["users"]["bowner"], foreign, operation, support, scenario),
        operation["route_evidence"], "A DELETE /api/me/sessions/<B session>; B GET /api/session")


def session_foreign(owner: Any, foreign: Any, session_id: str, operation: dict[str, Any],
                    support: dict[str, Any], scenario: dict[str, Any]) -> str:
    result = owner.send("DELETE", "/api/me/sessions/" + session_id)
    scenario["expected_response"](result, 404, "not_found", operation, support)
    support["assert_equal"](foreign.send("GET", "/api/session").status, 200, "foreign session revoked")
    return "404 not_found; B session still 200"


def deleted_organization(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
                         support: dict[str, Any], fixtures: dict[str, Any], scenario: dict[str, Any]) -> None:
    oid = fixture["uid"](fixture["b"]["org_id"])
    owner = fixture["users"]["bowner"]
    with LIFECYCLE["deletion_fixture"](stack, owner, "organization", fixture["b"], oid):
        LIFECYCLE["seed_state"](stack, "organization", oid, "deleted")
        for operation in inventory["operations"]:
            if not operation["implemented"] or "org_id" not in operation["path_ids"]:
                continue
            target = fixtures["path"](operation, fixture["b"])
            for role in ("owner", "outsider", "bowner", "badmin", "bviewer"):
                client = fixture["users"][role]
                evidence.check(f"a.deleted-organization.{operation['operationId']}.{role}", "403 not_member",
                    lambda c=client, p=target, op=operation: scenario["expected_response"](
                        c.send(op["method"], p, fixtures["body"](op, fixture)), 403, "not_member", op, support),
                    operation["route_evidence"], f"org=deleted; {operation['method']} {operation['path']} as {role}")


def terminal_children(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
                      support: dict[str, Any], scenario: dict[str, Any]) -> None:
    owner = fixture["users"]["owner"]
    org, project = fixture["a"]["org_id"], fixture["a"]["project_id"]
    base = f"/api/v1/orgs/{org}"
    owner.seed_stepup()
    # Terminal keys retain their record: revocation is deliberately idempotent.
    key = owner.request("POST", base + f"/projects/{project}/keys", 201, "createBackendKey",
                        {"name": "Terminal gate key", "environment": "production"})["key"]["id"]
    key_path = base + f"/projects/{project}/keys/{key}"
    owner.request("DELETE", key_path, 204, "revokeBackendKey")
    operation = next(op for op in inventory["operations"] if op["operationId"] == "revokeBackendKey")
    evidence.check("a.terminal.key.revoked", "204 idempotent revoke of retained key",
        lambda: scenario["expected_response"](owner.send("DELETE", key_path), 204, None, operation, support),
        operation["route_evidence"], "create key → revoke → repeat DELETE key")
    invitation = owner.request("POST", base + "/invitations", 201, "createInvitation",
        {"email": f"gate-terminal-{time.time_ns()}@example.test", "role": "viewer"})["id"]
    invite_path = base + "/invitations/" + invitation
    owner.request("DELETE", invite_path, 204, "revokeInvitation")
    for name, method, path in (("revokeInvitation", "DELETE", invite_path), ("resendInvitation", "POST", invite_path + "/resend")):
        operation = next(op for op in inventory["operations"] if op["operationId"] == name)
        evidence.check(f"a.terminal.invite.{name}", "409 invalid_state for revoked invitation",
            lambda op=operation, m=method, p=path: scenario["expected_response"](owner.send(m, p), 409, "invalid_state", op, support),
            operation["route_evidence"], f"revoked invitation → {method} {operation['path']}")
    removed = fixture["users"]["outsider"].user_id
    oid, uid = fixture["uid"](org), fixture["uid"](removed)
    stack.sql(f"INSERT INTO public.membership(organization_id,user_id,role) VALUES ('{oid}','{uid}','viewer');")
    member_path = base + "/members/" + removed
    owner.request("DELETE", member_path, 204, "removeMember")
    for name, method, body in (("updateMemberRole", "PATCH", {"role": "admin"}), ("removeMember", "DELETE", None)):
        operation = next(op for op in inventory["operations"] if op["operationId"] == name)
        evidence.check(f"a.terminal.member.{name}", "404 not_found for removed membership",
            lambda op=operation, m=method, b=body: scenario["expected_response"](owner.send(m, member_path, b), 404, "not_found", op, support),
            operation["route_evidence"], f"remove member → {method} {operation['path']}")
