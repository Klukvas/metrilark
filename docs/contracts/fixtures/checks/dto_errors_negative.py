"""Self-test of the refusal checks (dto_errors.py): broken copies of errors.json cases and of api.openapi.yaml.

`mutated(file, case_id, mutate)` is dto.py's factory; it is passed in so this module does not import dto.py.
"""
from __future__ import annotations

import copy
from typing import Callable

from .common import NegativeCase
from .dto_errors import check_documented_field_codes, check_documented_statuses

Mutated = Callable[[str, str, Callable[[dict], None]], Callable[[object], None]]


def _set(path: tuple, value) -> Callable[[dict], None]:
    def mutate(case: dict) -> None:
        node = case
        for key in path[:-1]:
            node = node[key]
        node[path[-1]] = value
    return mutate


def _drop(path: tuple) -> Callable[[dict], None]:
    def mutate(case: dict) -> None:
        node = case
        for key in path[:-1]:
            node = node[key]
        del node[path[-1]]
    return mutate


def _server_step_first(case: dict) -> None:
    steps = case["request"]["body"]["steps"]
    steps[0] = {"type": "event", "name": "invoice_paid", "source_class": "trusted_server"}


def _undocumented_diagnostics_500(schemas) -> None:
    document = copy.deepcopy(schemas.document)
    del document["paths"]["/v1/orgs/{org_id}/projects/{project_id}/diagnostics"]["get"]["responses"]["500"]
    check_documented_statuses(document)


def _settings_without_request_body(schemas) -> None:
    document = copy.deepcopy(schemas.document)
    del document["paths"]["/v1/orgs/{org_id}/projects/{project_id}/settings"]["patch"]["requestBody"]
    check_documented_statuses(document)


def _goals_without_503(schemas) -> None:
    document = copy.deepcopy(schemas.document)
    del document["paths"]["/v1/orgs/{org_id}/projects/{project_id}/goals"]["get"]["responses"]["503"]
    check_documented_statuses(document)


def _primary_goal_without_server_code(schemas) -> None:
    document = copy.deepcopy(schemas.document)
    member = document["components"]["schemas"]["ProjectPatch"]["properties"]["primary_goal_id"]
    member["description"] = "Цель этого проекта или null; чужая или несуществующая — 422 `code: not_found`."
    check_documented_field_codes(document)


