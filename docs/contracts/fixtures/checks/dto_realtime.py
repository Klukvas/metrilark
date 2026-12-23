"""DTO check of the realtime report (metrics.md «Realtime», gate finding N3-19).

`context.processed_until` is the watermark the window hangs on (null — none yet)
and `request.now` the moment of the request. The check recomputes the window and
the minute grid and the order of the two top-10 lists; numbers themselves come
from events and are pinned by the golden case of 3-09.
"""
from __future__ import annotations

from datetime import datetime, timedelta

from .common import fail, parse_instant
from .dto_common import covered_by_gap, instant_or_none

WINDOW = timedelta(minutes=30)
MINUTE = timedelta(minutes=1)
TOP = 10


def _minute_start(moment: datetime) -> datetime:
    return moment.replace(second=0, microsecond=0)


def _rank_key(row: dict, key: str) -> tuple:
    """Order of top-10: pageviews desc, key asc by UTF-8 bytes, null last."""
    value = row[key]
    return (-row["pageviews"], value is None, value.encode("utf-8") if value is not None else b"")


def _check_window(where: str, response: dict, watermark: datetime | None, now: datetime) -> list[datetime]:
    """Return the expected minute starts and report a wrong window."""
    window = response["window"]
    start, end = parse_instant(window["from"]), parse_instant(window["to"])
    if watermark is None:
        expected_end = _minute_start(now)
        if start != expected_end or end != expected_end:
            fail(where, f"window without a watermark must be empty at the minute of now {expected_end.isoformat()}")
        return []
    expected_end = _minute_start(watermark)
    if end != expected_end or start != expected_end - WINDOW:
        fail(where, f"window must be the 30 whole minutes up to the minute of processed_until {expected_end.isoformat()}")
    return [expected_end - WINDOW + MINUTE * index for index in range(30)]


def _check_top(where: str, rows: list[dict], key: str, total: int) -> None:
    if any(row["pageviews"] == 0 for row in rows):
        fail(where, f"{key}: rows with zero pageviews are not listed")
    counts = [row["pageviews"] for row in rows]
    if counts != sorted(counts, reverse=True):
        fail(where, f"{key}: top-10 must be by pageviews descending")
    elif rows != sorted(rows, key=lambda row: _rank_key(row, key)):
        fail(where, f"{key}: a pageviews tie is broken by the key ascending by UTF-8 bytes, null after the keys")
    keys = [row[key] for row in rows]
    if len(set(keys)) != len(keys):
        fail(where, f"{key}: a key appears twice")
    listed = sum(row["pageviews"] for row in rows)
    if listed > total or (len(rows) < TOP and listed != total):
        fail(where, f"{key}: rows sum to {listed}, minutes to {total} (equal when fewer than 10 rows)")


def check_realtime(where: str, case: dict, context: dict) -> None:
    response = case["response"]
    if "now" not in case["request"]:
        fail(where, "request.now is required: the window depends on it when there is no watermark")
        return
    now = parse_instant(case["request"]["now"])
    watermark = instant_or_none(context.get("processed_until"))
    if watermark is not None and watermark > now:
        fail(where, "context.processed_until is later than now")
    expected = _check_window(where, response, watermark, now)
    if parse_instant(response["generated_at"]) < parse_instant(response["window"]["to"]):
        fail(where, "generated_at is earlier than window.to")
    minutes = [parse_instant(point["minute"]) for point in response["minutes"]]
    if minutes != expected:
        fail(where, "minutes must be exactly the 30 minutes of the window, ascending, zeros included")
    for point in response["minutes"]:
        start = parse_instant(point["minute"])
        covered = covered_by_gap(start, start + MINUTE, response["data_gaps"])
        if covered != (point["pageviews"] is None) or covered != (point.get("reason") == "data_unavailable"):
            fail(where, "minute is null with reason data_unavailable exactly when fully covered by gaps")
    for gap in response["data_gaps"]:
        if ("in_comparison" in gap or parse_instant(gap["from"]) >= parse_instant(response["window"]["to"])
                or parse_instant(gap["to"]) <= parse_instant(response["window"]["from"])):
            fail(where, "realtime gap must intersect the window and have no in_comparison")
    total = sum(point["pageviews"] or 0 for point in response["minutes"])
    _check_top(where, response["pages"], "path", total)
    _check_top(where, response["sources"], "referrer_source", total)
