"""Expectations of a generated golden case, built only from the reference model (3-07 S6).

Nothing here is a number of its own: ingest results and usage come from
`checks.refingest.Ingestion`, report blocks from `checks.refvalues`,
`checks.refbreakdown`, `checks.reftimeseries` and `checks.refreport.CaseModel`,
and the envelope follows `checks.golden.check_report` (clock procedure: every
report runs at M = 2026-12-02T00:00:31Z, `processed_until` = M − 31 s).
`property.py` re-validates every case with `checks.golden.check_case`.

The caller must have put `docs/contracts/fixtures` on `sys.path`.
"""
from __future__ import annotations

import random
from dataclasses import dataclass
from datetime import date, timedelta, timezone
from fractions import Fraction

from checks.golden import MOMENT_WITHOUT_NOW, WATERMARK_LAG
from checks.ids import typeid
from checks.refbreakdown import breakdown, goals
from checks.refingest import SINGLE_STATUS, Decision, Ingestion
from checks.refmodel import canonical_tz
from checks.refreport import CaseModel
from checks.reftimeseries import instant, timeseries
from checks.refvalues import comparison_data, metrics
from checks.rules import BASE_KEYS, GOAL_KEYS, round4

MOMENT = MOMENT_WITHOUT_NOW
PROCESSED_UNTIL = MOMENT - WATERMARK_LAG
BREAKDOWN_DIMENSIONS = ("path", "name", "entry_path", "exit_path", "referrer_host", "referrer_source",
                        "utm_source", "prop:variant")
SERIES_METRICS = ("visitors", "visits", "pageviews", "events", "server_events", "views_per_visit",
                  "bounce_rate", "visit_duration")
LIMITS = (None, 1, 2, 3, 5)
MAX_REPORTS = 8


# --- ingest and usage --------------------------------------------------------------------------

def _result(decision: Decision, source_class: str) -> dict:
    """One ingest result, field for field as `golden.check_result` rebuilds it."""
    result = {"index": decision.index, "event_id": decision.event_id, "status": decision.status}
    if decision.code:
        result["code"] = decision.code
    if source_class == "trusted_server" and decision.status in ("accepted", "duplicate"):
        result["accepted_at"] = instant(decision.accepted_at)
    if decision.original_event_id:
        result["original_event_id"] = decision.original_event_id
    return result


def _answer(item: dict, decisions: list[Decision]) -> dict:
    single = "events" not in item["body"]
    http = SINGLE_STATUS[decisions[0].status] if single else 202
    answer = {"seq": item["seq"], "http_status": http,
              "results": [_result(decision, item["source_class"]) for decision in decisions]}
    if single and http >= 400:
        answer["error_code"] = decisions[0].code
    return answer


@dataclass(frozen=True)
class Ingested:
    ingest: list[dict]
    decisions: dict[int, list[Decision]]  # seq -> decisions; `flags` of an input are its decisions' flags
    ingestion: Ingestion


def ingest(case: dict) -> Ingested:
    """Feed the inputs in seq order, as `golden.check_ingest` does."""
    ingestion = Ingestion(case)
    answers, decisions = [], {}
    for item in sorted(case["inputs"], key=lambda row: row["seq"]):
        made = ingestion.submit(item)
        decisions[item["seq"]] = made
        answers.append(_answer(item, made))
    return Ingested(answers, decisions, ingestion)


def usage(ingestion: Ingestion, environments: list[str]) -> list[dict]:
    """Accepted and billable events per environment and UTC month, as `golden.check_usage` counts."""
    rows: dict[tuple[str, str], tuple[int, int]] = {}
    for event in ingestion.accepted:
        key = (event.environment, event.accepted_at.astimezone(timezone.utc).strftime("%Y-%m"))
        accepted, billable = rows.get(key, (0, 0))
        rows[key] = (accepted + 1, billable + int(event.environment == "production" and not event.is_bot))
    order = {name: index for index, name in enumerate(environments)}
    return [{"environment": environment, "period_utc": month, "accepted": accepted, "billable": billable}
            for (environment, month), (accepted, billable) in sorted(rows.items(), key=lambda kv: (order[kv[0][0]], kv[0][1]))]


# --- report blocks -----------------------------------------------------------------------------

def _plain(value):
    """Integral floats as JSON integers, like most golden files; everything else unchanged."""
    if isinstance(value, dict):
        return {key: _plain(item) for key, item in value.items()}
    if isinstance(value, list):
        return [_plain(item) for item in value]
    if isinstance(value, float) and value.is_integer():
        return int(value)
    return value


