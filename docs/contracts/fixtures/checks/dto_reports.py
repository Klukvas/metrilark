"""DTO checks of project reports: envelope, overview, goals, timeseries, breakdown, retention limits.

ReportEnvelope rules: scope and period echo the request, `is_current_interval_incomplete`
from `now`, the comparison period and `until` (metrics.md, «Сравнение периодов»), data
gap placement, one data block per operation, partial errors in `errors[]`. Refusals with an HTTP
error status: dto_errors.py.
"""
from __future__ import annotations

import re
from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone
from types import SimpleNamespace
from typing import Callable
from zoneinfo import ZoneInfo

from . import rules
from .common import fail, parse_instant
from .dto_common import (DERIVED_KEYS, SPEC, VISIT_LEVEL_KEYS, as_fraction, canonical_tz, check_derived,
                         actual_end, check_gap_coverage, check_gap_placement, check_metrics, check_null_reason, covered_by_gap, is_count, local_midnight, round4,
                         shift_local_days)
from .rules import BASE_KEYS, GOAL_KEYS

BREAKDOWN_KEYS = ["visitors", "visits", "pageviews", "events", "bounce_rate"]
EVENT_DIMENSION = re.compile(r"(path|name|prop:.+)", re.ASCII)
REPORT_OPS = {"getOverviewReport": "metrics", "getTimeseriesReport": "timeseries",
              "getBreakdownReport": "breakdown", "getGoalsReport": "goals", "getFunnelReport": "funnel"}
# Codes a report refuses with at 422 and 503, as a whole or as one block of errors[] (ReportError, Unavailable).
REPORT_422_CODES = frozenset({"validation_failed", "invalid_query", "filter_not_allowed", "range_too_large",
                              "raw_not_retained", "history_not_retained"})
REPORT_503_CODES = frozenset({"temporarily_unavailable", "reports_restoring"})
# A comparison side the server could not compute (breakdown_sides.rs, 4-01 S0b): only that side is refused.
COMPARISON_ONLY_CODES = {"internal_error"}


@dataclass(frozen=True)
class ReportView:
    first: date
    last: date
    tz: ZoneInfo
    now: datetime
    foreign: bool
    comparison: dict | None
    incomplete_baseline: bool
    gaps: tuple = ()

    @property
    def until(self) -> datetime | None:
        return parse_instant(self.comparison["until"]) if self.comparison and "until" in self.comparison else None

    @property
    def covered(self) -> bool:
        """The actual interval (to min(end, now)) lies wholly inside the declared gaps."""
        return covered_by_gap(self.start, actual_end(self.end, self.now), list(self.gaps))

    @property
    def previous_covered(self) -> bool | None:
        """The same for the comparison (to min(start of the period, until)); None when it is not compared."""
        if self.comparison is None or self.incomplete_baseline:
            return None
        start = shift_local_days(self.start, self.tz, -self.days)
        return covered_by_gap(start, actual_end(self.start, self.until), list(self.gaps))

    @property
    def days(self) -> int:
        return (self.last - self.first).days + 1

    @property
    def start(self) -> datetime:
        return local_midnight(self.first, self.tz)

    @property
    def end(self) -> datetime:
        return local_midnight(self.last + timedelta(days=1), self.tz)

    def includes_today(self) -> bool:
        return self.first <= self.now.astimezone(self.tz).date() <= self.last


def report_view(where: str, case: dict, context: dict) -> ReportView:
    request, response = case["request"], case["response"]
    period = response["period"]
    project_tz = context["project_timezone"]
    if period["timezone"] != canonical_tz(request.get("timezone", project_tz)):
        fail(where, "period.timezone must be the canonical name of the request timezone (default: project timezone)")
    if (period["from"], period["to"]) != (request["from"], request["to"]):
        fail(where, "period dates must echo the request")
    scope = response["scope"]
    expected_scope = (context["organization_id"], context["project_id"], request["environment"])
    if (scope["organization_id"], scope["project_id"], scope["environment"]) != expected_scope:
        fail(where, "scope must match the case context and the requested environment")
    comparison = response["data"].get("comparison")
    first_day = date.fromisoformat(context["first_analytic_date"])
    return ReportView(first=date.fromisoformat(period["from"]), last=date.fromisoformat(period["to"]),
                      tz=ZoneInfo(period["timezone"]), now=parse_instant(request["now"]),
                      foreign=canonical_tz(period["timezone"]) != canonical_tz(project_tz),
                      comparison=comparison,
                      incomplete_baseline=bool(comparison) and date.fromisoformat(comparison["from"]) < first_day,
                      gaps=tuple(response["data_gaps"]))


