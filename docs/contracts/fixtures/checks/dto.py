"""DTO fixtures of the reference screens 1-06/1-07/1-08 (dto/*.json, gate finding G-31).

Each file holds response bodies of one screen block under an OpenAPI component
(`schema`, overridden per case for a single-resource read); each case names its
`operation`, HTTP `status` and query `request`
(plus `now`, the moment the server handles the request). `context` (file level,
overridden per case) carries facts the body does not: project timezone and
`first_analytic_date`, and for diagnostics the ingestion-side state the status
is derived from.

Besides schema validation the module recomputes what can be recomputed from the
body and its context with exact arithmetic (metrics.md): rate and average values
from numerators and denominators, `previous`, `change`, `low_sample`, portfolio
totals, timeseries grid and data gaps, breakdown `(other)` nulls (ADR-0006 п. 8),
the diagnostics status order and `next_steps` rules, error codes per operation.
Billing files (`screen: 4-04`) have no file-level schema and go to dto_billing.py; export
files (`screen: 4-06`) likewise go to dto_exports.py, and the audit and property key deletion files
of the 4-13 service screens (`screen: 4-13`) to dto_service.py.
"""
from __future__ import annotations

import copy
from typing import Callable

from .common import FIXTURES, NegativeCase, fail, load_json
from .dto_billing import BILLING_SCREEN, check_billing_doc, negative_cases as billing_negative_cases
from .dto_common import check_request, check_typeids
from .dto_diagnostics import check_diagnostics, check_range_estimate
from .dto_exports import EXPORT_SCREEN, check_export_doc, negative_cases as export_negative_cases
from .dto_portfolio import check_portfolio
from .dto_projects import OPERATIONS as PROJECT_OPERATIONS, check_response as check_project_response
from .dto_realtime import check_realtime
from .auth import operations
from .dto_errors import (OPERATION_STATUSES, REQUIRED_ROLES, check_documented_field_codes,
                         check_documented_statuses, check_error)
from .dto_errors_negative import negative_cases as error_negative_cases
from .dto_reports import REPORT_OPS, check_envelope
from .dto_service import SERVICE_SCREEN, check_service_doc, negative_cases as service_negative_cases

DTO_DIR = FIXTURES / "dto"
SCREENS = {"1-06", "1-07", "1-08", "3-10"}


DOC_CHECKS: dict[str, Callable[[str, dict, dict], None]] = {
    "ReportEnvelope": check_envelope, "PortfolioReport": check_portfolio, "Diagnostics": check_diagnostics,
    "Error": check_error, "RangeEstimate": check_range_estimate, "RealtimeReport": check_realtime,
    **{schema: check_project_response for schema in PROJECT_OPERATIONS.values()},
}


def check_case_header(where: str, case: dict, schema: str) -> bool:
    operation, status = case.get("operation"), case.get("status")
    # A refusal of a project read (errors.json) goes by the error table below, like every other operation's.
    if (operation in PROJECT_OPERATIONS and schema != "Error") or schema in PROJECT_OPERATIONS.values():
        if status != 200 or schema != PROJECT_OPERATIONS.get(operation):
            fail(where, f"{operation} does not document status {status} with schema {schema}")
            return False
        return True
    if operation not in OPERATION_STATUSES:
        fail(where, f"unknown operation {operation}")
        return False
    is_error = schema == "Error"
    if is_error != (status != 200) or (is_error and status not in OPERATION_STATUSES[operation]):
        fail(where, f"{operation} does not document status {status} with schema {schema}")
        return False
    if schema == "ReportEnvelope" and operation not in REPORT_OPS:
        fail(where, f"{operation} does not return a ReportEnvelope")
        return False
    return True


