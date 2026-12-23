"""Calendar grids and point populations from metrics.md «Временные ряды»."""
from __future__ import annotations

from datetime import date, datetime, timedelta, timezone

from .refreport import Numbers, Window
from .refvalues import comparison_data, fields
from .rules import SPEC


def instant(moment: datetime) -> str:
    return moment.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")


def next_calendar(day: date, interval: str) -> date:
    if interval == "day":
        return day + timedelta(days=1)
    if interval == "week":
        return day + timedelta(days=7 - day.weekday())
    if interval == "month":
        return date(day.year + (day.month == 12), day.month % 12 + 1, 1)
    raise ValueError(f"unknown interval {interval}")


def grid(model, query: dict, now: datetime | None) -> list[tuple[datetime, datetime, bool]]:
    zone, _ = model.report_zone(query)
    start, end = date.fromisoformat(query["from"]), date.fromisoformat(query["to"])
    interval = query.get("interval", "day")
    points = []
    day = start
    cursor = model.boundary(start, zone)
    while day <= end and (now is None or cursor <= now):
        if interval == "hour":
            day_end = model.boundary(day + timedelta(days=1), zone)
            following = min(cursor + timedelta(hours=1), day_end)
            if following == day_end:
                day += timedelta(days=1)
        else:
            day = min(next_calendar(day, interval), end + timedelta(days=1))
            following = model.boundary(day, zone)
        points.append((cursor, following, now is not None and cursor <= now < following))
        cursor = following
    return points


def point_window(model, query: dict, start: datetime, end: datetime, cutoff) -> Window:
    zone, _ = model.report_zone(query)
    return Window(model.report_day(start, zone), model.report_day(end - timedelta(microseconds=1), zone),
                  cutoff, start, end)


def timeseries(model, query: dict, now) -> dict:
    key, interval = query["metric"], query.get("interval", "day")
    goal = model.goals.get(query.get("goal_id"))
    if key in ("conversion_rate", "goal_events") and goal is None:
        raise ValueError("goal metric requires goal_id")
    comparison = model.comparison(query, now)
    previous_window = model.previous_window(comparison)
    zone, _ = model.report_zone(query)
    days = (date.fromisoformat(query["to"]) - date.fromisoformat(query["from"])).days + 1
    points = []
    point_day = date.fromisoformat(query["from"])
    for start, end, incomplete in grid(model, query, now):
        current = model.metrics(query, point_window(model, query, start, end, now), goal)[key]
        previous = Numbers(reason="incomplete_baseline") if comparison and comparison.get("_incomplete") else None
        if previous_window:
            if interval == "hour":
                day = model.report_day(start, zone)
                day_end = model.boundary(day + timedelta(days=1), zone)
                old_day = day - timedelta(days=days)
                paired_start = model.boundary(old_day, zone)
                paired_end = model.boundary(old_day + timedelta(days=1), zone)
                elapsed = start - model.boundary(day, zone)
                old_start = min(paired_start + elapsed, paired_end)
                old_end = paired_end if end == day_end else min(paired_start + elapsed + timedelta(hours=1), paired_end)
            else:
                next_day = min(next_calendar(point_day, interval), date.fromisoformat(query["to"]) + timedelta(1))
                old_start = model.boundary(point_day - timedelta(days=days), zone)
                old_end = model.boundary(next_day - timedelta(days=days), zone)
                point_day = next_day
            previous = model.metrics(query, point_window(model, query, old_start, old_end, previous_window.cutoff), goal)[key]
        points.append({"start": instant(start), "end": instant(end), **fields(current, previous, comparison is not None),
                       "incomplete": incomplete})
    unit, estimate = SPEC[key]
    result = {"metric": key, "interval": interval, "unit": unit, "estimate": estimate, "points": points}
    if key == "visitors":
        result.update(unit="visitors" if interval == "hour" else "visitor_days",
                      basis="hourly_unique" if interval == "hour" else "daily_unique_sum")
    elif key == "conversion_rate" and interval == "hour":
        result["basis"] = "hourly_unique"
    return {"timeseries": result, **comparison_data(model, query, now)}
