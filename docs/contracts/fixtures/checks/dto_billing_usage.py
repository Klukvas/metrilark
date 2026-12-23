"""Billing DTOs of 4-04: catalog policy (listPlans) and the usage screen (getUsage).

Plan policy (ADR-0004 п. 2, the 2-02 seed CHECK of `plan`): paid — stop point
120 % Q, `trusted_server` 150 % Q, tolerance 20 000, staging max(10 % Q, 10 000),
interval month; trial — 100 % Q, no trusted point, tolerance 4 000, staging
10 000; `internal` — never in the catalog, all numbers null in `Usage.plan`.
"""
from __future__ import annotations

from datetime import datetime, timedelta, timezone
from functools import lru_cache

from .common import FIXTURES, fail, load_json, parse_instant

PAID = {"stop_pct": 120, "trusted_pct": 150, "tolerance": 20000, "staging_floor": 10000}
TRIAL = {"included": 100000, "tolerance": 4000, "staging": 10000}
TRIAL_WINDOW = timedelta(days=30)
POLICY_FIELDS = ("id", "name", "included_events", "stop_point_events", "tolerance_events",
                 "trusted_stop_point_events", "staging_limit_events", "overage")


@lru_cache(maxsize=None)
def _catalog() -> tuple[dict, ...]:
    return tuple(load_json(FIXTURES / "dto" / "plans.json")["cases"][0]["response"]["items"])


def catalog_plans(self_serve_only: bool = False) -> dict[str, dict]:
    """Plans of the listPlans fixture by id (trial included: it is a catalog row)."""
    return {plan["id"]: plan for plan in _catalog() if plan["self_serve"] or not self_serve_only}


def expected_policy(plan: dict) -> dict:
    q = plan["included_events"]
    if plan["id"] == "trial":
        return {"included_events": TRIAL["included"], "stop_point_events": TRIAL["included"],
                "trusted_stop_point_events": None, "tolerance_events": TRIAL["tolerance"],
                "staging_limit_events": TRIAL["staging"]}
    return {"included_events": q, "stop_point_events": q * PAID["stop_pct"] // 100,
            "trusted_stop_point_events": q * PAID["trusted_pct"] // 100, "tolerance_events": PAID["tolerance"],
            "staging_limit_events": max(q // 10, PAID["staging_floor"])}


def check_policy(where: str, plan: dict) -> None:
    for key, value in expected_policy(plan).items():
        if plan[key] != value:
            fail(where, f"plan {plan['id']}: {key} must be {value} (ADR-0004 п. 2)")


def check_plan_policy(where: str, plans: list[dict]) -> None:
    ids = [plan["id"] for plan in plans]
    if "internal" in ids or len(set(ids)) != len(ids):
        fail(where, "listPlans never returns the internal plan; ids are unique")
    for plan in plans:
        if plan["id"] == "internal":
            continue
        check_policy(where, plan)
        if (plan["id"] != "trial") != (plan.get("interval") == "month"):
            fail(where, f"plan {plan['id']}: paid plans bill by month, trial has no interval")


def month_window(now: datetime) -> dict:
    start = datetime(now.year, now.month, 1, tzinfo=timezone.utc)
    end = datetime(now.year + now.month // 12, now.month % 12 + 1, 1, tzinfo=timezone.utc)
    return {"kind": "calendar_month", "start": start, "end": end}


def check_window(where: str, usage: dict, now: datetime) -> None:
    window, plan = usage["window"], usage["plan"]
    if (window is None) != (plan is None):
        fail(where, "window and plan are null together (no right to ingest and no plan)")
        return
    if window is None:
        if usage["credits"] != 0 or any(usage["stop_state"].values()):
            fail(where, "without a window: credits 0 and every stop_state flag false")
        return
    start, end = parse_instant(window["start"]), parse_instant(window["end"])
    if (window["kind"] == "trial") != (plan["id"] == "trial"):
        fail(where, "a trial window belongs to the trial plan, a calendar month to paid and internal")
    if window["kind"] == "trial" and end - start != TRIAL_WINDOW:
        fail(where, "trial window is [trial_started_at, +30 d)")
    month = month_window(now)
    if window["kind"] == "calendar_month" and (start, end) != (month["start"], month["end"]):
        fail(where, "calendar_month window is the current UTC month")
    if not start <= now < end:
        fail(where, "the current window contains now")


def check_usage_plan(where: str, plan: dict | None) -> None:
    if plan is None:
        return
    if plan["id"] == "internal":
        if any(plan[key] is not None for key in POLICY_FIELDS[2:-1]):
            fail(where, "internal plan: all five numeric fields are null")
        return
    catalog = catalog_plans().get(plan["id"])
    if catalog is None or any(plan[key] != catalog[key] for key in POLICY_FIELDS):
        fail(where, f"Usage.plan {plan['id']} must copy the catalog policy of listPlans")


def check_counts(where: str, usage: dict) -> None:
    rows = usage["by_project"]
    totals = {key: sum(row["counts"][key] for row in rows) for key in usage["counts"]}
    if usage["counts"] != totals:
        fail(where, "counts must be the sum of by_project")
    ids = [row["project_id"] for row in rows]
    if ids != sorted(ids):
        fail(where, "by_project ascends by project_id")
    if any((row["name"] is None) != row["deleted"] for row in rows):
        fail(where, "only a deleted project has no name")


def check_usage_subscription(where: str, usage: dict, now: datetime) -> None:
    block, plan = usage["subscription"], usage["plan"]
    state, stops = block["state"], block["ingest_stops_at"]
    if (state == "internal") != (plan is not None and plan["id"] == "internal"):
        fail(where, "subscription state internal ⇔ plan internal")
    expected = state == "internal" or (usage["window"] is not None and state not in ("none", "canceled")
                                        and (stops is None or now < parse_instant(stops)))
    if block["ingest_allowed"] != expected:
        fail(where, f"subscription.ingest_allowed must be {expected}")
    if block["ingest_allowed"] and block["auto_deletion_at"] is not None:
        fail(where, "no auto_deletion_at while ingestion is allowed")
    if state == "past_due" and (block["past_due_since"] is None or stops is None):
        fail(where, "past_due shows past_due_since and the stop date")


def check_usage(where: str, usage: dict, now: datetime) -> None:
    check_window(where, usage, now)
    check_usage_plan(where, usage["plan"])
    check_counts(where, usage)
    check_usage_subscription(where, usage, now)
    if usage["updated_at"] is None and not usage["stale"]:
        fail(where, "a mirror that never wrote is stale")
    until = usage["sealed"]["until"]
    if until is not None and parse_instant(until) > now:
        fail(where, "sealed.until is not in the future")
