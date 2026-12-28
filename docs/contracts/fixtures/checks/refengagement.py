"""Reference model of `time_on_page` (metrics.md «Метрики», ADR-0011).

A report belongs to the pageview it names, inside one analytic day: the day the
report was accepted in. It has no visitor of its own. The largest cumulative
value wins. Period, path and filter are those of the pageview.
"""
from __future__ import annotations

from collections.abc import Callable
from fractions import Fraction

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
        key = (signal.analytic_date, signal.pageview_id)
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
               for key in [(event.analytic_date, event.event_id)] if key in longest]
    return model._ratio(Fraction(sum(engaged), 1000), len(engaged))


def total(model: CaseModel, query: dict, now) -> dict:
    comparison = model.comparison(query, now)
    previous = model.previous_window(comparison)
    return {"metric": metric(KEY, numbers(model, query, model.current(query, now)),
                             numbers(model, query, previous) if previous else None, comparison is not None,
                             bool(comparison and comparison.get("_incomplete"))),
            **comparison_data(model, query, now)}