def _funnel_block(model: CaseModel, request: dict) -> dict:
    query = request["query"]
    funnel = model.funnels[request["path"]["funnel_id"]]
    steps, reason = model.funnel_steps(query, model.current(query, MOMENT), funnel)
    head = {"window": funnel["window"], "unit": "visitor_days", "estimate": True}
    if steps is None:
        return {"funnel": {**head, "steps": None, "conversion_rate": None, "reason": reason}}
    rows = [{"index": index, "match": match, "visitors": visitors,
             **({"dropoff": steps[index - 2] - visitors} if index > 1 else {})}
            for index, (match, visitors) in enumerate(zip(funnel["steps"], steps), start=1)]
    first, last = steps[0], steps[-1]
    block = {**head, "steps": rows,
             "conversion_rate": float(round4(Fraction(last, first))) if first else None,
             "numerator": last, "denominator": first, "low_sample": first < 30}
    if not first:
        block["reason"] = "no_denominator"
    return {"funnel": block}


def _data(case: dict, model: CaseModel, request: dict) -> dict:
    operation, query = request["operation"], request["query"]
    if operation == "getOverviewReport":
        goal = model.goals.get(query.get("goal_id"))
        keys = BASE_KEYS + (GOAL_KEYS if goal else [])
        return {"metrics": metrics(model, query, MOMENT, goal, keys), **comparison_data(model, query, MOMENT)}
    if operation == "getFunnelReport":
        return _funnel_block(model, request)
    if operation == "getBreakdownReport":
        return breakdown(model, request, MOMENT)
    if operation == "getTimeseriesReport":
        return timeseries(model, query, MOMENT)
    if operation == "getGoalsReport":
        return goals(model, case, query, MOMENT)
    raise ValueError(f"operation {operation} is not generated")


def response(case: dict, model: CaseModel, request: dict) -> dict:
    """The whole report envelope, in the order golden files write it."""
    project, query = case["project"], request["query"]
    zone, _ = model.report_zone(query)
    end = model.boundary(date.fromisoformat(query["to"]) + timedelta(1), zone)
    return _plain({
        "version": 1,
        "scope": {"organization_id": typeid("org", project["organization_id"]),
                  "project_id": typeid("prj", project["project_id"]),
                  "environment": query["environment"]},
        "period": {"from": query["from"], "to": query["to"],
                   "timezone": canonical_tz(query.get("timezone") or model.project_tz),
                   "is_current_interval_incomplete": model.is_incomplete(query, MOMENT)},
        "generated_at": instant(PROCESSED_UNTIL),
        "freshness": {"processed_until": instant(PROCESSED_UNTIL), "is_complete": PROCESSED_UNTIL >= end},
        "metrics_v": 1,
        "data_gaps": model.expected_gaps(query, MOMENT),
        "data": _data(case, model, request),
    })


# --- report plan -------------------------------------------------------------------------------

@dataclass(frozen=True)
class Focus:
    """Days worth reporting on, from the traffic plan."""
    days: tuple[date, ...]  # DST day, both sides of each local midnight
    floor: date | None  # first day a report may touch (day after a timezone switch), or None
    switch_span: tuple[date, date] | None  # the one report allowed across the switch
    primary: date | None = None  # the DST day, always reported when the zone has one in the window


