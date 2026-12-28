"""Presentation rules of report metrics (metrics.md «Метрики», «Формат значений», «Сравнение периодов»).

These rules check how a report states its numbers — composition and order,
units, rounding, null reasons, change and low_sample. Which numbers are right
is decided by the reference model (refreport.py).
"""
from __future__ import annotations

from decimal import ROUND_HALF_UP, Decimal
from fractions import Fraction

from .common import fail
from .refmodel import canonical_tz

BASE_KEYS = ["visitors", "visits", "pageviews", "events", "server_events", "views_per_visit", "bounce_rate", "visit_duration"]
GOAL_KEYS = ["conversion_rate", "goal_events"]
SPEC = {  # key -> (unit, estimate)
    "visitors": ("visitor_days", True), "visits": ("count", True), "pageviews": ("count", False),
    "events": ("count", False), "server_events": ("count", False), "views_per_visit": ("ratio", True),
    "bounce_rate": ("fraction", True), "visit_duration": ("seconds", True),
    "conversion_rate": ("fraction", True), "goal_events": ("count", False),
    "time_on_page": ("seconds", True),
}
RATE_KEYS = {"conversion_rate", "bounce_rate"}
DERIVED_KEYS = RATE_KEYS | {"views_per_visit", "visit_duration", "time_on_page"}
LOW_SAMPLE_THRESHOLD = 30


def round4(value: Fraction) -> Decimal:
    """Round half away from zero to 4 decimal places (basis points of a fraction), exactly."""
    exact = Decimal(value.numerator) / Decimal(value.denominator)
    rounded = abs(exact).quantize(Decimal("0.0001"), rounding=ROUND_HALF_UP)
    return rounded if exact >= 0 else -rounded


def as_fraction(value) -> Fraction:
    return Fraction(Decimal(str(value)))


def exact_ratio(numerator, denominator) -> Fraction | None:
    if numerator is None or denominator in (None, 0):
        return None
    return as_fraction(numerator) / as_fraction(denominator)


def same_number(actual, expected: Decimal) -> bool:
    return actual is not None and Decimal(str(actual)) == expected


class ReportContext:
    def __init__(self, case: dict, query: dict, data: dict, goal: dict | None, covered: bool):
        self.query = query
        self.goal = goal
        self.covered = covered  # the actual interval (to `now` or `until`) lies wholly inside declared gaps
        project_tz = case["project"]["timezone"]
        self.foreign_timezone = canonical_tz(query.get("timezone") or project_tz) != canonical_tz(project_tz)
        self.server_goal = (goal or {}).get("source_class") == "trusted_server"
        comparison = data.get("comparison")
        self.incomplete_baseline = bool(comparison) and comparison["from"] < case["project"]["first_analytic_date"]


def expected_null_reason(key: str, context: ReportContext) -> str:
    if context.covered:
        return "data_unavailable"
    if key == "conversion_rate" and context.server_goal:
        return "no_visitor_identity"
    if key in ("visitors", "conversion_rate") and context.foreign_timezone:
        return "timezone_differs_from_project"
    return "no_denominator"


def check_shape(where: str, metrics: list[dict], context: ReportContext) -> None:
    expected_keys = BASE_KEYS + (GOAL_KEYS if context.goal else [])
    actual_keys = [metric["key"] for metric in metrics]
    if actual_keys != expected_keys:
        fail(where, f"metric keys/order {actual_keys} != {expected_keys}")
    for metric in metrics:
        unit, estimate = SPEC.get(metric["key"], (None, None))
        if metric.get("unit") != unit or metric.get("estimate") != estimate:
            fail(where, f"{metric['key']}: unit/estimate must be {unit}/{estimate}")
        if (metric.get("basis") == "daily_unique_sum") != (metric["key"] == "visitors"):
            fail(where, f"{metric['key']}: basis daily_unique_sum belongs to visitors only")
        if metric.get("suppressed") is not False:
            fail(where, f"{metric['key']}: suppressed must be false in v1 (k = 0)")


def check_derived(where: str, metric: dict) -> tuple[Fraction | None, Fraction | None]:
    key = metric["key"]
    current = exact_ratio(metric.get("numerator"), metric.get("denominator"))
    if current is None:
        if metric.get("value") is not None:
            fail(where, f"{key}: value must be null when the denominator is 0")
    elif not same_number(metric.get("value"), round4(current)):
        fail(where, f"{key}: value {metric.get('value')} != {round4(current)}")
    if "denominator" in metric:
        low = metric["denominator"] < LOW_SAMPLE_THRESHOLD or (
            "previous_denominator" in metric and metric["previous_denominator"] < LOW_SAMPLE_THRESHOLD)
        if metric.get("low_sample") != low:
            fail(where, f"{key}: low_sample must be {low}")
    previous = exact_ratio(metric.get("previous_numerator"), metric.get("previous_denominator"))
    if previous is None:
        if metric.get("previous") is not None:
            fail(where, f"{key}: previous must be null when the previous denominator is 0")
    elif not same_number(metric.get("previous"), round4(previous)):
        fail(where, f"{key}: previous {metric.get('previous')} != {round4(previous)}")
    return current, previous