def check_doc(where: str, doc: dict, schemas) -> None:
    if doc.get("screen") == BILLING_SCREEN:
        check_billing_doc(where, doc, schemas)
        return
    if doc.get("screen") == EXPORT_SCREEN:
        check_export_doc(where, doc, schemas)
        return
    if doc.get("screen") == SERVICE_SCREEN:
        check_service_doc(where, doc, schemas)
        return
    schema = doc["schema"]
    if doc.get("screen") not in SCREENS or schema not in DOC_CHECKS:
        fail(where, f"screen must be one of {sorted(SCREENS)} and schema one of {sorted(DOC_CHECKS)}")
        return
    seen: set[str] = set()
    for case in doc["cases"]:
        here = f"{where}#{case.get('id')}"
        if case.get("id") in seen or not case.get("title"):
            fail(here, "case id must be unique and the case needs a title")
        seen = seen | {case.get("id")}
        case_schema = case.get("schema", schema)
        if case_schema not in DOC_CHECKS:
            fail(here, f"unknown case schema {case_schema}")
            continue
        if case_schema != schema and case.get("operation") not in PROJECT_OPERATIONS:
            fail(here, "schema overrides belong to the 1-06 read operations only")
            continue
        case_validate = schemas.openapi(case_schema) if schemas else None
        schema_errors = case_validate(case["response"]) if case_validate else []
        for error in schema_errors:
            fail(here, error)
        check_typeids(here, case["response"])
        if schema_errors or not check_case_header(here, case, case_schema):
            continue
        check_request(here, case, schemas)
        DOC_CHECKS[case_schema](here, case, {**doc.get("context", {}), **case.get("context", {})})


def dto_files() -> list:
    return sorted(DTO_DIR.glob("*.json"))


def check_required_roles(document: dict) -> None:
    """REQUIRED_ROLES of the error checks is the `x-required-role` of api.openapi.yaml."""
    ops = operations(document)
    for name, role in sorted(REQUIRED_ROLES.items()):
        declared = ops.get(name, {}).get("x-required-role")
        if declared != role:
            fail("dto:roles", f"{name}: x-required-role is {declared}, the error checks assume {role}")


def check(schemas) -> int:
    if schemas is not None:
        check_required_roles(schemas.document)
        check_documented_statuses(schemas.document)
        check_documented_field_codes(schemas.document)
    count = 0
    for path in dto_files():
        doc = load_json(path)
        check_doc(f"dto/{path.name}", doc, schemas)
        count += len(doc["cases"])
    return count


def _mutated(file_name: str, case_id: str, mutate: Callable[[dict], None]) -> Callable[[object], None]:
    """Run check_doc on a deep copy of one file whose case `case_id` was changed by `mutate`."""
    def run(schemas) -> None:
        doc = copy.deepcopy(load_json(DTO_DIR / file_name))
        mutate(next(case for case in doc["cases"] if case["id"] == case_id))
        check_doc(f"selftest:dto/{file_name}", doc, schemas)
    return run


def _metric(metrics: list[dict], key: str) -> dict:
    return next(metric for metric in metrics if metric["key"] == key)


def _wrong_total(case: dict) -> None:
    _metric(case["response"]["totals"]["metrics"], "pageviews")["value"] += 1


def _wrong_rate(case: dict) -> None:
    _metric(case["response"]["data"]["breakdown"]["rows"][0]["metrics"], "bounce_rate")["value"] = 0.4291


def _value_inside_gap(case: dict) -> None:
    point = case["response"]["data"]["timeseries"]["points"][2]
    point["value"] = 100
    del point["reason"]


def _csp_for_server(case: dict) -> None:
    case["response"]["next_steps"].insert(0, "check_csp")


def _visit_metric_in_other(case: dict) -> None:
    visits = _metric(case["response"]["data"]["breakdown"]["other"]["metrics"], "visits")
    visits["value"] = 5
    del visits["reason"]


def _extra_property(case: dict) -> None:
    case["response"]["projects"][0]["bounce_rate"] = 0.5


def _overlapping_points(case: dict) -> None:
    points = case["response"]["data"]["timeseries"]["points"]
    points[1]["start"] = points[0]["start"]


