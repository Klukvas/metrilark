"""Inventory-driven negative matrices with concrete expected HTTP contracts."""
from __future__ import annotations

import json
import runpy
from pathlib import Path
import uuid
from typing import Any

LIFECYCLE = runpy.run_path(str(Path(__file__).with_name("lifecycle.py")))

KNOWN = frozenset('''getSession login logout register confirmRegistration requestRecovery confirmRecovery
reauthenticate confirmEmailChange getMe updateMe changePassword requestEmailChange cancelEmailChange
listMySessions revokeMySession revokeOtherSessions listMySecurityEvents lookupInvitation acceptInvitation
getAuthMethods startGoogle completeGoogle getMySignInMethods disconnectGoogle
deleteMe requestProjectDeletion getProjectDeletion cancelProjectDeletion requestPropertyDeletion
getPropertyDeletion listBackendKeys createBackendKey revokeBackendKey listOrganizations createOrganization
listReadTokens createReadToken revokeReadToken
getOrganization updateOrganization transferOwnership listMembers updateMemberRole removeMember
listAuditEvents listInvitations createInvitation revokeInvitation resendInvitation requestOrganizationDeletion
getOrganizationDeletion cancelOrganizationDeletion keepOrganizationData listProjects createProject getProject
updateProject listEnvironments getEnvironment updateEnvironment rotatePublicId getProjectSettings
updateProjectSettings
listGoals createGoal updateGoal deleteGoal listFunnels createFunnel getFunnel updateFunnel deleteFunnel
listEventNames listPropertyKeys listDimensions approvePropertyKey denyPropertyKey getOverviewReport getTimeseriesReport
getBreakdownReport getGoalsReport getFunnelReport getRealtimeReport getRangeEstimate getPortfolioReport
getDiagnostics createDiagnosticToken getUsage listPlans getSubscription getCheckout createCheckout
previewPlanChange changePlan receiveBillingWebhook createExport listExports getExport downloadExport'''.split())
SAFE_READ_REFUSALS = {
    "getOrganizationDeletion": (404, "not_found"),
    "getProjectDeletion": (404, "not_found"),
    "downloadExport": (409, "export_not_ready"),
}
DELETION_EXEMPT = {"getOrganizationDeletion", "requestOrganizationDeletion", "cancelOrganizationDeletion"}
FUTURE = frozenset('''ingestEvents preflightEvents getTrackerScript getTrackerScriptVersion'''.split())
# Path names scoped by their project, not global IDs: the project_id cell proves
# ownership, the name cell proves a refused name changes nothing. A well-formed
# unknown property key is a legitimate new decision, so the refused one is the
# key the fixture already submitted for deletion (409 invalid_state).
NAMED_CHILDREN = frozenset({"environment", "dimension", "property_key"})


def named_child(parameter: str, ids: dict[str, Any]) -> tuple[str, int, str]:
    if parameter == "environment":
        return "foreign_environment", 404, "not_found"
    if parameter == "dimension":
        return "foreign_dimension", 422, "validation_failed"
    return ids["deleted_property_key"], 409, "invalid_state"


# G2-08 / OpenAPI Forbidden: foreign, missing, and deleted org are indistinguishable.
NOT_MEMBER_STATES = ("foreign", "nonexistent", "deleted")
NOT_MEMBER_SCENARIOS = tuple(f"{state}_org" for state in NOT_MEMBER_STATES)
# Well-formed org TypeID with no row (same sentinel as scripts/ci/tenancy_http.py::idor).
NONEXISTENT_ORG_ID = "org_01jcz9b3x4f7m2k8q6r5t0v9wy"


def coverage(inventory: dict[str, Any]) -> dict[str, list[str]]:
    all_ids = {op["operationId"] for op in inventory["operations"]}
    if all_ids != KNOWN | FUTURE:
        raise ValueError(f"explicit operation classification missing/stale: new={sorted(all_ids - KNOWN - FUTURE)}, removed={sorted((KNOWN | FUTURE) - all_ids)}")
    runpy.run_path(str(Path(__file__).with_name("request_bodies.py")))["validate_inventory"](inventory["operations"])
    implemented = {op["operationId"] for op in inventory["operations"] if op["implemented"]}
    if implemented != KNOWN:
        raise ValueError(f"explicit scenarios missing/stale: new={sorted(implemented - KNOWN)}, removed={sorted(KNOWN - implemented)}")
    return {op["operationId"]: (["safe_reads"] if op["method"] == "GET" else ["csrf"])
            + (["session_idor"] if op["operationId"] == "revokeMySession" else [])
            + (["unknown_provider"] if op["csrf"] == "billing-webhook-exempt" else [])
            + (["foreign_body_member"] if op["operationId"] == "transferOwnership" else [])
            + ([*NOT_MEMBER_SCENARIOS, "freeze"] if "org_id" in op["path_ids"] else [])
            + (["foreign_child"] if any(p != "org_id" for p in op["path_ids"]) and "org_id" in op["path_ids"] else [])
            + ([op["request_body"]["scenario"]] if op.get("request_body") else [])
            for op in inventory["operations"] if op["implemented"]}


