"""Portfolio sums of independently computed project reports (metrics.md «Портфель»)."""
from __future__ import annotations

from datetime import date, timedelta
from fractions import Fraction

from .common import parse_instant
from .ids import typeid
from .refingest import Ingestion
from .refmodel import canonical_tz
from .refreport import CaseModel, Numbers
from .reftimeseries import instant
from .refvalues import metric

KEYS = ["visitors", "pageviews", "events", "server_events"]


def aggregate(key: str, values: list[Numbers]) -> Numbers:
    available = [value for value in values if value.value is not None or value.reason == "no_denominator"]
    if not available:
        return Numbers(reason="data_unavailable")
    if key == "conversion_rate":
        numerator = sum((value.numerator for value in available), Fraction(0))
        denominator = sum((value.denominator for value in available), Fraction(0))
        return CaseModel._ratio(numerator, denominator)
    return Numbers(sum((value.value for value in available), Fraction(0)))


def project_model(case: dict) -> CaseModel:
    ingestion = Ingestion(case)
    for item in sorted(case["inputs"], key=lambda item: item["seq"]):
        ingestion.submit(item)
    return CaseModel(case, ingestion.accepted)


def portfolio(case: dict, query: dict, now, processed_until) -> dict:
    cases = [case, *case.get("additional_projects", [])]
    if len({child["project"]["project_id"] for child in cases}) != len(cases):
        raise ValueError("portfolio project ids must be unique")
    environments = [environment for child in cases for environment in child["project"]["environments"].values()]
    if len(set(environments)) != len(environments):
        raise ValueError("portfolio environment ids must be unique")
    current, previous, rows = [], [], []
    any_incomplete, any_today, all_complete = False, False, True
    # 3-10 S7 m2: one project's null comparison side nulls the totals' previous.
    any_previous_unavailable = False
    for child in cases:
        project = child["project"]
        model = project_model(child)
        if project["organization_id"] != case["project"]["organization_id"]:
            raise ValueError("portfolio projects must belong to the same organization")
        goal_id = project.get("primary_goal_id")
        goal = model.goals.get(goal_id)
        if goal_id and (goal is None or goal.get("source_class") == "trusted_server"):
            raise ValueError("portfolio primary_goal_id must name a browser goal")
        comparison = model.comparison(query, now)
        old_window = model.previous_window(comparison)
        numbers = model.metrics(query, model.current(query, now), goal)
        old = model.metrics(query, old_window, goal) if old_window else {}
        keys = KEYS + (["conversion_rate"] if goal else [])
        incomplete = bool(comparison and comparison.get("_incomplete"))
        any_incomplete |= incomplete
        any_previous_unavailable |= bool(comparison) and not incomplete and any(
            old[key].value is None and old[key].reason == "data_unavailable" for key in KEYS if key in old)
        any_today |= model.is_incomplete(query, now)
        all_complete &= processed_until is not None and processed_until >= model.boundary(
            date.fromisoformat(query["to"]) + timedelta(days=1), model.project_zone)
        latest = max((event.accepted_at for event in model.accepted if event.environment == query["environment"]
                      and event.accepted_at <= now), default=None)
        status = "never_received" if latest is None else "no_recent_events" if now - latest > timedelta(days=1) else "receiving"
        if latest and ((processed_until is None and now - latest > timedelta(seconds=120)) or
                       (processed_until and latest > processed_until and now - processed_until > timedelta(seconds=120))):
            status = "processing_delayed"
        flushed = project.get("ingest_outcome_flushed_at")
        if flushed and now - parse_instant(flushed) > timedelta(seconds=180):
            status = "check_unavailable"
        row = {"project_id": typeid("prj", project["project_id"]), "name": project["name"],
               "domain": next(iter(project.get("domains", [])), None), "timezone": canonical_tz(project["timezone"]),
               "collection": {"status": status, "last_accepted_at": instant(latest) if latest else None,
                              "processed_until": instant(processed_until) if processed_until else None},
               "metrics": [metric(key, numbers[key], old.get(key), comparison is not None, incomplete) for key in keys],
               "primary_goal_id": goal_id, "data_gaps": model.expected_gaps(query, now)}
        if comparison and "until" in comparison:
            row["comparison_until"] = comparison["until"]
        rows.append(row)
        current.append({key: numbers[key] for key in keys})
        previous.append({key: old[key] for key in keys if key in old})
    keys = KEYS + (["conversion_rate"] if any("conversion_rate" in item for item in current) else [])
    compare = query.get("compare") == "previous_period"
    def total_previous(key: str) -> Numbers | None:
        if not compare or any_incomplete:
            return None
        if any_previous_unavailable:
            return Numbers(reason="data_unavailable")
        return aggregate(key, [item[key] for item in previous if key in item])

    totals = [metric(key, aggregate(key, [item[key] for item in current if key in item]), total_previous(key),
                     compare, any_incomplete, "project_daily_unique_sum") for key in keys]
    result = {"version": 1, "organization_id": typeid("org", case["project"]["organization_id"]),
              "environment": query["environment"], "period": {"from": query["from"], "to": query["to"],
              "is_current_interval_incomplete": any_today}, "generated_at": instant(now), "metrics_v": 1,
              "freshness": {"processed_until": instant(processed_until) if processed_until else None,
                            "is_complete": bool(all_complete and not any_today)},
              "projects": rows, "totals": {"metrics": totals}}
    if compare:
        days = (date.fromisoformat(query["to"]) - date.fromisoformat(query["from"])).days + 1
        result["comparison"] = {"from": (date.fromisoformat(query["from"]) - timedelta(days=days)).isoformat(),
                                "to": (date.fromisoformat(query["from"]) - timedelta(days=1)).isoformat()}
    return result
