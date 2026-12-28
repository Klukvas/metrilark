"""Shared helpers of the DTO checks: metric arithmetic, time grid, data gaps, TypeIDs.

Rate rounding and the derived-metric check come from rules.py (metrics.md,
«Формат значений»); this module adds what the golden reports do not need:
dictionary order of arbitrary metric subsets, counters as integers, comparison
fields only with a comparison, and gap placement (ADR-0008 п. 10).
"""
from __future__ import annotations

import re
from datetime import date, datetime, timedelta
from decimal import Decimal
from fractions import Fraction
from zoneinfo import ZoneInfo

from . import rules
from .common import fail, parse_instant
from .golden_api import IMPLIED_PATH, operations, request_body_schema, resolve_parameter
from .refmodel import canonical_tz
from .rules import DERIVED_KEYS, RATE_KEYS, SPEC, as_fraction, round4, same_number

__all__ = ["DERIVED_KEYS", "RATE_KEYS", "SPEC", "as_fraction", "canonical_tz", "round4", "same_number"]

METRIC_ORDER = ["visitors", "visits", "pageviews", "events", "server_events", "views_per_visit",
                "bounce_rate", "visit_duration", "time_on_page", "conversion_rate", "goal_events"]
VISIT_LEVEL_KEYS = {"visitors", "visits", "views_per_visit", "bounce_rate", "visit_duration", "conversion_rate"}
COMPARISON_FIELDS = {"previous", "previous_reason", "previous_numerator", "previous_denominator", "change", "change_kind", "change_reason"}
# metrics.md «Формат значений», «Периоды и timezone», «Цели и конверсия»; ADR-0006 п. 8; ADR-0008 п. 10.
NON_HTTP_KEYS = {"now", "body"}  # harness clock and the JSON request body, not HTTP parameters
# A parameter an operation does not declare but documents refusing (getPortfolioReport: «`filter` — 422
# `validation_failed` … до любого чтения»): allowed only in an error case, whose body dto_errors.py checks.
REFUSED_PARAMETERS = {"getPortfolioReport": {"filter": {"path": "query.filter", "code": "not_allowed"}}}
NULL_REASON_KEYS = {"timezone_differs_from_project": {"visitors", "conversion_rate"},
                    "no_denominator": DERIVED_KEYS,
                    "no_visitor_identity": {"conversion_rate"},
                    "not_available_for_other": VISIT_LEVEL_KEYS,
                    "data_unavailable": set(METRIC_ORDER)}
TYPEID_KEYS = {"organization_id": "org", "project_id": "prj", "goal_id": "goal", "primary_goal_id": "goal"}
TYPEID_BODY = re.compile(r"[0-7][0-9a-hjkmnp-tv-z]{25}", re.ASCII)


def is_count(value) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= 0


def local_midnight(day: date, tz: ZoneInfo) -> datetime:
    return datetime(day.year, day.month, day.day, tzinfo=tz)


def shift_local_days(instant: datetime, tz: ZoneInfo, days: int) -> datetime:
    wall = instant.astimezone(tz).replace(tzinfo=None) + timedelta(days=days)
    return wall.replace(tzinfo=tz)


def instant_or_none(text: str | None) -> datetime | None:
    return parse_instant(text) if text else None


def check_metric_order(where: str, metrics: list[dict]) -> list[str]:
    keys = [metric["key"] for metric in metrics]
    positions = [METRIC_ORDER.index(key) for key in keys]
    if positions != sorted(set(positions)):
        fail(where, f"metric keys {keys} are duplicated or not in dictionary order")
    return keys


def check_metric_shape(where: str, metric: dict) -> None:
    key = metric["key"]
    unit, estimate = SPEC[key]
    if metric.get("unit") != unit or metric.get("estimate") != estimate:
        fail(where, f"{key}: unit/estimate must be {unit}/{estimate}")
    if metric.get("suppressed") is not False:
        fail(where, f"{key}: suppressed must be false in v1 (k = 0)")
    if ("basis" in metric) != (key == "visitors"):
        fail(where, f"{key}: basis belongs to visitors only and visitors always has it")
    check_null_reason(where, key, metric.get("value"), metric.get("reason"))
    if key not in DERIVED_KEYS:
        for field in ("value", "previous"):
            if metric.get(field) is not None and not is_count(metric[field]):
                fail(where, f"{key}: {field} of a counter must be a non-negative integer")


