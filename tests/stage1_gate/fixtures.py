"""Disposable gate records inside an explicitly owned live_stack database."""
from __future__ import annotations

import re
import ssl
import time
import uuid
from datetime import datetime, timezone
from typing import Any
from urllib.parse import urlencode, urlsplit

RUN = str(time.time_ns())
# A built-in breakdown dimension (crates/query/src/dimensions.rs BUILTIN_ROWS).
DIMENSION = "path"
# Required query parameters of the mounted report reads (OpenAPI EnvironmentQuery,
# FromQuery, ToQuery, metric, report); without them every cell would test 422.
REPORT_PERIOD = ("getOverviewReport", "getBreakdownReport", "getGoalsReport", "getFunnelReport",
                 "getTimeseriesReport", "getRangeEstimate", "getPortfolioReport")
ENVIRONMENT_ONLY = ("listDimensions", "getRealtimeReport", "getDiagnostics", "listPropertyKeys")
EXTRA_QUERY = {"getTimeseriesReport": {"metric": "visitors"}, "getRangeEstimate": {"report": "overview"}}
# Organization A pays for GATE_PLAN (a real fake-provider checkout); the
# preview asks about an upgrade from it, so the safe read is a 200, not 409.
GATE_PLAN = "paid_100k"
PLAN_QUERY = {"previewPlanChange": {"plan_id": "paid_1m"}}
ACTIVE_TIMEOUT_SECONDS = 30
CHECKOUT_PAGE_PATH = re.compile(r"/checkout/[A-Za-z0-9_-]{1,128}")


def typeid(prefix: str, raw: str) -> str:
    """TypeID of a database UUID (the inverse of support.fixture_uuid)."""
    alphabet, value = "0123456789abcdefghjkmnpqrstvwxyz", uuid.UUID(raw.strip()).int
    return prefix + "_" + "".join(alphabet[(value >> (5 * (25 - i))) & 31] for i in range(26))


def billing_checkout(stack: Any, org_uuid: str) -> str:
    """A live checkout row without a provider call: the gate stack has no provider."""
    raw = stack.sql(f"""INSERT INTO public.checkout (organization_id,plan_id,provider,expires_at)
      VALUES ('{org_uuid}','paid_1m','fake',now()+interval '1 hour') RETURNING id;""")
    # psql prints the command tag (`INSERT 0 1`) after the RETURNING row.
    return typeid("chk", raw.splitlines()[0])


def export_job(stack: Any, org_uuid: str, project_uuid: str, owner_uuid: str) -> str:
    """A failed export of the owner: no worker runs on the gate stack, and a
    failed row holds no concurrent slot of the organization (4-06 S9)."""
    raw = stack.sql(f"""INSERT INTO public.export (organization_id,project_id,generation,requested_by,state,error_code,request,finished_at)
      VALUES ('{org_uuid}','{project_uuid}',1,'{owner_uuid}','failed','internal_error','{{}}'::jsonb,now()) RETURNING id;""")
    # psql prints the command tag (`INSERT 0 1`) after the RETURNING row.
    return typeid("exp", raw.splitlines()[0])


def provider_pay_path(checkout_url: str, page_origin: str) -> str:
    """The «Оплатить» path of a Checkout.url on this stack's fake provider page, or an error."""
    page, expected = urlsplit(checkout_url), urlsplit(page_origin)
    if (page.scheme, page.netloc) != ("https", expected.netloc) or page.query or page.fragment \
            or not CHECKOUT_PAGE_PATH.fullmatch(page.path):
        raise RuntimeError("Checkout.url is not a checkout page of this stack's fake provider")
    return page.path + "/pay"


def paid_subscription(stack: Any, owner: Any, org: str, support: dict[str, Any]) -> None:
    """An active subscription the way a customer gets one: createCheckout,
    «Оплатить» on the fake provider's https page through Caddy, its webhook."""
    base = f"/api/v1/orgs/{org}/subscription"
    checkout = owner.request("POST", base + "/checkout", 201, "createCheckout", {"plan_id": GATE_PLAN},
                             headers={"Idempotency-Key": str(uuid.uuid4())})
    page_origin = stack.state["METRILARK_LIVE_FAKE_PROVIDER_PAGE_URL"]
    pay = provider_pay_path(checkout["url"], page_origin)
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE  # Fixture Caddy internal CA, loopback only.
    page = urlsplit(page_origin)
    connection = support["LIVE"]["LoopbackTLS"](page.hostname, page.port, timeout=35, context=context)
    try:
        connection.request("POST", pay, body=b"", headers={"Content-Length": "0"})
        status = connection.getresponse().status
    finally:
        connection.close()
    if status != 200:
        raise RuntimeError(f"fake provider «Оплатить»: HTTP {status}")
    deadline = time.monotonic() + ACTIVE_TIMEOUT_SECONDS
    while True:
        subscription = owner.request("GET", base, 200, "getSubscription")
        if subscription.get("state") == "active" and subscription.get("plan_id") == GATE_PLAN:
            return
        if time.monotonic() >= deadline:
            raise RuntimeError(f"subscription not active {ACTIVE_TIMEOUT_SECONDS}s after «Оплатить»: {subscription.get('state')}")
        time.sleep(0.5)