def check_change(where: str, metric: dict, current, previous, context: ReportContext) -> None:
    key = metric["key"]
    expected_kind = "absolute" if key in RATE_KEYS else "relative"
    if metric.get("change_kind") != expected_kind:
        fail(where, f"{key}: change_kind must be {expected_kind}")
    if context.incomplete_baseline:
        expected, reason = None, "incomplete_baseline"
    elif current is None:
        expected, reason = None, "no_value"
    elif previous is None:
        expected, reason = None, "no_baseline"
    elif key in RATE_KEYS:
        expected, reason = round4(current - previous), None
    elif previous == 0:
        expected, reason = None, "no_baseline"
    else:
        expected, reason = round4((current - previous) / previous), None
    if expected is None:
        if metric.get("change") is not None or metric.get("change_reason") != reason:
            fail(where, f"{key}: change must be null with change_reason {reason}")
        if reason == "incomplete_baseline" and (metric.get("previous") is not None or "previous_reason" in metric):
            fail(where, f"{key}: incomplete_baseline requires null previous without previous_reason")
    elif not same_number(metric.get("change"), expected) or "change_reason" in metric:
        fail(where, f"{key}: change {metric.get('change')} != {expected}")


def check_metric(where: str, metric: dict, context: ReportContext) -> None:
    key = metric["key"]
    if key in DERIVED_KEYS:
        current, previous = check_derived(where, metric)
    else:
        current = None if metric.get("value") is None else as_fraction(metric["value"])
        previous = None if metric.get("previous") is None else as_fraction(metric["previous"])
    if metric.get("value") is None and metric.get("reason") != expected_null_reason(key, context):
        fail(where, f"{key}: null value needs reason {expected_null_reason(key, context)}")
    if context.query.get("compare") == "previous_period":
        check_change(where, metric, current, previous, context)
    elif "change_kind" in metric:
        fail(where, f"{key}: comparison fields without compare")


def check_funnel(where: str, funnel: dict, context: ReportContext, requested: dict) -> None:
    if funnel.get("window") != requested.get("window"):
        fail(where, "funnel window differs from request")
    steps = funnel.get("steps")
    if steps is None:
        # Priority of reasons (metrics.md «Разрывы данных»): data_unavailable → timezone_differs_from_project.
        expected = "data_unavailable" if context.covered else (
            "timezone_differs_from_project" if context.foreign_timezone else None)
        if expected is None or funnel.get("reason") != expected:
            fail(where, "funnel without steps only wholly inside data gaps (data_unavailable) "
                        "or in a foreign timezone (timezone_differs_from_project)")
        stray = [field for field in ("numerator", "denominator", "low_sample") if field in funnel]
        if funnel.get("conversion_rate") is not None:
            fail(where, "undefined funnel must have null conversion_rate")
        if stray:
            fail(where, f"undefined funnel must not carry {stray}")
        return
    if context.covered:
        fail(where, "funnel wholly inside data gaps must have steps null with reason data_unavailable")
    if [step["index"] for step in steps] != list(range(1, len(steps) + 1)):
        fail(where, "funnel step indexes must be 1..n")
    if [step["match"] for step in steps] != requested.get("steps"):
        fail(where, "funnel step matches differ from request")
    for index, step in enumerate(steps[1:], start=1):
        previous = steps[index - 1]["visitors"]
        if step["visitors"] > previous or step.get("dropoff") != previous - step["visitors"]:
            fail(where, f"funnel step {index + 1}: visitors/dropoff are wrong")
    if funnel.get("numerator") != steps[-1]["visitors"] or funnel.get("denominator") != steps[0]["visitors"]:
        fail(where, "funnel numerator/denominator must be last/first step visitors")
    if funnel.get("low_sample") != (steps[0]["visitors"] < LOW_SAMPLE_THRESHOLD):
        fail(where, "funnel low_sample is wrong")
    rate = exact_ratio(steps[-1]["visitors"], steps[0]["visitors"])
    if rate is None:
        if funnel.get("conversion_rate") is not None or funnel.get("reason") != "no_denominator":
            fail(where, "funnel with no step-1 visitors: conversion_rate null with reason no_denominator")
    elif not same_number(funnel.get("conversion_rate"), round4(rate)) or "reason" in funnel:
        fail(where, f"funnel conversion_rate {funnel.get('conversion_rate')} != {round4(rate)} (no reason)")
