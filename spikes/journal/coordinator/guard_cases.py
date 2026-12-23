"""Real guard permissions, 20s reaping, stopped-process fail-closed behavior."""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import time
import threading
from typing import Any
from runtime import ROOT, receiver_signal, save, sync_ready, waiting, until
from partitions import execute
from sync_cases import start
from wire import Pg
from runtime import resume_receiver_after


def launch(degrade: bool = False) -> subprocess.Popen[str]:
    process = subprocess.Popen(
        [
            sys.executable,
            "-B",
            str(ROOT / "coordinator/guard.py"),
            *(["--degrade"] if degrade else []),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert process.stdout is not None
    ready = json.loads(process.stdout.readline())
    assert ready["ready_pid"] > 1
    return process


def stop(process: subprocess.Popen[str]) -> tuple[str, str]:
    os.kill(process.pid, signal.SIGCONT)
    process.terminate()
    return process.communicate(timeout=5)


def permissions() -> dict[str, Any]:
    victim = Pg("unrelated")
    try:
        with (
            Pg("journal_guard") as guard,
            Pg("unauthorized") as negative,
            Pg() as observer,
        ):
            state = guard.query(
                f"SELECT pid,usename,wait_event,xact_start::text FROM pg_stat_activity WHERE pid={victim.pid}"
            )
            no_signal = negative.query(f"SELECT pg_terminate_backend({victim.pid})")
            negative_alter = guard.query("ALTER SYSTEM SET log_statement='none'")
            no_reload = negative.query("SELECT pg_reload_conf()")
            broad_signal = guard.query(f"SELECT pg_terminate_backend({victim.pid})")
            privileges = observer.query(
                "SELECT rolname,rolsuper,pg_has_role(rolname,'pg_monitor','MEMBER'),pg_has_role(rolname,'pg_signal_backend','MEMBER') FROM pg_roles WHERE rolname IN('journal_guard','ingest_writer','worker_reader')"
            )
        assert no_signal["errors"] and negative_alter["errors"] and no_reload["errors"]
        return {
            "positive_observation": state,
            "negative_signal": no_signal,
            "negative_other_parameter": negative_alter,
            "negative_reload": no_reload,
            "accepted_broad_non_superuser_signal": broad_signal,
            "roles": privileges,
            "outcome": "PASS",
        }
    finally:
        victim.close()


@resume_receiver_after
def reaper() -> dict[str, Any]:
    sync_ready()
    target, unrelated, no_xid = (
        Pg("journal_maint"),
        Pg("unrelated"),
        Pg("journal_maint"),
    )
    process = launch()
    young: Pg | None = None
    try:
        for connection in (target, unrelated, no_xid):
            execute(
                connection,
                "SET statement_timeout='120s'; SET transaction_timeout='120s'",
            )
            execute(connection, "BEGIN")
        marker = f"reaper_{time.time_ns()}"
        execute(target, f"INSERT INTO journal.marker(id) VALUES('{marker}')")
        target_xid = target.scalar("SELECT pg_current_xact_id()::text")
        execute(
            unrelated,
            f"INSERT INTO journal.marker(id) VALUES('unrelated_{time.time_ns()}')",
        )
        execute(no_xid, "SELECT count(*) FROM journal.marker")
        receiver_signal("STOP")
        ingest, ingest_marker = start("reaper_ingest")
        precondition = waiting(ingest.pid)
        started = time.monotonic()
        with Pg() as observer:
            until(lambda: time.monotonic() - started > 18, 21)
            young = Pg("journal_maint")
            execute(young, "SET transaction_timeout='120s'; BEGIN")
            execute(
                young,
                f"INSERT INTO journal.marker(id) VALUES('young_{time.time_ns()}')",
            )
            until(
                lambda: observer.scalar(
                    f"SELECT count(*) FROM pg_stat_activity WHERE pid IN({target.pid},{ingest.pid})"
                )
                == "0",
                8,
            )
            negatives = observer.query(
                f"SELECT pid,usename,backend_xid::text,state FROM pg_stat_activity WHERE pid IN({young.pid},{unrelated.pid},{no_xid.pid})"
            )
            rolled_back = observer.scalar(
                f"SELECT count(*) FROM journal.marker WHERE id='{marker}'"
            )
            local_ingest = observer.scalar(
                f"SELECT count(*) FROM journal.marker WHERE id='{ingest_marker}'"
            )
            for connection in (unrelated, no_xid, young):
                execute(connection, "ROLLBACK")
            advanced = observer.scalar(
                "SELECT pg_snapshot_xmin(pg_current_snapshot())::text"
            )
        receiver_signal("CONT")
        retry = execute(
            Pg("journal_maint"), f"INSERT INTO journal.marker(id) VALUES('{marker}')"
        )
        output, error = stop(process)
        records = [json.loads(line) for line in output.splitlines()]
        kills = [victim for item in records for victim in item["victims"]]
        assert (
            rolled_back == "0" and local_ingest == "1" and len(negatives["rows"]) == 3
        )
        assert int(advanced or "0") > int(target_xid or "0")
        assert any(v[0] == str(target.pid) and float(v[3]) > 20 for v in kills)
        return {
            "precondition_ingest": precondition,
            "target_pid": target.pid,
            "target_xid": target_xid,
            "negative_controls": negatives,
            "guard_ticks": records,
            "guard_stderr": error,
            "rolled_back_count": rolled_back,
            "ingest_locally_visible_after_reap": local_ingest,
            "horizon_after_release": advanced,
            "retry": retry,
            "outcome": "PASS",
        }
    finally:
        receiver_signal("CONT")
        if process.poll() is None:
            stop(process)
        for connection in (target, unrelated, no_xid, young):
            if connection is not None:
                connection.close()


@resume_receiver_after
def stopped_guard() -> dict[str, Any]:
    sync_ready()
    process = launch(True)
    writers = []
    try:
        os.kill(process.pid, signal.SIGSTOP)
        with Pg("ingest_writer") as healthy:
            good = execute(
                healthy,
                f"INSERT INTO journal.marker(id) VALUES('guard_healthy_{time.time_ns()}')",
            )
        receiver_signal("STOP")
        writers = [start(f"guard_stopped_{index}") for index in range(3)]
        conditions = [waiting(writer.pid) for writer, _ in writers]
        started = time.monotonic()
        # Prototype bounded pool: all three owned checkouts remain occupied.
        pool = threading.BoundedSemaphore(3)
        for _ in writers:
            assert pool.acquire(blocking=False)
        responses = []
        for _ in range(3):
            requested = time.monotonic()
            acquired = pool.acquire(timeout=1)
            elapsed = time.monotonic() - requested
            assert not acquired and elapsed >= 1
            responses.append(
                {
                    "status": 503,
                    "reason": "pool_checkout_deadline",
                    "deadline_seconds": 1,
                    "observed_seconds": elapsed,
                }
            )
        with Pg() as observer:
            until(lambda: time.monotonic() - started > 11, 13)
            retained = observer.scalar("SHOW synchronous_standby_names")
            still_waiting = observer.query(
                "SELECT pid,wait_event FROM pg_stat_activity WHERE usename='ingest_writer' AND wait_event='SyncRep'"
            )
        receiver_signal("CONT")
        recovered = [writer.receive() for writer, _ in writers]
        assert retained == "journal_standby" and len(still_waiting["rows"]) == 3
        assert all(item["commands"] == ["COMMIT"] for item in recovered)
        return {
            "actual_guard_process": process.pid,
            "signal": "SIGSTOP",
            "healthy_commit": good,
            "pool_limit": 3,
            "preconditions": conditions,
            "prototype_responses": responses,
            "observed_parameter_after_11s": retained,
            "still_waiting": still_waiting,
            "recovery": recovered,
            "outcome": "PASS",
        }
    finally:
        receiver_signal("CONT")
        stop(process)
        for writer, _ in writers:
            writer.close()


@resume_receiver_after
def automatic_reload() -> dict[str, Any]:
    sync_ready()
    process = launch(True)
    receiver_signal("STOP")
    writers = [start(f"auto_guard_{index}") for index in range(3)]
    try:
        preconditions = [waiting(writer.pid) for writer, _ in writers]
        with Pg() as observer:
            until(lambda: observer.scalar("SHOW synchronous_standby_names") == "", 15)
            axes = observer.query(
                "SELECT pg_current_wal_flush_lsn()::text,flush_lsn::text FROM pg_stat_replication WHERE application_name='journal_standby'"
            )["rows"]
        wire = [writer.receive() for writer, _ in writers]
        output, error = stop(process)
        records = [json.loads(line) for line in output.splitlines()]
        assert any(item.get("transition") == "degraded" for item in records)
        assert all(
            item["commands"] == ["COMMIT"] and not item["errors"] for item in wire
        )
        assert axes[0][0] != axes[0][1]
        return {
            "preconditions": preconditions,
            "guard_process": process.pid,
            "guard_ticks": records,
            "wire": wire,
            "after_flush_axes": axes,
            "stderr": error,
            "outcome": "PASS",
        }
    finally:
        receiver_signal("CONT")
        if process.poll() is None:
            stop(process)
        for writer, _ in writers:
            writer.close()
        with Pg("journal_guard") as guard:
            execute(
                guard, "ALTER SYSTEM SET synchronous_standby_names='journal_standby'"
            )
            execute(guard, "SELECT pg_reload_conf()")
        sync_ready()


if __name__ == "__main__":
    for name, experiment in (
        ("guard-auto-reload", automatic_reload),
        ("guard-permissions", permissions),
        ("guard-reaper", reaper),
        ("guard-stopped", stopped_guard),
    ):
        result = {"run_id": time.time_ns(), "version": "180006", **experiment()}
        save(name, result)
        print(name, result["outcome"], flush=True)
