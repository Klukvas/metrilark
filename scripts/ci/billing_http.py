#!/usr/bin/env python3
"""4-04 S7/S8/S9 billing routes against auth_ci's owned API/DB, under real cp_api grants.

Every answer is checked twice: against the OpenAPI schema (response-schemas
mode) and against the rules the S1 DTO fixtures are verified with
(docs/contracts/fixtures/checks/dto_billing.py), so the live API and the
fixtures cannot drift apart. No provider runs here: reads never call one, and
createCheckout, changePlan and previewPlanChange answer every situation that
needs one with 503 (release build, D-11); the provider paths are the Rust
billing::checkout_tests and billing::change_tests.
"""
from __future__ import annotations

import http.client
import json
import re
import runpy
import sys
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path
from typing import Any
from urllib.parse import urlencode

ROOT = Path(__file__).resolve().parents[2]
TENANCY = runpy.run_path(str(Path(__file__).with_name("tenancy_http.py")))
OPERATIONS = {"listPlans", "getSubscription", "getCheckout", "createCheckout", "previewPlanChange", "changePlan"}
CREATE = "createCheckout"
CHANGE = "changePlan"
PREVIEW = "previewPlanChange"
# x-step-up-condition of the one billing operation with step-up: its MATRIX
# rule asks for it only on an upgrade or a cancel.
STEP_UP = {CHANGE: ("plan-upgrade-or-cancel", "StepUp::WhenUpgradingOrCanceling")}
WEBHOOK = "receiveBillingWebhook"
WEBHOOK_BODY_MAX = 65536
FAKE_ORIGIN = "https://fake-provider.metrilark.localhost"
PAID_TIERS = ("paid_100k", "paid_1m", "paid_5m", "paid_10m")


def fixture_checks() -> tuple[Any, Any, Any]:
    """The fixture rule modules; `python3 -I` leaves their package off sys.path."""
    sys.path.insert(0, str(ROOT / "docs/contracts/fixtures"))
    from checks import common, dto_billing, dto_billing_usage  # type: ignore[import-not-found]
    return common, dto_billing, dto_billing_usage


class Harness(TENANCY["Harness"]):  # type: ignore[misc]
    def __init__(self, base: str, mailpit: str, schema: bool, index: int) -> None:
        super().__init__(base, mailpit, False, f"100.66.{index}.1")
        if schema:
            import yaml
            from jsonschema import Draft202012Validator, FormatChecker
            self.contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
            wanted = OPERATIONS | TENANCY["AUTH_USED"] | {"login", "createOrganization", WEBHOOK}
            self.operations = TENANCY["Templates"]({
                (method.upper(), "/api" + path): op
                for path, methods in self.contract["paths"].items()
                for method, op in methods.items()
                if isinstance(op, dict) and op.get("operationId") in wanted
            })
            self.validator, self.formats = Draft202012Validator, FormatChecker()


def inventory() -> list[str]:
    """Billing routes, MATRIX rows and the contract agree on role and step-up."""
    import yaml
    contract = yaml.safe_load((ROOT / "docs/contracts/api.openapi.yaml").read_text())
    source = (ROOT / "crates/api/src/billing/routes.rs").read_text()
    routes = [(name, path, "get") for name, path in re.findall(r'op\(\s*"(\w+)",\s*"([^"]+)",?\s*\)', source)]
    routes += [(name, path, verb.lower()) for name, path, verb in re.findall(
        r'Operation \{\s*name: "(\w+)",\s*path: "([^"]+)",\s*method: MethodFilter::\w+,\s*verb: "(\w+)",\s*'
        r'authenticated: true,\s*\}', source)]
    assert {name for name, _, _ in routes} == OPERATIONS and len(routes) == len(OPERATIONS), routes
    matrix = (ROOT / "crates/control/src/authz.rs").read_text()
    for name, path, method in routes:
        op = contract["paths"][path.removeprefix("/api")][method]
        requirement = {"authenticated": r"Requirement::Authenticated",
                       "owner": r"Requirement::AtLeast\(Role::Owner\)"}[op["x-required-role"]]
        condition, step_up = STEP_UP.get(name, (None, "StepUp::Never"))
        assert op["operationId"] == name and bool(op.get("x-step-up")) == (condition is not None), name
        assert op.get("x-step-up-condition") == condition, name
        assert re.search(r'rule\(\s*"' + name + r'",\s*' + requirement + r',\s*' + step_up, matrix), name
    print(f"billing-inventory PASS operations={len(routes)}")
    return sorted(OPERATIONS)