def _uuid_scope(case: dict) -> None:
    case["response"]["scope"]["project_id"] = "0190f5c2-0000-7000-8000-0000000000a1"


def _wrong_status(case: dict) -> None:
    case["response"]["status"] = "accepted"


def _total_rate_averaged(case: dict) -> None:
    conversion = _metric(case["response"]["totals"]["metrics"], "conversion_rate")
    conversion["numerator"], conversion["denominator"] = 2, 100


def _misspelt_parameter(case: dict) -> None:
    case["request"]["timezon"] = "Europe/Kyiv"


def _from_after_to(case: dict) -> None:
    case["request"]["from"], case["request"]["to"] = case["request"]["to"], case["request"]["from"]


def _period_already_started(case: dict) -> None:
    case["request"]["now"] = "2026-11-12T08:00:00Z"


def _period_field_at_to(case: dict) -> None:
    case["response"]["details"]["fields"][0]["path"] = "query.to"


def _report_insufficient_role(case: dict) -> None:
    case["operation"] = "getOverviewReport"
    case["request"] = {"environment": "production", "from": "2026-11-01", "to": "2026-11-07"}


def _comparison_error_on_data_block(case: dict) -> None:
    case["response"]["errors"][0]["block"] = "breakdown"
    del case["response"]["data"]["breakdown"]


def _undocumented_internal_error(case: dict) -> None:
    case["operation"] = "updateProject"
    case["request"] = {"body": {"name": "Магазин"}}


def _daily_as_weekly(case: dict) -> None:
    case["request"]["interval"] = "week"
    case["response"]["data"]["timeseries"]["interval"] = "week"


def _null_counter(case: dict) -> None:
    events = _metric(case["response"]["data"]["metrics"], "events")
    events["value"], events["reason"] = None, "no_denominator"


def _impossible_state(case: dict) -> None:
    case["context"]["state"]["ever_accepted"] = False


def _counters_not_from_state(case: dict) -> None:
    case["response"]["counters"]["bots"] += 1


def _block_still_present(case: dict) -> None:
    case["response"]["errors"][0]["block"] = "metrics"


def _old_check_keeps_accepted(case: dict) -> None:
    case["response"]["status"] = "accepted"
    case["response"]["next_steps"] = []


def _steps_out_of_table(case: dict) -> None:
    case["response"]["next_steps"] = ["retry_check", "check_environment"]


def _foreign_alias_timezone(case: dict) -> None:
    case["response"]["period"]["timezone"] = "UTC"


def _funnel_counted_in_gap(case: dict) -> None:
    case["response"]["data"]["funnel"] = {
        "window": "visit", "unit": "visitor_days", "estimate": True,
        "steps": [{"index": 1, "match": {"type": "pageview", "path": "/pricing"}, "visitors": 0},
                  {"index": 2, "match": {"type": "event", "name": "signup"}, "visitors": 0, "dropoff": 0}],
        "conversion_rate": None, "numerator": 0, "denominator": 0, "low_sample": True, "reason": "no_denominator"}


def _set_response(path: tuple, value) -> Callable[[dict], None]:
    def mutate(case: dict) -> None:
        node = case["response"]
        for key in path[:-1]:
            node = node[key]
        node[path[-1]] = value
    return mutate


def _collection_receiving(case: dict) -> None:
    for project in case["response"]["projects"]:
        project["collection"]["status"] = "receiving" if project["collection"]["last_accepted_at"] else "never_received"


def _previous_zero_in_gap(case: dict) -> None:
    pageviews = _metric(case["response"]["data"]["metrics"], "pageviews")
    pageviews["previous"], pageviews["change"] = 0, None
    del pageviews["previous_reason"]


def _project_null_without_gap(case: dict) -> None:
    pageviews = _metric(case["response"]["projects"][3]["metrics"], "pageviews")
    pageviews.update(value=None, reason="data_unavailable", previous=None, previous_reason="data_unavailable",
                     change=None, change_reason="no_value")


