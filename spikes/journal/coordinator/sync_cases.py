"""Independent synchronous replication cases with wire, visibility and LSN axes."""

from __future__ import annotations

import time
import select
from typing import Any
from runtime import receiver_signal, save, sync_ready, waiting
from wire import Pg
from runtime import resume_receiver_after


def axes(marker: str) -> dict[str, Any]:
    with Pg() as observer:
        return {
            "fresh_snapshot": observer.query(
                f"SELECT count(*),pg_snapshot_xmin(pg_current_snapshot())::text,"
                "pg_current_wal_flush_lsn()::text,(SELECT flush_lsn::text FROM pg_stat_replication "
                "WHERE application_name='journal_standby') FROM journal.marker "
                f"WHERE id='{marker}'"
            )["rows"]
        }


def start(name: str, settings: str = "") -> tuple[Pg, str]:
    connection = Pg("ingest_writer", application=f"spike_{name}")
    if settings:
        connection.query(settings)
    if name == "statement_timeout":
        connection.calibration = connection.query("SELECT pg_sleep(0.8)")
        connection.effective_timeout = connection.scalar("SHOW statement_timeout")
    connection.query("BEGIN")
    marker = f"{name}_{time.time_ns()}"
    connection.query(f"INSERT INTO journal.marker(id) VALUES ('{marker}')")
    connection.send("COMMIT")
    return connection, marker


@resume_receiver_after
def one(name: str) -> dict[str, Any]:
    sync_ready()
    receiver_signal("STOP")
    settings = {
        "statement_timeout": "SET statement_timeout='500ms'",
        "transaction_timeout": "SET transaction_timeout='500ms'",
    }.get(name, "")
    writer, marker = start(name, settings)
    evidence: dict[str, Any] = {
        "case": name,
        "run_id": time.time_ns(),
        "version": "180006",
        "pid": writer.pid,
        "precondition": waiting(writer.pid),
    }
    try:
        evidence["during"] = axes(marker)
        if name == "statement_timeout":
            evidence["effective_statement_timeout"] = writer.effective_timeout
            evidence["same_session_pg_sleep_calibration"] = writer.calibration
        with Pg() as observer:
            if name in ("cancel", "terminate"):
                action = (
                    "pg_cancel_backend" if name == "cancel" else "pg_terminate_backend"
                )
                evidence["signal_result"] = observer.scalar(
                    f"SELECT {action}({writer.pid})"
                )
        if name in ("transaction_timeout", "statement_timeout"):
            readable, _, _ = select.select([writer.sock], [], [], 1.2)
            with Pg() as observer:
                remaining = observer.query(
                    f"SELECT wait_event FROM pg_stat_activity WHERE pid={writer.pid}"
                )["rows"]
            evidence["after_timeout_backend"] = remaining
            evidence["wire_readable_after_deadline"] = bool(readable)
            if not readable:
                evidence["after_timeout_before_release"] = axes(marker)
                receiver_signal("CONT")
        wire = writer.receive()
        evidence["wire"] = wire
        evidence["after_action"] = axes(marker)
        if name in ("statement_timeout", "cancel"):
            passed = wire["commands"] == ["COMMIT"] and any(
                n.get("S") == "WARNING" for n in wire["notices"]
            )
        elif name == "terminate":
            passed = wire.get("eof") and not wire["commands"]
        else:
            passed = (wire.get("eof") and not wire["commands"]) or bool(
                evidence["after_timeout_backend"]
            )
        evidence["outcome"] = "PASS" if passed else "CONTRADICTED"
        return evidence
    finally:
        receiver_signal("CONT")
        writer.close()
        sync_ready()


@resume_receiver_after
def reload_waiters() -> dict[str, Any]:
    sync_ready()
    receiver_signal("STOP")
    writers = [start(f"reload_{index}") for index in range(3)]
    try:
        precondition = [waiting(writer.pid) for writer, _ in writers]
        with Pg("journal_guard") as guard:
            observed = guard.query(
                "SELECT pid,wait_event,xact_start::text FROM pg_stat_activity WHERE usename='ingest_writer' AND wait_event='SyncRep'"
            )
            change = guard.query("ALTER SYSTEM SET synchronous_standby_names=''")
            reload = guard.query("SELECT pg_reload_conf()")
        wire = [writer.receive() for writer, _ in writers]
        after = [axes(marker) for _, marker in writers]
        behind = all(
            int(axis["fresh_snapshot"][0][0]) == 1
            and axis["fresh_snapshot"][0][2] != axis["fresh_snapshot"][0][3]
            for axis in after
        )
        return {
            "version": "180006",
            "run_id": time.time_ns(),
            "precondition": precondition,
            "guard_observation": observed,
            "guard_change": change,
            "reload": reload,
            "wire": wire,
            "after": after,
            "outcome": "PASS"
            if behind and all(w["commands"] == ["COMMIT"] for w in wire)
            else "CONTRADICTED",
        }
    finally:
        receiver_signal("CONT")
        for writer, _ in writers:
            writer.close()
        with Pg("journal_guard") as guard:
            guard.query("ALTER SYSTEM SET synchronous_standby_names='journal_standby'")
            guard.query("SELECT pg_reload_conf()")
        sync_ready()


if __name__ == "__main__":
    for case in ("statement_timeout", "cancel", "terminate", "transaction_timeout"):
        result = one(case)
        save(f"sync-{case}", result)
        print(case, result["outcome"], flush=True)
    result = reload_waiters()
    save("sync-reload", result)
    print("reload", result["outcome"], flush=True)