def checked(where: str, check: Any) -> None:
    common, _, _ = fixture_checks()
    with common.capture() as failures:
        check()
    assert not failures, f"{where}: {failures}"


def subscription(owner: Harness, org: str, context: dict[str, Any]) -> dict[str, Any]:
    _, rules, _ = fixture_checks()
    body = owner.request("GET", f"/api/v1/orgs/{org}/subscription", 200, "getSubscription")
    now = datetime.now(timezone.utc)
    checked(f"getSubscription {body['state']}", lambda: rules.check_subscription("live", body, now, context))
    return body


def checkout_row(container: str, org: str, age: str, ttl: str) -> str:
    """A pending checkout row; createCheckout lands with 4-04 S8."""
    raw = TENANCY["sql"](container, f"""INSERT INTO public.checkout
      (organization_id,plan_id,provider,provider_session_ref,url,created_at,expires_at)
      VALUES ('{TENANCY["uuid_of"](org)}','paid_1m','fake','fcs_live','{FAKE_ORIGIN}/checkout/fcs_live',
              now()-interval '{age}',now()-interval '{age}'+interval '{ttl}') RETURNING id""")
    return typeid("chk", raw.splitlines()[0])


def typeid(prefix: str, raw: str) -> str:
    alphabet, value = "0123456789abcdefghjkmnpqrstvwxyz", int(raw.replace("-", ""), 16)
    return prefix + "_" + "".join(alphabet[(value >> (5 * (25 - i))) & 31] for i in range(26))


def catalog(owner: Harness) -> None:
    _, _, usage_rules = fixture_checks()
    owner.request("GET", "/api/v1/plans", 401, "listPlans", authenticated=False)
    plans = owner.request("GET", "/api/v1/plans", 200, "listPlans")["items"]
    ids = [plan["id"] for plan in plans]
    assert ids[0] == "trial" and set(PAID_TIERS) <= set(ids) and "internal" not in ids, ids
    # The suites before this one seed their own test plans (q235-paid, ...) into
    # the shared database; the ADR-0004 policy binds the seeded catalog.
    fixture = usage_rules.catalog_plans()
    assert set(fixture) <= set(ids), (sorted(fixture), ids)
    seeded = [plan for plan in plans if plan["id"] in fixture]
    checked("listPlans", lambda: usage_rules.check_plan_policy("live", seeded))
    for plan in seeded:
        assert plan == fixture[plan["id"]], (plan, fixture[plan["id"]])


def checkouts(owner: Harness, org: str, foreign: str, container: str) -> None:
    _, rules, _ = fixture_checks()
    live = checkout_row(container, org, "1 minute", "1 hour")
    body = owner.request("GET", f"/api/v1/orgs/{org}/subscription/checkouts/{live}", 200, "getCheckout")
    assert body["state"] == "pending" and body["id"] == live, body
    checked("getCheckout pending", lambda: rules.check_checkout_body("live", body, FAKE_ORIGIN))
    pending = subscription(owner, org, {"live_checkout": {"id": live, "plan_id": "paid_1m"}})
    assert pending["state"] == "pending" and pending["plan_id"] == "paid_1m", pending
    TENANCY["sql"](container, f"UPDATE public.checkout SET created_at=now()-interval '2 hours',"
                              f"expires_at=now()-interval '1 hour' WHERE id='{TENANCY['uuid_of'](live)}'")
    body = owner.request("GET", f"/api/v1/orgs/{org}/subscription/checkouts/{live}", 200, "getCheckout")
    assert body["state"] == "expired" and body["url"] is None, body
    checked("getCheckout expired", lambda: rules.check_checkout_body("live", body, FAKE_ORIGIN))
    # Already past expires_at: the foreign organization later gets an active
    # subscription, which a live checkout would show as `pending`.
    other = checkout_row(container, foreign, "2 hours", "1 hour")
    error = owner.request("GET", f"/api/v1/orgs/{org}/subscription/checkouts/{other}", 404, "getCheckout")
    assert error["code"] == "not_found", error


