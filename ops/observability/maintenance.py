"""Announced maintenance windows (4-08 S17).

No Prometheus series and no table carries them (see the header of
ops/observability/rules/recording/slo.yml), so the source is the checked-in
file ops/status-page/maintenance.json that the operator edits when the
announcement goes out (page and letters). The status page shows every window;
the SLO report excludes only what the methodology allows
(docs/operations/README.md «Методика доступности ingestion», «Исключения»).
"""
from __future__ import annotations

import json
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from pathlib import Path

ANNOUNCE_AHEAD = timedelta(hours=72)
SLOT_START_HOUR, SLOT_END_HOUR = 1, 5  # 01:00–05:00 UTC
MAX_WINDOWS_PER_MONTH = 2
MAX_MINUTES_PER_MONTH = 60
MAX_SUMMARY_LENGTH = 200
DEFAULT_FILE = Path(__file__).resolve().parents[1] / "status-page/maintenance.json"


@dataclass(frozen=True)
class MaintenanceWindow:
    start: datetime
    end: datetime
    announced_at: datetime
    summary: str

    @property
    def announced_in_time(self) -> bool:
        return self.start - self.announced_at >= ANNOUNCE_AHEAD


def parse_utc(text: object, field: str) -> datetime:
    if not isinstance(text, str) or not text.endswith("Z"):
        raise ValueError(f"{field}: expected an RFC 3339 UTC time ending in Z, got {text!r}")
    try:
        return datetime.fromisoformat(text[:-1]).replace(tzinfo=timezone.utc)
    except ValueError as error:
        raise ValueError(f"{field}: {error}") from error


def load(path: Path = DEFAULT_FILE) -> list[MaintenanceWindow]:
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise ValueError(f"{path}: {error}") from error
    entries = document.get("windows") if isinstance(document, dict) else None
    if not isinstance(entries, list):
        raise ValueError(f"{path}: expected an object with a \"windows\" list")
    return sorted((_window(entry, f"{path}: windows[{index}]") for index, entry in enumerate(entries)),
                  key=lambda window: window.start)


def _window(entry: object, where: str) -> MaintenanceWindow:
    if not isinstance(entry, dict) or set(entry) != {"start", "end", "announced_at", "summary"}:
        raise ValueError(f"{where}: expected exactly start, end, announced_at and summary")
    summary = entry["summary"]
    # Public text: short, one line, nothing a template could misread.
    if not isinstance(summary, str) or not 0 < len(summary) <= MAX_SUMMARY_LENGTH or not summary.isprintable():
        raise ValueError(f"{where}.summary: one printable line of 1..{MAX_SUMMARY_LENGTH} characters")
    window = MaintenanceWindow(
        start=parse_utc(entry["start"], f"{where}.start"),
        end=parse_utc(entry["end"], f"{where}.end"),
        announced_at=parse_utc(entry["announced_at"], f"{where}.announced_at"),
        summary=summary,
    )
    if window.end <= window.start:
        raise ValueError(f"{where}: end must be after start")
    return window


def excluded_intervals(windows: list[MaintenanceWindow], month_start: datetime, month_end: datetime
                       ) -> list[tuple[datetime, datetime]]:
    """Parts of the month excluded from every SLO: announced >= 72 h ahead,
    inside 01:00–05:00 UTC, the first two windows, 60 minutes in all."""
    intervals: list[tuple[datetime, datetime]] = []
    budget = timedelta(minutes=MAX_MINUTES_PER_MONTH)
    for window in windows:
        if len(intervals) == MAX_WINDOWS_PER_MONTH or budget <= timedelta(0):
            break
        if not window.announced_in_time:
            continue
        day = window.start.replace(hour=0, minute=0, second=0, microsecond=0)
        start = max(window.start, month_start, day + timedelta(hours=SLOT_START_HOUR))
        end = min(window.end, month_end, day + timedelta(hours=SLOT_END_HOUR))
        if end <= start:
            continue
        end = min(end, start + budget)
        intervals.append((start, end))
        budget -= end - start
    return intervals
