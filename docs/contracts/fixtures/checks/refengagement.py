"""Reference model of `time_on_page` (metrics.md «Метрики», ADR-0011).

A report belongs to the pageview it names, inside one analytic day of one
visitor; the largest cumulative value wins. Period, path and filter are those
of the pageview, never of the report.
"""
from __future__ import annotations

from collections.abc import Callable
from fractions import Fraction

from .refbreakdown import population, rank
from .reffilter import predicate
from .refmodel import Event
from .refreport import CaseModel, Numbers, Window
from .refvalues import comparison_data, metric

KEY = "time_on_page"


def longest_reports(model: CaseModel, environment: str, window: Window) -> dict[tuple, int]:
    longest: dict[tuple, int] = {}
    for signal in model.signals:
        if signal.environment != environment or (window.cutoff and signal.accepted_at >= window.cutoff):
            continue
        key = (signal.analytic_date, signal.visitor, signal.pageview_id)
        longest[key] = max(longest.get(key, 0), signal.engaged_ms)
    return longest


def numbers(model: CaseModel, query: dict, window: Window, row: Callable[[Event], bool] | None = None) -> Numbers:
    zone, foreign = model.report_zone(query)
    if model.fully_covered(window, zone, query["environment"]):
        return Numbers(reason="data_unavailable")
    accepts = predicate(query, model.attribution(query["environment"], window.cutoff))
    longest = longest_reports(model, query["environment"], window)
    engaged = [longest[key] for event in model._selected(query["environment"], window, zone, foreign)
               if event.is_browser and event.name == "pageview" and accepts(event) and (row is None or row(event))
               for key in [(event.analytic_date, event.visitor, event.event_id)] if key in longest]
    return model._ratio(Fraction(sum(engaged), 1000), len(engaged))


def total(model: CaseModel, query: dict, now) -> dict:
    comparison = model.comparison(query, now)
    previous = model.previous_window(comparison)
    return {"metric": metric(KEY, numbers(model, query, model.current(query, now)),
                             numbers(model, query, previous) if previous else None, comparison is not None,
                             bool(comparison and comparison.get("_incomplete"))),
            **comparison_data(model, query, now)}


def by_path(model: CaseModel, query: dict, now, limit: int) -> dict:
    """Rows of the `path` breakdown of the current period, in its order, and `other`."""
    window = model.current(query, now)
    value_of, survives, counts, folded, _ = population(model, query, window, "path")
    values = rank(counts)
    top = values[:limit]
    in_top = lambda event: survives(event) and value_of(event) in top
    row = lambda value: numbers(model, query, window, lambda event: in_top(event) and value_of(event) == value)
    other = numbers(model, query, window, lambda event: not in_top(event)) if len(values) > limit or folded else None
    return {"limit": limit, "rows": [{"value": value, "metric": metric(KEY, row(value))} for value in top],
            "other": metric(KEY, other) if other else None}
