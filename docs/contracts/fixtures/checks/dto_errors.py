"""DTO checks of refusals (errors.json): which status and `Error.code` each operation answers, and what the
body, the headers and the request of a refusal must agree on.

The tables follow what crates/api answers and api.openapi.yaml documents; the documented statuses, roles and
request bodies are checked against api.openapi.yaml for drift (dto.py). Report rules: ReportError and
FromQuery (4-01 S0); goals, funnels, project settings and diagnostics: 4-02/4-03 S0; their 503 without
PostgreSQL: 4-02/4-03 backend gaps. Export, property registry and audit refusals of the 4-13 service screens:
4-13 S1 (api.openapi.yaml; the export limits — 4-06 decision 0-31 and D-15).
"""
from __future__ import annotations

import re
from datetime import date
from zoneinfo import ZoneInfo

from .common import FIXTURES, fail, load_json, parse_instant
from .dto_common import REFUSED_PARAMETERS, canonical_tz
from .dto_reports import REPORT_422_CODES, REPORT_503_CODES, REPORT_OPS, check_retention_limits
from .golden_api import operation_objects, request_body_schema

DELETING = {"project_deleting", "organization_deleting"}
RESTORING = {"temporarily_unavailable", "reports_restoring"}
# The Error.code of a status unless the operation's row says otherwise (OpenAPI shared responses).
STATUS_CODES = {400: {"invalid_payload"}, 401: {"unauthorized"}, 403: {"not_member", "insufficient_role"},
                404: {"not_found"}, 409: DELETING, 412: {"version_conflict"}, 413: {"payload_too_large"},
                422: {"validation_failed"}, 428: {"precondition_required"}, 429: {"rate_limited"},
                500: {"internal_error"}, 503: {"temporarily_unavailable"}}
REPORT = {422: REPORT_422_CODES, 503: REPORT_503_CODES}
WRITE = {403: {"not_member", "insufficient_role", "csrf_invalid"}}  # session + csrf (crates/api http.rs)
REPORT_STATUSES = {401, 403, 404, 409, 422, 429, 500, 503}
BODY_STATUSES = {400, 401, 403, 404, 409, 413, 422}
PROJECT_READ_STATUSES = {401, 403, 404, 409, 503}  # a project child without a body: reads and deletes
OBJECT_STATUSES = {401, 403, 404, 409}  # one object of a project or organization, no documented 503 (4-13 S1)
STEP_UP = {403: WRITE[403] | {"reauth_required"}}  # x-step-up: a stale step-up is 403 reauth_required


def _table(statuses: set[int], overrides: dict[int, set[str]] | None = None) -> dict[int, frozenset[str]]:
    merged = {**STATUS_CODES, **(overrides or {})}
    return {status: frozenset(merged[status]) for status in sorted(statuses)}


