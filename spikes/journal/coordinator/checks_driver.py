"""Focused evidence predicates; missing facts are invalid, never implicitly PASS."""

from __future__ import annotations
from typing import Any


def evaluate(identifier: str, data: dict[str, Any]) -> bool:
    if identifier.startswith("SQLX_"):
        if identifier == "SQLX_CANCEL_DETECTOR":
            return (
                data["positive_control"]["detected"] == 1
                and data["positive_control"]["wire"]["errors"][0]["C"] == "57014"
            )
        mode = {
            "SQLX_DROP_QUERY": "drop-query",
            "SQLX_TIMEOUT_QUERY": "timeout-query",
            "SQLX_DROP_COMMIT": "drop-commit",
            "SQLX_TIMEOUT_COMMIT": "timeout-commit",
        }[identifier]
        case = next(case for case in data["cases"] if case["mode"] == mode)
        return (
            case["cancel_packet_delta"] == 0
            and case["returncode"] == 0
            and case["discard"]["abandoned_pid"] != case["discard"]["checkout_pid"]
            and case["precondition"][0][1]
            == ("SyncRep" if mode.endswith("commit") else "PgSleep")
        )
    if identifier.startswith("PLAN_"):
        generic = [row[1] for row in data["force_generic_plan"]["locks"]]
        custom = [row[1] for row in data["force_custom_plan"]["locks"]]
        if identifier == "PLAN_GENERIC":
            return "plan_keys_0_key_idx" in generic and "plan_keys_7_key_idx" in generic
        return custom == [
            "plan_keys",
            "plan_keys_3",
            "plan_keys_3_key_idx",
            "plan_keys_key_idx",
        ]
    raise KeyError(identifier)