def create_checkout(caller: Harness, org: str, plan: str, expected: int, key: str | None = "new") -> Any:
    headers = {"Idempotency-Key": str(uuid.uuid4())} if key == "new" else {}
    return caller.request("POST", f"/api/v1/orgs/{org}/subscription/checkout", expected, CREATE,
                          {"plan_id": plan}, headers)


def billing_restoring(caller: Harness, org: str, operation: str = "checkout", plan: str = "paid_1m") -> dict[str, Any]:
    """A payment mutation during the billing restore pause, sent past the
    shared harness: it holds every 503 to the auth contract
    (`temporarily_unavailable` only), and billing_restoring is the other 503
    createCheckout and changePlan document."""
    connection = http.client.HTTPConnection(caller.hostname, caller.base.port, timeout=35)
    connection.request("POST", f"/api/v1/orgs/{org}/subscription/{operation}",
                       body=json.dumps({"plan_id": plan}).encode(),
                       headers={"Origin": caller.origin, "User-Agent": caller.ua, "Cookie": caller.cookie,
                                "X-CSRF-Token": caller.csrf, "X-Forwarded-For": caller.forwarded,
                                "Content-Type": "application/json", "Idempotency-Key": str(uuid.uuid4())})
    response = connection.getresponse()
    payload = json.loads(response.read())
    received = {key.lower(): value for key, value in response.getheaders()}
    connection.close()
    assert response.status == 503 and received.get("cache-control") == "no-store", (response.status, payload)
    assert set(payload) == {"code", "message", "request_id"} and payload["code"] == "billing_restoring", payload
    assert payload["request_id"] == received.get("x-request-id") and received.get("retry-after") == "120", received
    caller.last_headers = received
    return payload