def _realtime_window_from_now(case: dict) -> None:
    case["response"]["window"] = {"from": "2026-11-11T11:50:00Z", "to": "2026-11-11T12:20:00Z"}


def _realtime_tie_reversed(case: dict) -> None:
    pages = case["response"]["pages"]
    pages[2], pages[3] = pages[3], pages[2]


def _realtime_case_insensitive_tie(case: dict) -> None:
    """`/Z` (0x5A) sorts before `/a` (0x61) by bytes; a case-insensitive order puts it after."""
    pages = case["response"]["pages"]
    pages[2], pages[3] = {"path": "/a", "pageviews": 6}, {"path": "/Z", "pageviews": 6}


def _realtime_null_before_tied_name(case: dict) -> None:
    case["response"]["sources"] = [{"referrer_source": "Bing", "pageviews": 21}, {"referrer_source": None, "pageviews": 16},
                                   {"referrer_source": "Google", "pageviews": 16}]


def _history_allowed_after_floor(case: dict) -> None:
    case["response"]["details"]["allowed_period"] = {"from": "2025-11-20", "to": "2025-11-30", "max_days": 11}


def _other_catalog_project(case: dict) -> None:
    case["response"] = copy.deepcopy(load_json(DTO_DIR / "projects.json")["cases"][0]["response"]["items"][1])


def _wrong_project_component(case: dict) -> None:
    case["schema"] = "OrganizationSummaryList"
    case["response"] = {"items": []}


def _event_name_tie_reversed(case: dict) -> None:
    items = case["response"]["items"]
    items[2], items[3] = items[3], items[2]


def _property_key_tie_reversed(case: dict) -> None:
    items = case["response"]["items"]
    items[0], items[1] = items[1], items[0]


def _over_project_limit_hidden(case: dict) -> None:
    items = case["response"]["items"]
    template = next(item for item in items if item["status"] == "allowed")
    items[:] = [{**copy.deepcopy(template), "key": f"key_{index:03d}", "events_7d": 0} for index in range(101)]


def _token_replaced(case: dict) -> None:
    case["context"]["state"]["last_check"]["reason_code"] = "diagnostic_token_replaced"
    case["response"]["reason_code"] = "diagnostic_token_replaced"


def _expired_reason_on_live_token(case: dict) -> None:
    check = case["context"]["state"]["last_check"]
    check["issued_at"], check["expires_at"] = "2026-11-11T09:50:00Z", "2026-11-11T10:05:00Z"
    case["response"]["checked_at"] = check["issued_at"]
    case["response"]["active_checks"] = [{"source_class": check["source_class"], "expires_at": check["expires_at"]}]


def _active_after_expired_check(case: dict) -> None:
    case["response"]["active_checks"] = [{"source_class": "public_browser", "expires_at": "2026-11-11T10:10:00Z"}]


def _older_token_outlives_last(case: dict) -> None:
    case["response"]["active_checks"].append({"source_class": "public_browser", "expires_at": "2026-11-11T10:10:00Z"})


def _hourly_token_reason(case: dict) -> None:
    case["context"]["state"]["rejected_by_code_1h"] = {"hostname_not_allowed": 5}
    case["response"]["reason_code"] = "diagnostic_token_exhausted"
    case["response"]["next_steps"] = ["retry_check"]


def _session_as_diagnostics(case: dict) -> None:
    case["operation"] = "getDiagnostics"
    case["context"] = {"organization_id": "org_01j3tw4000e00800000000005h",
                       "project_id": "prj_01j3tw4000e008000000000051"}
    case["request"] = {"org_id": case["context"]["organization_id"],
                       "project_id": case["context"]["project_id"],
                       "environment": "production", "now": case["request"]["now"]}