def check_freshness(where: str, response: dict, view: ReportView) -> None:
    incomplete = view.includes_today()
    if response["period"].get("is_current_interval_incomplete", False) != incomplete:
        fail(where, f"period.is_current_interval_incomplete must be {incomplete}")
    closed = parse_instant(response["freshness"]["processed_until"]) >= view.end
    if response["freshness"]["is_complete"] != closed:
        fail(where, f"freshness.is_complete must be {closed}: processed_until vs the end of the period")
    if incomplete and response["freshness"]["is_complete"]:
        fail(where, "freshness.is_complete must be false while the period includes today")
    if parse_instant(response["freshness"]["processed_until"]) > parse_instant(response["generated_at"]):
        fail(where, "freshness.processed_until is later than generated_at")


def expected_until(view: ReportView) -> datetime:
    today = view.now.astimezone(view.tz).date()
    paired = local_midnight(today - timedelta(days=view.days), view.tz)
    elapsed = view.now - local_midnight(today, view.tz)
    return min(paired + elapsed, local_midnight(today - timedelta(days=view.days - 1), view.tz))


def check_comparison(where: str, case: dict, view: ReportView) -> None:
    requested = case["request"].get("compare") == "previous_period"
    comparison, errors = view.comparison, case["response"].get("errors")
    if comparison is None:
        if requested and not any(error.get("block") in ("comparison", REPORT_OPS[case["operation"]]) for error in errors or []):
            fail(where, "compare=previous_period needs data.comparison (or a partial error of its block)")
        return
    if not requested:
        fail(where, "data.comparison without compare=previous_period")
    expected = (str(view.first - timedelta(days=view.days)), str(view.first - timedelta(days=1)))
    if (comparison["from"], comparison["to"]) != expected:
        fail(where, f"comparison period must be {expected}")
    if view.includes_today() and not view.incomplete_baseline:
        until = comparison.get("until")
        if until is None or parse_instant(until) != expected_until(view):
            fail(where, f"comparison.until must be {expected_until(view).isoformat()}")
    elif "until" in comparison:
        fail(where, "comparison.until only when the period includes today and the baseline is complete")


def check_envelope(where: str, case: dict, context: dict) -> None:
    response = case["response"]
    view = report_view(where, case, context)
    check_freshness(where, response, view)
    check_comparison(where, case, view)
    check_gap_placement(where, response["data_gaps"], view.start, view.end, view.days, view.tz, view.now, view.until)
    check_partial_errors(where, case)
    block = REPORT_OPS[case["operation"]]
    present = {name for name in REPORT_OPS.values() if name in response["data"]}
    if present - {block}:
        fail(where, f"{case['operation']} must not fill {sorted(present - {block})}")
    if block in present:
        BLOCK_CHECKS[block](f"{where}/data/{block}", case, view)
    elif not response.get("errors"):
        fail(where, f"data.{block} is missing and errors[] is empty")


def check_partial_errors(where: str, case: dict) -> None:
    """A failed block is named in errors[].block, is missing from data, and has a code documented for 422/503;
    `internal_error` refuses only the comparison side, like the InternalError body (no details, no scope)."""
    response = case["response"]
    errors = response.get("errors", [])
    allowed = REPORT_422_CODES | REPORT_503_CODES
    own_blocks = {REPORT_OPS[case["operation"]], "comparison"}
    for index, error in enumerate(errors):
        block = error.get("block")
        if error["code"] in COMPARISON_ONLY_CODES:
            if block != "comparison":
                fail(where, f"errors[{index}]: {error['code']} refuses the comparison side only; a failed {block} is HTTP 500")
            if {"details", "scope"} & error.keys():
                fail(where, f"errors[{index}]: {error['code']} carries neither details nor scope")
        elif error["code"] not in allowed:
            fail(where, f"errors[{index}]: {error['code']} is not a partial report error of {case['operation']}")
        if block not in own_blocks:
            fail(where, f"errors[{index}]: block {block} is not a block of {case['operation']}")
        elif block in response["data"]:
            fail(where, f"errors[{index}]: failed block {block} must be missing from data")
        if block == "comparison" and case["request"].get("compare") != "previous_period":
            fail(where, f"errors[{index}]: comparison failed without compare=previous_period")
    if errors and case["status"] != 200:
        fail(where, "partial errors come with HTTP 200")


