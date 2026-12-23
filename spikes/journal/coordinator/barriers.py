"""Prototype duplicate/worker barriers and horizon-based worker cycles."""

from __future__ import annotations

import time
from typing import Any
from runtime import receiver_signal, save, sync_ready, waiting
from partitions import execute
from sync_cases import start
from wire import Pg
from runtime import resume_receiver_after


def wait_flush(connection: Pg, target: str, timeout: float) -> tuple[bool, int, float]:
    started = time.monotonic()
    polls = 0
    while True:
        polls += 1
        value = connection.scalar(
            f"SELECT journal.standby_flush_lsn()>='{target}'::pg_lsn"
        )
        if value == "t":
            return True, polls, time.monotonic() - started
        if time.monotonic() - started >= timeout:
            return False, polls, time.monotonic() - started
        time.sleep(0.005)


def policy(
    connection: Pg, target: str, degraded: bool, timeout: float
) -> dict[str, Any]:
    if degraded:
        return {"status": 200, "barrier_skipped": True, "polls": 0}
    passed, polls, seconds = wait_flush(connection, target, timeout)
    return {
        "status": 200 if passed else 503,
        "barrier_skipped": False,
        "polls": polls,
        "seconds": seconds,
    }


def lsn_value(value: str) -> int:
    high, low = value.split("/")
    return (int(high, 16) << 32) + int(low, 16)


@resume_receiver_after
def barrier_case() -> dict[str, Any]:
    sync_ready()
    receiver_signal("STOP")
    writer, marker = start("lsn_barrier")
    sink: list[str] = []
    try:
        condition = waiting(writer.pid)
        with Pg() as observer:
            execute(observer, f"SELECT pg_cancel_backend({writer.pid})")
            wire = writer.receive()
            assert wire["commands"] == ["COMMIT"]
            visible = observer.scalar(
                f"SELECT count(*) FROM journal.marker WHERE id='{marker}'"
            )
            target = observer.scalar("SELECT pg_current_wal_flush_lsn()::text")
        assert visible == "1"
        with Pg("ingest_writer") as ingest, Pg("worker_reader") as worker:
            denied_direct = ingest.query(
                "SELECT flush_lsn::text FROM pg_stat_replication WHERE application_name='journal_standby'"
            )
            before = {
                "ingest": ingest.scalar("SELECT journal.standby_flush_lsn()::text"),
                "worker": worker.scalar("SELECT journal.standby_flush_lsn()::text"),
            }
            assert all(
                value is not None and lsn_value(value) < lsn_value(str(target))
                for value in before.values()
            )
            assert denied_direct["rows"] == [[None]]
            degraded = policy(ingest, str(target), True, 2)
            degraded_sink = [marker] if degraded["status"] == 200 else []
            assert degraded["barrier_skipped"] and degraded_sink == [marker]
            duplicate = wait_flush(ingest, str(target), 2)
            worker_barrier = wait_flush(worker, str(target), 0.05)
            assert not duplicate[0] and not worker_barrier[0] and not sink
            receiver_signal("CONT")
            successful_duplicate = wait_flush(ingest, str(target), 5)
            successful_worker = wait_flush(worker, str(target), 5)
            assert successful_duplicate[0] and successful_worker[0]
            sink.append(marker)
        with Pg("unauthorized") as negative:
            negative_function = negative.query("SELECT journal.standby_flush_lsn()")
        with Pg("journal_guard") as guard:
            execute(guard, "ALTER SYSTEM SET synchronous_standby_names=''")
            execute(guard, "SELECT pg_reload_conf()")
        with Pg("ingest_writer") as ingest:
            from runtime import until

            until(
                lambda: ingest.scalar("SELECT journal.standby_flush_lsn()::text")
                is None
            )
            null_barrier = wait_flush(ingest, str(target), 0.05)
            assert not null_barrier[0]
        with Pg() as observer:
            definition = observer.query(
                "SELECT p.prosecdef,r.rolname,r.rolcanlogin,p.proconfig::text,p.proacl::text FROM pg_proc p JOIN pg_roles r ON r.oid=p.proowner WHERE p.oid='journal.standby_flush_lsn()'::regprocedure"
            )
            temp = observer.query(
                "SELECT has_database_privilege('ingest_writer','journal','TEMP')"
            )
        return {
            "precondition": condition,
            "wire_local_release": wire,
            "local_visible": visible,
            "target_lsn": target,
            "before_flush": before,
            "direct_stats_limited": denied_direct,
            "duplicate_timeout": {"barrier": duplicate, "prototype_http_status": 503},
            "worker_before_release": {"barrier": worker_barrier, "sink_writes": 0},
            "after_release": {
                "duplicate": successful_duplicate,
                "worker": successful_worker,
                "fake_sink": sink,
            },
            "negative_function": negative_function,
            "function_definition": definition,
            "temp_privilege": temp,
            "null_standby_barrier": null_barrier,
            "degraded_bypass_policy": {
                "explicit_published_degraded": True,
                "executed_result": degraded,
                "fake_sink": degraded_sink,
            },
            "outcome": "PASS",
        }
    finally:
        receiver_signal("CONT")
        writer.close()
        with Pg("journal_guard") as guard:
            guard.query("ALTER SYSTEM SET synchronous_standby_names='journal_standby'")
            guard.query("SELECT pg_reload_conf()")
        sync_ready()


