"""Independent acceptance of the predeclared strict profiles and required repeat files."""

from __future__ import annotations

import hashlib
from datetime import datetime, timedelta
import json
from pathlib import Path
from typing import Any

SETTINGS = ["0", "8s", "2s", "force_custom_plan", "on"]


def utc_stamp(value: str) -> datetime:
    result = datetime.fromisoformat(value)
    assert result.tzinfo is not None and result.utcoffset() == timedelta(0)
    return result


def profile_shape(
    data: dict[str, Any],
    topology: str,
    batch: int,
    phase: str,
    seconds: int,
    freeze: dict[str, Any],
    freeze_sha: str,
) -> None:
    assert (
        data["topology"] == topology
        and data["batch"] == batch
        and data["phase"] == phase
    )
    assert (
        data["version"] == "180006"
        and type(data["run_id"]) is int
        and data["run_id"] > 0
    )
    assert data["seconds"] == seconds and data["offered_eps"] == 1000
    assert data["scheduled_events"] == data["completed_events"] == seconds * 1000
    assert (
        data["completed_events"]
        == data["successful_events"]
        + data["rejected_events"]
        + data["unresolved_events"]
    )
    assert data["stages"]["scheduled_to_result_ms"]["count"] == seconds * 1000 // batch
    assert data["successful_ack_ms"]["count"] == data["successful_events"] // batch
    assert (
        sum(window["count"] for window in data["third_window_total_ms"])
        == seconds * 1000 // batch
    )
    assert data["dropped_arrivals"] == 0 and data["effective_settings"] == SETTINGS
    assert data["binary_sha256"] == freeze["binary_sha256"]
    if "freeze_sha256" in data:
        assert (
            data["freeze_sha256"] == freeze_sha
            and data["freeze_run_id"] == freeze["run_id"]
        )
    else:
        # Historical reference artifacts predate explicit freeze identity fields.
        assert utc_stamp(freeze["frozen_at_utc"]) <= utc_stamp(data["start_utc"])
    for metric, limit in (
        (data["begin_age_ms"], 2000),
        (data["successful_ack_ms"], 25000),
    ):
        assert (metric["count"] == 0 and metric["max"] is None) or (
            metric["count"] > 0 and 0 <= metric["max"] <= limit
        )


def classify(data: dict[str, Any]) -> dict[str, bool]:
    lookup = data["stages"]["lookup_ms"]["p95"]
    total = data["stages"]["scheduled_to_result_ms"]["p95"]
    hard = (
        lookup is None
        or total is None
        or lookup > 20
        or total > 200
        or bool(data["errors"])
        or data["successful_events"] != data["scheduled_events"]
        or data["unresolved_events"] != 0
    )
    backlog = data["backlog_samples"]
    assert backlog and all(
        item["pending_events"] == max(0, item["offered_events"] - item["result_events"])
        for item in backlog
    )
    growth = max(0, backlog[-1]["pending_events"] - backlog[0]["pending_events"]) > 1000
    thirds = data["third_window_total_ms"]
    assert len(thirds) == 3 and all(
        item["count"] > 0 and item["p95"] is not None for item in thirds
    )
    variation = (
        thirds[-1]["p95"] > thirds[0]["p95"] * 1.25
        and thirds[-1]["p95"] - thirds[0]["p95"] > 5
    )
    unstable = growth or variation
    borderline = (lookup is not None and 16 <= lookup <= 20) or (
        total is not None and 160 <= total <= 200
    )
    return {
        "pass": not hard and not unstable,
        "repeat_required": not hard and (borderline or unstable),
    }


def evaluate_profile(identifier: str, data: dict[str, Any], evidence: Path) -> bool:
    topology = "4h" if identifier.startswith("BENCH_4H_BATCH") else "hourly"
    batch = int(identifier.rsplit("BATCH", 1)[1])
    freeze_path = evidence / "strict-freeze.json"
    freeze_bytes = freeze_path.read_bytes()
    freeze = json.loads(freeze_bytes)
    freeze_sha = hashlib.sha256(freeze_bytes).hexdigest()
    profile_shape(
        data,
        topology,
        batch,
        "measured",
        300 if batch == 100 else 60,
        freeze,
        freeze_sha,
    )
    warm = json.loads(
        (evidence / f"benchmark-strict-{topology}-b{batch}-warmup.json").read_text()
    )
    profile_shape(warm, topology, batch, "warmup", 60, freeze, freeze_sha)
    assert utc_stamp(warm["end_utc"]) <= utc_stamp(data["start_utc"])
    decision = classify(data)
    repeat_ok = True
    if decision["repeat_required"]:
        previous = data["end_utc"]
        for number in (1, 2, 3):
            repeated = json.loads(
                (
                    evidence
                    / f"benchmark-strict-{topology}-b{batch}-repeat{number}.json"
                ).read_text()
            )
            profile_shape(
                repeated, topology, batch, f"repeat{number}", 300, freeze, freeze_sha
            )
            assert utc_stamp(previous) <= utc_stamp(repeated["start_utc"])
            previous = repeated["end_utc"]
            repeat_ok = classify(repeated)["pass"] and repeat_ok
    return decision["pass"] and repeat_ok