def check_overview(where: str, case: dict, view: ReportView) -> None:
    metrics = case["response"]["data"]["metrics"]
    keys = check_metrics(where, metrics, view.comparison is not None, view.incomplete_baseline)
    expected = BASE_KEYS + (GOAL_KEYS if case["request"].get("goal_id") else [])
    if keys != expected:
        fail(where, f"overview keys {keys} != {expected}")
    check_null_reasons(where, metrics, view)


def check_null_reasons(where: str, metrics: list[dict], view: ReportView) -> None:
    """Priority of null reasons: data_unavailable → timezone_differs_from_project → the metric's own."""
    check_gap_coverage(where, metrics, view.covered, view.previous_covered)
    for metric in metrics:
        reason = metric.get("reason")
        if view.covered:
            continue
        if view.foreign and metric["key"] in ("visitors", "conversion_rate"):
            if metric["value"] is not None or reason not in ("timezone_differs_from_project", "no_visitor_identity"):
                fail(where, f"{metric['key']}: foreign timezone needs null with timezone_differs_from_project")
        elif reason == "timezone_differs_from_project":
            fail(where, f"{metric['key']}: timezone_differs_from_project only for visitors/conversion_rate in a foreign timezone")
        if reason == "not_available_for_other":
            fail(where, f"{metric['key']}: not_available_for_other belongs to the (other) row only")


def check_goals(where: str, case: dict, view: ReportView) -> None:
    rows = case["response"]["data"]["goals"]["rows"]
    goal_ids = [row["goal_id"] for row in rows]
    if len(set(goal_ids)) != len(goal_ids):
        fail(where, "duplicate goal_id")
    for row in rows:
        here = f"{where}/{row['goal_id']}"
        keys = check_metrics(here, row["metrics"], view.comparison is not None, view.incomplete_baseline)
        if keys != GOAL_KEYS:
            fail(here, f"goal row keys {keys} != {GOAL_KEYS}")
        conversion = next((m for m in row["metrics"] if m["key"] == "conversion_rate"), {})
        is_server = row["source_class"] == "trusted_server"
        if is_server and (conversion.get("value") is not None or conversion.get("reason") != "no_visitor_identity"):
            fail(here, "server goal: conversion_rate must be null with no_visitor_identity")
        if not is_server and conversion.get("reason") == "no_visitor_identity":
            fail(here, "browser goal: no_visitor_identity is for server goals only")
        if not is_server:
            check_null_reasons(here, row["metrics"], view)