def negative_cases(mutated: Mutated) -> list[NegativeCase]:
    def errors(case_id: str, mutate: Callable[[dict], None]) -> Callable[[object], None]:
        return mutated("errors.json", case_id, mutate)

    return [
        NegativeCase("dto: ProjectPatch.primary_goal_id does not name no_visitor_identity (4-02/4-03 backend gaps)",
                     _primary_goal_without_server_code, needs_schema=True, expect="names no field code"),
        NegativeCase("dto: 503 of listGoals missing from api.openapi.yaml (4-02/4-03 backend gaps)",
                     _goals_without_503, needs_schema=True, expect="listGoals: api.openapi.yaml documents"),
        NegativeCase("dto: reports_restoring from goals, which never read ClickHouse (4-02/4-03 backend gaps)",
                     errors("err-goals-unavailable", _set(("response", "code"), "reports_restoring")),
                     expect="does not document 503 reports_restoring"),
        NegativeCase("dto: 503 of the settings without Retry-After (4-02/4-03 backend gaps)",
                     errors("err-settings-unavailable", _drop(("headers",))), expect="503 needs Retry-After"),
        NegativeCase("dto: 500 of getDiagnostics missing from api.openapi.yaml (4-02/4-03 S0, R3)",
                     _undocumented_diagnostics_500, needs_schema=True, expect="getDiagnostics: api.openapi.yaml documents"),
        NegativeCase("dto: updateProjectSettings loses its requestBody in api.openapi.yaml (4-02/4-03 S0)",
                     _settings_without_request_body, needs_schema=True, expect="requestBody disagrees"),
        NegativeCase("dto: already_exists from createFunnel, which has no uniqueness (4-02 S0)",
                     errors("err-create-funnel-limit", _set(("response", "code"), "already_exists")),
                     expect="does not document 409 already_exists"),
        NegativeCase("dto: write refusal without its request body (4-02 S0)",
                     errors("err-create-goal-exists", _drop(("request", "body"))), expect="needs request.body"),
        NegativeCase("dto: request body breaks the operation's requestBody schema (4-02 S0)",
                     errors("err-create-funnel-limit", _set(("request", "body", "steps"), [{"type": "pageview", "path": "/"}])),
                     needs_schema=True, expect="request.body: steps"),
        NegativeCase("dto: request body on an operation that takes none (4-02 S0)",
                     errors("err-diagnostics-not-member", _set(("request", "body"), {"environment": "production"})),
                     needs_schema=True, expect="takes no request body"),
        NegativeCase("dto: field path does not point into the request body (4-02 S0)",
                     errors("err-settings-domain-public-suffix", _set(("response", "details", "fields", 0, "path"), "/domains/3")),
                     expect="does not point into request.body"),
        NegativeCase("dto: body operation names a field as a query parameter (4-02 S0)",
                     errors("err-primary-goal-server", _set(("response", "details", "fields", 0, "path"), "query.primary_goal_id")),
                     expect="as a JSON Pointer"),
        NegativeCase("dto: validation_failed without details.fields (4-02 S0)",
                     errors("err-create-funnel-server-step", _drop(("response", "details"))), expect="details.fields"),
        NegativeCase("dto: browser event step refused as a server step (4-02 S0, G1)",
                     errors("err-create-funnel-server-step", _set(("request", "body", "steps", 1, "source_class"), "public_browser")),
                     expect="only as a server step"),
        NegativeCase("dto: server step reported after an earlier server step (4-02 S0, G1)",
                     errors("err-create-funnel-server-step", _server_step_first), expect="an earlier step breaks first"),
        NegativeCase("dto: server step refused with another field code (4-02 S0, G1)",
                     errors("err-create-funnel-server-step", _set(("response", "details", "fields", 0, "code"), "not_allowed")),
                     expect="invalid_format only"),
        NegativeCase("dto: 428 precondition_required although If-Match was sent (4-02 S0)",
                     errors("err-settings-precondition-required", _set(("request", "If-Match"), '"7"')),
                     expect="the request has no If-Match"),
        NegativeCase("dto: 412 version_conflict without If-Match (4-02 S0)",
                     errors("err-settings-version-conflict", _drop(("request", "If-Match"))), expect="428 without If-Match first"),
        NegativeCase("dto: settings field error with a weak ETag (4-02 S0)",
                     errors("err-settings-domain-public-suffix", _set(("request", "If-Match"), 'W/"7"')),
                     expect="strong ETag"),
        NegativeCase("dto: 503 without Retry-After (4-02/4-03 S0)",
                     errors("err-diag-token-restoring", _drop(("headers",))), expect="503 needs Retry-After"),
        NegativeCase("dto: Retry-After on a 409 (4-02/4-03 S0)",
                     errors("err-diag-token-project-deleting", _set(("headers",), {"Retry-After": "5"})),
                     expect="429 and 503 only"),
        NegativeCase("dto: version_conflict with details (4-02 S0)",
                     errors("err-settings-version-conflict", _set(("response", "details"), {"required_role": "admin"})),
                     expect="carries no details"),
        NegativeCase("dto: scope outside rate_limited (4-02/4-03 S0)",
                     errors("err-diagnostics-unavailable", _set(("response", "scope"), "project")), expect="carries no scope"),
        NegativeCase("dto: diagnostic token limit with the report queue scope (4-03 S0)",
                     errors("err-diag-token-rate-limited", _set(("response", "scope"), "organization")),
                     expect="scope project"),
        NegativeCase("dto: diagnostic token limit past one hour (4-03 S0)",
                     errors("err-diag-token-rate-limited", _set(("headers", "Retry-After"), "7200")), expect="1–3600"),
        NegativeCase("dto: portfolio period_in_future while the easternmost project's today has begun (4-02 S0)",
                     errors("err-portfolio-period-in-future", _set(("request", "now"), "2026-11-12T08:30:00Z")),
                     expect="easternmost project"),
        NegativeCase("dto: portfolio period_in_future without the projects' timezones (4-02 S0)",
                     errors("err-portfolio-period-in-future", _drop(("context",))), expect="portfolio_timezones"),
        NegativeCase("dto: portfolio filter refused with another field (4-02 S0)",
                     errors("err-portfolio-filter-not-allowed", _set(("response", "details", "fields", 0, "path"), "query.filter[0]")),
                     expect="refuses filter"),
        NegativeCase("dto: portfolio filter in an answer other than its refusal (4-02 S0)",
                     errors("err-portfolio-unavailable", _set(("request", "filter"), ["path:is:/pricing"])),
                     expect="refuses filter"),
        NegativeCase("dto: a third export while two run waits until the day window frees (4-13 S1)",
                     errors("err-export-two-running", _set(("headers", "Retry-After"), "5400")),
                     expect="waits Retry-After 60"),
        NegativeCase("dto: the export limit without the running jobs it was hit at (4-13 S1)",
                     errors("err-export-daily-limit", _drop(("context",))), expect="running_exports"),
        NegativeCase("dto: a third download stream limited for the organization (4-13 S1)",
                     errors("err-export-download-streams", _set(("response", "scope"), "organization")),
                     expect="scope user"),
        NegativeCase("dto: deletion_rate_limited waits longer than a day (4-13 S1)",
                     errors("err-property-deletion-rate-limited", _set(("headers", "Retry-After"), "90000")),
                     expect="deletion_rate_limited waits"),
        NegativeCase("dto: the audit refuses an admin naming admin as the required role (4-13 S1)",
                     errors("err-audit-insufficient-role", _set(("response", "details", "required_role"), "admin")),
                     expect="required_role: owner"),
        NegativeCase("dto: an unsatisfiable range answered with an Error body (4-13 S1)",
                     errors("err-export-expired", _set(("status",), 416)), expect="does not document 416"),
    ]
