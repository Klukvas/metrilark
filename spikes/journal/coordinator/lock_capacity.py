"""48 actually overlapping writers, each with 300 distinct advisory keys."""

from __future__ import annotations

import hashlib
import time
from typing import Any
from partitions import execute
from runtime import compose, save
from wire import Pg


def run() -> dict[str, Any]:
    writers = []
    started = time.monotonic()
    try:
        for writer_number in range(48):
            connection = Pg("ingest_writer")
            writers.append(connection)
            execute(connection, "SET transaction_timeout='120s'")
            execute(connection, "BEGIN")
            execute(connection, "SET LOCAL plan_cache_mode=force_custom_plan")
            keys = [
                hashlib.sha256(f"capacity_{writer_number}_{key}".encode()).digest()
                for key in range(300)
            ]
            signed = [int.from_bytes(key[:8], "big", signed=True) for key in keys]
            execute(
                connection,
                f"SELECT journal.lock_keys(ARRAY[{','.join(map(str, signed))}]::bigint[])",
            )
            ids = ",".join("'" + key[:16].hex() + "'" for key in keys[:100])
            tags = ",".join(
                "decode('" + key[:16].hex() + "','hex')" for key in keys[100:]
            )
            execute(
                connection,
                f"SELECT event_id FROM journal.dedup_event_key WHERE environment_id=md5('0')::uuid AND source_class=2 AND event_id=ANY(ARRAY[{ids}]) AND accepted_at>=now()-interval '96 hours' AND accepted_at<now()+interval '1 hour'",
            )
            execute(
                connection,
                f"SELECT bk_tag FROM journal.dedup_business_key WHERE environment_id=md5('0')::uuid AND name='purchase' AND bk_tag=ANY(ARRAY[{tags}]) AND accepted_at>=now()-interval '7 days' AND accepted_at<now()+interval '1 hour'",
            )
            execute(
                connection,
                f"INSERT INTO journal.dedup_event_key SELECT md5('0')::uuid,2,id,clock_timestamp(),md5('0')::uuid,decode(md5(id),'hex'),1,1,1 FROM unnest(ARRAY[{ids}])id",
            )
            execute(
                connection,
                f"INSERT INTO journal.dedup_business_key SELECT md5('0')::uuid,'purchase',tag,((n-1)%2+1)::smallint,clock_timestamp(),md5('0')::uuid,md5(n::text) FROM unnest(ARRAY[{tags}]) WITH ORDINALITY x(tag,n)",
            )
            execute(
                connection,
                f"INSERT INTO journal.bench_event(accepted_at,environment_id,organization_id,event_id,payload,record_bytes,batch_index) SELECT clock_timestamp(),md5('0')::uuid,md5('0')::uuid,id,convert_to(repeat('x',600),'UTF8'),720,(n-1)::smallint FROM unnest(ARRAY[{ids}]) WITH ORDINALITY x(id,n)",
            )
            if writer_number % 12 == 11:
                print(f"lock capacity holding writers={writer_number + 1}", flush=True)
        pids = ",".join(str(connection.pid) for connection in writers)
        with Pg() as observer:
            table = observer.query(
                f"SELECT locktype,mode,count(*)::text,count(DISTINCT pid)::text FROM pg_locks WHERE pid IN({pids}) GROUP BY locktype,mode ORDER BY locktype,mode"
            )["rows"]
            per_writer = observer.query(
                f"SELECT pid,count(*)::text,count(*) FILTER(WHERE locktype='advisory')::text,count(*) FILTER(WHERE locktype='relation')::text FROM pg_locks WHERE pid IN({pids}) GROUP BY pid ORDER BY pid"
            )["rows"]
            global_locks = observer.scalar("SELECT count(*) FROM pg_locks")
            settings = observer.query(
                "SELECT name,setting FROM pg_settings WHERE name IN('max_connections','max_locks_per_transaction','max_prepared_transactions')"
            )["rows"]
        assert len(per_writer) == 48 and all(int(row[2]) == 300 for row in per_writer)
        logs = compose("logs", "--tail", "100", "primary")
        assert (
            "out of shared memory" not in logs.lower()
            and "increase max_locks_per_transaction" not in logs.lower()
        )
        return {
            "run_id": time.time_ns(),
            "version": "180006",
            "writers": 48,
            "keys_per_writer": {"event": 100, "business": 100, "kids": 2},
            "capacity_fixture_override": "transaction_timeout120s solely to construct simultaneous held writers; not a latency claim",
            "overlapping_pids": [connection.pid for connection in writers],
            "actual_lock_table": table,
            "per_writer": per_writer,
            "global_locks": global_locks,
            "settings": settings,
            "server_log_exhaustion_matches": 0,
            "hold_build_seconds": time.monotonic() - started,
            "outcome": "PASS",
        }
    finally:
        for connection in writers:
            connection.query("ROLLBACK")
            connection.close()


if __name__ == "__main__":
    result = run()
    save("lock-capacity", result)
    print("lock-capacity PASS", flush=True)