def org_routes(inventory: dict[str, Any]) -> list[dict[str, Any]]:
    return [op for op in inventory["operations"] if op["implemented"] and "org_id" in op["path_ids"]]


def not_member_cells(inventory: dict[str, Any]) -> list[tuple[str, str, str]]:
    """Offline matrix cells: each mounted /v1/orgs/{org}/… route × {foreign, nonexistent, deleted}.

    live_prefix is the evidence.check scenario stem that the live runner must emit
    for that cell (G2-08 / docs/contracts/api.openapi.yaml Forbidden).
    """
    return [(op["operationId"], state, f"a.not_member.{state}.{op['operationId']}")
            for op in org_routes(inventory) for state in NOT_MEMBER_STATES]


def expected_response(response: Any, status: int, error: str | None, operation: dict[str, Any],
                      support: dict[str, Any], forbidden: tuple[str, ...] = ()) -> str:
    support["assert_equal"](response.status, status, operation["operationId"])
    if status not in operation["responses"]:
        raise AssertionError(f"HTTP {status} missing from OpenAPI responses for {operation['operationId']}")
    if error:
        support["assert_equal"](support["code"](response), error, operation["operationId"])
        assert isinstance(response.payload, dict), "Error body is not an object"
        assert {"code", "message", "request_id"} <= set(response.payload), "Error missing required contract fields"
        request_id = response.payload["request_id"]
        assert str(uuid.UUID(request_id)) == request_id, "Error request_id is not UUID"
        assert response.headers.get("x-request-id") == request_id, "Error request_id/header differs"
    for item in forbidden:
        assert item.encode() not in response.raw, f"foreign data leaked ({operation['operationId']})"
    support["validate_api_cache"](response)
    return f"HTTP {response.status} {support['code'](response) if error else 'contract status'}"


def not_member_exact(response: Any, operation: dict[str, Any], support: dict[str, Any],
                     forbidden: tuple[str, ...] = ()) -> dict[str, Any]:
    """403 not_member with an exact Error body and no distinguishing extras.

    OpenAPI (api.openapi.yaml description + Forbidden): foreign, nonexistent and
    deleted organizations share one body except request_id; existence must not leak.
    """
    expected_response(response, 403, "not_member", operation, support, forbidden)
    keys = set(response.payload)
    if keys != {"code", "message", "request_id"}:
        raise AssertionError(f"not_member body has distinguishing fields: {sorted(keys)}")
    return {key: value for key, value in response.payload.items() if key != "request_id"}


def unchanged_attack(stack: Any, client: Any, operation: dict[str, Any], target: str, body: Any,
                     status: int, error: str, support: dict[str, Any], forbidden: tuple[str, ...]) -> str:
    """Denied requests preserve the complete domain/auth/audit/outbox snapshot.

    Keep the state oracle independent from the response oracle: a wrong status,
    leak or transport failure must never skip the after-snapshot.
    """
    stack.wait_outbox_quiet()
    before = stack.snapshot()
    failures = []
    observed = "request failed"
    result = None
    try:
        result = client.send(operation["method"], target, body)
        observed = expected_response(result, status, error, operation, support)
    except Exception as failure:
        failures.append(f"response oracle: {failure}")
    # A status/contract failure must not suppress the independent leak oracle.
    if result is not None and any(item.encode() in result.raw for item in forbidden):
        failures.append(f"body oracle: foreign data leaked ({operation['operationId']})")
    try:
        stack.wait_outbox_quiet()
        support["assert_equal"](stack.snapshot(), before, "denied request changed domain/auth/audit/outbox state")
    except Exception as failure:
        failures.append(f"state oracle: {failure}")
    if failures:
        raise AssertionError("; ".join(failures))
    return observed + "; complete domain/auth/audit/outbox snapshot unchanged"


