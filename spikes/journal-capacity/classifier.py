"""Independent nearest-rank classification of every scheduled request, never summaries."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from math import ceil, isfinite
from typing import Any

STAGES = ("pool_ms", "advisory_ms", "lookup_ms", "insert_ms", "sync_commit_ms")
OUTCOMES = ("success", "reject", "error", "unresolved", "drop")


class PartialSuccess(ValueError):
    """A scheduled request returned only part of its event result."""


@dataclass(frozen=True)
class Profile:
    run_id: str
    freeze_id: str
    roster_id: str
    batch: int
    seconds: float
    phase: str


@dataclass(frozen=True)
class Decision:
    status: str
    reasons: tuple[str, ...]
    lookup_p95_ms: float | None = None
    ack_p95_ms: float | None = None
    total_p95_ms: float | None = None
    repeat_required: bool = False


def p95(values: Sequence[float]) -> float:
    if not values or any(not isfinite(value) or value < 0 for value in values):
        raise ValueError("quantile: missing/nonfinite/negative duration")
    return sorted(values)[ceil(len(values) * 0.95) - 1]


def number(row: Mapping[str, Any], key: str) -> float:
    value = row[key]
    if type(value) not in (int, float) or not isfinite(value):
        raise ValueError(f"request {row.get('request_id')}: invalid {key}")
    return float(value)


def validate_row(row: Mapping[str, Any], profile: Profile, index: int) -> None:
    expected = {
        "request_id": index,
        "run_id": profile.run_id,
        "freeze_id": profile.freeze_id,
        "roster_id": profile.roster_id,
        "batch": profile.batch,
        "phase": profile.phase,
    }
    if any(row[key] != value for key, value in expected.items()):
        raise ValueError(f"request[{index}]: identity/profile mismatch")
    scheduled = number(row, "scheduled_us")
    if scheduled != index * profile.batch * 1000:
        raise ValueError(f"request[{index}]: cadence mismatch")
    result = number(row, "result_us")
    if result < scheduled or row["outcome"] not in OUTCOMES:
        raise ValueError(f"request[{index}]: invalid result/outcome")
    if not isinstance(row["discarded"], bool) or not isinstance(
        row["commit_started"], bool
    ):
        raise ValueError(f"request[{index}]: missing wire disposition")
    for key in ("scheduled_utc_us", "result_utc_us"):
        number(row, key)
    for stage in STAGES:
        if row[stage] is not None and number(row, stage) < 0:
            raise ValueError(f"request[{index}]: invalid stage {stage}")
    if row["outcome"] == "success":
        validate_success(row, index)
    elif not row["failure_stage"] or not row["error"]:
        raise ValueError(f"request[{index}]: missing failure provenance")
    if row["outcome"] in ("error", "unresolved") and not row["discarded"]:
        raise ValueError(f"request[{index}]: uncertain connection reused")


def validate_success(row: Mapping[str, Any], index: int) -> None:
    times = tuple(
        number(row, key)
        for key in ("scheduled_us", "received_us", "begin_us", "commit_us", "result_us")
    )
    if times != tuple(sorted(times)) or not row["commit_started"] or row["discarded"]:
        raise ValueError(f"request[{index}]: impossible success timeline")
    for key in ("received_utc_us", "begin_utc_us", "commit_utc_us", "pid"):
        number(row, key)
    if any(row[key] is None for key in STAGES) or row["error"] is not None:
        raise ValueError(f"request[{index}]: incomplete successful stages")
    if row["failure_stage"] is not None:
        raise ValueError(f"request[{index}]: success has failure stage")
    counts = tuple(
        row[key] for key in ("new_events", "duplicate_events", "business_tags")
    )
    if any(type(value) is not int or value < 0 for value in counts):
        raise ValueError(f"request[{index}]: invalid event counts")
    if counts[0] + counts[1] != row["batch"]:
        raise PartialSuccess(f"request[{index}]: partial success")


def counters(rows: Sequence[Mapping[str, Any]]) -> dict[str, int]:
    return {
        **{
            f"{outcome}_requests": sum(row["outcome"] == outcome for row in rows)
            for outcome in OUTCOMES
        },
        **{
            f"{outcome}_events": sum(
                row["batch"] for row in rows if row["outcome"] == outcome
            )
            for outcome in OUTCOMES
        },
        "result_requests": len(rows),
        "result_events": sum(row["batch"] for row in rows),
        "new_events": sum(
            row["new_events"] for row in rows if row["outcome"] == "success"
        ),
        "duplicate_events": sum(
            row["duplicate_events"] for row in rows if row["outcome"] == "success"
        ),
        "business_tags": sum(
            row["business_tags"] for row in rows if row["outcome"] == "success"
        ),
    }


def classify(
    rows: Sequence[Mapping[str, Any]], profile: Profile, summary: Mapping[str, Any]
) -> Decision:
    try:
        expected = int(profile.seconds * 1000 / profile.batch)
        ordered = sorted(rows, key=lambda row: row["request_id"])
        if len(ordered) != expected or expected < 3:
            raise ValueError("run: missing scheduled requests")
        for index, row in enumerate(ordered):
            validate_row(row, profile, index)
        observed = counters(ordered)
        if any(summary[key] != value for key, value in observed.items()):
            raise ValueError("run: request/event counters do not match full vectors")
        validate_window(summary, profile, ordered)
        failures = tuple(
            row["outcome"] for row in ordered if row["outcome"] != "success"
        )
        if failures:
            return Decision("FAIL", (f"non-success outcomes: {failures[:5]}",))
        return thresholds(ordered, profile)
    except PartialSuccess as error:
        return Decision("FAIL", (str(error),))
    except (KeyError, TypeError, ValueError, OverflowError) as error:
        return Decision("INCOMPLETE", (str(error),))


def validate_window(
    summary: Mapping[str, Any], profile: Profile, rows: Sequence[Mapping[str, Any]]
) -> None:
    if summary["scheduled_events"] != int(profile.seconds * 1000):
        raise ValueError("run: offered events mismatch")
    if summary["scheduled_requests"] != len(rows) or summary["offered_eps"] != 1000:
        raise ValueError("run: offered request/EPS mismatch")
    end = number(summary, "offered_end_us")
    drain = number(summary, "drain_end_us")
    if end != profile.seconds * 1_000_000 or not end <= drain <= end + 30_000_000:
        raise ValueError("run: invalid offered/drain window")
    if any(number(row, "result_us") > drain for row in rows):
        raise ValueError("run: results beyond recorded drain")


def thresholds(rows: Sequence[Mapping[str, Any]], profile: Profile) -> Decision:
    lookup = p95([number(row, "lookup_ms") for row in rows])
    total = [
        (number(row, "result_us") - number(row, "scheduled_us")) / 1000 for row in rows
    ]
    ack = p95(
        [(number(row, "result_us") - number(row, "received_us")) / 1000 for row in rows]
    )
    total_p95 = p95(total)
    thirds = tuple(
        p95(
            [
                value
                for row, value in zip(rows, total, strict=True)
                if third * profile.seconds / 3
                <= number(row, "scheduled_us") / 1e6
                < (third + 1) * profile.seconds / 3
            ]
        )
        for third in range(3)
    )
    boundaries = (0.0, profile.seconds * 1e6 - profile.batch * 1000)
    pending = tuple(
        sum(
            row["batch"]
            for row in rows
            if number(row, "scheduled_us") <= bound < number(row, "result_us")
        )
        for bound in boundaries
    )
    reasons = tuple(
        reason
        for condition, reason in (
            (lookup > 20, "lookup p95 >20ms"),
            (ack > 200, "successful ACK p95 >200ms"),
            (total_p95 > 200, "scheduled result p95 >200ms"),
            (
                thirds[2] > thirds[0] * 1.25 and thirds[2] - thirds[0] > 5,
                "terminal instability",
            ),
            (pending[1] - pending[0] > 1000, "queue growth >1000 events"),
            (
                any(
                    number(row, "begin_us") - number(row, "received_us") > 2e6
                    for row in rows
                ),
                "server-confirmed BEGIN >2s",
            ),
            (
                any(
                    number(row, "result_us") - number(row, "received_us") > 25e6
                    for row in rows
                ),
                "absolute ACK >25s",
            ),
        )
        if condition
    )
    borderline = 16 <= lookup <= 20 or 160 <= ack <= 200 or 160 <= total_p95 <= 200
    return Decision(
        "FAIL" if reasons else "PASS",
        reasons,
        lookup,
        ack,
        total_p95,
        not reasons and borderline,
    )


def experiment(profiles: Mapping[int, tuple[Decision, Sequence[Decision]]]) -> Decision:
    if set(profiles) != {1, 10, 100}:
        return Decision("INCOMPLETE", ("B1/B10/B100 are all mandatory",))
    for batch, (baseline, repeats) in profiles.items():
        if baseline.status != "PASS":
            return Decision(baseline.status, (f"B{batch} baseline terminal; no retry",))
        required = 3 if baseline.repeat_required else 0
        if len(repeats) != required:
            return Decision(
                "INCOMPLETE", (f"B{batch}: requires exactly {required} repeats",)
            )
        if any(repeat.status != "PASS" for repeat in repeats):
            return Decision("FAIL", (f"B{batch}: repeat failed/incomplete",))
    return Decision("PASS", ())
