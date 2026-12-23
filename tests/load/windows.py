"""Window arithmetic of the 5-02 verdict, offline-tested.

The runner samples counters every few seconds (samples.jsonl). These helpers
turn the samples into the windows docs/operations/README.md judges («Соответствие
SLO за период»), the accepted rate past the global ceiling's burst, the rate
k6 actually achieved and the worker's drain rate.
"""
from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from typing import Any

# docs/operations/README.md «Соответствие SLO за период»: 5-minute windows,
# ≥ 100 good responses to count, ≤ 500 EPS, ≥ 95 % within 200 ms, ≥ 99 % good windows.
SLO_WINDOW_S = 300
MIN_GOOD_RESPONSES = 100
SLO_EPS_MAX = 500.0
GOOD_SHARE = 0.95
GOOD_WINDOWS = 0.99
FRESHNESS_LIMIT_S = 60.0
# Harness rule, not the document's: a 300 s profile spans a little less than 300 s of
# traffic samples, and its only window must still count.
MIN_FINAL_WINDOW_S = 240


@dataclass(frozen=True)
class Window:
    start: float
    end: float
    first: Mapping[str, Any]
    last: Mapping[str, Any]
    rows: tuple[Mapping[str, Any], ...]

    def delta(self, key: str) -> float:
        return float(self.last.get(key) or 0.0) - float(self.first.get(key) or 0.0)

    def rate(self, key: str) -> float:
        return self.delta(key) / (self.end - self.start) if self.end > self.start else 0.0


def split(rows: Sequence[Mapping[str, Any]], seconds: float, skip: float = 0.0, key: str | None = None,
          min_tail: float | None = None) -> list[Window | None]:
    """Consecutive windows of `seconds`, starting `skip` seconds after the first sample.

    A window's counters run from the last reading at or before its start to the
    last reading at or before its end. A final partial window counts when it
    spans at least `min_tail` seconds (default: only full windows). Readings
    without `key` (the sampler missed them) are skipped; a window left with no
    reading at an edge is None — not measured, and the callers judge it bad."""
    if len(rows) < 2:
        return []
    usable = [row for row in rows if key is None or row.get(key) is not None]
    origin, last = rows[0]["at"] + skip, rows[-1]["at"]
    tail = seconds if min_tail is None else min_tail
    windows: list[Window | None] = []
    index = 0
    while True:
        start = origin + index * seconds
        end = min(start + seconds, last)
        if end - start < tail:
            return windows
        before = [row for row in usable if row["at"] <= start]
        inside = [row for row in usable if start < row["at"] <= end]
        windows.append(Window(before[-1]["at"], inside[-1]["at"], before[-1], inside[-1], tuple(inside))
                       if before and inside else None)
        if start + seconds >= last:
            return windows
        index += 1


def traffic_start(rows: Sequence[Mapping[str, Any]], key: str = "ingest_input_events") -> float:
    """Seconds from the first sample to the last reading before `key` starts to grow (k6 start-up excluded)."""
    usable = [row for row in rows if row.get(key) is not None]
    for previous, row in zip(usable, usable[1:]):
        if row[key] > usable[0][key]:
            return previous["at"] - rows[0]["at"]
    return 0.0


def slo_windows(rows: Sequence[Mapping[str, Any]], key: str | None) -> list[Window | None]:
    """5-minute windows from the first traffic; a final window of ≥ 240 s counts (a 300 s profile has one)."""
    return split(rows, SLO_WINDOW_S, traffic_start(rows), key, MIN_FINAL_WINDOW_S)


@dataclass(frozen=True)
class SloResult:
    passed: bool
    detail: str


def ack_slo(rows: Sequence[Mapping[str, Any]], eps_tolerance: float) -> SloResult:
    """Latency rule: counted windows ≥ 99 % good and the pooled small windows ≥ 95 % within 200 ms.

    `eps_tolerance` widens the 500 EPS limit only for the measurement edge of
    snapshot-based windows (a 500 EPS open-model run must stay counted)."""
    counted, good, pooled_fast, pooled_all, over, unmeasured = 0, 0, 0.0, 0.0, 0, 0
    for window in slo_windows(rows, "ingest_ack_count"):
        if window is None:
            counted, unmeasured = counted + 1, unmeasured + 1
            continue
        if window.rate("ingest_input_events") > SLO_EPS_MAX * (1 + eps_tolerance):
            over += 1
            continue
        fast, total = window.delta("ingest_ack_le_200ms"), window.delta("ingest_ack_count")
        if total < MIN_GOOD_RESPONSES:
            pooled_fast, pooled_all = pooled_fast + fast, pooled_all + total
            continue
        counted += 1
        good += fast / total >= GOOD_SHARE
    pooled_ok = pooled_all == 0 or pooled_fast / pooled_all >= GOOD_SHARE
    windows_ok = counted > 0 and good / counted >= GOOD_WINDOWS
    detail = (f"{good}/{counted} counted windows good ({unmeasured} unmeasured), {over} over 500 EPS, "
              f"pooled {pooled_fast:.0f}/{pooled_all:.0f}")
    return SloResult(windows_ok and pooled_ok, detail)


def freshness_slo(rows: Sequence[Mapping[str, Any]]) -> SloResult:
    """Freshness rule: a window is good when ≥ 95 % of its lag samples are ≤ 60 s; no sample is bad."""
    windows = slo_windows(rows, None)
    good = 0
    for window in windows:
        lags = [row["freshness_lag_s"] for row in (window.rows if window else ()) if row.get("freshness_lag_s") is not None]
        good += bool(lags) and sum(lag <= FRESHNESS_LIMIT_S for lag in lags) / len(lags) >= GOOD_SHARE
    passed = bool(windows) and good / len(windows) >= GOOD_WINDOWS
    return SloResult(passed, f"{good}/{len(windows)} windows good")


def ceiling_rates(rows: Sequence[Mapping[str, Any]], settle_s: float, window_s: float) -> list[float | None]:
    """Accepted EPS per full `window_s` window once the burst is spent (`settle_s` after the first sample);
    None for a window the sampler did not measure."""
    return [window.rate("ingest_accepted_events") if window else None
            for window in split(rows, window_s, settle_s, "ingest_accepted_events")]


def scenario_requests(spec: Mapping[str, Any]) -> float:
    """Requests an arrival-rate scenario should start: rate × duration, or the area under its stages."""
    if "stages" not in spec:
        return float(spec["rate"]) * float(spec["duration_s"])
    total, previous = 0.0, 0.0
    for seconds, target in spec["stages"]:
        total += (previous + float(target)) / 2 * float(seconds)
        previous = float(target)
    return total


def drain_rate(rows_at_resume: int, resumed_at: float, rows_now: int, now: float) -> float | None:
    if now <= resumed_at:
        return None
    return round((rows_now - rows_at_resume) / (now - resumed_at), 1)
