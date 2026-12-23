"""DTO checks of the portfolio (metrics.md, «Портфель»).

Totals are sums of the projects (a project null with data_unavailable is left
out); rates come from summed numerators and denominators of the projects that
carry the metric; visitors of the totals are `project_daily_unique_sum`; one
project with incomplete_baseline makes the totals' comparison incomplete.
Every project has its own `first_analytic_date` and `comparison_until`.
Collection status thresholds mirror Diagnostics (outcome flush 180 s, lag 120 s,
quiet 24 h); `context.ingest_outcome_flushed_at` is the latest outcome flush.
"""
from __future__ import annotations

from datetime import date, datetime, timedelta
from zoneinfo import ZoneInfo

from .common import fail, parse_instant
from .dto_common import (DERIVED_KEYS, actual_end, check_gap_coverage, check_gap_placement, check_metrics,
                         covered_by_gap, instant_or_none, local_midnight, shift_local_days)
from .dto_reports import ReportView, expected_until

PORTFOLIO_KEYS = ["visitors", "pageviews", "events", "server_events"]
LAG_LIMIT = timedelta(seconds=120)
FLUSH_LIMIT = timedelta(seconds=180)
QUIET_LIMIT = timedelta(hours=24)


def waits_processing(last: datetime | None, processed: datetime | None, now: datetime) -> bool:
    """An accepted event has waited for processing longer than 120 s (Portfolio and Diagnostics)."""
    if last is None:
        return False
    if processed is None:
        return now - last > LAG_LIMIT
    return last > processed and now - processed > LAG_LIMIT


def expected_collection_status(collection: dict, now: datetime, flushed_at: str | None) -> str:
    """The first matching condition of `PortfolioProject.collection.status` wins."""
    last = instant_or_none(collection["last_accepted_at"])
    processed = instant_or_none(collection["processed_until"])
    if flushed_at is None or parse_instant(flushed_at) < now - FLUSH_LIMIT:
        return "check_unavailable"
    if last is None:
        return "never_received"
    if waits_processing(last, processed, now):
        return "processing_delayed"
    if now - last > QUIET_LIMIT:
        return "no_recent_events"
    return "receiving"


def check_portfolio_project(where: str, project: dict, report: dict, case: dict, context: dict) -> None:
    now = parse_instant(case["request"]["now"])
    status = expected_collection_status(project["collection"], now, context.get("ingest_outcome_flushed_at"))
    if project["collection"]["status"] != status:
        fail(where, f"collection.status must be {status}")
    expected = PORTFOLIO_KEYS + (["conversion_rate"] if project.get("primary_goal_id") else [])
    comparison = report.get("comparison")
    incomplete_baseline = project_incomplete_baseline(project, report, context)
    keys = check_metrics(where, project["metrics"], comparison is not None, incomplete_baseline)
    if keys != expected:
        fail(where, f"project metric keys {keys} != {expected}")
    visitors = next((m for m in project["metrics"] if m["key"] == "visitors"), {})
    if visitors.get("basis") != "daily_unique_sum":
        fail(where, "project visitors basis must be daily_unique_sum")
    tz = ZoneInfo(project["timezone"])
    first, last = date.fromisoformat(report["period"]["from"]), date.fromisoformat(report["period"]["to"])
    start, end = local_midnight(first, tz), local_midnight(last + timedelta(days=1), tz)
    view = ReportView(first=first, last=last, tz=tz, now=now, foreign=False, comparison=comparison,
                      incomplete_baseline=incomplete_baseline)
    expects_until = comparison is not None and view.includes_today() and not incomplete_baseline
    until = project.get("comparison_until")
    check_gap_placement(where, project["data_gaps"], start, end, (last - first).days + 1, tz, now,
                        instant_or_none(until))
    days = (last - first).days + 1
    previous_covered = None if comparison is None or incomplete_baseline else covered_by_gap(
        shift_local_days(start, tz, -days), actual_end(start, instant_or_none(until)), project["data_gaps"])
    check_gap_coverage(where, project["metrics"], covered_by_gap(start, actual_end(end, now), project["data_gaps"]),
                       previous_covered)
    if expects_until != (until is not None) or (until and parse_instant(until) != expected_until(view)):
        fail(where, f"comparison_until must be {expected_until(view).isoformat() if expects_until else 'absent'}")


def project_incomplete_baseline(project: dict, report: dict, context: dict) -> bool:
    first_day = context.get("projects", {}).get(project["project_id"], {}).get("first_analytic_date")
    comparison = report.get("comparison")
    return bool(comparison and first_day and comparison["from"] < first_day)


