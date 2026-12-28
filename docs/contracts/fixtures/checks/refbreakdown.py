"""Breakdown and goal-list models, independent of fixture responses."""
from __future__ import annotations

from collections import Counter, defaultdict

from .refengagement import KEY as TIME_ON_PAGE, numbers as engaged_numbers
from .reffilter import daily_population, dimension_value, predicate, scope
from .refreport import Numbers
from .refvalues import comparison_data, metric, metrics

ROW_KEYS = ["visitors", "visits", "pageviews", "events", "bounce_rate"]
GOAL_KEYS = ["conversion_rate", "goal_events"]
TIME_ON_PAGE_DIMENSION = "path"  # the only breakdown with engaged time (metrics.md, ADR-0011)


def row_keys(dimension: str, goal: bool) -> list[str]:
    return (ROW_KEYS + ([TIME_ON_PAGE] if dimension == TIME_ON_PAGE_DIMENSION else [])
            + (GOAL_KEYS if goal else []))


def rank(counts: Counter) -> list:
    return sorted(counts, key=lambda value: (-counts[value], value is None,
                                           value.encode("utf-8") if value is not None else b""))


def population(model, query: dict, window, dimension: str) -> tuple:
    zone, foreign = model.report_zone(query)
    attributed = model.attribution(query["environment"], window.cutoff)
    daily_events, daily_attributed = daily_population(model, query, window)
    value_of = lambda event: dimension_value(event, dimension, daily_attributed)
    accepts = predicate(query, attributed)
    selected = model._selected(query["environment"], window, zone, foreign)
    daily = defaultdict(Counter)
    for event in daily_events:
        daily[event.analytic_date][value_of(event)] += 1
    cap = 1000 if dimension.startswith("prop:") else 50_000 if dimension == "path" else 10_000
    kept = {day: set(rank(counts)[:cap]) for day, counts in daily.items()}
    folded = any(len(counts) > cap for counts in daily.values())
    search = query.get("search")
    selected = [event for event in selected if accepts(event)]
    eligible = lambda value: search is None or (value is not None and search.lower() in value.lower())
    survives = lambda event: value_of(event) in kept.get(event.analytic_date, set())
    counts = Counter(value_of(event) for event in selected if survives(event) and eligible(value_of(event)))
    return value_of, survives, counts, folded, eligible


def breakdown(model, request: dict, now) -> dict:
    query, dimension = request["query"], request["path"]["dimension"]
    current_window = model.current(query, now)
    comparison = model.comparison(query, now)
    previous_window = model.previous_window(comparison)
    current_population = population(model, query, current_window, dimension)
    old_population = population(model, query, previous_window, dimension) if previous_window else None
    value_of, survives, counts, folded, eligible = current_population
    limit = query.get("limit", 10)
    values = rank(counts)
    top = values[:limit]
    goal = model.goals.get(query.get("goal_id"))
    keys = row_keys(dimension, bool(goal))

    def row_selector(prepared, value, other):
        get_value, retained, _, _, eligible = prepared
        return lambda event: eligible(get_value(event)) and (not query.get("search") or retained(event)) and (
            (get_value(event) not in top or not retained(event)) if other else
            get_value(event) == value and retained(event))

    def row_numbers(window, prepared, value, other):
        selected = row_selector(prepared, value, other)
        numbers = model.metrics(query, window, goal, selected)
        if TIME_ON_PAGE in keys:
            numbers[TIME_ON_PAGE] = engaged_numbers(model, query, window, selected)
        if other and scope(dimension) == "event":
            numbers = {key: Numbers(reason="not_available_for_other")
                       if key in ("visitors", "visits", "bounce_rate", "conversion_rate")
                       and numbers[key].reason != "data_unavailable" else numbers[key] for key in keys}
        return numbers

    def row(value, other=False):
        current = row_numbers(current_window, current_population, value, other)
        previous = row_numbers(previous_window, old_population, value, other) if previous_window else {}
        return {"value": value, "metrics": [metric(key, current[key], previous.get(key), comparison is not None,
                        bool(comparison and comparison.get("_incomplete"))) for key in keys]}

    has_other = len(values) > limit or folded
    if previous_window and not has_other:
        zone, foreign = model.report_zone(query)
        accepts_filter = predicate(query, model.attribution(query["environment"], previous_window.cutoff))
        accepts_tail = row_selector(old_population, None, True)
        has_other = any(accepts_filter(event) and accepts_tail(event) for event in model._selected(
            query["environment"], previous_window, zone, foreign))

    return {"breakdown": {"dimension": dimension, "scope": scope(dimension), "limit": limit,
                          "truncated": len(values) > limit, "daily_tail_folded": folded,
                          "rows": [row(value) for value in top],
                          "other": row("(other)", True) if has_other else None},
            **comparison_data(model, query, now)}


def time_on_page_by_path(model, query: dict, now, limit: int) -> dict:
    """Rows of the `path` breakdown of the current period, in its order, and `other`."""
    window = model.current(query, now)
    value_of, survives, counts, folded, _ = population(model, query, window, "path")
    values = rank(counts)
    top = values[:limit]
    in_top = lambda event: survives(event) and value_of(event) in top
    row = lambda value: engaged_numbers(model, query, window, lambda event: in_top(event) and value_of(event) == value)
    other = engaged_numbers(model, query, window, lambda event: not in_top(event)) if len(values) > limit or folded else None
    return {"limit": limit, "rows": [{"value": value, "metric": metric(TIME_ON_PAGE, row(value))} for value in top],
            "other": metric(TIME_ON_PAGE, other) if other else None}


def goals(model, case: dict, query: dict, now) -> dict:
    rows = [{"goal_id": goal["id"], "name": goal["name"],
             "source_class": goal["match"].get("source_class", "public_browser"),
             "metrics": metrics(model, query, now, goal["match"], ["goal_events", "conversion_rate"])}
            for goal in case["project"].get("goals", [])]
    return {"goals": {"rows": rows}, **comparison_data(model, query, now)}
