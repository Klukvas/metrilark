"""INSERT arriving behind queued DDL and during successful ATTACH lock hold."""

from __future__ import annotations

import time
from typing import Any
from partitions import execute, locks
from runtime import save, until
from wire import Pg


def run() -> dict[str, Any]:
    results = []
    suffix = str(time.time_ns())
    for operation in ("create_partition", "ordinary_detach", "attach"):
        parent = f"arrival_{operation}_{suffix}"
        with Pg() as admin:
            execute(
                admin,
                f"CREATE TABLE journal.{parent}(hour int,marker int) PARTITION BY RANGE(hour)",
            )
            execute(
                admin,
                f"CREATE TABLE journal.{parent}_current PARTITION OF journal.{parent} FOR VALUES FROM(0) TO(1)",
            )
            execute(
                admin,
                f"CREATE TABLE journal.{parent}_old PARTITION OF journal.{parent} FOR VALUES FROM(-1) TO(0)",
            )
            execute(
                admin,
                f"CREATE TABLE journal.{parent}_future(LIKE journal.{parent} INCLUDING ALL)",
            )
        with Pg() as holder, Pg() as ddl, Pg() as actor, Pg() as observer:
            execute(holder, "BEGIN")
            execute(holder, f"INSERT INTO journal.{parent} VALUES(0,1)")
            execute(ddl, "SET lock_timeout='1s'")
            if operation == "attach":
                execute(ddl, "BEGIN")
                result = execute(
                    ddl,
                    f"ALTER TABLE journal.{parent} ATTACH PARTITION journal.{parent}_future FOR VALUES FROM(1) TO(2)",
                )
                condition = {"ddl_locks_held": locks(ddl.pid)}
            else:
                sql = (
                    f"CREATE TABLE journal.{parent}_new PARTITION OF journal.{parent} FOR VALUES FROM(1) TO(2)"
                    if operation == "create_partition"
                    else f"ALTER TABLE journal.{parent} DETACH PARTITION journal.{parent}_old"
                )
                ddl.send(sql)
                condition = until(
                    lambda: observer.query(
                        f"SELECT pid,wait_event,pg_blocking_pids(pid)::text FROM pg_stat_activity WHERE pid={ddl.pid} AND wait_event_type='Lock'"
                    )["rows"]
                )
                result = None
            before = locks(ddl.pid)
            started = time.monotonic()
            actor.send(f"INSERT INTO journal.{parent} VALUES(0,2)")
            actor_state = observer.query(
                f"SELECT pid,wait_event,pg_blocking_pids(pid)::text FROM pg_stat_activity WHERE pid={actor.pid}"
            )
            inserted = actor.receive()
            elapsed = time.monotonic() - started
            assert not inserted["errors"] and elapsed < 1.5, (inserted, elapsed)
            if result is None:
                result = ddl.receive()
                assert result["errors"][0]["C"] == "55P03"
            execute(holder, "ROLLBACK")
            if operation == "attach":
                execute(ddl, "COMMIT")
            results.append(
                {
                    "operation": operation,
                    "holder_pid": holder.pid,
                    "ddl_pid": ddl.pid,
                    "actor_pid": actor.pid,
                    "precondition": condition,
                    "ddl_locks": before,
                    "actor_state": actor_state,
                    "insert_seconds": elapsed,
                    "insert_result": inserted,
                    "ddl_result": result,
                }
            )
    return {
        "run_id": time.time_ns(),
        "version": "180006",
        "cases": results,
        "outcome": "PASS",
    }


if __name__ == "__main__":
    result = run()
    save("partition-arriving-inserts", result)
    print("partition arriving INSERT PASS", flush=True)