def summed(projects: list[dict], key: str, field: str) -> int | None:
    """Sum over the projects that define the field; None when none does."""
    values = [m.get(field) for p in projects for m in p["metrics"] if m["key"] == key and m.get(field) is not None]
    return sum(values) if values else None


def check_portfolio_totals(where: str, report: dict, context: dict) -> None:
    projects, totals = report["projects"], report["totals"]["metrics"]
    has_goal = any(m["key"] == "conversion_rate" for p in projects for m in p["metrics"])
    expected = PORTFOLIO_KEYS + (["conversion_rate"] if has_goal else [])
    incomplete = any(project_incomplete_baseline(p, report, context) for p in projects)
    # 3-10 S7 m2: one project's null comparison side nulls the totals' previous.
    previous_unavailable = not incomplete and any(
        m.get("previous_reason") == "data_unavailable" for p in projects for m in p["metrics"] if m["key"] in PORTFOLIO_KEYS)
    keys = check_metrics(f"{where}/totals", totals, "comparison" in report, incomplete)
    if keys != expected:
        fail(where, f"totals keys {keys} != {expected}")
    for metric in totals:
        key = metric["key"]
        fields = ("numerator", "denominator", "previous_numerator", "previous_denominator") \
            if key in DERIVED_KEYS else ("value", "previous")
        if previous_unavailable and (metric.get("previous") is not None or metric.get("change") is not None):
            fail(where, f"totals/{key}: previous and change must be null when a project's previous is null")
        for field in fields:
            if (incomplete or previous_unavailable) and field.startswith("previous"):
                continue
            if field in metric and metric[field] != summed(projects, key, field):
                fail(where, f"totals/{key}.{field} {metric[field]} != sum over projects {summed(projects, key, field)}")
        if key == "visitors" and metric.get("basis") != "project_daily_unique_sum":
            fail(where, "totals visitors basis must be project_daily_unique_sum")


def check_portfolio(where: str, case: dict, context: dict) -> None:
    report, request = case["response"], case["request"]
    if report["organization_id"] != context["organization_id"] or report["environment"] != request["environment"]:
        fail(where, "organization and environment must match the context and the request")
    period = report["period"]
    first, last = date.fromisoformat(request["from"]), date.fromisoformat(request["to"])
    if (period["from"], period["to"]) != (request["from"], request["to"]):
        fail(where, "period dates must echo the request")
    now = parse_instant(request["now"])
    today_somewhere = any(first <= now.astimezone(ZoneInfo(p["timezone"])).date() <= last for p in report["projects"])
    if period.get("is_current_interval_incomplete", False) != today_somewhere:
        fail(where, f"period.is_current_interval_incomplete must be {today_somewhere}")
    days = (last - first).days + 1
    expected_comparison = {"from": str(first - timedelta(days=days)), "to": str(first - timedelta(days=1))}
    if (request.get("compare") == "previous_period") != ("comparison" in report) or \
            report.get("comparison", expected_comparison) != expected_comparison:
        fail(where, f"comparison must be {expected_comparison} exactly when compare=previous_period")
    project_ids = [p["project_id"] for p in report["projects"]]
    if len(set(project_ids)) != len(project_ids):
        fail(where, "duplicate project_id")
    for project in report["projects"]:
        check_portfolio_project(f"{where}/{project['project_id']}", project, report, case, context)
    check_portfolio_totals(where, report, context)
    check_portfolio_freshness(where, report)


def project_closed(project: dict, last: date) -> bool:
    """The project's watermark passed the end of `to` in its timezone; a project without one has nothing open."""
    processed = instant_or_none(project["collection"]["processed_until"])
    return processed is None or processed >= local_midnight(last + timedelta(days=1), ZoneInfo(project["timezone"]))


def check_portfolio_freshness(where: str, report: dict) -> None:
    times = [p["collection"]["processed_until"] for p in report["projects"] if p["collection"]["processed_until"]]
    earliest = min(times, key=parse_instant) if times else None
    freshness = report["freshness"]
    if freshness["processed_until"] != earliest:
        fail(where, f"freshness.processed_until must be the earliest project processed_until {earliest}")
    last = date.fromisoformat(report["period"]["to"])
    closed = all(project_closed(project, last) for project in report["projects"])
    if freshness["is_complete"] != closed:
        fail(where, f"freshness.is_complete must be {closed}: processed_until of every project vs the end of to")
    if report["period"].get("is_current_interval_incomplete", False) and freshness["is_complete"]:
        fail(where, "freshness.is_complete must be false while the period includes today of a project")
