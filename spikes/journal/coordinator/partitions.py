"""Relation OIDs and two-phase detach, not EXPLAIN-only inference."""

from __future__ import annotations

import time
from typing import Any
from runtime import save, until
from wire import Pg


def execute(connection: Pg, sql: str) -> dict[str, Any]:
    result = connection.query(sql)
    assert not result["errors"], result
    return result


def locks(pid: int) -> list[Any]:
    with Pg() as observer:
        return observer.query(
            f"SELECT l.relation::text,c.relname,c.relkind,l.mode,l.granted::text FROM pg_locks l JOIN pg_class c ON c.oid=l.relation WHERE l.pid={pid} AND c.relnamespace='journal'::regnamespace ORDER BY c.relname,l.mode"
        )["rows"]


def plans() -> dict[str, Any]:
    with Pg("journal_maint") as maint:
        execute(
            maint,
            'CREATE TABLE journal.plan_keys (hour int,key text COLLATE "C") PARTITION BY RANGE(hour)',
        )
        for hour in range(8):
            execute(
                maint,
                f"CREATE TABLE journal.plan_keys_{hour} PARTITION OF journal.plan_keys FOR VALUES FROM ({hour}) TO ({hour + 1})",
            )
        execute(maint, "CREATE INDEX ON journal.plan_keys(key)")
        execute(maint, "INSERT INTO journal.plan_keys VALUES(3,'synthetic')")
    evidence: dict[str, Any] = {}
    for mode in ("force_generic_plan", "force_custom_plan"):
        with Pg() as reader:
            execute(reader, f"SET plan_cache_mode={mode}")
            execute(
                reader,
                "PREPARE plan_lookup(int,int,text) AS SELECT * FROM journal.plan_keys WHERE hour >= $1 AND hour < $2 AND key=$3",
            )
            execute(reader, "BEGIN")
            rows = execute(reader, "EXECUTE plan_lookup(3,4,'synthetic')")
            explain = execute(reader, "EXPLAIN EXECUTE plan_lookup(3,4,'synthetic')")
            evidence[mode] = {
                "pid": reader.pid,
                "rows": rows["rows"],
                "locks": locks(reader.pid),
                "explain": explain["rows"],
            }
            execute(reader, "ROLLBACK")
    evidence["outcome"] = "PASS"
    return evidence


def ddl_conflicts() -> dict[str, Any]:
    with Pg("journal_maint") as maint:
        execute(
            maint,
            "CREATE TABLE journal.ddl_keys (hour int,key int) PARTITION BY RANGE(hour)",
        )
        for hour in (0, 1, 2):
            execute(
                maint,
                f"CREATE TABLE journal.ddl_keys_{hour} PARTITION OF journal.ddl_keys FOR VALUES FROM ({hour}) TO ({hour + 1})",
            )
        execute(
            maint,
            "CREATE TABLE journal.ddl_attached(LIKE journal.ddl_keys INCLUDING ALL)",
        )
    operations = (
        (
            "create_partition",
            "CREATE TABLE journal.ddl_future PARTITION OF journal.ddl_keys FOR VALUES FROM (4) TO (5)",
        ),
        (
            "standalone_create",
            "CREATE TABLE journal.ddl_standalone(LIKE journal.ddl_keys INCLUDING ALL)",
        ),
        (
            "attach",
            "ALTER TABLE journal.ddl_keys ATTACH PARTITION journal.ddl_attached FOR VALUES FROM (3) TO (4)",
        ),
        ("detach", "ALTER TABLE journal.ddl_keys DETACH PARTITION journal.ddl_keys_0"),
        (
            "detach_concurrent",
            "ALTER TABLE journal.ddl_keys DETACH PARTITION journal.ddl_keys_2 CONCURRENTLY",
        ),
    )
    results = []
    for name, sql in operations:
        with Pg() as writer, Pg("journal_maint") as maint:
            execute(writer, "BEGIN")
            execute(writer, "INSERT INTO journal.ddl_keys VALUES(1,1)")
            writer_locks = locks(writer.pid)
            start = time.monotonic()
            maint.send(sql)
            # Bounded wire receive: role lock_timeout=1s; statement_timeout=5s.
            result = maint.receive()
            elapsed = time.monotonic() - start
            pending = []
            if name == "detach_concurrent":
                with Pg() as observer:
                    pending = observer.query(
                        "SELECT inhdetachpending FROM pg_inherits WHERE inhrelid='journal.ddl_keys_2'::regclass"
                    )["rows"]
            execute(writer, "ROLLBACK")
            retry = None
            if result["errors"]:
                retry_sql = sql
                if pending and pending[0][0] == "t":
                    retry_sql = "ALTER TABLE journal.ddl_keys DETACH PARTITION journal.ddl_keys_2 FINALIZE"
                retry = execute(maint, retry_sql)
            results.append(
                {
                    "operation": name,
                    "precondition_writer_pid": writer.pid,
                    "writer_locks": writer_locks,
                    "seconds": elapsed,
                    "first": result,
                    "pending": pending,
                    "retry": retry,
                }
            )
    return {"cases": results, "outcome": "PASS"}