def isolation(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
              support: dict[str, Any], fixtures: dict[str, Any]) -> None:
    operations = [op for op in inventory["operations"] if op["implemented"] and "org_id" in op["path_ids"]]
    roles = ("owner", "admin", "viewer", "outsider")
    forbidden = tuple(fixture["b"]["markers"])
    for operation in operations:
        for role in roles:
            client = fixture["users"][role]
            target = fixtures["path"](operation, fixture["b"])
            evidence.check(f"a.foreign_org.{fixture.get('label', 'A')}.{operation['operationId']}.{role}", "403 not_member, no foreign tenant markers",
                lambda c=client, p=target, op=operation: unchanged_attack(stack, c, op, p, fixtures["body"](op, fixture),
                    403, "not_member", support, forbidden), operation["route_evidence"], f"{operation['method']} {operation['path']} as source org {fixture.get('label', 'A')} {role} with foreign tenant ids")
        children = [p for p in operation["path_ids"] if p != "org_id"]
        if not children:
            continue
        # Viewer/admin can be rejected at role admission; owner proves object ownership.
        for parameter in children:
            if parameter in NAMED_CHILDREN:
                value, status, error = named_child(parameter, fixture["a"])
                mixed = {**fixture["a"], parameter: value}
            else:
                mixed = {**fixture["a"], parameter: fixture["b"][parameter]}
                status, error = 404, "not_found"
            target = fixtures["path"](operation, mixed)
            evidence.check(f"a.mixed.{fixture.get('label', 'A')}.{operation['operationId']}.{parameter}", f"{status} {error}, no foreign tenant markers",
                lambda p=target, op=operation, st=status, e=error: unchanged_attack(stack, fixture["users"]["owner"], op, p, fixtures["body"](op, fixture),
                    st, e, support, forbidden), operation["route_evidence"], f"{operation['method']} {operation['path']} source org {fixture.get('label', 'A')} with foreign {parameter}")
        if len(children) > 1:
            mixed = {**fixture["b"], "org_id": fixture["a"]["org_id"]}
            target = fixtures["path"](operation, mixed)
            evidence.check(f"a.mixed-all.{fixture.get('label', 'A')}.{operation['operationId']}", "404 not_found",
                lambda p=target, op=operation: unchanged_attack(stack, fixture["users"]["owner"], op, p, fixtures["body"](op, fixture),
                    404, "not_found", support, forbidden), operation["route_evidence"], "own org + all foreign nested IDs")
    transfer = next(op for op in operations if op["operationId"] == "transferOwnership")
    evidence.check(f"a.transfer-foreign-member.{fixture.get('label', 'A')}", "404 not_found",
        lambda: unchanged_attack(stack, fixture["users"]["owner"], transfer, fixtures["path"](transfer, fixture["a"]),
            {"user_id": fixture["b"]["user_id"], "keep_owner_role": True}, 404, "not_found", support, forbidden),
        transfer["route_evidence"], "own org transferOwnership body user_id from foreign org")


def not_member_matrix(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
                      support: dict[str, Any], fixtures: dict[str, Any]) -> None:
    """Live G2-08 matrix: every mounted org route × {foreign, nonexistent, deleted}.

    Each cell must be 403 not_member with an identical Error body except request_id
    (docs/contracts/api.openapi.yaml Forbidden; backlog 2-06 «403 not_member»).
    """
    operations = org_routes(inventory)
    client = fixture["users"]["outsider"]
    forbidden_b = tuple(fixture["b"]["markers"])
    baselines: dict[str, dict[str, Any]] = {}

    def probe(state: str, operation: dict[str, Any], ids: dict[str, Any],
              forbidden: tuple[str, ...]) -> None:
        target = fixtures["path"](operation, ids)
        body = fixtures["body"](operation, fixture)

        def check(op: dict[str, Any] = operation, path: str = target, payload: Any = body,
                  marks: tuple[str, ...] = forbidden, label: str = state) -> str:
            normalized = not_member_exact(client.send(op["method"], path, payload), op, support, marks)
            prior = baselines.get(op["operationId"])
            if prior is None:
                baselines[op["operationId"]] = normalized
            else:
                support["assert_equal"](normalized, prior,
                    f"not_member body differs across org states for {op['operationId']} ({label})")
            return f"HTTP 403 not_member; exact body matches {label}"

        evidence.check(f"a.not_member.{state}.{operation['operationId']}",
            "403 not_member exact body, identical across org states", check,
            operation["route_evidence"],
            f"{state} org; outsider {operation['method']} {operation['path']}")

    for operation in operations:
        probe("foreign", operation, fixture["b"], forbidden_b)
    missing = {**fixture["a"], "org_id": NONEXISTENT_ORG_ID}
    assert missing["org_id"] not in (fixture["a"]["org_id"], fixture["b"]["org_id"])
    for operation in operations:
        probe("nonexistent", operation, missing, ())
    oid = fixture["uid"](fixture["b"]["org_id"])
    with LIFECYCLE["deletion_fixture"](stack, fixture["users"]["bowner"], "organization", fixture["b"], oid):
        LIFECYCLE["seed_state"](stack, "organization", oid, "deleted")
        for operation in operations:
            probe("deleted", operation, fixture["b"], forbidden_b)