OPERATION_CODES: dict[str, dict[int, frozenset[str]]] = {
    **{op: _table(REPORT_STATUSES, REPORT) for op in REPORT_OPS},
    "getPortfolioReport": _table(REPORT_STATUSES - {404}, REPORT),
    "getRealtimeReport": _table(REPORT_STATUSES, {503: RESTORING}),
    "getRangeEstimate": _table(REPORT_STATUSES, {503: RESTORING}),
    "getDiagnostics": _table({401, 403, 404, 409, 422, 500, 503}, {503: RESTORING}),
    "createDiagnosticToken": _table(BODY_STATUSES | {429, 500, 503},
                                    {**WRITE, 409: DELETING | {"already_exists"}, 503: RESTORING}),
    "updateProject": _table(BODY_STATUSES | {503}, {**WRITE, 503: RESTORING}),
    # Goals, funnels, event names and settings read PostgreSQL only: without it they answer 503
    # temporarily_unavailable with Retry-After (crates/api projects/error.rs, ApiError::unavailable).
    "listGoals": _table(PROJECT_READ_STATUSES),
    "createGoal": _table(BODY_STATUSES | {503}, {**WRITE, 409: DELETING | {"already_exists", "limit_exceeded"}}),
    "updateGoal": _table(BODY_STATUSES | {503}, WRITE),
    "deleteGoal": _table(PROJECT_READ_STATUSES, WRITE),
    "listFunnels": _table(PROJECT_READ_STATUSES),
    "createFunnel": _table(BODY_STATUSES | {503}, {**WRITE, 409: DELETING | {"limit_exceeded"}}),
    "getFunnel": _table(PROJECT_READ_STATUSES),
    "updateFunnel": _table(BODY_STATUSES | {503}, WRITE),
    "deleteFunnel": _table(PROJECT_READ_STATUSES, WRITE),
    "listEventNames": _table(PROJECT_READ_STATUSES),
    "getProjectSettings": _table(PROJECT_READ_STATUSES),
    "listPropertyKeys": _table(PROJECT_READ_STATUSES | {422}),
    "updateProjectSettings": _table(BODY_STATUSES | {412, 428, 503}, {**WRITE, 409: DELETING | {"invalid_state"}}),
    # 4-13 service screens. approve refuses a deleted key with 409 invalid_state (ADR-0007).
    "approvePropertyKey": _table(OBJECT_STATUSES, {**WRITE, 409: DELETING | {"invalid_state"}}),
    "denyPropertyKey": _table(OBJECT_STATUSES, WRITE),
    "requestPropertyDeletion": _table(BODY_STATUSES | {429}, {**STEP_UP, 429: {"deletion_rate_limited"}}),
    "getPropertyDeletion": _table(OBJECT_STATUSES),
    "createExport": _table(BODY_STATUSES | {429, 503}, {**WRITE, **REPORT}),
    "listExports": _table({401, 403, 409, 422}),
    "getExport": _table(OBJECT_STATUSES),
    # 416 answers with an empty body: no Error code fits it.
    "downloadExport": _table({401, 403, 404, 409, 410, 416, 429, 500, 503},
                             {409: DELETING | {"export_not_ready"}, 410: {"export_expired"}, 416: set(),
                              503: RESTORING}),
    "listAuditEvents": _table({401, 403, 409, 422, 503}),
}
OPERATION_STATUSES = {op: set(table) for op, table in OPERATION_CODES.items()}
ADMIN_OPERATIONS = {"updateProject", "createDiagnosticToken", "createGoal", "updateGoal", "deleteGoal",
                    "createFunnel", "updateFunnel", "deleteFunnel", "updateProjectSettings",
                    "approvePropertyKey", "denyPropertyKey", "requestPropertyDeletion"}
OWNER_OPERATIONS = {"listAuditEvents"}
# `x-required-role` of each operation above. Every member holds at least viewer, so a viewer operation never
# answers insufficient_role; the drift against api.openapi.yaml is checked in dto.py.
REQUIRED_ROLES = {op: "owner" if op in OWNER_OPERATIONS else "admin" if op in ADMIN_OPERATIONS else "viewer"
                  for op in OPERATION_CODES}
# Operations with a requestBody (drift-checked).
BODY_OPERATIONS = (ADMIN_OPERATIONS - {"deleteGoal", "deleteFunnel", "approvePropertyKey", "denyPropertyKey"}) \
    | {"createExport"}
FUNNEL_WRITES = {"createFunnel", "updateFunnel"}
# Codes whose body may carry `details` (ErrorDetails); `scope` belongs to rate_limited only (Error.scope).
DETAILED_CODES = {"validation_failed", "invalid_query", "insufficient_role", "filter_not_allowed",
                  "range_too_large", "raw_not_retained", "history_not_retained"}
RETRY_AFTER_REPORT_QUEUE = (4, 6)  # 5 s ± 20 % (ADR-0004 п. 12)
RETRY_AFTER_UNAVAILABLE = (1, 300)  # OpenAPI Unavailable: Retry-After required, 1–300
RETRY_AFTER_DIAGNOSTIC_TOKENS = (1, 3600)  # 20 tokens per project per sliding hour (diagnostic_tokens.rs)
# createExport: a third job while two run waits 60 s (the release moment is unknown); the 21st job of a
# sliding day waits until the oldest row leaves the window (decision 0-31). downloadExport: a third stream of
# the user always waits 60 s (D-15 of the 4-06 slicing).
EXPORT_RUNNING_RETRY_AFTER = 60
RETRY_AFTER_SLIDING_DAY = (1, 86400)
DOWNLOAD_STREAMS_RETRY_AFTER = 60
# FromQuery (m3-35): field codes of 422 validation_failed at query.from, not values of Error.code.
PERIOD_FIELD_CODES = {"from_after_to", "period_too_long", "period_in_future"}
MAX_PERIOD_DAYS = 762  # 25 months — the aggregate retention of the paid plan
SERVER_STEP = re.compile(r"/steps/(\d+)/source_class", re.ASCII)
STRONG_ETAG = re.compile(r'"[1-9][0-9]{0,8}"', re.ASCII)  # ETag of getProjectSettings: "<config_version>"
# updateProjectSettings reads If-Match before the settings: only 428 comes without it (projects/mod.rs).
IF_MATCH_READ_FIRST = {404, 409, 412, 422}
NO_PROJECTS_ZONE = "Etc/UTC"


