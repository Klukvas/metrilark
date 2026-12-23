"""Comparable 4h topology from the frozen seed, excluding benchmark mutations."""

from __future__ import annotations

import json
import time
from typing import Any
from partitions import execute
from runtime import ROOT, save, sync_ready
from seed import zero, EVENT_ROWS, BUSINESS_ROWS
from wire import Pg


def run() -> dict[str, Any]:
    seed = json.loads((ROOT / "evidence/seed.json").read_text())
    base = seed["base_hour"]
    before = {}
    with Pg() as admin:
        admin.sock.settimeout(300)
        for table, history, columns, expected in (
            ("dedup_event_key", 96, ("event_id", "fp_tag"), EVENT_ROWS),
            (
                "dedup_business_key",
                168,
                ("name", "bk_tag", "original_event_id"),
                BUSINESS_ROWS,
            ),
        ):
            before[table] = admin.scalar(f"SELECT count(*)::text FROM journal.{table}")
            execute(admin, f"ALTER TABLE journal.{table} RENAME TO {table}_hourly")
            execute(
                admin,
                f"CREATE TABLE journal.{table}(LIKE journal.{table}_hourly INCLUDING ALL) PARTITION BY RANGE(accepted_at)",
            )
            zero(admin, table, columns)
            for hour in range(-history, 73, 4):
                suffix = f"m{-hour}" if hour < 0 else f"p{hour}"
                leaf = f"{table}_four_{suffix}"
                execute(
                    admin,
                    f"CREATE TABLE journal.{leaf} PARTITION OF journal.{table} FOR VALUES FROM('{base}'::timestamptz+interval '{hour} hours') TO('{base}'::timestamptz+interval '{hour + 4} hours')",
                )
                zero(admin, leaf, columns)
            # All initial seed rows are before base_hour. Every benchmark mutation is later.
            execute(
                admin,
                f"INSERT INTO journal.{table} SELECT * FROM journal.{table}_hourly WHERE accepted_at<'{base}'::timestamptz",
            )
            count = int(
                admin.scalar(f"SELECT count(*)::text FROM journal.{table}") or "0"
            )
            assert count == expected, (table, count, expected)
            execute(admin, f"ANALYZE journal.{table}")
            execute(admin, f"GRANT SELECT,INSERT ON journal.{table} TO ingest_writer")
            print(f"4h frozen seed copied {table} rows={count}", flush=True)
        sizes = admin.query(
            "SELECT p.relname,sum(pg_total_relation_size(c.oid))::text FROM pg_inherits i JOIN pg_class p ON p.oid=i.inhparent JOIN pg_class c ON c.oid=i.inhrelid WHERE p.relnamespace='journal'::regnamespace AND p.relname IN('dedup_event_key','dedup_business_key') GROUP BY p.relname"
        )["rows"]
        assert sum(int(row[1]) for row in sizes) < 6 * 1024**3
    sync_ready()
    return {
        "run_id": time.time_ns(),
        "version": "180006",
        "frozen_cutoff": base,
        "initial_seed_counts": {"event": EVENT_ROWS, "business": BUSINESS_ROWS},
        "hourly_counts_after_profiles": before,
        "four_hour_key_bytes": sizes,
        "semantic_mix": "same frozen historical rows and initial resources; disjoint fresh run namespace; same query semantics and batch profiles",
        "outcome": "PASS",
    }


if __name__ == "__main__":
    result = run()
    save("repartition", result)
    print("4h equivalent seed PASS", flush=True)