def csrf(inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
         support: dict[str, Any], fixtures: dict[str, Any]) -> None:
    owner = fixture["users"]["owner"]
    stale = fixture["users"]["bowner"].csrf
    mutations = {
        "missing-origin-fetch": {"Origin": "__absent__", "Sec-Fetch-Site": "__absent__"},
        "null-origin": {"Origin": "null"}, "foreign-origin": {"Origin": "https://foreign.example"},
        "ingest-origin": {"Origin": owner.origin.replace("app.", "ingest.")},
        "cross-site": {"Sec-Fetch-Site": "cross-site"},
        "missing-token": {"X-CSRF-Token": "__absent__"}, "wrong-token": {"X-CSRF-Token": "invalid"}, "stale-token": {"X-CSRF-Token": stale},
    }
    for operation in inventory["operations"]:
        if not operation["implemented"] or operation["method"] in ("GET", "HEAD", "OPTIONS"):
            continue
        if operation["csrf"] == "billing-webhook-exempt":
            webhook_ignores_session(operation, owner, mutations, fixture, evidence, support, fixtures)
            continue
        for label, headers in mutations.items():
            target = fixtures["path"](operation, fixture["a"])
            evidence.check(f"b.csrf.{operation['operationId']}.{label}", "403 csrf_invalid",
                lambda p=target, op=operation, h=headers: expected_response(owner.send(op["method"], p, fixtures["body"](op, fixture), h),
                    403, "csrf_invalid", op, support), operation["route_evidence"], f"{operation['method']} {operation['path']} signed-in cookie + {label}")


def webhook_ignores_session(operation: dict[str, Any], owner: Any, mutations: dict[str, dict[str, str]],
                            fixture: dict[str, Any], evidence: Any, support: dict[str, Any],
                            fixtures: dict[str, Any]) -> None:
    """A provider webhook never reads Origin, CSRF or the session (x-csrf-exempt).

    `gate` is never a configured provider, so every mutation of a signed-in
    request must reach the provider lookup (404), never the CSRF layer (403).
    """
    target = fixtures["path"](operation, {**fixture["a"], "provider": "gate"})
    for label, headers in mutations.items():
        evidence.check(f"b.csrf.{operation['operationId']}.{label}", "404 not_found: CSRF and session not consulted",
            lambda h=headers: expected_response(owner.send(operation["method"], target, {}, h), 404, "not_found", operation, support),
            operation["route_evidence"], f"{operation['method']} {operation['path']} signed-in cookie + {label}")


def safe_reads(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
               support: dict[str, Any], fixtures: dict[str, Any]) -> None:
    owner = fixture["users"]["owner"]
    for operation in inventory["operations"]:
        if not operation["implemented"] or operation["method"] != "GET":
            continue
        target = fixtures["path"](operation, fixture["a"])
        def check(op: dict[str, Any] = operation, path: str = target) -> str:
            stack.wait_outbox_quiet()
            before = stack.snapshot()
            result = owner.send("GET", path)
            # The fixture export is failed (no worker runs here): its file is 409.
            expected, error = SAFE_READ_REFUSALS.get(op["operationId"], (200, None))
            observed = expected_response(result, expected, error, op, support)
            support["assert_equal"](stack.snapshot(), before, "GET changed domain state")
            return observed + "; domain snapshot unchanged"
        evidence.check(f"b.safe_reads.{operation['operationId']}", "documented GET; unchanged domain snapshot; no-store", check,
                       operation["route_evidence"], f"snapshot → GET {operation['path']} → snapshot")


