"""Focused evidence predicates; missing facts are invalid, never implicitly PASS."""

from __future__ import annotations
from typing import Any


def warning_commit(data: dict[str, Any]) -> bool:
    wire = data["wire"]
    return (
        wire["commands"] == ["COMMIT"]
        and not wire["errors"]
        and any(n["S"] == "WARNING" for n in wire["notices"])
    )


def lsn(value: str) -> int:
    high, low = value.split("/")
    return (int(high, 16) << 32) + int(low, 16)


def confirmed_wait(data: dict[str, Any]) -> None:
    assert type(data["pid"]) is int and data["pid"] > 1
    row = data["precondition"][0]
    axes = data["during"]["fresh_snapshot"][0]
    assert int(row[0]) == data["pid"] and row[1] == "SyncRep" and row[2] is not None
    assert axes[0] == "0" and int(axes[1]) <= int(row[2])
    assert lsn(axes[2]) > lsn(axes[3])


def evaluate(identifier: str, data: dict[str, Any]) -> bool:
    if identifier == "SYNC_VISIBILITY":
        return (
            data["confirmed_wait"][0][1] == "SyncRep"
            and data["fresh_observer_during"][0] == "0"
            and data["fresh_observer_after"][0][0] == "1"
        )
    if identifier == "SYNC_XMIN":
        return (
            int(data["fresh_observer_during"][1])
            <= data["writer_xid"]
            < int(data["later_committed_xid"])
            and int(data["fresh_observer_after"][0][1]) > data["writer_xid"]
        )
    if identifier in (
        "SYNC_STATEMENT_TIMEOUT",
        "SYNC_CANCEL",
        "SYNC_TERMINATE",
        "SYNC_TRANSACTION_TIMEOUT",
    ):
        confirmed_wait(data)
    if identifier == "SYNC_STATEMENT_TIMEOUT":
        assert data["effective_statement_timeout"] == "500ms"
        assert data["same_session_pg_sleep_calibration"]["errors"][0]["C"] == "57014"
        assert data["precondition"][0][1] == "SyncRep"
        assert data["case"] == "statement_timeout"
        if data.get("wire_readable_after_deadline") is False:
            assert data["after_timeout_backend"] == [["SyncRep"]]
            assert data["after_timeout_before_release"]["fresh_snapshot"][0][0] == "0"
            return False
        return data["wire_readable_after_deadline"] is True and warning_commit(data)
    if identifier == "SYNC_CANCEL":
        assert data["case"] == "cancel" and data["signal_result"] == "t"
        return (
            warning_commit(data) and data["after_action"]["fresh_snapshot"][0][0] == "1"
        )
    if identifier == "SYNC_TERMINATE":
        assert data["case"] == "terminate" and data["signal_result"] == "t"
        return data["wire"].get("eof", False) and not data["wire"]["commands"]
    if identifier == "SYNC_TRANSACTION_TIMEOUT":
        assert data["case"] == "transaction_timeout"
        waiting = (
            data["after_timeout_backend"] == [["SyncRep"]]
            and data["wire_readable_after_deadline"] is False
        )
        if waiting:
            axes = data["after_timeout_before_release"]["fresh_snapshot"][0]
            return axes[0] == "0" and lsn(axes[2]) > lsn(axes[3])
        wire = data["wire"]
        return wire.get("eof") is True and not wire["commands"]
    if identifier == "GUARD_RELOAD":
        return (
            len(data["precondition"]) >= 2
            and not data["guard_change"]["errors"]
            and all(wire["commands"] == ["COMMIT"] for wire in data["wire"])
            and all(
                axis["fresh_snapshot"][0][2] != axis["fresh_snapshot"][0][3]
                for axis in data["after"]
            )
        )
    raise KeyError(identifier)