def next_boundary(start: datetime, interval: str, tz: ZoneInfo) -> datetime:
    """End of the interval that starts at `start`; weeks start on Monday (ISO 8601)."""
    local = start.astimezone(tz).date()
    if interval == "hour":
        return start + timedelta(hours=1)
    if interval == "day":
        return local_midnight(local + timedelta(days=1), tz)
    if interval == "week":
        return local_midnight(local + timedelta(days=7 - local.weekday()), tz)
    first_of_next = date(local.year + local.month // 12, local.month % 12 + 1, 1)
    return local_midnight(first_of_next, tz)


def check_point_grid(where: str, points: list[dict], interval: str, view: ReportView) -> None:
    """Points tile the period; the first and the last interval may be clipped to it."""
    expected_start = view.start
    for index, point in enumerate(points):
        start, end = parse_instant(point["start"]), parse_instant(point["end"])
        if start != expected_start:
            fail(where, f"points[{index}]: start {point['start']} leaves a gap or overlap (expected {expected_start.isoformat()})")
        expected_end = min(next_boundary(start, interval, view.tz), view.end)
        if end != expected_end:
            fail(where, f"points[{index}]: end {point['end']} must be {expected_end.isoformat()} for interval {interval}")
        if point["incomplete"] != (start <= view.now < end):
            fail(where, f"points[{index}]: incomplete must be {start <= view.now < end}")
        expected_start = end
    complete_end = points[-1]["incomplete"] or expected_start == view.end
    if not complete_end or expected_start > view.end:
        fail(where, "points must cover the period exactly, up to the incomplete current point")


def expected_point_reason(covered: bool, foreign_null: bool) -> str | None:
    """Priority: data_unavailable → timezone_differs_from_project (metrics.md «Разрывы данных»)."""
    return "data_unavailable" if covered else ("timezone_differs_from_project" if foreign_null else None)


def check_point_nulls(where: str, points: list[dict], view: ReportView, gaps: list[dict], metric: str, interval: str) -> None:
    """A point is in a gap when its actual interval [start, min(end, now)) is; the paired one — up to `until`."""
    foreign_null = view.foreign and metric in ("visitors", "conversion_rate")
    for index, point in enumerate(points):
        start, end = parse_instant(point["start"]), parse_instant(point["end"])
        here = f"{where}/points[{index}]"
        expected = expected_point_reason(covered_by_gap(start, actual_end(end, view.now), gaps), foreign_null)
        check_point_value(here, point, "value", "reason", expected, metric)
        if view.comparison is None:
            if "previous" in point or "previous_reason" in point:
                fail(here, "previous without a comparison")
            continue
        if view.incomplete_baseline:
            if point.get("previous") is not None or point.get("previous_reason") != "incomplete_baseline":
                fail(here, "incomplete_baseline requires previous null and previous_reason incomplete_baseline at every point")
            continue
        if point.get("previous_reason") == "incomplete_baseline":
            fail(here, "incomplete_baseline does not apply to this period")
        if interval == "hour":
            day = start.astimezone(view.tz).date()
            today_start = local_midnight(day, view.tz).astimezone(timezone.utc)
            today_end = local_midnight(day + timedelta(days=1), view.tz).astimezone(timezone.utc)
            old_day = day - timedelta(days=view.days)
            old_start = local_midnight(old_day, view.tz).astimezone(timezone.utc)
            old_end = local_midnight(old_day + timedelta(days=1), view.tz).astimezone(timezone.utc)
            paired_start = min(old_start + (start - today_start), old_end)
            paired_end = old_end if end == today_end else min(old_start + (end - today_start), old_end)
        else:
            paired_start = shift_local_days(start, view.tz, -view.days)
            paired_end = shift_local_days(end, view.tz, -view.days)
        paired_end = actual_end(paired_end, view.until)
        expected_previous = expected_point_reason(covered_by_gap(paired_start, paired_end, gaps), foreign_null)
        if "previous" not in point:
            fail(here, "previous is missing while comparing")
        check_point_value(here, point, "previous", "previous_reason", expected_previous, metric)


def check_point_value(where: str, point: dict, field: str, reason_field: str, expected_reason: str | None,
                      metric: str) -> None:
    value, reason = point.get(field), point.get(reason_field)
    check_null_reason(where, metric, value, reason, field)
    if expected_reason and (value is not None or reason != expected_reason):
        fail(where, f"{field} must be null with {reason_field} {expected_reason}")
    if not expected_reason and reason in ("timezone_differs_from_project", "data_unavailable"):
        fail(where, f"{reason_field} {reason} does not apply to this point")


RATIO_POINT_FIELDS = {"numerator", "denominator", "low_sample", "previous_numerator", "previous_denominator"}
STRUCTURAL_NULLS = {"timezone_differs_from_project", "data_unavailable", "no_visitor_identity", "incomplete_baseline"}


def check_point_ratio(where: str, point: dict, metric: str) -> None:
    """Rate and average points carry numerator/denominator like ReportMetric; counters do not."""
    if metric not in DERIVED_KEYS:
        if RATIO_POINT_FIELDS & point.keys():
            fail(where, f"{metric}: a counter point has no numerator, denominator or low_sample")
        return
    for value_field, reason_field, prefix in (("value", "reason", ""), ("previous", "previous_reason", "previous_")):
        if value_field not in point:
            continue
        needs = point.get(reason_field) not in STRUCTURAL_NULLS
        has = f"{prefix}denominator" in point
        if needs != has or has != (f"{prefix}numerator" in point):
            fail(where, f"{metric}: {prefix}numerator/{prefix}denominator exactly unless {reason_field} is structural")
    if "denominator" in point or "previous_denominator" in point:
        check_derived(where, {"key": metric, **point})
    elif "low_sample" in point:
        fail(where, f"{metric}: low_sample without a denominator")


def check_point_numbers(where: str, points: list[dict], metric: str) -> None:
    for index, point in enumerate(points):
        check_point_ratio(f"{where}/points[{index}]", point, metric)
        for field in ("value", "previous"):
            value = point.get(field)
            if value is None:
                continue
            if metric not in DERIVED_KEYS and not is_count(value):
                fail(where, f"points[{index}].{field}: a counter must be a non-negative integer")
            elif metric in DERIVED_KEYS and as_fraction(value) != as_fraction(round4(as_fraction(value))):
                fail(where, f"points[{index}].{field}: more than 4 decimals")
            if SPEC[metric][0] == "fraction" and not 0 <= value <= 1:
                fail(where, f"points[{index}].{field}: a fraction must be within 0..1")


def check_timeseries(where: str, case: dict, view: ReportView) -> None:
    series = case["response"]["data"]["timeseries"]
    metric, interval = series["metric"], series["interval"]
    if (metric, interval) != (case["request"]["metric"], case["request"].get("interval", "day")):
        fail(where, "metric/interval must echo the request")
    unit, estimate = SPEC[metric]
    if metric == "visitors" and interval == "hour":
        unit = "visitors"  # unique per hour, not visitor-days (metrics.md, «Временные ряды»)
    if (series["unit"], series["estimate"]) != (unit, estimate):
        fail(where, f"unit/estimate must be {unit}/{estimate}")
    expected_basis = None if metric != "visitors" else ("hourly_unique" if interval == "hour" else "daily_unique_sum")
    if metric == "conversion_rate" and interval == "hour":
        expected_basis = "hourly_unique"
    if series.get("basis") != expected_basis:
        fail(where, f"basis must be {expected_basis}")
    points = series["points"]
    if not points:
        fail(where, "empty series")
        return
    check_point_grid(where, points, interval, view)
    check_point_nulls(where, points, view, case["response"]["data_gaps"], metric, interval)
    check_point_numbers(where, points, metric)


def events_count(row: dict) -> int:
    return sum(m["value"] or 0 for m in row["metrics"] if m["key"] in ("pageviews", "events"))


def breakdown_keys(goal: bool) -> list[str]:
    return BREAKDOWN_KEYS + (GOAL_KEYS if goal else [])


def check_breakdown_rows(where: str, result: dict, view: ReportView, goal: bool) -> None:
    rows, compare = result["rows"], view.comparison is not None
    values = [row["value"] for row in rows]
    if len(set(values)) != len(values) or "(other)" in values:
        fail(where, "row values must be unique and must not be (other)")
    ranking = [(-events_count(row), row["value"] is None,
                row["value"].encode("utf-8") if row["value"] is not None else b"") for row in rows]
    if ranking != sorted(ranking):
        fail(where, "rows must be ranked by event count desc, then value (ADR-0006 п. 8)")
    expected = breakdown_keys(goal)
    for index, row in enumerate(rows):
        keys = check_metrics(f"{where}/rows[{index}]", row["metrics"], compare, view.incomplete_baseline)
        if keys != expected:
            fail(where, f"rows[{index}]: metric keys {keys} != {expected} (BreakdownRow)")
    for index, row in enumerate(rows):
        check_null_reasons(f"{where}/rows[{index}]", row["metrics"], view)


def check_other_row(where: str, result: dict, view: ReportView, goal: bool) -> None:
    other = result["other"]
    if result["truncated"] and other is None:
        fail(where, "truncated requires the (other) row")
    if other is None:
        return
    if other["value"] != "(other)":
        fail(where, "the other row value must be (other)")
    keys = check_metrics(f"{where}/other", other["metrics"], view.comparison is not None, view.incomplete_baseline)
    if keys != breakdown_keys(goal):
        fail(where, f"other: metric keys {keys} != {breakdown_keys(goal)} (BreakdownRow)")
    is_event_dimension = result["scope"] == "event"
    for metric in other["metrics"]:
        folded = metric.get("reason") == "not_available_for_other"
        must_fold = is_event_dimension and metric["key"] in VISIT_LEVEL_KEYS
        if must_fold and (metric["value"] is not None or not folded):
            fail(where, f"other/{metric['key']}: visit-level metric of an event dimension must be null with not_available_for_other")
        if not must_fold and (folded or metric["value"] is None):
            fail(where, f"other/{metric['key']}: must be exact (ADR-0006 п. 8)")


def check_breakdown(where: str, case: dict, view: ReportView) -> None:
    result = case["response"]["data"]["breakdown"]
    if result["dimension"] != case["request"]["dimension"]:
        fail(where, "dimension must echo the request")
    expected_scope = "event" if EVENT_DIMENSION.fullmatch(result["dimension"]) else "visit"
    if result["scope"] != expected_scope:
        fail(where, f"scope of {result['dimension']} must be {expected_scope}")
    if result["limit"] != case["request"].get("limit", 10) or len(result["rows"]) > result["limit"]:
        fail(where, "limit must echo the request and bound the rows")
    if result["truncated"] and len(result["rows"]) != result["limit"]:
        fail(where, "truncated means the rows fill the limit")
    goal = "goal_id" in case["request"]
    check_breakdown_rows(where, result, view, goal)
    check_other_row(where, result, view, goal)


def check_funnel_block(where: str, case: dict, view: ReportView) -> None:
    """Presentation of FunnelResult (rules.check_funnel); step numbers themselves come from golden/ (verify.py)."""
    funnel = case["response"]["data"]["funnel"]
    requested = {"window": funnel["window"], "steps": [step["match"] for step in funnel.get("steps") or []]}
    rules.check_funnel(where, funnel, SimpleNamespace(covered=view.covered, foreign_timezone=view.foreign), requested)


BLOCK_CHECKS: dict[str, Callable[[str, dict, ReportView], None]] = {
    "metrics": check_overview, "timeseries": check_timeseries, "breakdown": check_breakdown, "goals": check_goals,
    "funnel": check_funnel_block,
}


def check_allowed_period(where: str, allowed: dict, request: dict) -> None:
    first, last = date.fromisoformat(allowed["from"]), date.fromisoformat(allowed["to"])
    requested = (date.fromisoformat(request["to"]) - date.fromisoformat(request["from"])).days + 1
    if allowed["to"] != request["to"]:
        fail(where, "allowed_period must end on the requested to")
    if (last - first).days + 1 != allowed["max_days"]:
        fail(where, "allowed_period.max_days must equal its length in days")
    if allowed["max_days"] >= requested:
        fail(where, "allowed_period must be shorter than the requested period")


def check_raw_limit(where: str, code: str, allowed: dict | None, request: dict, floor: str | None) -> None:
    """Limits of the raw path (ReportError): raw_not_retained is checked before range_too_large.

    raw_not_retained — the period starts before `raw_floor_date`; `allowed_period` is the longest period
    ending at `to`, not before the floor and within the row budget (so it may start later than the floor),
    and is absent when the whole period is older than raw (`to < raw_floor_date`). range_too_large — only
    for a period not before the floor, always with `allowed_period`.
    """
    if code == "raw_not_retained":
        if floor is None or request["from"] >= floor:
            fail(where, "raw_not_retained: the period must start before context.raw_floor_date")
            return
        if request["to"] < floor:
            if allowed is not None:
                fail(where, "raw_not_retained: no allowed_period when the whole period is before raw_floor_date")
            return
    elif floor is not None and request["from"] < floor:
        fail(where, "range_too_large: a period before raw_floor_date gives raw_not_retained first")
    if allowed is None:
        fail(where, f"{code} needs allowed_period")
        return
    check_allowed_period(where, allowed, request)
    if floor is not None and allowed["from"] < floor:
        fail(where, f"{code}: allowed_period must not start before raw_floor_date")


def check_history_limit(where: str, allowed: dict | None, request: dict, floor: str | None) -> None:
    """history_not_retained (m3-35): the period starts before `agg_floor_date`; `allowed_period` runs from the floor
    to `to` (aggregates have no row budget) and is absent when the whole period is older than the aggregates."""
    if floor is None or request["from"] >= floor:
        fail(where, "history_not_retained: the period must start before context.agg_floor_date")
        return
    if request["to"] < floor:
        if allowed is not None:
            fail(where, "history_not_retained: no allowed_period when the whole period is before agg_floor_date")
        return
    if allowed is None:
        fail(where, "history_not_retained needs allowed_period")
        return
    check_allowed_period(where, allowed, request)
    if allowed["from"] != floor:
        fail(where, "history_not_retained: allowed_period must start at agg_floor_date")


def check_retention_limits(where: str, code: str, allowed: dict | None, request: dict, context: dict) -> None:
    """history_not_retained comes before the raw-path limits."""
    agg_floor = context.get("agg_floor_date")
    if code == "history_not_retained":
        check_history_limit(where, allowed, request, agg_floor)
        return
    if agg_floor is not None and request["from"] < agg_floor:
        fail(where, f"{code}: a period before agg_floor_date gives history_not_retained first")
    check_raw_limit(where, code, allowed, request, context.get("raw_floor_date"))