def concurrent_detach() -> dict[str, Any]:
    with Pg("journal_maint") as maint:
        execute(
            maint,
            "CREATE TABLE journal.detach_keys (hour int,marker text) PARTITION BY RANGE(hour)",
        )
        execute(
            maint,
            "CREATE TABLE journal.detach_old PARTITION OF journal.detach_keys FOR VALUES FROM (0) TO (1)",
        )
        execute(maint, "INSERT INTO journal.detach_keys VALUES(0,'intact')")
    reader, ddl = Pg(), Pg("journal_maint")
    try:
        execute(reader, "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        touched = execute(reader, "SELECT * FROM journal.detach_keys")
        execute(ddl, "SET statement_timeout='11min'; SET transaction_timeout='11min'")
        ddl.send(
            "ALTER TABLE journal.detach_keys DETACH PARTITION journal.detach_old CONCURRENTLY"
        )
        with Pg() as observer:
            pending = until(
                lambda: observer.query(
                    "SELECT inhdetachpending::text FROM pg_inherits WHERE inhrelid='journal.detach_old'::regclass"
                )["rows"]
                == [["true"]]
            )
            state = until(
                lambda: observer.query(
                    f"SELECT pid,backend_xid::text,backend_xmin::text,wait_event,query FROM pg_stat_activity WHERE pid={ddl.pid} AND wait_event_type='Lock'"
                )["rows"]
            )
            ddl_locks = locks(ddl.pid)
            horizons = []
            for index in range(4):
                execute(
                    observer,
                    f"INSERT INTO journal.marker(id) VALUES('detach_h_{time.time_ns()}_{index}')",
                )
                horizons.append(
                    observer.query(
                        f"SELECT pg_snapshot_xmin(pg_current_snapshot())::text,pg_snapshot_xmax(pg_current_snapshot())::text,(SELECT backend_xid::text FROM pg_stat_activity WHERE pid={ddl.pid})"
                    )["rows"]
                )
            execute(observer, f"SELECT pg_cancel_backend({ddl.pid})")
            interrupted = ddl.receive()
            after_interrupt = observer.query(
                "SELECT inhdetachpending::text FROM pg_inherits WHERE inhrelid='journal.detach_old'::regclass"
            )["rows"]
        execute(reader, "ROLLBACK")
        finalized = execute(
            ddl,
            "ALTER TABLE journal.detach_keys DETACH PARTITION journal.detach_old FINALIZE",
        )
        intact = execute(ddl, "SELECT * FROM journal.detach_old")["rows"]
        held_xid = state[0][1] is not None
        return {
            "reader_pid": reader.pid,
            "reader_touched": touched["rows"],
            "ddl_pid": ddl.pid,
            "pending_observed": pending,
            "phase2_state": state,
            "phase2_locks": ddl_locks,
            "horizon_samples": horizons,
            "interrupt": interrupted,
            "pending_after_interrupt": after_interrupt,
            "finalize": finalized,
            "data_after": intact,
            "outcome": "CONTRADICTED" if held_xid else "PASS",
        }
    finally:
        reader.query("ROLLBACK")
        reader.close()
        ddl.close()


if __name__ == "__main__":
    for name, experiment in (
        ("partition-plans", plans),
        ("partition-ddl", ddl_conflicts),
        ("partition-detach", concurrent_detach),
    ):
        result = {"run_id": time.time_ns(), "version": "180006", **experiment()}
        save(name, result)
        print(name, result["outcome"], flush=True)