def private_markers(value: Any, field: str = "") -> list[str]:
    """Tenant identity fields only: never generic roles/statuses/timestamps."""
    if isinstance(value, dict):
        return [marker for key, item in value.items() for marker in private_markers(item, key)]
    if isinstance(value, list):
        return [marker for item in value for marker in private_markers(item, field)]
    if isinstance(value, str) and value and (field in {"id", "public_id", "secret"} or field.endswith("_id")
                                                   or field in {"name", "email", "keys"} and RUN in value):
        return [value]
    return []


def make(stack: Any, support: dict[str, Any]) -> dict[str, Any]:
    person, uid = support["person"], support["fixture_uuid"]
    users = {"owner": person(stack, "owner", RUN)}
    # Caddy deliberately preserves the true client IP. Seeding other fixture
    # accounts avoids exhausting the production registration limiter on one IP.
    for role in ("admin", "viewer", "outsider", "bowner", "badmin", "bviewer"):
        client = support["Client"](stack)
        client.email = f"gate-{role}-{RUN}@example.test"
        source = uid(users["owner"].user_id)
        new_id = stack.sql(f"""WITH new_user AS (
          INSERT INTO public."user"(email,email_canonical)
          VALUES ('{client.email}','{client.email}') RETURNING id
        ), new_password AS (
          INSERT INTO public.authenticator(user_id,kind,secret,pepper_kid)
          SELECT n.id,a.kind,a.secret,a.pepper_kid FROM new_user n CROSS JOIN public.authenticator a
          WHERE a.user_id='{source}' AND a.kind='password' RETURNING user_id
        ) SELECT user_id FROM new_password;""")
        client.user_id = client.request("POST", "/api/auth/login", 200, "login",
            {"email": client.email, "password": support["PASSWORD"]})["user"]["id"]
        assert uid(client.user_id) == new_id
        users[role] = client
    a = users["owner"].request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": f"Gate org A {RUN}"})["id"]
    b = users["bowner"].request("POST", "/api/v1/orgs", 201, "createOrganization", {"name": f"Gate org B {RUN}"})["id"]
    for role in ("admin", "viewer"):
        stack.sql(f"INSERT INTO public.membership(organization_id,user_id,role) VALUES ('{uid(a)}','{uid(users[role].user_id)}','{role}');")
    for role in ("admin", "viewer"):
        member = users["b" + role]
        stack.sql(f"INSERT INTO public.membership(organization_id,user_id,role) VALUES ('{uid(b)}','{uid(member.user_id)}','{role}');")
    resources = {}
    for label, org, owner in [("a", a, users["owner"]), ("b", b, users["bowner"])]:
        owner.seed_stepup()
        base = f"/api/v1/orgs/{org}"
        org_name, project_name = f"Gate org {label.upper()} {RUN}", f"Gate project {label.upper()} {RUN}"
        key_name = f"Gate key {label.upper()} {RUN}"
        invite_email = f"gate-{label}-{RUN}@example.test"
        property_key = f"gate_private_{label}_{RUN}"
        support["REDACTOR"].remember_fixture_markers([org_name, project_name, key_name, property_key])
        project = owner.request("POST", base + "/projects", 201, "createProject", {"name": project_name, "timezone": "UTC"})["id"]
        path = base + "/projects/" + project
        key_response = owner.request("POST", path + "/keys", 201, "createBackendKey", {"name": key_name, "environment": "production"})
        key = key_response["key"]["id"]
        token_response = owner.request("POST", base + "/read-tokens", 201, "createReadToken", {"name": f"Gate token {label.upper()} {RUN}"})
        environments = owner.request("GET", path + "/environments", 200, "listEnvironments")
        invite_response = owner.request("POST", base + "/invitations", 201, "createInvitation", {"email": invite_email, "role": "viewer"})
        invitation = invite_response["id"]
        deletion_response = owner.request("POST", path + "/property-deletions", 202, "requestPropertyDeletion", {"keys": [property_key]})
        deletion = deletion_response["id"]
        analytics = analytics_children(owner, path, label, support)
        if label == "a":
            paid_subscription(stack, owner, org, support)
        checkout = billing_checkout(stack, uid(org))
        export = export_job(stack, uid(org), uid(project), uid(owner.user_id))
        resources[label] = {"org_id": org, "project_id": project, "environment": "production", "key_id": key,
                            "token_id": token_response["token"]["id"],
                            "invitation_id": invitation, "user_id": owner.user_id, "property_deletion_id": deletion,
                            "checkout_id": checkout, "export_id": export,
                            **analytics["ids"], "deleted_property_key": property_key,
                            "markers": [*analytics["markers"], *private_markers(key_response), *private_markers(token_response), *private_markers(environments),
                                        *private_markers(invite_response), *private_markers(deletion_response),
                                        org, project, key, invitation, deletion, checkout, export, org_name, project_name, key_name,
                                        invite_email, property_key, owner.user_id, owner.email,
                                        *[users[prefix + role].email for prefix in ([""] if label == "a" else ["b"]) for role in ("admin", "viewer")],
                                        *[users[prefix + role].user_id for prefix in ([""] if label == "a" else ["b"]) for role in ("admin", "viewer")]]}
    sessions = users["owner"].request("GET", "/api/me/sessions", 200, "listMySessions")["items"]
    resources["a"]["session_id"] = next(s["id"] for s in sessions if s["current"])
    bsessions = users["bowner"].request("GET", "/api/me/sessions", 200, "listMySessions")["items"]
    resources["b"]["session_id"] = next(s["id"] for s in bsessions if s["current"])
    return {"users": users, **resources, "uid": uid}