def check_null_reason(where: str, key: str, value, reason: str | None, field: str = "value") -> None:
    """A null carries a reason, and the reason must be one that applies to this metric."""
    if (value is None) != (reason is not None):
        fail(where, f"{key}: {field} is null exactly when its reason is set")
    if reason is not None and key not in NULL_REASON_KEYS.get(reason, set()):
        fail(where, f"{key}: null reason {reason} does not apply to {key} (metrics.md)")


def check_derived(where: str, metric: dict) -> tuple[Fraction | None, Fraction | None]:
    """rules.check_derived plus: a zero denominator is reported as no_denominator."""
    current, previous = rules.check_derived(where, metric)
    if metric.get("denominator") == 0 and metric.get("reason") != "no_denominator":
        fail(where, f"{metric['key']}: zero denominator needs reason no_denominator")
    return current, previous


def expected_change(key: str, current, previous, incomplete_baseline: bool) -> tuple[Decimal | None, str | None]:
    if incomplete_baseline:
        return None, "incomplete_baseline"
    if current is None:
        return None, "no_value"
    if previous is None:
        return None, "no_baseline"
    if key in RATE_KEYS:
        return round4(current - previous), None
    if previous == 0:
        return None, "no_baseline"
    return round4((current - previous) / previous), None


def check_change(where: str, metric: dict, current, previous, incomplete_baseline: bool) -> None:
    key = metric["key"]
    kind = "absolute" if key in RATE_KEYS else "relative"
    if metric.get("change_kind") != kind:
        fail(where, f"{key}: change_kind must be {kind}")
    expected, reason = expected_change(key, current, previous, incomplete_baseline)
    if expected is None:
        if metric.get("change") is not None or metric.get("change_reason") != reason:
            fail(where, f"{key}: change must be null with change_reason {reason}")
        if reason == "incomplete_baseline" and (metric.get("previous") is not None or "previous_reason" in metric):
            fail(where, f"{key}: incomplete_baseline requires null previous without previous_reason")
    elif not same_number(metric.get("change"), expected) or "change_reason" in metric:
        fail(where, f"{key}: change {metric.get('change')} != {expected}")


def check_metric(where: str, metric: dict, compare: bool, incomplete_baseline: bool = False) -> None:
    key = metric["key"]
    check_metric_shape(where, metric)
    if key in DERIVED_KEYS:
        current, previous = check_derived(where, metric)
    else:
        current = None if metric.get("value") is None else as_fraction(metric["value"])
        previous = None if metric.get("previous") is None else as_fraction(metric["previous"])
    if compare:
        check_change(where, metric, current, previous, incomplete_baseline)
        if not incomplete_baseline:
            check_null_reason(where, key, metric.get("previous"), metric.get("previous_reason"), "previous")
    elif COMPARISON_FIELDS & metric.keys():
        fail(where, f"{key}: comparison fields without a comparison")


def check_metrics(where: str, metrics: list[dict], compare: bool, incomplete_baseline: bool = False) -> list[str]:
    for metric in metrics:
        check_metric(f"{where}/{metric['key']}", metric, compare, incomplete_baseline)
    return check_metric_order(where, metrics)


def check_typeids(where: str, node, path: str = "") -> None:
    """Every `*_id` scope field of an API response is a TypeID, not a UUID."""
    if isinstance(node, list):
        for index, item in enumerate(node):
            check_typeids(where, item, f"{path}/{index}")
        return
    if not isinstance(node, dict):
        return
    for key, value in node.items():
        prefix = TYPEID_KEYS.get(key)
        if prefix and value is not None:
            head, _, body = str(value).partition("_")
            if head != prefix or not TYPEID_BODY.fullmatch(body):
                fail(where, f"{path}/{key}: {value!r} is not a {prefix}_ TypeID")
        check_typeids(where, value, f"{path}/{key}")


def overlaps(start: datetime, end: datetime, gap: dict) -> bool:
    """An empty actual interval (a period in the future) overlaps nothing."""
    return start < end and parse_instant(gap["from"]) < end and start < parse_instant(gap["to"])