def deletion_resource(response: Any, state: str, operation: dict[str, Any], support: dict[str, Any]) -> str:
    expected_response(response, 200, None, operation, support)
    support["assert_equal"](response.payload["state"], state, "deletion resource state")
    return f"HTTP 200; SEEDED deletion resource state={state}"


def freeze(stack: Any, inventory: dict[str, Any], fixture: dict[str, Any], evidence: Any,
           support: dict[str, Any], fixtures: dict[str, Any]) -> None:
    owner = fixture["users"]["owner"]
    org = fixture["a"]["org_id"]
    oid = fixture["uid"](org)
    path = f"/api/v1/orgs/{org}/deletion"
    owner.seed_stepup()
    versions = stack.sql(f'SELECT json_object_agg(id,authz_version) FROM public."user" WHERE id IN (SELECT user_id FROM public.membership WHERE organization_id=\'{oid}\');')
    with LIFECYCLE["deletion_fixture"](stack, owner, "organization", fixture["a"], oid):
        after = json.loads(stack.sql(f'SELECT json_object_agg(id,authz_version) FROM public."user" WHERE id IN (SELECT user_id FROM public.membership WHERE organization_id=\'{oid}\');'))
        evidence.check("c.deletion.authz_version", "every member version increases", lambda: support["assert_equal"](
            all(after[key] > value for key, value in json.loads(versions).items()), True), "public.user.authz_version", "read versions → requestOrganizationDeletion → read versions")
        for state in ("deleting.scheduled", "deleting.fenced", "deleting.purging", "deleting.verifying"):
            LIFECYCLE["seed_state"](stack, "organization", oid, state)
            for operation in inventory["operations"]:
                if not operation["implemented"] or "org_id" not in operation["path_ids"]:
                    continue
                target = fixtures["path"](operation, fixture["a"])
                if operation["operationId"] not in DELETION_EXEMPT:
                    for role in ("owner", "admin", "viewer"):
                        client = fixture["users"][role]
                        evidence.check(f"c.freeze.{state}.{operation['operationId']}.{role}", "409 organization_deleting",
                            lambda op=operation, p=target, c=client: expected_response(c.send(op["method"], p, fixtures["body"](op, fixture)),
                                409, "organization_deleting", op, support), operation["route_evidence"], f"SEEDED org/job={state}; {operation['method']} {operation['path']} as {role}")
                outsider = fixture["users"]["outsider"]
                evidence.check(f"c.outsider.{state}.{operation['operationId']}", "403 not_member",
                    lambda op=operation, p=target: expected_response(outsider.send(op["method"], p, fixtures["body"](op, fixture)),
                        403, "not_member", op, support), operation["route_evidence"], f"SEEDED org/job={state}; outsider {operation['method']} {operation['path']}")
            # GET and repeated POST stay admitted. Cancellation is exercised on the
            # real scheduled state below, and must reject irreversible states.
            for name, method in (("getOrganizationDeletion", "GET"), ("requestOrganizationDeletion", "POST")):
                operation = next(op for op in inventory["operations"] if op["operationId"] == name)
                evidence.check(f"c.exemption.{state}.{name}", "200 deletion resource",
                    lambda op=operation, m=method, s=state: deletion_resource(owner.send(m, path), s, op, support),
                    operation["route_evidence"], f"SEEDED org/job={state}; {method} {path}")
            if state != "deleting.scheduled":
                operation = next(op for op in inventory["operations"] if op["operationId"] == "cancelOrganizationDeletion")
                evidence.check(f"c.exemption.{state}.cancelOrganizationDeletion", "409 deletion_not_cancellable",
                    lambda op=operation: expected_response(owner.send("DELETE", path), 409, "deletion_not_cancellable", op, support),
                    operation["route_evidence"], f"SEEDED org/job={state}; DELETE {path}")
        uid = fixture["uid"](owner.user_id)
        stack.sql(f"UPDATE public.auth_session SET reauth_at=to_timestamp(0) WHERE user_id='{uid}';")
    evidence.check("c.exemption.cancel", "actual cleanup cancellation active without step-up",
                   lambda: support["assert_equal"](stack.sql(f"SELECT lifecycle_state FROM public.organization WHERE id='{oid}';"), "active"),
                   "cancelOrganizationDeletion", "expire reauth_at → finally restore scheduled fixture → real DELETE org/deletion")

