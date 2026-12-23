"""Bounded post-timing schema/planner/IO audit, without tuning or data scans."""

from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import time
from typing import Any
from machine import info, stats
from partitions import execute
from runtime import compose, save, sync_ready
from wire import Pg


def run() -> dict[str, Any]:
    sync_ready()
    with Pg() as admin:
        execute(admin, "SET statement_timeout='2s'; SET lock_timeout='1s'")
        indices = admin.query(
            "SELECT p.relname,c.relname,c.reltuples::text,c.relpages::text,i.indisvalid::text,i.indisready::text,pg_get_indexdef(i.indexrelid) FROM pg_inherits h JOIN pg_class p ON p.oid=h.inhparent JOIN pg_class c ON c.oid=h.inhrelid LEFT JOIN pg_index i ON i.indrelid=c.oid WHERE p.relnamespace='journal'::regnamespace AND p.relname IN('dedup_event_key','dedup_business_key') ORDER BY p.relname,c.relname"
        )["rows"]
        targets = admin.query(
            "SELECT c.relname,a.attname,a.attstattarget FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid WHERE c.relnamespace='journal'::regnamespace AND (c.oid IN(SELECT inhrelid FROM pg_inherits WHERE inhparent IN('journal.dedup_event_key'::regclass,'journal.dedup_business_key'::regclass)) OR c.oid IN('journal.dedup_event_key'::regclass,'journal.dedup_business_key'::regclass)) AND a.atttypid IN('text'::regtype,'bytea'::regtype) AND a.attnum>0 ORDER BY c.relname,a.attname"
        )["rows"]
        analyzes = admin.query(
            "SELECT c.relname,s.last_analyze::text,s.last_autoanalyze::text,s.n_live_tup::text,s.n_dead_tup::text FROM pg_stat_all_tables s JOIN pg_class c ON c.oid=s.relid WHERE c.oid IN(SELECT inhrelid FROM pg_inherits WHERE inhparent IN('journal.dedup_event_key'::regclass,'journal.dedup_business_key'::regclass)) ORDER BY c.relname"
        )["rows"]
        io = {
            name: admin.query(f"SELECT row_to_json(v)::text FROM {name} v")["rows"]
            for name in (
                "pg_stat_checkpointer",
                "pg_stat_bgwriter",
                "pg_stat_wal",
                "pg_stat_io",
            )
        }
        settings = admin.query(
            "SELECT name,setting,unit FROM pg_settings WHERE name IN('track_io_timing','track_wal_io_timing','shared_buffers','work_mem','maintenance_work_mem','max_connections','max_locks_per_transaction','max_wal_size','checkpoint_timeout','checkpoint_completion_target','wal_compression','fsync')"
        )["rows"]
        activity = admin.query(
            "SELECT usename,state,wait_event_type,wait_event,count(*)::text FROM pg_stat_activity WHERE datname='journal' GROUP BY usename,state,wait_event_type,wait_event"
        )["rows"]
    assert indices and all(row[4:6] == ["true", "true"] and row[6] for row in indices)
    assert all(row[2] == "0" for row in targets)
    plans = []
    with Pg("ingest_writer") as client:
        execute(client, "SET statement_timeout='2s'")
        execute(
            client,
            "PREPARE audit_event(text,text[],double precision) AS SELECT event_id,fp_tag FROM journal.dedup_event_key WHERE environment_id=md5($1::text)::uuid AND source_class=2 AND event_id=ANY($2) AND accepted_at>=to_timestamp($3)-interval '96 hours' AND accepted_at<to_timestamp($3)+interval '1 hour'",
        )
        execute(
            client,
            "PREPARE audit_business(text,bytea[],double precision) AS SELECT bk_tag,original_event_id FROM journal.dedup_business_key WHERE environment_id=md5($1::text)::uuid AND name='purchase' AND bk_tag=ANY($2) AND accepted_at>=to_timestamp($3)-interval '7 days' AND accepted_at<to_timestamp($3)+interval '1 hour'",
        )
        for batch in (1, 10, 100):
            ids = [hashlib.md5(b"event_1000000").hexdigest()] + [
                hashlib.sha256(f"audit_{index}".encode()).hexdigest()[:32]
                for index in range(batch - 1)
            ]
            array = (
                "ARRAY[" + ",".join("'" + identifier + "'" for identifier in ids) + "]"
            )
            event = execute(
                client,
                f"EXPLAIN(FORMAT JSON,SETTINGS) EXECUTE audit_event('0',{array},{time.time()})",
            )
            tags = (
                "ARRAY["
                + ",".join(
                    "decode('"
                    + hashlib.sha256(f"bus_{index}".encode()).hexdigest()[:32]
                    + "','hex')"
                    for index in range(max(2, batch // 5))
                )
                + "]"
            )
            business = execute(
                client,
                f"EXPLAIN(FORMAT JSON,SETTINGS) EXECUTE audit_business('0',{tags},{time.time()})",
            )
            plans.append(
                {"batch": batch, "event": event["rows"], "business": business["rows"]}
            )
    logs = compose("logs", "--since", "2026-11-12T17:58:45Z", "primary")
    checkpoint_logs = [
        line
        for line in logs.splitlines()
        if any(
            term in line.lower()
            for term in (
                "checkpoint",
                "out of shared memory",
                "max_locks_per_transaction",
            )
        )
    ]
    return {
        "run_id": time.time_ns(),
        "version": "180006",
        "at_utc": datetime.now(timezone.utc).isoformat(),
        "index_definitions_each_leaf": indices,
        "sensitive_targets": targets,
        "analyze_catalog_estimates": analyzes,
        "exact_shape_plans": plans,
        "plan_limit": "EXPLAIN without ANALYZE; no full data scan, not a causal latency diagnosis",
        "io_cumulative_snapshots": io,
        "io_caveat": "cumulative counts cannot attribute a single profile; timing0 with track_io_timing off is not proof of lowIO",
        "settings": settings,
        "activity": activity,
        "checkpoint_and_lock_log_lines": checkpoint_logs,
        "resources": {"docker_info": info(), "docker_stats": stats()},
        "schema_verified": True,
        "outcome": "PASS",
    }


if __name__ == "__main__":
    result = run()
    save("benchmark-diagnosis", result)
    print("bounded schema/plan/IO audit PASS; no tuning performed", flush=True)