class Planner:
    def __init__(self, rng: random.Random, case: dict, model: CaseModel, focus: Focus):
        self.rng, self.model, self.focus = rng, model, focus
        project = case["project"]
        self.goal_ids = [goal["id"] for goal in project.get("goals", [])]
        self.funnel_ids = [funnel["id"] for funnel in project.get("funnels", [])]
        self.with_timezone = rng.random() < 0.5
        dates = sorted({event.analytic_date for event in model.events if event.environment == "production"
                        and (focus.floor is None or event.analytic_date >= focus.floor)})
        self.first, self.last = (dates[0], dates[-1]) if dates else (focus.days[0], focus.days[-1])
        self.staging = any(event.environment == "staging" for event in model.events)

    def query(self, start: date, end: date, environment: str = "production", compare: str | None = None,
              **extra) -> dict:
        query = {"environment": environment, "from": start.isoformat(), "to": end.isoformat()}
        if self.with_timezone:
            query["timezone"] = self.model.project_tz
        if compare:
            query["compare"] = compare
        return {**query, **{key: value for key, value in extra.items() if value is not None}}

    def compare(self, start: date, end: date, bias: float = 0.5) -> str | None:
        """previous_period only where the previous window stays clear of the timezone switch."""
        days = (end - start).days + 1
        clear = self.focus.floor is None or start - timedelta(days) >= self.focus.floor
        if clear and self.rng.random() < bias:
            return "previous_period"
        return self.rng.choice(("none", None))

    def day(self) -> date:
        return self.rng.choice(self.focus.days)

    def span(self) -> tuple[date, date]:
        """A multi-day range around the traffic: whole range, or a few days around a focus day."""
        if self.rng.random() < 0.4:
            return self.first, self.last
        centre = self.day()
        start = max(centre - timedelta(self.rng.randint(1, 3)), self.focus.floor or date.min)
        return start, max(centre + timedelta(self.rng.randint(0, 3)), start + timedelta(1))

    def overview_day(self, day: date | None = None) -> dict:
        day = day or self.day()
        return {"operation": "getOverviewReport", "query": self.query(day, day, compare=self.compare(day, day, 0.4))}

    def overview_span(self, goal_id: str | None = None) -> dict:
        start, end = self.span()
        return {"operation": "getOverviewReport",
                "query": self.query(start, end, compare=self.compare(start, end, 0.7), goal_id=goal_id)}

    def series(self, goal_id: str | None = None) -> dict:
        start, end = self.span()
        metric = self.rng.choice(("goal_events", "conversion_rate") if goal_id else SERIES_METRICS)
        interval = self.rng.choice(("day", None))
        return {"operation": "getTimeseriesReport",
                "query": self.query(start, end, compare=self.compare(start, end), metric=metric,
                                    interval=interval, goal_id=goal_id)}

    def breakdown(self) -> dict:
        start, end = (self.day(),) * 2 if self.rng.random() < 0.4 else self.span()
        return {"operation": "getBreakdownReport", "path": {"dimension": self.rng.choice(BREAKDOWN_DIMENSIONS)},
                "query": self.query(start, end, compare=self.compare(start, end), limit=self.rng.choice(LIMITS))}

    def goals(self) -> dict:
        start, end = self.span()
        return {"operation": "getGoalsReport", "query": self.query(start, end, compare=self.compare(start, end))}

    def funnel(self) -> dict:
        start, end = self.span()
        return {"operation": "getFunnelReport", "path": {"funnel_id": self.rng.choice(self.funnel_ids)},
                "query": self.query(start, end)}

    def staging_overview(self) -> dict:
        start, end = self.first, self.last
        return {"operation": "getOverviewReport", "query": self.query(start, end, "staging", "none")}

    def partial_today(self) -> dict:
        """A period ending today at M: `is_current_interval_incomplete` and, compared, `until`."""
        today = self.model.report_day(MOMENT, self.model.report_zone({})[0])
        start = max(self.last, today - timedelta(self.rng.randint(0, 2)))
        compare = self.compare(start, today, 0.7)
        if self.rng.random() < 0.5:
            return {"operation": "getOverviewReport", "query": self.query(start, today, compare=compare)}
        return {"operation": "getTimeseriesReport",
                "query": self.query(start, today, compare=compare, metric=self.rng.choice(SERIES_METRICS),
                                    interval="day")}

    def switch_report(self) -> dict:
        start, end = self.focus.switch_span
        return {"operation": "getOverviewReport", "query": self.query(start, end, compare="none")}

    def plan(self) -> tuple[list[dict], int | None]:
        """3–8 requests; returns them and the index of the report spanning the switch, if any."""
        required = [self.overview_day(self.focus.primary), self.series(), self.breakdown()]
        if self.goal_ids:
            required.append(self.goals())
        if self.funnel_ids:
            required.append(self.funnel())
        optional = [self.overview_span(), self.breakdown(), self.series(), self.overview_day(), self.partial_today()]
        if self.goal_ids:
            optional += [self.overview_span(self.rng.choice(self.goal_ids)), self.series(self.rng.choice(self.goal_ids))]
        if self.staging:
            optional.append(self.staging_overview())
        spanning = [self.switch_report()] if self.focus.switch_span else []
        room = MAX_REPORTS - len(required) - len(spanning)
        extra = self.rng.sample(optional, self.rng.randint(min(1, room), min(room, len(optional))))
        requests = required + extra
        self.rng.shuffle(requests)
        if not spanning:
            return requests, None
        position = self.rng.randint(0, len(requests))
        return requests[:position] + spanning + requests[position:], position


def reports(case: dict, model: CaseModel, requests: list[dict]) -> list[dict]:
    return [{"request": request, "response": response(case, model, request)} for request in requests]


def earliest_day(request: dict, model: CaseModel) -> date:
    """First day a request reads: its comparison window's start, else its period's (switch-safety check)."""
    query = request["query"]
    comparison = model.comparison(query, MOMENT)
    return date.fromisoformat(comparison["from"] if comparison else query["from"])
