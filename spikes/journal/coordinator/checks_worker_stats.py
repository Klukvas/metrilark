"""Focused evidence predicates; missing facts are invalid, never implicitly PASS."""

from __future__ import annotations
from typing import Any


def evaluate(identifier: str, data: dict[str, Any]) -> bool:
    if identifier == "WORKER_WATERMARK":
        return (
            all(
                cycle["processed_until"] is None and cycle["processed_count"] == 0
                for cycle in data["held_cycles"]
            )
            and len(data["processed"]) == len(set(data["processed"])) == 4
            and data["all_cycles"][-1]["processed_until"] is not None
        )
    if identifier == "GUARD_STOPPED":
        return (
            data["signal"] == "SIGSTOP"
            and not data["healthy_commit"]["errors"]
            and len(data["still_waiting"]["rows"]) == 3
            and data["observed_parameter_after_11s"] == "journal_standby"
            and all(
                response["status"] == 503 and response["observed_seconds"] >= 1
                for response in data["prototype_responses"]
            )
            and all(result["commands"] == ["COMMIT"] for result in data["recovery"])
        )
    if identifier.startswith("STATS_"):
        if identifier == "STATS_INHERITANCE":
            return len(data["inherited_targets"]) == 6 and set(data["facts"]) == {
                "partition_of_inherits_zero",
                "attach_like_inherits_zero",
                "analyze_removed_existing_secret_rows",
            }
        if identifier == "STATS_EXISTING":
            return any(
                "synthetic_canary" in str(row)
                for row in data["positive_control_actual_statistic"]
            ) and isinstance(data["after_leaf_analyze"], list)
        return all(
            row[0] != "stats_fresh" or row[1] not in ("secret_text", "secret_bytes")
            for row in data["after_parent_recursive_analyze"]
        ) and all(
            row[2] == "0" for row in data["final_targets"] if row[0] == "stats_fresh"
        )
    raise KeyError(identifier)