def check_documented_statuses(document: dict) -> None:
    """OPERATION_CODES and BODY_OPERATIONS are the error responses and request bodies of api.openapi.yaml."""
    objects = operation_objects(document)
    for name, table in sorted(OPERATION_CODES.items()):
        responses = objects.get(name, {}).get("responses", {})
        documented = {int(status) for status in responses if not str(status).startswith("2")}
        if documented != set(table):
            fail("dto:statuses", f"{name}: api.openapi.yaml documents {sorted(documented)}, "
                                 f"the error checks assume {sorted(table)}")
        if ("requestBody" in objects.get(name, {})) != (name in BODY_OPERATIONS):
            fail("dto:statuses", f"{name}: requestBody disagrees with the error checks")


def _component(document: dict, schema: dict) -> dict:
    """The schema a local `$ref` points at, or the schema itself."""
    ref = schema.get("$ref", "")
    return document["components"]["schemas"][ref.rsplit("/", 1)[-1]] if ref.startswith("#/components/schemas/") else schema


def check_documented_field_codes(document: dict) -> None:
    """A refusal of a top-level member of a request body (errors.json) names its field code in that member's
    description, so a client learns every code from the schema it sends (stale ProjectPatch.primary_goal_id,
    4-02/4-03 backend gaps)."""
    for case in load_json(FIXTURES / "dto" / "errors.json")["cases"]:
        operation = case["operation"]
        schema = request_body_schema(document, operation) if operation in BODY_OPERATIONS else None
        if schema is None:
            continue
        properties = _component(document, schema).get("properties", {})
        for field in case["response"].get("details", {}).get("fields", []):
            member = field["path"].removeprefix("/")
            if not field["path"].startswith("/") or member not in properties:
                continue
            description = properties[member].get("description", "")
            if not re.search(rf"\b{re.escape(field['code'])}\b", description):
                fail(f"dto/errors.json:{case['id']}", f"{operation}: the description of /{member} names no field "
                                                      f"code {field['code']} that the API answers")


def check_period_fields(where: str, case: dict, context: dict) -> None:
    """Period rules of FromQuery: 422 validation_failed, `details.fields[{path: query.from, code}]`, and the
    request really breaks the rule. The portfolio's «today» is the easternmost project's
    (`context.portfolio_timezones`; UTC without projects)."""
    error, request = case["response"], case["request"]
    for field in error.get("details", {}).get("fields", []):
        code = field["code"]
        if code not in PERIOD_FIELD_CODES:
            continue
        if error["code"] != "validation_failed" or field["path"] != "query.from":
            fail(where, f"{code} is a field of 422 validation_failed at query.from")
        first, last = date.fromisoformat(request["from"]), date.fromisoformat(request["to"])
        if code == "period_too_long" and (last - first).days + 1 <= MAX_PERIOD_DAYS:
            fail(where, f"period_too_long needs a period longer than {MAX_PERIOD_DAYS} days")
        if code == "period_in_future":
            check_period_in_future(where, case, context, first)


def check_period_in_future(where: str, case: dict, context: dict, first: date) -> None:
    request, operation = case["request"], case["operation"]
    if "now" not in request:
        fail(where, "period_in_future needs request.now")
        return
    now = parse_instant(request["now"])
    if operation == "getPortfolioReport":
        if "portfolio_timezones" not in context:
            fail(where, "period_in_future of the portfolio needs context.portfolio_timezones")
            return
        zones = context["portfolio_timezones"] or [NO_PROJECTS_ZONE]
        today = max(now.astimezone(ZoneInfo(canonical_tz(zone))).date() for zone in zones)
        if first <= today:
            fail(where, "period_in_future of the portfolio needs from later than today of the easternmost project")
    elif operation in REPORT_OPS:
        tz = ZoneInfo(canonical_tz(request.get("timezone", context["project_timezone"])))
        if first <= now.astimezone(tz).date():
            fail(where, "period_in_future needs from later than today in the report timezone")


def check_insufficient_role(where: str, operation: str, error: dict) -> None:
    """403 insufficient_role names the operation's `x-required-role`, which must be above viewer (Forbidden)."""
    role = REQUIRED_ROLES[operation]
    if role == "viewer":
        fail(where, f"{operation} requires viewer, which every member holds: it never answers insufficient_role")
    elif error.get("details") != {"required_role": role}:
        fail(where, f"insufficient_role of {operation}: details is exactly {{required_role: {role}}} (x-required-role)")