def negative_cases() -> list[NegativeCase]:
    return billing_negative_cases() + export_negative_cases() + service_negative_cases() + \
        error_negative_cases(_mutated) + [
        NegativeCase("dto: CurrentUser omits required email change status",
                     _mutated("session.json", "session-current",
                              lambda case: case["response"]["user"].pop("email_change_pending")),
                     needs_schema=True, expect="'email_change_pending' is a required property"),
        NegativeCase("dto: CurrentUser email change status is not a boolean",
                     _mutated("session.json", "session-current",
                              _set_response(("user", "email_change_pending"), "false")),
                     needs_schema=True, expect="is not of type 'boolean'"),
        NegativeCase("dto: CurrentUser omits required trial availability",
                     _mutated("session.json", "session-current",
                              lambda case: case["response"]["user"].pop("trial_available")),
                     needs_schema=True, expect="'trial_available' is a required property"),
        NegativeCase("dto: CurrentUser trial availability is not a boolean",
                     _mutated("session.json", "session-current",
                              _set_response(("user", "trial_available"), "false")),
                     needs_schema=True, expect="is not of type 'boolean'"),
        NegativeCase("dto: CurrentSession masquerades as a diagnostics response",
                     _mutated("session.json", "session-current", _session_as_diagnostics),
                     expect="does not document status 200 with schema CurrentSession"),
        NegativeCase("dto: getProject returns another valid project",
                     _mutated("projects.json", "project-current", _other_catalog_project),
                     expect="getProject ID must match context"),
        NegativeCase("dto: per-case schema override disagrees with operation",
                     _mutated("projects.json", "project-current", _wrong_project_component),
                     expect="does not document status 200 with schema OrganizationSummaryList"),
        NegativeCase("dto: event name suggestions out of events_7d order",
                     _mutated("event-names.json", "event-names-top",
                              lambda case: case["response"]["items"].reverse()),
                     expect="events_7d descending, then by name"),
        NegativeCase("dto: event name suggestions tie broken against the name",
                     _mutated("event-names.json", "event-names-top", _event_name_tie_reversed),
                     expect="events_7d descending, then by name"),
        NegativeCase("dto: property key registry tie broken against the key",
                     _mutated("property-keys.json", "property-keys-registry", _property_key_tie_reversed),
                     expect="events_7d descending, then by key"),
        NegativeCase("dto: 101 live property keys without over_project_limit",
                     _mutated("property-keys.json", "property-keys-registry", _over_project_limit_hidden),
                     expect="over_project_limit must be true"),
        NegativeCase("dto: a property key hold that begins after now (4-13 S1)",
                     _mutated("property-keys.json", "property-keys-held",
                              _set_response(("property_key_hold", "held_at"), "2026-11-12T07:30:00Z")),
                     expect="held_at is later than now"),
        NegativeCase("dto: a property key list without property_key_hold (C1 backend)",
                     _mutated("property-keys.json", "property-keys-empty",
                              lambda case: case["response"].pop("property_key_hold")),
                     needs_schema=True, expect="'property_key_hold' is a required property"),
        NegativeCase("dto: a property key hold that names its key (4-13 S1)",
                     _mutated("property-keys.json", "property-keys-held",
                              _set_response(("property_key_hold", "key"), "customer_email")),
                     needs_schema=True, expect="is not valid under any of the given schemas"),
        NegativeCase("dto: pageview offered as an event name suggestion",
                     _mutated("event-names.json", "event-names-top",
                              _set_response(("items", 0, "name"), "pageview")),
                     needs_schema=True, expect="does not match"),
        NegativeCase("dto: environment public ID has an invalid checksum",
                     _mutated("environments.json", "environment-production",
                              _set_response(("public_id",), "mlk_prod_pk_" + "0" * 33)),
                     expect="valid matching public ID"),
        NegativeCase("dto: project path and context differ",
                     _mutated("projects.json", "project-current",
                              lambda case: case["request"].update(project_id="prj_01j3tw4000e00800000000007b")),
                     expect="request project_id must match context"),
        NegativeCase("dto: session organizations differ from listOrganizations",
                     _mutated("session.json", "session-current",
                              _set_response(("organizations",), [])), expect="session organizations must equal"),
        NegativeCase("dto: backend read DTO leaks a secret",
                     _mutated("backend-keys.json", "backend-keys-active",
                              _set_response(("items", 0, "name"), "mlk_prod_sk_" + "A" * 49)), expect="backend secret"),
        NegativeCase("dto: zero previous for a comparison wholly in a gap (N-03)",
                     _mutated("overview.json", "overview-previous-in-gap", _previous_zero_in_gap),
                     expect="previous null with previous_reason data_unavailable"),
        NegativeCase("dto: portfolio project data_unavailable over a partial gap (N-03)",
                     _mutated("portfolio.json", "portfolio-four-projects-compare", _project_null_without_gap),
                     expect="null with data_unavailable exactly"),
        NegativeCase("dto: funnel wholly in a gap counted as zeros (N-03)",
                     _mutated("funnel.json", "funnel-data-unavailable", _funnel_counted_in_gap), expect="data_unavailable"),
        NegativeCase("dto: foreign timezone before data_unavailable in a funnel (N-03)",
                     _mutated("funnel.json", "funnel-foreign-timezone-in-gap",
                              _set_response(("data", "funnel", "reason"), "timezone_differs_from_project")),
                     expect="funnel without steps only"),
        NegativeCase("dto: is_complete before the watermark reached midnight (m-06)",
                     _mutated("funnel.json", "funnel-after-midnight", _set_response(("freshness", "is_complete"), True)),
                     expect="freshness.is_complete must be False"),
        NegativeCase("dto: raw_not_retained allowed_period before raw_floor_date (m-33)",
                     _mutated("errors.json", "err-raw-not-retained",
                              _set_response(("details", "allowed_period"), {"from": "2025-11-14", "to": "2025-11-30", "max_days": 17})),
                     expect="must not start before raw_floor_date"),
        NegativeCase("dto: allowed_period for a period wholly older than raw (m-33)",
                     _mutated("errors.json", "err-raw-not-retained-whole-period",
                              _set_response(("details",), {"allowed_period": {"from": "2025-10-15", "to": "2025-10-31", "max_days": 17}})),
                     expect="no allowed_period when the whole period"),
        NegativeCase("dto: range_too_large before raw_not_retained (limit priority)",
                     _mutated("range-estimate.json", "range-raw-floor-before-budget",
                              _set_response(("limit_reason",), "range_too_large")),
                     expect="gives raw_not_retained first"),
        NegativeCase("dto: stale outcome flush ignored by diagnostics (N-01)",
                     _mutated("diagnostics.json", "diag-outcome-flush-stale", _wrong_status), expect="by the status order"),
        NegativeCase("dto: stale outcome flush ignored by the portfolio collection status",
                     _mutated("portfolio.json", "portfolio-outcome-flush-stale", _collection_receiving),
                     expect="collection.status must be check_unavailable"),
        NegativeCase("dto: portfolio total is not the sum of projects",
                     _mutated("portfolio.json", "portfolio-four-projects-compare", _wrong_total), expect="sum over projects"),
        NegativeCase("dto: portfolio rate total not from summed numerators",
                     _mutated("portfolio.json", "portfolio-four-projects-compare", _total_rate_averaged),
                     expect="conversion_rate.numerator"),
        NegativeCase("dto: breakdown rate does not match numerator/denominator",
                     _mutated("breakdown.json", "bd-path-truncated", _wrong_rate), expect="bounce_rate: value"),
        NegativeCase("dto: non-null timeseries point inside a data gap",
                     _mutated("timeseries.json", "ts-data-gaps", _value_inside_gap), expect="data_unavailable"),
        NegativeCase("dto: check_csp offered for a server check",
                     _mutated("diagnostics.json", "diag-not-detected-server", _csp_for_server), expect="browser-only"),
        NegativeCase("dto: diagnostics status breaks the status order",
                     _mutated("diagnostics.json", "diag-not-detected-server", _wrong_status), expect="by the status order"),
        NegativeCase("dto: visit metric in (other) of an event dimension",
                     _mutated("breakdown.json", "bd-path-truncated", _visit_metric_in_other),
                     expect="not_available_for_other"),
        NegativeCase("dto: overlapping timeseries points",
                     _mutated("timeseries.json", "ts-day-compare", _overlapping_points), expect="gap or overlap"),
        NegativeCase("dto: UUID instead of a TypeID in scope",
                     _mutated("timeseries.json", "ts-day-compare", _uuid_scope), expect="TypeID"),
        NegativeCase("dto: extra property in a closed schema",
                     _mutated("portfolio.json", "portfolio-four-projects-compare", _extra_property),
                     needs_schema=True, expect="Additional properties"),
        NegativeCase("dto: request parameter not declared by the operation",
                     _mutated("timeseries.json", "ts-day-compare", _misspelt_parameter),
                     needs_schema=True, expect="timezon is not declared"),
        NegativeCase("dto: request from after to",
                     _mutated("range-estimate.json", "range-overview-aggregates", _from_after_to),
                     expect="is after to"),
        NegativeCase("dto: daily points relabelled as weeks",
                     _mutated("timeseries.json", "ts-day-compare", _daily_as_weekly), expect="for interval week"),
        NegativeCase("dto: counter null with a rate-only reason",
                     _mutated("partial-error.json", "partial-comparison-failed", _null_counter),
                     expect="no_denominator does not apply to events"),
        NegativeCase("dto: diagnostics state contradicts itself",
                     _mutated("diagnostics.json", "diag-accepted-with-active-checks", _impossible_state),
                     expect="ever_accepted"),
        NegativeCase("dto: partial error names a block that is still in data",
                     _mutated("partial-error.json", "partial-comparison-failed", _block_still_present),
                     expect="must be missing from data"),
        NegativeCase("dto: accepted check older than 24 h keeps the status accepted",
                     _mutated("diagnostics.json", "diag-no-traffic-after-check", _old_check_keeps_accepted),
                     expect="by the status order"),
        NegativeCase("dto: replaced token as the last check (4-03 S0)",
                     _mutated("diagnostics.json", "diag-rejected-token-expired", _token_replaced),
                     expect="never the last check"),
        NegativeCase("dto: diagnostic_token_expired on a live token (4-03 S0)",
                     _mutated("diagnostics.json", "diag-rejected-token-expired", _expired_reason_on_live_token),
                     expect="expires_at has passed"),
        NegativeCase("dto: live rejected last check missing from active_checks (4-03 S0)",
                     _mutated("diagnostics.json", "diag-rejected-token-exhausted", _set_response(("active_checks",), [])),
                     expect="live last check must be listed"),
        NegativeCase("dto: active check after the last check expired (4-03 S0)",
                     _mutated("diagnostics.json", "diag-not-detected-server", _active_after_expired_check),
                     expect="expired last check leaves no active check"),
        NegativeCase("dto: an older token outlives the last check (4-03 S0)",
                     _mutated("diagnostics.json", "diag-rejected-token-exhausted", _older_token_outlives_last),
                     expect="no later than the last check"),
        NegativeCase("dto: active check without any check (4-03 S0)",
                     _mutated("diagnostics.json", "diag-rejected-hourly-no-check",
                              _set_response(("active_checks",), [{"source_class": "public_browser",
                                                                  "expires_at": "2026-11-11T10:05:00Z"}])),
                     expect="no token can be active"),
        NegativeCase("dto: hourly reason_code not the most frequent of the hour (4-03 S0)",
                     _mutated("diagnostics.json", "diag-rejected-hourly-no-check",
                              _set_response(("reason_code",), "invalid_payload")),
                     expect="most frequent refusal of the last hour"),
        NegativeCase("dto: token reason without a last check (4-03 S0)",
                     _mutated("diagnostics.json", "diag-rejected-hourly-no-check", _hourly_token_reason),
                     expect="only from the last check's token"),
        NegativeCase("dto: next_steps out of the table order",
                     _mutated("diagnostics.json", "diag-no-traffic", _steps_out_of_table), expect="Diagnostics.next_steps"),
        NegativeCase("dto: alias instead of the canonical timezone in period",
                     _mutated("timeseries.json", "ts-foreign-timezone-visitors", _foreign_alias_timezone),
                     expect="canonical name"),
        NegativeCase("dto: diagnostics counters do not echo the state",
                     _mutated("diagnostics.json", "diag-accepted-with-active-checks", _counters_not_from_state),
                     expect="counters must be"),
        NegativeCase("dto: realtime window hangs on now instead of processed_until (N3-19)",
                     _mutated("realtime.json", "realtime-window", _realtime_window_from_now), expect="minute of processed_until"),
        NegativeCase("dto: realtime top-10 tie not broken by the key (N3-19)",
                     _mutated("realtime.json", "realtime-window", _realtime_tie_reversed), expect="tie is broken"),
        NegativeCase("dto: realtime tie ordered case-insensitively instead of by bytes (N3-19)",
                     _mutated("realtime.json", "realtime-window", _realtime_case_insensitive_tie), expect="tie is broken"),
        NegativeCase("dto: realtime null source before a tied name (N3-19)",
                     _mutated("realtime.json", "realtime-window", _realtime_null_before_tied_name), expect="tie is broken"),
        NegativeCase("dto: history_not_retained allowed_period not from agg_floor_date (m3-35)",
                     _mutated("errors.json", "err-history-not-retained", _history_allowed_after_floor),
                     expect="must start at agg_floor_date"),
        NegativeCase("dto: period_in_future for a period that has already started (4-01 S0, G2)",
                     _mutated("errors.json", "err-period-in-future", _period_already_started),
                     expect="from later than today"),
        NegativeCase("dto: period_in_future not at query.from (4-01 S0, G2)",
                     _mutated("errors.json", "err-period-in-future", _period_field_at_to), expect="at query.from"),
        NegativeCase("dto: internal_error with details (4-01 S0, G1)",
                     _mutated("errors.json", "err-internal-error",
                              _set_response(("details",), {"fields": [{"path": "query.from", "code": "invalid_format"}]})),
                     expect="neither details nor scope"),
        NegativeCase("dto: 500 on an operation that does not document it (4-01 S0, G1)",
                     _mutated("errors.json", "err-internal-error", _undocumented_internal_error),
                     expect="does not document status 500"),
        NegativeCase("dto: insufficient_role from a report read every member may call (4-01 S0b)",
                     _mutated("errors.json", "err-insufficient-role-primary-goal", _report_insufficient_role),
                     expect="never answers insufficient_role"),
        NegativeCase("dto: insufficient_role without the operation's x-required-role (4-01 S0b)",
                     _mutated("errors.json", "err-insufficient-role-primary-goal",
                              _set_response(("details",), {"required_role": "owner"})),
                     expect="x-required-role"),
        NegativeCase("dto: internal_error refuses a data block at HTTP 200 (4-01 S0b)",
                     _mutated("breakdown.json", "bd-foreign-comparison-internal-error", _comparison_error_on_data_block),
                     expect="comparison side only"),
        NegativeCase("dto: partial internal_error with details (4-01 S0b)",
                     _mutated("breakdown.json", "bd-foreign-comparison-internal-error",
                              _set_response(("errors", 0, "details"), {"fields": [{"path": "query.compare", "code": "x"}]})),
                     expect="neither details nor scope"),
    ]
