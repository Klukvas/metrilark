"""Reference model of metrics.md (metrics_v = 1), written independently of the expected values.

It rebuilds every number of a golden report from the case inputs and the
ingest decisions: populations, visitor-days, ordering key, t_eff, visits,
counters, goals, funnels, timezones, periods, comparison with `until`, and
declared data gaps. Plain Python on exact integers and Fractions — it is a
model to compare against, not an implementation to copy.
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import date, datetime, time, timedelta, timezone
from fractions import Fraction
from zoneinfo import ZoneInfo

from .common import parse_instant

VISIT_GAP = timedelta(minutes=30)
CLAMP = timedelta(minutes=15)
FUNNEL_WINDOWS = {"1h": timedelta(hours=1), "6h": timedelta(hours=6)}
TZ_ALIASES = {"Europe/Kiev": "Europe/Kyiv", "UTC": "Etc/UTC", "Etc/UTC": "Etc/UTC", "Etc/UCT": "Etc/UTC"}


def canonical_tz(name: str) -> str:
    return TZ_ALIASES.get(name, name)


@dataclass(frozen=True)
class Event:
    environment: str
    source_class: str
    name: str
    path: str | None
    occurred_at: datetime
    accepted_at: datetime
    batch_index: int
    event_id: str
    visitor: str | None  # alias; None — no visitor_id
    analytic_date: date
    clock_skew: bool
    analytic_day_start: datetime
    is_bot: bool = False
    dimensions: tuple[tuple[str, str | int | float | bool | None], ...] = ()
    pageview_id: str | None = None  # set only on an engagement signal (ADR-0011)
    engaged_ms: int = 0

    @property
    def is_engagement(self) -> bool:
        return self.pageview_id is not None

    @property
    def order_key(self) -> tuple:
        return (self.accepted_at, self.batch_index, self.event_id.encode("utf-8"))

    @property
    def is_browser(self) -> bool:
        return self.source_class == "public_browser"


@dataclass(frozen=True)
class Visit:
    events: tuple[Event, ...]
    t_eff: tuple[datetime, ...]

    @property
    def first(self) -> Event:
        return self.events[0]

    def duration(self) -> Fraction:
        delta = self.t_eff[-1] - self.t_eff[0]
        return Fraction(delta.days * 86_400_000_000 + delta.seconds * 1_000_000 + delta.microseconds, 1_000_000)


def day_start(day: date, zone: ZoneInfo) -> datetime:
    """UTC instant of local midnight. Kept in UTC: Python subtracts and compares two
    datetimes sharing one ZoneInfo by wall clock, which is wrong across DST."""
    return datetime.combine(day, time.min, tzinfo=zone).astimezone(timezone.utc)


class ProjectClock:
    """Timezone segments and nondecreasing analytic days (consilium 3-09, 2:1)."""

    def __init__(self, project: dict):
        self.zone = ZoneInfo(project["timezone"])
        self.history = tuple((ZoneInfo(row["timezone"]), parse_instant(row["until"]))
                             for row in project.get("timezone_history", []))
        for index, (zone, until) in enumerate(self.history):
            if until.tzinfo is None:
                raise ValueError("timezone history: until must have a UTC offset")
            if index and until <= self.history[index - 1][1]:
                raise ValueError("timezone history: until must strictly increase")
            old_date = until.astimezone(zone).date()
            if until != day_start(old_date, zone):
                raise ValueError("timezone history: switch must be at the old timezone's midnight")

    def zone_at(self, moment: datetime) -> ZoneInfo:
        return next((zone for zone, until in self.history if moment < until), self.zone)

    def analytic_date(self, moment: datetime) -> date:
        floor = max((until.astimezone(zone).date() for zone, until in self.history if until <= moment),
                    default=date.min)
        return max(floor, moment.astimezone(self.zone_at(moment)).date())

    def day_start(self, day: date) -> datetime:
        """First instant with analytic date >= day; skipped dates share a boundary.

        Invert the max rule within each timezone segment, including empty
        segments of a date after an eastward switch. No row data is needed.
        """
        lower, floor = None, date.min
        for zone, upper in (*self.history, (self.zone, None)):
            candidate = lower if lower is not None and day <= floor else day_start(day, zone)
            if lower is not None:
                candidate = max(lower, candidate)
            if upper is None or candidate <= upper:
                return candidate
            lower = upper
            floor = max(floor, upper.astimezone(zone).date())
        raise AssertionError("the final timezone segment has no upper bound")


def t_raw(event: Event, zone: ZoneInfo) -> datetime:
    if event.clock_skew:
        return event.accepted_at
    lower = max(event.accepted_at - CLAMP, event.analytic_day_start)
    return min(max(event.occurred_at, lower), event.accepted_at)


def visitor_days(events: list[Event]) -> dict[tuple, list[Event]]:
    """(environment, analytic_date, alias) -> events in ordering-key order."""
    groups: dict[tuple, list[Event]] = {}
    for event in events:
        if event.is_browser and event.visitor is not None:
            groups.setdefault((event.environment, event.analytic_date, event.visitor), []).append(event)
    return {key: sorted(group, key=lambda e: e.order_key) for key, group in groups.items()}


def effective_times(ordered: list[Event], zone: ZoneInfo) -> list[datetime]:
    result: list[datetime] = []
    for event in ordered:
        raw = t_raw(event, zone)
        result.append(max(result[-1], raw) if result else raw)
    return result


def split_visits(ordered: list[Event], zone: ZoneInfo) -> list[Visit]:
    times = effective_times(ordered, zone)
    visits: list[tuple[list[Event], list[datetime]]] = []
    for event, moment in zip(ordered, times):
        if not visits or moment - visits[-1][1][-1] > VISIT_GAP:
            visits.append(([], []))
        visits[-1][0].append(event)
        visits[-1][1].append(moment)
    return [Visit(tuple(events), tuple(moments)) for events, moments in visits]


def matches(step: dict, event: Event) -> bool:
    if step["type"] == "pageview":
        return event.is_browser and event.name == "pageview" and event.path == step["path"]
    return event.name == step["name"] and event.source_class == step.get("source_class", "public_browser")


def chain_level(start: int, ordered: list[Event], times: list[datetime], visit_of: list[int],
                steps: list[dict], window: str) -> int:
    """Longest prefix of steps matched by a chain starting at ordered[start] (greedy is optimal for a fixed start)."""
    level, position = 1, start + 1
    for step in steps[1:]:
        while position < len(ordered):
            candidate = position
            position += 1
            if not within_window(start, candidate, times, visit_of, window):
                return level
            if matches(step, ordered[candidate]):
                level += 1
                break
        else:
            return level
    return level


def within_window(start: int, candidate: int, times: list[datetime], visit_of: list[int], window: str) -> bool:
    if window == "visit":
        return visit_of[candidate] == visit_of[start]
    if window == "day":
        return True
    return times[candidate] - times[start] <= FUNNEL_WINDOWS[window]


def funnel_level(ordered: list[Event], zone: ZoneInfo, steps: list[dict], window: str) -> int:
    times = effective_times(ordered, zone)
    visit_of, current = [], -1
    for index, moment in enumerate(times):
        if index == 0 or moment - times[index - 1] > VISIT_GAP:
            current += 1
        visit_of.append(current)
    starts = [index for index, event in enumerate(ordered) if matches(steps[0], event)]
    return max((chain_level(start, ordered, times, visit_of, steps, window) for start in starts), default=0)