def retry_after(case: dict) -> int | None:
    value = case.get("headers", {}).get("Retry-After", "")
    return int(value) if value.isdigit() else None


def check_headers(where: str, case: dict) -> None:
    """Retry-After is the only header of a refusal: required with 503 (1–300), absent outside 429 and 503."""
    headers, status = case.get("headers", {}), case["status"]
    if set(headers) - {"Retry-After"}:
        fail(where, f"headers {sorted(set(headers) - {'Retry-After'})}: a refusal carries Retry-After only")
    seconds = retry_after(case)
    low, high = RETRY_AFTER_UNAVAILABLE
    if status == 503 and (seconds is None or not low <= seconds <= high):
        fail(where, f"503 needs Retry-After of {low}–{high} s (OpenAPI Unavailable)")
    elif status not in (429, 503) and "Retry-After" in headers:
        fail(where, f"Retry-After comes with 429 and 503 only, not with {status}")


def check_rate_limited(where: str, case: dict) -> None:
    error, seconds = case["response"], retry_after(case)
    if case["operation"] == "createDiagnosticToken":
        low, high = RETRY_AFTER_DIAGNOSTIC_TOKENS
        if error.get("scope") != "project" or seconds is None or not low <= seconds <= high:
            fail(where, f"diagnostic token rate_limited needs scope project and Retry-After {low}–{high} s")
        return
    if case["operation"] == "createExport":
        check_export_limit(where, case, error, seconds)
        return
    if case["operation"] == "downloadExport":
        if error.get("scope") != "user" or seconds != DOWNLOAD_STREAMS_RETRY_AFTER:
            fail(where, f"a third download stream is rate_limited with scope user and Retry-After "
                        f"{DOWNLOAD_STREAMS_RETRY_AFTER}")
        return
    low, high = RETRY_AFTER_REPORT_QUEUE
    if error.get("scope") != "organization" or seconds is None or not low <= seconds <= high:
        fail(where, "report queue rate_limited needs scope organization and Retry-After 5 ± 20 %")


def check_export_limit(where: str, case: dict, error: dict, seconds: int | None) -> None:
    """The organization's export limit: `context.running_exports` says which of its two limits was hit."""
    low, high = RETRY_AFTER_SLIDING_DAY
    if error.get("scope") != "organization" or seconds is None or not low <= seconds <= high:
        fail(where, f"the export limit is rate_limited with scope organization and Retry-After {low}–{high} s")
    running = case.get("context", {}).get("running_exports")
    if running not in (0, 1, 2):
        fail(where, "an export limit case names context.running_exports (0–2)")
    elif running == 2 and seconds != EXPORT_RUNNING_RETRY_AFTER:
        fail(where, f"a third export while two run waits Retry-After {EXPORT_RUNNING_RETRY_AFTER}")


def check_deletion_rate_limited(where: str, case: dict) -> None:
    seconds, (low, high) = retry_after(case), RETRY_AFTER_SLIDING_DAY
    if seconds is not None and not low <= seconds <= high:
        fail(where, f"deletion_rate_limited waits a Retry-After of {low}–{high} s (DeletionRateLimited)")


def check_body_shape(where: str, error: dict) -> None:
    code = error["code"]
    if code == "internal_error" and {"details", "scope"} & error.keys():
        fail(where, "internal_error carries neither details nor scope (OpenAPI InternalError)")
    elif "details" in error and code not in DETAILED_CODES:
        fail(where, f"{code} carries no details")
    if "scope" in error and code != "rate_limited":
        fail(where, f"{code} carries no scope: it is a field of 429 rate_limited")
    if code == "validation_failed" and not error.get("details", {}).get("fields"):
        fail(where, "validation_failed names the broken fields in details.fields")


def pointer_target(body, pointer: str):
    """The member of `body` at a JSON Pointer, or KeyError."""
    node = body
    for token in pointer.split("/")[1:] if pointer != "/" else []:
        token = token.replace("~1", "/").replace("~0", "~")
        node = node[int(token)] if isinstance(node, list) and token.isdigit() else node[token]
    return node