def watermark() -> dict[str, Any]:
    with Pg() as admin:
        execute(
            admin,
            "CREATE TABLE journal.worker_events(txid xid8 DEFAULT pg_current_xact_id(),seq bigint GENERATED ALWAYS AS IDENTITY,accepted_at timestamptz DEFAULT clock_timestamp(),marker text)",
        )
    hold = Pg("unrelated")
    execute(hold, "BEGIN")
    early = int(hold.scalar("SELECT pg_current_xact_id()::text") or "0")
    with Pg() as writer:
        for index in range(4):
            execute(
                writer,
                f"INSERT INTO journal.worker_events(marker) VALUES('worker_{index}')",
            )
    cursor = (0, 0)
    history: list[tuple[float, int]] = []
    processed: list[str] = []
    until_time: float | None = None
    cycles: list[dict[str, Any]] = []

    def cycle() -> None:
        nonlocal cursor, history, processed, until_time, cycles
        with Pg() as worker:
            tk = float(
                worker.scalar("SELECT extract(epoch FROM clock_timestamp())") or "0"
            )
            execute(worker, "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            snapshot = worker.query(
                "SELECT pg_snapshot_xmin(pg_current_snapshot())::text,pg_snapshot_xmax(pg_current_snapshot())::text,pg_current_wal_flush_lsn()::text"
            )["rows"][0]
            horizon, xmax = int(snapshot[0]), int(snapshot[1])
            rows = worker.query(
                f"SELECT txid::text,seq::text,marker FROM journal.worker_events WHERE (txid,seq)>('{cursor[0]}'::xid8,{cursor[1]}) AND txid<'{horizon}'::xid8 ORDER BY txid,seq"
            )["rows"]
            execute(worker, "COMMIT")
            for row in rows:
                processed = [*processed, row[2]]
                cursor = (int(row[0]), int(row[1]))
            candidates = [t - 31 for t, x in history if horizon >= x]
            if candidates:
                until_time = max(
                    candidates + ([until_time] if until_time is not None else [])
                )
            cycles = [
                *cycles,
                {
                    "T_k": tk,
                    "X_k": xmax,
                    "h": horizon,
                    "L": snapshot[2],
                    "rows": rows,
                    "cursor": cursor,
                    "processed_until": until_time,
                    "processed_count": len(processed),
                },
            ]
            history = [*history, (tk, xmax)]

    try:
        for _ in range(3):
            cycle()
        before_release = list(cycles)
        assert not processed and all(item["processed_until"] is None for item in cycles)
        execute(hold, "ROLLBACK")
        for _ in range(3):
            cycle()
        assert len(processed) == len(set(processed)) == 4
        assert cycles[-1]["processed_until"] is not None
        return {
            "early_unrelated_xid": early,
            "held_cycles": before_release,
            "all_cycles": cycles,
            "processed": processed,
            "ordering": "all eligible rows processed before watermark update",
            "outcome": "PASS",
        }
    finally:
        hold.query("ROLLBACK")
        hold.close()


if __name__ == "__main__":
    for name, experiment in (("lsn-barriers", barrier_case), ("watermark", watermark)):
        result = {"run_id": time.time_ns(), "version": "180006", **experiment()}
        save(name, result)
        print(name, result["outcome"], flush=True)
