"""Focused evidence predicates; missing facts are invalid, never implicitly PASS."""

from __future__ import annotations
from typing import Any


def evaluate(identifier: str, data: dict[str, Any]) -> bool:
    if identifier == "BENCH_SCHEMA":
        return (
            data["schema_verified"]
            and len(data["index_definitions_each_leaf"]) == 104
            and all(
                row[4:6] == ["true", "true"]
                for row in data["index_definitions_each_leaf"]
            )
            and all(row[2] == "0" for row in data["sensitive_targets"])
            and len(data["exact_shape_plans"]) == 3
        )
    if identifier == "BENCH_SEED":
        return (
            data["rows"] == {"event": 13_824_000, "business": 4_838_400}
            and sum(int(row[1]) for row in data["key_bytes"]) < 6 * 1024**3
            and data["distribution"]["live_kids"] == 2
        )
    if identifier == "BENCH_LOCK_CAPACITY":
        return (
            data["writers"] == 48
            and len(data["per_writer"]) == 48
            and all(int(row[2]) == 300 for row in data["per_writer"])
            and data["server_log_exhaustion_matches"] == 0
        )
    if identifier.startswith(("BENCH_BATCH", "BENCH_4H_BATCH")):
        from benchmark_acceptance import classify

        batch = int(identifier.rsplit("BATCH", 1)[1])
        assert data["batch"] == batch and data["phase"] == "measured"
        assert data["topology"] == (
            "4h" if identifier.startswith("BENCH_4H_BATCH") else "hourly"
        )
        return classify(data)["pass"]
    if identifier == "BENCH_4H":
        return data["topology"] == "4h" and len(data["profiles"]) == 3
    raise KeyError(identifier)