def covered_by_gap(start: datetime, end: datetime, gaps: list[dict]) -> bool:
    """The actual interval [start, end) is non-empty and the union of the gaps covers it (metrics.md «Разрывы данных»)."""
    if start >= end:
        return False
    cursor = start
    for gap in sorted(gaps, key=lambda item: parse_instant(item["from"])):
        if parse_instant(gap["from"]) <= cursor < parse_instant(gap["to"]):
            cursor = parse_instant(gap["to"])
    return cursor >= end


def actual_end(end: datetime, cutoff: datetime | None) -> datetime:
    """End of the actual interval: min(end, `now`) for the current period, min(end, `until`) for the previous."""
    return min(end, cutoff) if cutoff else end


def check_gap_coverage(where: str, metrics: list[dict], covered: bool, previous_covered: bool | None) -> None:
    """`data_unavailable` ⇔ the actual interval is wholly in the gaps; for `previous` — the comparison's.

    `previous_covered` is None when the previous period is not compared (no comparison, incomplete_baseline).
    """
    for metric in metrics:
        key = metric["key"]
        if covered != (metric.get("reason") == "data_unavailable") or (covered and metric.get("value") is not None):
            fail(where, f"{key}: null with data_unavailable exactly when the actual interval is wholly in data gaps"
                        f" (here {'covered' if covered else 'not covered'})")
        if previous_covered is None or "previous" not in metric:
            continue
        if previous_covered != (metric.get("previous_reason") == "data_unavailable") or (
                previous_covered and metric.get("previous") is not None):
            fail(where, f"{key}: previous null with previous_reason data_unavailable exactly when the actual interval"
                        f" of the comparison is wholly in data gaps (here {'covered' if previous_covered else 'not covered'})")


def check_gap_placement(where: str, gaps: list[dict], start: datetime, end: datetime, days: int, tz: ZoneInfo,
                        now: datetime | None = None, until: datetime | None = None) -> None:
    """A gap crosses the actual interval of the period, or with `in_comparison` only that of the comparison period."""
    current_end = actual_end(end, now)
    comparison_start = shift_local_days(start, tz, -days)
    comparison_end = actual_end(start, until)
    for index, gap in enumerate(gaps):
        if parse_instant(gap["from"]) >= parse_instant(gap["to"]):
            fail(where, f"data_gaps[{index}]: empty or reversed interval")
        in_current = overlaps(start, current_end, gap)
        if gap.get("in_comparison", False) == in_current:
            fail(where, f"data_gaps[{index}]: in_comparison must be {not in_current}")
        if not in_current and not overlaps(comparison_start, comparison_end, gap):
            fail(where, f"data_gaps[{index}]: crosses neither the period nor the comparison period")


def check_request(where: str, case: dict, schemas) -> None:
    """`request` holds the query and path parameters of `operation` by their HTTP names, plus `now`."""
    request = case["request"]
    if "from" in request and "to" in request and request["from"] > request["to"]:
        fail(where, f"request from {request['from']} is after to {request['to']}")
    if schemas is None:
        return
    document = schemas.document
    declared = {p["name"]: p for p in (resolve_parameter(document, item) for item in
                                       operations(document).get(case["operation"], []))}
    refused = REFUSED_PARAMETERS.get(case["operation"], {}) if case.get("status") != 200 else {}
    for name, value in request.items():
        if name in NON_HTTP_KEYS or name in refused:
            continue
        if name not in declared:
            fail(where, f"request parameter {name} is not declared by {case['operation']}")
            continue
        for error in schemas.inline(declared[name]["schema"])(value):
            fail(where, f"request.{name}: {error}")
    for name, parameter in declared.items():
        if parameter.get("required") and name not in request and name not in IMPLIED_PATH:
            fail(where, f"required parameter {name} of {case['operation']} is missing")
    check_request_body(where, case, schemas)


def check_request_body(where: str, case: dict, schemas) -> None:
    """`request.body` is the JSON body of an operation that takes one and validates against its requestBody.
    A 400 or 413 refuses the body before it is read, so its body is not validated."""
    schema = request_body_schema(schemas.document, case["operation"])
    body = case["request"].get("body")
    if schema is None:
        if body is not None:
            fail(where, f"{case['operation']} takes no request body")
        return
    if body is None or case.get("status") in (400, 413):
        return
    for error in schemas.inline(schema)(body):
        fail(where, f"request.body: {error}")