def checked_refusal(caller: Harness, error: dict[str, Any], plan: str, context: dict[str, Any]) -> None:
    """The live refusal against the createCheckout situations of the fixtures."""
    _, rules, _ = fixture_checks()
    case = {"operation": CREATE, "status": int(error["_status"]), "body": {"plan_id": plan},
            "response": {key: value for key, value in error.items() if key not in {"_status", "request_id"}},
            "request": {"now": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")},
            "headers": {"Retry-After": caller.last_headers.get("retry-after")}}
    checked(f"createCheckout {plan} {case['status']}", lambda: rules.check_error("live", case, context))


def rate_rows(container: str, org: str) -> str:
    return TENANCY["sql"](container, "SELECT count(*) FROM public.billing_rate "
                                     f"WHERE organization_id='{TENANCY['uuid_of'](org)}'")


def checkout_situations(owner: Harness, viewer: Harness, outsider: Harness, org: str, container: str) -> None:
    """4-04 S8 on a stack without providers: every situation before the provider."""
    base = {"member": True, "role": "owner", "billing_write": False, "live_pending": None,
            "billing_state": "trialing", "mutations_last_hour": 0, "provider_available": False}
    error = create_checkout(viewer, org, "paid_1m", 403)
    assert error["code"] == "insufficient_role", error
    error = create_checkout(outsider, org, "paid_1m", 403)
    assert error["code"] == "not_member", error
    error = create_checkout(owner, org, "paid_1m", 422, key=None)
    assert error["details"] == {"fields": [{"path": "header.Idempotency-Key", "code": "required"}]}, error
    for plan in ("trial", "internal"):
        error = create_checkout(owner, org, plan, 422)
        checked_refusal(owner, {**error, "_status": 422}, plan, base)
    TENANCY["sql"](container, "INSERT INTO public.maintenance_pause (job,reason) VALUES ('billing_write','billing-http')")
    try:
        error = billing_restoring(owner, org)
    finally:
        TENANCY["sql"](container, "DELETE FROM public.maintenance_pause WHERE job='billing_write' AND reason='billing-http'")
    checked_refusal(owner, {**error, "_status": 503}, "paid_1m", {**base, "billing_write": True})
    # The live pending of the same plan comes back as is: no provider, no budget.
    live = checkout_row(container, org, "1 minute", "1 hour")
    stored = owner.request("GET", f"/api/v1/orgs/{org}/subscription/checkouts/{live}", 200, "getCheckout")
    same = create_checkout(owner, org, "paid_1m", 201)
    assert same == stored, (same, stored)
    # The fixtures' stored live pending also carries expires_at, which the DTO does not show.
    stored = {**stored, "expires_at": TENANCY["sql"](
        container, "SELECT to_char(expires_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') "
                   f"FROM public.checkout WHERE id='{TENANCY['uuid_of'](live)}'")}
    _, rules, _ = fixture_checks()
    case = {"operation": CREATE, "status": 201, "body": {"plan_id": "paid_1m"}, "response": same,
            "request": {"now": datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")}}
    checked("createCheckout same plan", lambda: rules.check_checkout(
        "live", case, {**base, "live_pending": stored, "fake_provider_origin": FAKE_ORIGIN}))
    # Another plan needs the provider this build does not have.
    error = create_checkout(owner, org, "paid_5m", 503)
    assert error["code"] == "temporarily_unavailable" and owner.last_headers.get("retry-after") == "30", error
    checked_refusal(owner, {**error, "_status": 503}, "paid_5m", {**base, "live_pending": stored})
    assert rate_rows(container, org) == "0", "no call reached a provider"
    TENANCY["sql"](container, f"UPDATE public.checkout SET expires_at=now() WHERE id='{TENANCY['uuid_of'](live)}'")


def change_plan(caller: Harness, org: str, plan: str, expected: int, key: bool = True) -> Any:
    headers = {"Idempotency-Key": str(uuid.uuid4())} if key else {}
    return caller.request("POST", f"/api/v1/orgs/{org}/subscription/change", expected, CHANGE,
                          {"plan_id": plan}, headers)


def preview_change(caller: Harness, org: str, plan: str | None, expected: int) -> Any:
    query = "" if plan is None else "?" + urlencode({"plan_id": plan})
    return caller.request("GET", f"/api/v1/orgs/{org}/subscription/change-preview{query}", expected, PREVIEW)


def checked_change_refusal(caller: Harness, operation: str, error: dict[str, Any], status: int, plan: str,
                           sub: dict[str, Any], context: dict[str, Any]) -> None:
    """The live refusal against the plan-change rules of the fixtures, from
    the live subscription instead of a fixture one."""
    _, rules, _ = fixture_checks()
    now = datetime.now(timezone.utc)
    response = {key: value for key, value in error.items() if key != "request_id"}
    case = {"operation": operation, "status": status, "response": response,
            "request": {"now": now.isoformat().replace("+00:00", "Z"), "plan_id": plan},
            "headers": {"Retry-After": caller.last_headers.get("retry-after")}}

    def check() -> None:
        assert response["code"] in rules.RESPONSES[operation][1].get(status, set()), (operation, status, response)
        rules.check_retry_after("live", case, context, now)
        kind, refusals = rules.change_situation(sub, plan, now)
        allowed = rules.applicable_refusals(case, context, kind, refusals)
        assert response["code"] in allowed, (operation, plan, response["code"], sorted(allowed))
        if response["code"] == "validation_failed":
            path = "query.plan_id" if operation == PREVIEW else "/plan_id"
            assert response.get("details") == {"fields": [{"path": path, "code": "not_allowed"}]}, response
    checked(f"{operation} {plan} {status}", check)


def stale_step_up(container: str, caller: Harness, stale: bool) -> None:
    moment = "now()-interval '11 minutes'" if stale else "now()"
    TENANCY["sql"](container, f"UPDATE public.auth_session SET reauth_at={moment} "
                              f"WHERE user_id='{TENANCY['uuid_of'](caller.user_id)}' AND revoked_at IS NULL")


def plan_changes(owner: Harness, viewer: Harness, outsider: Harness, org: str, active: str, container: str) -> None:
    """4-04 S9 on a stack without providers: every situation before the
    provider. `org` has no paid subscription, `active` pays for paid_1m."""
    none = subscription(owner, org, {})
    paid = subscription(owner, active, {})
    base = {"member": True, "role": "owner", "billing_write": False, "provider_available": False,
            "mutations_last_hour": 0, "previews_last_hour": 0, "step_up": True}
    assert change_plan(viewer, org, "paid_5m", 403)["code"] == "insufficient_role"
    assert preview_change(viewer, org, "cancel", 403)["code"] == "insufficient_role"
    assert change_plan(outsider, org, "paid_5m", 403)["code"] == "not_member"
    assert preview_change(outsider, org, "cancel", 403)["code"] == "not_member"
    for plan in ("paid_5m", "cancel", "resume"):
        error = change_plan(owner, org, plan, 409)
        checked_change_refusal(owner, CHANGE, error, 409, plan, none, base)
        error = preview_change(owner, org, plan, 409)
        checked_change_refusal(owner, PREVIEW, error, 409, plan, none, base)
    # trial is self-serve as a sign-up, never as a purchase (4-04 S1 Q-trial).
    for plan in ("internal", "no_such_plan", "trial"):
        error = change_plan(owner, active, plan, 422)
        checked_change_refusal(owner, CHANGE, error, 422, plan, paid, base)
        error = preview_change(owner, active, plan, 422)
        checked_change_refusal(owner, PREVIEW, error, 422, plan, paid, base)
    error = preview_change(owner, active, None, 422)
    assert error["details"] == {"fields": [{"path": "query.plan_id", "code": "required"}]}, error
    error = change_plan(owner, active, "paid_5m", 422, key=False)
    assert error["details"] == {"fields": [{"path": "header.Idempotency-Key", "code": "required"}]}, error
    assert change_plan(owner, active, "paid_1m", 409)["code"] == "invalid_state"
    # Step-up only for an upgrade and a cancel; it is asked after the state.
    stale_step_up(container, owner, True)
    try:
        for plan in ("paid_5m", "cancel"):
            error = change_plan(owner, active, plan, 403)
            checked_change_refusal(owner, CHANGE, error, 403, plan, paid, {**base, "step_up": False})
        error = change_plan(owner, active, "paid_100k", 503)
        checked_change_refusal(owner, CHANGE, error, 503, "paid_100k", paid, {**base, "step_up": False})
    finally:
        stale_step_up(container, owner, False)
    # Each one needs the provider this build does not have.
    for plan in ("paid_5m", "paid_100k", "cancel"):
        error = change_plan(owner, active, plan, 503)
        assert owner.last_headers.get("retry-after") == "30", owner.last_headers
        checked_change_refusal(owner, CHANGE, error, 503, plan, paid, base)
        error = preview_change(owner, active, plan, 503)
        checked_change_refusal(owner, PREVIEW, error, 503, plan, paid, base)
    TENANCY["sql"](container, "INSERT INTO public.maintenance_pause (job,reason) VALUES ('billing_write','billing-http')")
    try:
        error = billing_restoring(owner, active, "change", "paid_100k")
        # The preview is not a payment mutation.
        preview = preview_change(owner, active, "paid_100k", 503)
    finally:
        TENANCY["sql"](container, "DELETE FROM public.maintenance_pause WHERE job='billing_write' AND reason='billing-http'")
    checked_change_refusal(owner, CHANGE, error, 503, "paid_100k", paid, {**base, "billing_write": True})
    assert preview["code"] == "temporarily_unavailable", preview
    assert rate_rows(container, active) == "0", "no call reached a provider"


def webhook(owner: Harness) -> None:
    """4-04 S6 transport: no provider is configured on this stack, so a JSON
    body within budget ends at the provider lookup (404) — never at CSRF (403),
    even with a signed-in cookie and a wrong token; 415 and 413 come first."""
    path = "/api/v1/billing/webhooks/fake"
    wrong_token = {"X-CSRF-Token": "invalid", "Origin": "https://foreign.example"}
    assert owner.request("POST", path, 404, WEBHOOK, {}, wrong_token)["code"] == "not_found"
    assert owner.request("POST", path, 404, WEBHOOK, {}, authenticated=False)["code"] == "not_found"
    owner.request("POST", path, 415, WEBHOOK, headers={"Content-Type": "text/plain"}, raw=b"{}")
    oversized = b"{}" + b" " * (WEBHOOK_BODY_MAX - 1)
    owner.request("POST", path, 413, WEBHOOK, headers={"Content-Type": "application/json"}, raw=oversized)


def run(base: str, mailpit: str, schema: bool, container: str) -> None:
    users = {role: Harness(base, mailpit, schema, i + 10) for i, role in enumerate(["owner", "viewer", "outsider"])}
    for role, h in users.items():
        session = h.register(f"billing-{role}-{time.time_ns()}@example.test", TENANCY["PASSWORD"])
        h.user_id = session["user"]["id"]
    owner, viewer, outsider = users["owner"], users["viewer"], users["outsider"]
    org = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Billing A"})["id"]
    foreign = owner.request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": "Billing B"})["id"]
    TENANCY["join"](container, org, viewer.user_id, "viewer")
    catalog(owner)
    webhook(owner)
    path = f"/api/v1/orgs/{org}/subscription"
    assert viewer.request("GET", path, 403, "getSubscription")["code"] == "insufficient_role"
    assert outsider.request("GET", path, 403, "getSubscription")["code"] == "not_member"
    assert subscription(owner, org, {})["state"] == "none"
    TENANCY["sql"](container, "UPDATE public.organization SET trial_eligible=true,"
                              f"trial_started_at=date_trunc('hour',now())-interval '1 day' WHERE id='{TENANCY['uuid_of'](org)}'")
    assert subscription(owner, org, {})["state"] == "trialing"
    checkouts(owner, org, foreign, container)
    checkout_situations(owner, viewer, outsider, org, container)
    TENANCY["sql"](container, f"""BEGIN;
      INSERT INTO public.plan_version (organization_id,version,effective_from,limits_effective_at,plan_id,
        included_events,stop_point_pct,trusted_stop_pct,tolerance,staging_limit)
      VALUES ('{TENANCY["uuid_of"](foreign)}',1,date_trunc('hour',now())-interval '1 hour',
        date_trunc('hour',now())-interval '1 hour','paid_1m',1000000,120,150,20000,100000);
      INSERT INTO public.subscription (organization_id,plan_id,state,current_period_end,provider,provider_ref)
      VALUES ('{TENANCY["uuid_of"](foreign)}','paid_1m','active',now()+interval '20 days','fake','fsub_live');
      COMMIT;""")
    active = subscription(owner, foreign, {})
    assert active["state"] == "active" and active["next_payment_at"] == active["current_period_end"], active
    assert create_checkout(owner, foreign, "paid_5m", 409)["code"] == "invalid_state"
    plan_changes(owner, viewer, outsider, org, foreign, container)
    print("billing-http PASS listPlans getSubscription getCheckout createCheckout(no provider) "
          "previewPlanChange changePlan(no provider) receiveBillingWebhook(transport)")
