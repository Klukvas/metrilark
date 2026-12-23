"""Dimension predicates and attribution (metrics.md «Фильтры», ADR-0006 §8).

Event predicates and population predicates share scalar comparisons. Negative
groups exclude a whole visit / visitor-day if any event matches the positive
operator; they are not lifted through any(negative event predicate).
"""
from __future__ import annotations

import re
from collections import defaultdict
from collections.abc import Callable, Sequence
from dataclasses import replace
from urllib.parse import unquote

from .refmodel import Event, Visit
from .vectors import jcs

EXPRESSION = re.compile(r'^(prop:[a-z][a-z0-9_]{0,63}|path|name|referrer_host|referrer_source|utm_source|utm_medium|utm_campaign|utm_term|utm_content|entry_path|exit_path|browser|os|device_type):(is|is_not|contains|not_contains):(.+)$')


def scope(dimension: str) -> str:
    return "event" if dimension in ("path", "name") or dimension.startswith("prop:") else "visit"


def identity(event: Event) -> tuple:
    return event.environment, event.source_class, event.event_id, event.accepted_at


def visit_dimensions(visit: Visit) -> dict:
    views = [event for event in visit.events if event.name == "pageview"]
    source = views[0] if views else visit.first
    first = dict(visit.first.dimensions)
    return {**dict(source.dimensions),
            **{key: first.get(key) for key in ("browser", "os", "device_type")},
            "entry_path": views[0].path if views else None,
            "exit_path": views[-1].path if views else None}


def attributes(events: list[Event], visits: list[Visit]) -> dict[tuple, dict]:
    own = {identity(event): dict(event.dimensions) for event in events}
    for visit in visits:
        values = visit_dimensions(visit)
        for event in visit.events:
            own[identity(event)] = values
    return own


def dimension_value(event: Event, dimension: str, attributed: dict) -> str | None:
    if dimension == "path":
        return event.path
    if dimension == "name":
        return event.name
    values = dict(event.dimensions) if dimension.startswith("prop:") else attributed[identity(event)]
    value = values.get(dimension)
    if value is None or value == "":
        return None
    return value if isinstance(value, str) else jcs(value)


def parsed_filters(query: dict) -> list[dict]:
    groups = defaultdict(set)
    for expression in query.get("filter", []):
        match = EXPRESSION.fullmatch(expression)
        if not match:
            raise ValueError(f"invalid filter expression: {expression}")
        dimension, op, encoded = match.groups()
        value = unquote(encoded, errors="strict")
        if not 1 <= len(value.encode("utf-8")) <= 512:
            raise ValueError("filter value must be 1–512 bytes")
        groups[dimension, op].add(value)
    return [{"dimension": dimension, "op": op, "values": sorted(values, key=lambda s: s.encode("utf-8")),
             "scope": scope(dimension)} for (dimension, op), values in sorted(
                 groups.items(), key=lambda item: tuple(part.encode("utf-8") for part in item[0]))]


def group_matches(event: Event, group: dict, attributed: dict) -> bool:
    """Match the positive counterpart of a group, including its OR-list."""
    value = dimension_value(event, group["dimension"], attributed)
    if group["op"] in ("is", "is_not"):
        return any(value == expected for expected in group["values"])
    return value is not None and any(expected.lower() in value.lower() for expected in group["values"])


def population_predicate(query: dict, attributed: dict,
                         row_predicate: Callable[[Event], bool] | None = None) -> Callable[[Sequence[Event]], bool]:
    filters = parsed_filters(query)
    positive = [group for group in filters if group["op"] in ("is", "contains")]
    negative = [group for group in filters if group["op"] in ("is_not", "not_contains")]

    def accepts(events: Sequence[Event]) -> bool:
        if any(group_matches(event, group, attributed) for group in negative for event in events):
            return False
        return any((row_predicate is None or row_predicate(event))
                   and all(group_matches(event, group, attributed) for group in positive) for event in events)

    return accepts


def predicate(query: dict, attributed: dict) -> Callable[[Event], bool]:
    accepts_population = population_predicate(query, attributed)
    return lambda event: accepts_population((event,))


def daily_population(model, query: dict, window) -> tuple[list[Event], dict]:
    """Daily folding precedes metric cutoffs and population filters.

    A foreign report timezone may intersect only part of an analytic day;
    its top-K still belongs to the whole stored analytic day.
    """
    zone, foreign = model.report_zone(query)
    full_window = replace(window, cutoff=None, instant_start=None, instant_end=None)
    touched = model._selected(query["environment"], full_window, zone, foreign)
    days = {event.analytic_date for event in touched}
    events = [event for event in model.events
              if event.environment == query["environment"] and event.analytic_date in days]
    return events, model.attribution(query["environment"], None)


def filter_requires_raw(model, query: dict, window) -> bool:
    """A single filter can use daily aggregates only without a folded daily tail.

    Inspect the unfiltered population, including dimensions other than the
    breakdown's dimension. Multiple groups already need the raw path.
    """
    groups = parsed_filters(query)
    if not groups:
        return False
    if len(groups) != 1:
        return True
    dimension = groups[0]["dimension"]
    events, attributed = daily_population(model, query, window)
    daily = defaultdict(set)
    for event in events:
        daily[event.analytic_date].add(dimension_value(event, dimension, attributed))
    cap = 1000 if dimension.startswith("prop:") else 50_000 if dimension == "path" else 10_000
    return any(len(values) > cap for values in daily.values())