def check_field_paths(where: str, case: dict) -> None:
    """A query operation names `query.<name>`; a body operation a JSON Pointer into `request.body` that the
    request supplied (only `required` points at a missing member)."""
    body = case["request"].get("body")
    for field in case["response"].get("details", {}).get("fields", []):
        path = field["path"]
        if case["operation"] not in BODY_OPERATIONS:
            if not path.startswith("query."):
                fail(where, f"{path}: a query operation names its fields as query.<name>")
            continue
        if not path.startswith("/"):
            fail(where, f"{path}: a body operation names its fields as a JSON Pointer")
            continue
        if field["code"] == "required" or body is None:
            continue
        try:
            pointer_target(body, path)
        except (KeyError, IndexError, TypeError):
            fail(where, f"{path} does not point into request.body")


def is_server_step(step: dict) -> bool:
    return step.get("type") == "event" and step.get("source_class") == "trusted_server"


def check_server_step(where: str, case: dict) -> None:
    """Funnel steps are browser conditions (FunnelInput.steps): the API refuses the first step that breaks,
    a server step as 422 at `/steps/<i>/source_class` with `invalid_format` (crates/control goal.rs)."""
    steps = case["request"].get("body", {}).get("steps") or []
    for field in case["response"].get("details", {}).get("fields", []):
        match = SERVER_STEP.fullmatch(field["path"])
        if not match or int(match[1]) >= len(steps):
            continue
        index = int(match[1])
        step = steps[index]
        if field["code"] != "invalid_format":
            fail(where, f"{field['path']}: a step's source_class is refused with invalid_format only")
        if "source_class" not in step or (step.get("type") == "event" and not is_server_step(step)):
            fail(where, f"{field['path']}: an event step is refused at source_class only as a server step "
                        "(trusted_server)")
        if any(is_server_step(earlier) or (earlier.get("type") == "pageview" and "source_class" in earlier)
               for earlier in steps[:index]):
            fail(where, f"{field['path']}: an earlier step breaks first, and the API names the first one")


def check_if_match(where: str, case: dict) -> None:
    tag, status = case["request"].get("If-Match"), case["status"]
    if status == 428 and tag is not None:
        fail(where, "428 precondition_required: the request has no If-Match")
    elif status in IF_MATCH_READ_FIRST and tag is None:
        fail(where, f"{status} {case['response']['code']}: updateProjectSettings answers 428 without If-Match first")
    if tag is not None and status != 412 and not STRONG_ETAG.fullmatch(tag):
        fail(where, 'If-Match is the strong ETag "<config_version>" of getProjectSettings')


def check_refused_parameters(where: str, case: dict) -> None:
    """A documented refusal of a parameter the operation does not declare: exactly that field, before any read."""
    for name, field in REFUSED_PARAMETERS.get(case["operation"], {}).items():
        if name not in case["request"]:
            continue
        error = case["response"]
        if case["status"] != 422 or error["code"] != "validation_failed" or error.get("details") != {"fields": [field]}:
            fail(where, f"{case['operation']} refuses {name} with 422 validation_failed "
                        f"[{{path: {field['path']}, code: {field['code']}}}] before any read")


def check_request_shape(where: str, case: dict) -> None:
    operation, body = case["operation"], case["request"].get("body")
    if operation in BODY_OPERATIONS and body is None:
        fail(where, f"{operation} needs request.body (its JSON request body)")
    if operation in FUNNEL_WRITES:
        check_server_step(where, case)
    if operation == "updateProjectSettings":
        check_if_match(where, case)
    check_refused_parameters(where, case)


def check_error(where: str, case: dict, context: dict) -> None:
    error, status, request = case["response"], case["status"], case["request"]
    if error["code"] not in OPERATION_CODES[case["operation"]].get(status, set()):
        fail(where, f"{case['operation']} does not document {status} {error['code']}")
    check_body_shape(where, error)
    check_headers(where, case)
    check_request_shape(where, case)
    check_field_paths(where, case)
    if error["code"] == "insufficient_role":
        check_insufficient_role(where, case["operation"], error)
    check_period_fields(where, case, context)
    details = error.get("details", {})
    if error["code"] in ("range_too_large", "raw_not_retained", "history_not_retained"):
        check_retention_limits(where, error["code"], details.get("allowed_period"), request, context)
    if error["code"] == "filter_not_allowed":
        filters = request.get("filter", [])
        paths = {f"query.filter[{index}]" for index in range(len(filters))}
        if not details.get("fields") or any(field["path"] not in paths for field in details["fields"]):
            fail(where, "filter_not_allowed must point at the offending query.filter[i]")
    if error["code"] == "rate_limited":
        check_rate_limited(where, case)
    if error["code"] == "deletion_rate_limited":
        check_deletion_rate_limited(where, case)
