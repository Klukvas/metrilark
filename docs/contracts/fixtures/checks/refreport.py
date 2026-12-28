"""Reference report numbers for golden cases (metrics.md: Метрики, Цели, Воронка, Периоды, Сравнение).

Produces, per metric key, only the numbers a report must contain — value,
numerator, denominator and the `previous*` counterparts — plus the null reason.
Presentation rules (units, rounding, `change`, `low_sample`) stay in golden.py.
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone
from fractions import Fraction
from zoneinfo import ZoneInfo

from .common import parse_instant
from .reffilter import attributes, population_predicate, predicate
from .refmodel import Event, ProjectClock, Visit, canonical_tz, day_start, funnel_level, matches, split_visits, visitor_days

COUNTERS = ("visitors", "visits", "pageviews", "events", "server_events")
DERIVED = ("views_per_visit", "bounce_rate", "visit_duration")


@dataclass(frozen=True)
class Numbers:
    value: Fraction | None = None
    numerator: Fraction | None = None
    denominator: Fraction | None = None
    reason: str | None = None


@dataclass(frozen=True)
class Gap:
    start: datetime
    end: datetime
    reason: str
    from_text: str  # as declared, so the expected `data_gaps` keeps the fixture spelling
    to_text: str


def _merge_runs(gaps: list[Gap]) -> list[Gap]:
    """Merge adjacent and overlapping gaps of one reason, given sorted by start."""
    runs: list[Gap] = []
    for gap in gaps:
        last = runs[-1] if runs else None
        if last and gap.start <= last.end:
            runs[-1] = last if last.end >= gap.end else Gap(last.start, gap.end, gap.reason, last.from_text, gap.to_text)
        else:
            runs.append(gap)
    return runs


def _crosses(gap: Gap, span: tuple[datetime, datetime]) -> bool:
    """An empty actual interval (a period in the future) crosses nothing."""
    start, end = span
    return start < end and gap.start < end and gap.end > start


@dataclass(frozen=True)
class Window:
    start: date
    end: date
    cutoff: datetime | None  # `now` or `until`: events with accepted_at < cutoff, actual interval ends there
    instant_start: datetime | None = None
    instant_end: datetime | None = None


class CaseModel:
    def __init__(self, case: dict, accepted: list[Event]):
        project = case["project"]
        self.project_zone = ZoneInfo(project["timezone"])
        self.clock = ProjectClock(project)
        self.project_tz = canonical_tz(project["timezone"])
        self.first_day = date.fromisoformat(project["first_analytic_date"])
        self.goals = {goal["id"]: goal["match"] for goal in project.get("goals", [])}
        self.funnels = {funnel["id"]: funnel for funnel in project.get("funnels", [])}
        self.gaps = project.get("data_gaps", [])
        self.accepted = tuple(accepted)
        self.events = [event for event in accepted if not event.is_bot and not event.is_engagement]
        self.signals = [event for event in accepted if not event.is_bot and event.is_engagement]

    def all_visits(self, environment: str, cutoff: datetime | None) -> list[Visit]:
        pool = [event for event in self.events if event.environment == environment
                and (cutoff is None or event.accepted_at < cutoff)]
        return [visit for ordered in visitor_days(pool).values()
                for visit in split_visits(ordered, self.project_zone)]

    def attribution(self, environment: str, cutoff: datetime | None) -> dict:
        return attributes(self.events, self.all_visits(environment, cutoff))

    # --- periods ---------------------------------------------------------------

    def boundary(self, day: date, zone: ZoneInfo) -> datetime:
        if canonical_tz(zone.key) == self.project_tz:
            return self.clock.day_start(day)
        return day_start(day, zone)

    def report_day(self, moment: datetime, zone: ZoneInfo) -> date:
        if canonical_tz(zone.key) == self.project_tz:
            return self.clock.analytic_date(moment)
        return moment.astimezone(zone).date()

    def report_zone(self, query: dict) -> tuple[ZoneInfo, bool]:
        name = query.get("timezone") or self.project_tz
        return ZoneInfo(name), canonical_tz(name) != self.project_tz

    def current(self, query: dict, now: datetime | None) -> Window:
        return Window(date.fromisoformat(query["from"]), date.fromisoformat(query["to"]), now)

    def comparison(self, query: dict, now: datetime | None) -> dict | None:
        """Expected `data.comparison`, with the internal cutoff under key `_cutoff`."""
        if query.get("compare", "none") != "previous_period":
            return None
        zone, _ = self.report_zone(query)
        start, end = date.fromisoformat(query["from"]), date.fromisoformat(query["to"])
        days = (end - start).days + 1
        result: dict = {"from": (start - timedelta(days)).isoformat(), "to": (start - timedelta(1)).isoformat()}
        if start - timedelta(days) < self.first_day:
            return {**result, "_incomplete": True}
        today = self.report_day(now, zone) if now else None
        if today and start <= today <= end:
            elapsed = now - self.boundary(today, zone)
            until = min(self.boundary(today - timedelta(days), zone) + elapsed,
                        self.boundary(today - timedelta(days - 1), zone))
            result["until"] = until.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")
            result["_cutoff"] = until
        return result

    def is_incomplete(self, query: dict, now: datetime | None) -> bool:
        if not now:
            return False
        zone, _ = self.report_zone(query)
        return date.fromisoformat(query["from"]) <= self.report_day(now, zone) <= date.fromisoformat(query["to"])

    # --- data gaps (metrics.md «Разрывы данных») -----------------------------------

    def _gaps(self, environment: str) -> list[Gap]:
        """Declared gaps of one environment by start; adjacent and overlapping gaps merged within each reason.

        Merging is per reason, so a gap of another reason in between does not split a run of one reason.
        """
        own = [Gap(parse_instant(gap["from"]), parse_instant(gap["to"]), gap["reason"], gap["from"], gap["to"])
               for gap in self.gaps if gap["environment"] == environment]
        merged: list[Gap] = []
        for reason in sorted({gap.reason for gap in own}):
            merged.extend(_merge_runs(sorted((gap for gap in own if gap.reason == reason), key=lambda gap: gap.start)))
        return sorted(merged, key=lambda gap: gap.start)

    def _span(self, window: Window, zone: ZoneInfo) -> tuple[datetime, datetime]:
        """Actual interval: from the start of the period to min(end of period, cutoff) — `now` or `until`."""
        start = window.instant_start or self.boundary(window.start, zone)
        end = window.instant_end or self.boundary(window.end + timedelta(1), zone)
        return start, min(end, window.cutoff) if window.cutoff else end

    def previous_window(self, comparison: dict | None) -> Window | None:
        if not comparison or comparison.get("_incomplete"):
            return None
        return Window(date.fromisoformat(comparison["from"]), date.fromisoformat(comparison["to"]),
                      comparison.get("_cutoff"))

    def expected_gaps(self, query: dict, now: datetime | None) -> list[dict]:
        zone, _ = self.report_zone(query)
        current = self._span(self.current(query, now), zone)
        previous_window = self.previous_window(self.comparison(query, now))
        previous = self._span(previous_window, zone) if previous_window else None
        result = []
        for gap in self._gaps(query["environment"]):
            in_current = _crosses(gap, current)
            in_previous = previous is not None and _crosses(gap, previous)
            if in_current or in_previous:
                item = {"from": gap.from_text, "to": gap.to_text, "reason": gap.reason}
                result.append(item if in_current else {**item, "in_comparison": True})
        return result

    def fully_covered(self, window: Window, zone: ZoneInfo, environment: str) -> bool:
        """The actual interval is non-empty and the union of the environment's gaps covers it."""
        start, end = self._span(window, zone)
        if start >= end:
            return False
        cursor = start
        for gap in self._gaps(environment):
            if gap.start <= cursor < gap.end:
                cursor = gap.end
        return cursor >= end

    # --- selection -------------------------------------------------------------

    def _event_date(self, event: Event, zone: ZoneInfo, foreign: bool) -> date:
        return event.accepted_at.astimezone(zone).date() if foreign else event.analytic_date

    def _selected(self, environment: str, window: Window, zone: ZoneInfo, foreign: bool) -> list[Event]:
        return [event for event in self.events
                if event.environment == environment
                and (window.cutoff is None or event.accepted_at < window.cutoff)
                and (window.instant_start is None or event.accepted_at >= window.instant_start)
                and (window.instant_end is None or event.accepted_at < window.instant_end)
                and window.start <= self._event_date(event, zone, foreign) <= window.end]

    def _visits(self, environment: str, window: Window, zone: ZoneInfo, foreign: bool) -> list[Visit]:
        return [visit for visit in self.all_visits(environment, window.cutoff)
                if (window.instant_start is None or visit.first.accepted_at >= window.instant_start)
                and (window.instant_end is None or visit.first.accepted_at < window.instant_end)
                if window.start <= self._event_date(visit.first, zone, foreign) <= window.end]

    # --- metrics ---------------------------------------------------------------

    def metrics(self, query: dict, window: Window, goal: dict | None, row_predicate=None) -> dict[str, Numbers]:
        zone, foreign = self.report_zone(query)
        keys = list(COUNTERS + DERIVED) + (["conversion_rate", "goal_events"] if goal else [])
        if self.fully_covered(window, zone, query["environment"]):
            return {key: Numbers(reason="data_unavailable") for key in keys}
        selected = self._selected(query["environment"], window, zone, foreign)
        attributed = self.attribution(query["environment"], window.cutoff)
        accepts_filter = predicate(query, attributed)
        accepts_population = population_predicate(query, attributed, row_predicate)
        accepts = lambda event: accepts_filter(event) and (row_predicate is None or row_predicate(event))
        events = [event for event in selected if accepts(event)]
        visits = [visit for visit in self._visits(query["environment"], window, zone, foreign)
                  if accepts_population(visit.events)]
        matched_days = {(day, visitor) for (_, day, visitor), ordered in visitor_days(selected).items()
                        if accepts_population(ordered)}
        browser = [event for event in selected if event.is_browser
                   and (event.analytic_date, event.visitor) in matched_days]
        days = {(event.analytic_date, event.visitor) for event in browser if event.visitor is not None}
        result = {
            "visitors": Numbers(reason="timezone_differs_from_project") if foreign else Numbers(Fraction(len(days))),
            "visits": Numbers(Fraction(len(visits))),
            "pageviews": Numbers(Fraction(sum(1 for event in events if event.is_browser and event.name == "pageview"))),
            "events": Numbers(Fraction(sum(1 for event in events if event.is_browser and event.name != "pageview"))),
            "server_events": Numbers(Fraction(sum(1 for event in events if not event.is_browser))),
        }
        result.update(self._visit_metrics(visits))
        if goal:
            whole_days = [event for event in selected if (event.analytic_date, event.visitor) in matched_days]
            result.update(self._goal_metrics(goal, events, days, foreign, whole_days))
        return result

    @staticmethod
    def _ratio(numerator: Fraction, denominator: int) -> Numbers:
        if denominator == 0:
            return Numbers(None, numerator, Fraction(0), "no_denominator")
        return Numbers(numerator / denominator, numerator, Fraction(denominator))

    def _visit_metrics(self, visits: list[Visit]) -> dict[str, Numbers]:
        views = sum(sum(1 for event in visit.events if event.name == "pageview") for visit in visits)
        bounces = sum(1 for visit in visits if len(visit.events) == 1 and visit.first.name == "pageview")
        duration = sum((visit.duration() for visit in visits), Fraction(0))
        return {"views_per_visit": self._ratio(Fraction(views), len(visits)),
                "bounce_rate": self._ratio(Fraction(bounces), len(visits)),
                "visit_duration": self._ratio(duration, len(visits))}

    def _goal_metrics(self, goal: dict, events: list[Event], days: set, foreign: bool,
                      whole_days: list[Event]) -> dict[str, Numbers]:
        hits = [event for event in events if matches(goal, event)]
        result = {"goal_events": Numbers(Fraction(len(hits)))}
        if goal.get("source_class") == "trusted_server":
            result["conversion_rate"] = Numbers(reason="no_visitor_identity")
        elif foreign:
            result["conversion_rate"] = Numbers(reason="timezone_differs_from_project")
        else:
            converted = {(event.analytic_date, event.visitor) for event in whole_days
                         if event.visitor is not None and matches(goal, event)}
            result["conversion_rate"] = self._ratio(Fraction(len(converted & days)), len(days))
        return result

    # --- funnel ----------------------------------------------------------------

    def funnel_steps(self, query: dict, window: Window, funnel: dict) -> tuple[list[int] | None, str | None]:
        """Visitor-days reaching each step, or (None, reason) when the funnel is undefined.

        Priority of reasons: data_unavailable → timezone_differs_from_project.
        """
        zone, foreign = self.report_zone(query)
        if self.fully_covered(window, zone, query["environment"]):
            return None, "data_unavailable"
        if foreign:
            return None, "timezone_differs_from_project"
        pool = [event for event in self.events
                if event.environment == query["environment"] and (window.cutoff is None or event.accepted_at < window.cutoff)]
        accepts = population_predicate(query, self.attribution(query["environment"], window.cutoff))
        levels = [funnel_level(ordered, self.project_zone, funnel["steps"], funnel["window"])
                  for (_, day, _), ordered in visitor_days(pool).items() if window.start <= day <= window.end
                  and accepts(ordered)]
        return [sum(1 for level in levels if level >= step) for step in range(1, len(funnel["steps"]) + 1)], None

    def events_inside_gaps(self) -> list[Event]:
        """Accepted events lying inside a declared gap of their environment: a case must not have any."""
        return [event for event in self.events + self.signals
                if any(gap.start <= event.accepted_at < gap.end for gap in self._gaps(event.environment))]