def analytics_children(owner: Any, path: str, label: str, support: dict[str, Any]) -> dict[str, Any]:
    """Stage-3 children of a project: a goal, a funnel and an approvable property key."""
    goal_name, funnel_name = f"Gate goal {label.upper()} {RUN}", f"Gate funnel {label.upper()} {RUN}"
    property_key = f"gate_key_{label}_{RUN}"
    support["REDACTOR"].remember_fixture_markers([goal_name, funnel_name, property_key])
    goal = owner.request("POST", path + "/goals", 201, "createGoal",
                         {"name": goal_name, "match": {"type": "pageview", "path": f"/gate-{label}"}})["id"]
    steps = [{"type": "pageview", "path": f"/gate-{label}"}, {"type": "pageview", "path": f"/gate-{label}/done"}]
    funnel = owner.request("POST", path + "/funnels", 201, "createFunnel", {"name": funnel_name, "steps": steps})["id"]
    return {"ids": {"goal_id": goal, "funnel_id": funnel, "property_key": property_key, "dimension": DIMENSION},
            "markers": [goal, funnel, goal_name, funnel_name, property_key]}


def report_query(operation: dict[str, Any], ids: dict[str, Any]) -> str:
    name = operation["operationId"]
    if name in PLAN_QUERY:
        return "?" + urlencode(PLAN_QUERY[name])
    if name not in REPORT_PERIOD and name not in ENVIRONMENT_ONLY:
        return ""
    query = {"environment": ids.get("environment", "production")}
    if name in REPORT_PERIOD:
        today = datetime.now(timezone.utc).date().isoformat()
        query |= {"from": today, "to": today, **EXTRA_QUERY.get(name, {})}
    return "?" + urlencode(query)


def path(operation: dict[str, Any], ids: dict[str, Any]) -> str:
    result = "/api" + operation["path"]
    for parameter in operation["path_ids"]:
        if parameter not in ids:
            raise ValueError(f"missing fixture for {operation['operationId']} parameter {parameter}")
        result = result.replace("{" + parameter + "}", ids[parameter])
    return result + report_query(operation, ids)


def body(operation: dict[str, Any], fixture: dict[str, Any]) -> Any:
    name = operation["operationId"]
    if operation["method"] in ("GET", "DELETE"):
        return None
    return {
        "transferOwnership": {"user_id": fixture["users"]["viewer"].user_id, "keep_owner_role": True},
        "updateMemberRole": {"role": "viewer"},
        "createInvitation": {"email": f"gate-pending-{time.time_ns()}@example.test", "role": "viewer"},
        "updateOrganization": {"name": f"Gate renamed {RUN}"},
        "createProject": {"name": f"Gate additional {RUN}", "timezone": "UTC"},
        "updateProject": {"name": f"Gate updated {RUN}", "timezone": "UTC"},
        "updateEnvironment": {"hostname_filter_enabled": False},
        "createBackendKey": {"name": f"Gate extra key {RUN}", "environment": "production"},
        "createReadToken": {"name": f"Gate extra token {RUN}"},
        "requestPropertyDeletion": {"keys": [f"gate_private_{RUN}"]},
        "createGoal": {"name": f"Gate extra goal {RUN}", "match": {"type": "pageview", "path": "/gate-extra"}},
        "updateGoal": {"name": f"Gate renamed goal {RUN}"},
        "createFunnel": {"name": f"Gate extra funnel {RUN}", "steps": [{"type": "pageview", "path": "/gate-extra"},
                                                                       {"type": "pageview", "path": "/gate-extra/done"}]},
        "updateFunnel": {"name": f"Gate renamed funnel {RUN}"},
        "createDiagnosticToken": {"environment": "production", "source_class": "public_browser"},
        "createExport": {"environment": "production", "from": datetime.now(timezone.utc).date().isoformat(),
                         "to": datetime.now(timezone.utc).date().isoformat(), "datasets": ["overview"]},
    }.get(name, {})
