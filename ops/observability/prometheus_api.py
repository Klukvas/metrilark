"""Read-only Prometheus HTTP API client of the status page and the monthly SLO
report (4-08 S17), standard library only: both run from a node timer or the
operator's machine without the CI venv.

Degradation windows come from the journal guard gauges (4-08 D-5), not from
durability_log: reading the journal database would need a new grant.
"""
from __future__ import annotations

import json
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass

# Prometheus refuses a range query of more than 11 000 points per series.
MAX_POINTS_PER_QUERY = 10_000
TIMEOUT_SECONDS = 30.0

# The `at` of the open degraded durability_log row, from the guard that
# publishes it: a standby guard publishes 0 for both gauges, so only a guard
# whose own journal_guard_degraded is 1 contributes.
DEGRADED_SINCE_QUERY = (
    "max(journal_guard_degraded_since_timestamp_seconds"
    " and on (job, instance) (journal_guard_degraded > 0))"
)
# Any guard scraped in the range: without it no window can be known.
GUARD_SEEN_QUERY = "count(count_over_time(journal_guard_degraded[{range}]))"


class PrometheusError(RuntimeError):
    """The API failed or answered with a shape this client does not know."""


@dataclass(frozen=True)
class Sample:
    labels: dict[str, str]
    value: float


@dataclass(frozen=True)
class Series:
    labels: dict[str, str]
    points: tuple[tuple[float, float], ...]


@dataclass(frozen=True)
class DegradationWindow:
    start: float
    end: float | None  # None: still open at the last evaluated point


def duration(seconds: float) -> str:
    """A PromQL range of whole minutes."""
    return f"{max(1, round(seconds / 60))}m"


class PrometheusClient:
    def __init__(self, base_url: str, timeout: float = TIMEOUT_SECONDS) -> None:
        parts = urllib.parse.urlsplit(base_url)
        if parts.scheme not in ("http", "https") or not parts.netloc:
            raise ValueError(f"Prometheus URL must be http(s)://host[:port]: {base_url!r}")
        self._base = base_url.rstrip("/")
        self._timeout = timeout

    def instant(self, query: str, at: float) -> list[Sample]:
        data = self._get("query", {"query": query, "time": f"{at:.3f}"})
        if data.get("resultType") != "vector":
            raise PrometheusError(f"{query!r}: expected a vector, got {data.get('resultType')!r}")
        return [Sample(_labels(item), _value(item.get("value"), query)) for item in data.get("result", [])]

    def range(self, query: str, start: float, end: float, step: float) -> list[Series]:
        """Points at start + k * step up to end, in chunks under the API limit."""
        merged: dict[tuple[tuple[str, str], ...], list[tuple[float, float]]] = {}
        chunk_start = start
        while chunk_start <= end:
            chunk_end = min(end, chunk_start + (MAX_POINTS_PER_QUERY - 1) * step)
            data = self._get("query_range", {
                "query": query, "start": f"{chunk_start:.3f}", "end": f"{chunk_end:.3f}", "step": f"{step:g}",
            })
            if data.get("resultType") != "matrix":
                raise PrometheusError(f"{query!r}: expected a matrix, got {data.get('resultType')!r}")
            for item in data.get("result", []):
                key = tuple(sorted(_labels(item).items()))
                merged.setdefault(key, []).extend(
                    (float(pair[0]), _value(pair, query)) for pair in item.get("values", []))
            chunk_start = chunk_end + step
        return [Series(dict(key), tuple(sorted(points))) for key, points in merged.items()]

    def _get(self, endpoint: str, params: dict[str, str]) -> dict:
        url = f"{self._base}/api/v1/{endpoint}?{urllib.parse.urlencode(params)}"
        try:
            with urllib.request.urlopen(url, timeout=self._timeout) as response:
                body = json.load(response)
        except urllib.error.HTTPError as error:
            raise PrometheusError(f"{endpoint} {params.get('query')!r}: HTTP {error.code} {_error_text(error)}") from error
        except (urllib.error.URLError, TimeoutError, json.JSONDecodeError) as error:
            raise PrometheusError(f"{endpoint} {params.get('query')!r}: {error}") from error
        if not isinstance(body, dict) or body.get("status") != "success" or not isinstance(body.get("data"), dict):
            raise PrometheusError(f"{endpoint} {params.get('query')!r}: unexpected answer {str(body)[:200]}")
        return body["data"]


def guard_seen(client: PrometheusClient, start: float, end: float) -> bool:
    return bool(client.instant(GUARD_SEEN_QUERY.format(range=duration(end - start)), end))


def degradation_windows(client: PrometheusClient, start: float, end: float, step: float) -> list[DegradationWindow]:
    """Windows whose start is the row's `at`; the end is known to one step."""
    points = sorted(point for series in client.range(DEGRADED_SINCE_QUERY, start, end, step) for point in series.points)
    windows: list[DegradationWindow] = []
    since: float | None = None
    last_seen = 0.0
    for at, value in points:
        row_at = value if value > 0 else at
        has_gap = at - last_seen > 1.5 * step
        if since is not None and (has_gap or row_at != since):
            # Closed before the next point, or earlier by a newer degraded row.
            closed_at = last_seen + step if has_gap else max(last_seen, min(last_seen + step, row_at))
            windows.append(DegradationWindow(since, closed_at))
            since = None
        if since is None:
            since = row_at
        last_seen = at
    if since is not None:
        still_open = last_seen > end - step
        windows.append(DegradationWindow(since, None if still_open else last_seen + step))
    return windows


def _labels(item: object) -> dict[str, str]:
    metric = item.get("metric") if isinstance(item, dict) else None
    if not isinstance(metric, dict):
        raise PrometheusError(f"result without a metric object: {str(item)[:200]}")
    return {str(key): str(value) for key, value in metric.items()}


def _value(pair: object, query: str) -> float:
    try:
        return float(pair[1])  # type: ignore[index]
    except (TypeError, ValueError, IndexError) as error:
        raise PrometheusError(f"{query!r}: bad sample {str(pair)[:100]}") from error


def _error_text(error: urllib.error.HTTPError) -> str:
    try:
        return str(json.load(error).get("error", ""))[:300]
    except (ValueError, AttributeError):
        return ""
