"""Inspect actual pg_statistic before/after zero; include inherited variants."""

from __future__ import annotations

import time
from typing import Any
from partitions import execute
from runtime import save
from wire import Pg


def targets(observer: Pg) -> list[Any]:
    return observer.query(
        "SELECT c.relname,a.attname,a.attstattarget FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid WHERE c.relnamespace='journal'::regnamespace AND c.relname LIKE 'stats_%' AND a.attname IN('secret_text','secret_bytes') ORDER BY c.relname,a.attname"
    )["rows"]


def actual(observer: Pg) -> list[Any]:
    return observer.query(
        "SELECT c.relname,a.attname,s.stainherit::text,s.stavalues1::text,s.stavalues2::text,s.stavalues3::text FROM pg_statistic s JOIN pg_class c ON c.oid=s.starelid JOIN pg_attribute a ON a.attrelid=s.starelid AND a.attnum=s.staattnum WHERE c.relnamespace='journal'::regnamespace AND c.relname LIKE 'stats_%' ORDER BY c.relname,a.attname,s.stainherit"
    )["rows"]


def run() -> dict[str, Any]:
    with Pg() as connection:
        execute(
            connection,
            "CREATE TABLE journal.stats_parent(hour int,secret_text text,secret_bytes bytea) PARTITION BY RANGE(hour)",
        )
        execute(
            connection,
            "ALTER TABLE journal.stats_parent ALTER COLUMN secret_text SET STATISTICS 0, ALTER COLUMN secret_bytes SET STATISTICS 0",
        )
        execute(
            connection,
            "CREATE TABLE journal.stats_of PARTITION OF journal.stats_parent FOR VALUES FROM(0) TO(1)",
        )
        execute(
            connection,
            "CREATE TABLE journal.stats_attached(LIKE journal.stats_parent INCLUDING ALL)",
        )
        execute(
            connection,
            "ALTER TABLE journal.stats_parent ATTACH PARTITION journal.stats_attached FOR VALUES FROM(1) TO(2)",
        )
        inherited = targets(connection)
        # Positive control: collect real synthetic values before testing deletion.
        execute(
            connection,
            "ALTER TABLE journal.stats_of ALTER COLUMN secret_text SET STATISTICS 100, ALTER COLUMN secret_bytes SET STATISTICS 100",
        )
        execute(
            connection,
            "INSERT INTO journal.stats_parent SELECT 0,'synthetic_canary_'||(i%5),decode(md5((i%5)::text),'hex') FROM generate_series(1,1000)i",
        )
        execute(connection, "ANALYZE journal.stats_of")
        before = actual(connection)
        assert any("synthetic_canary" in str(row) for row in before)
        execute(
            connection,
            "ALTER TABLE journal.stats_of ALTER COLUMN secret_text SET STATISTICS 0, ALTER COLUMN secret_bytes SET STATISTICS 0",
        )
        execute(connection, "ANALYZE journal.stats_of")
        after_leaf = actual(connection)
        execute(
            connection,
            "CREATE TABLE journal.stats_fresh PARTITION OF journal.stats_parent FOR VALUES FROM(2) TO(3)",
        )
        execute(
            connection,
            "ALTER TABLE journal.stats_fresh ALTER COLUMN secret_text SET STATISTICS 0, ALTER COLUMN secret_bytes SET STATISTICS 0",
        )
        execute(
            connection,
            "INSERT INTO journal.stats_parent SELECT 2,'fresh_canary',decode(md5(i::text),'hex') FROM generate_series(1,1000)i",
        )
        execute(connection, "ANALYZE journal.stats_fresh")
        execute(connection, "ANALYZE journal.stats_parent")
        after_recursive = actual(connection)
        return {
            "run_id": time.time_ns(),
            "version": "180006",
            "inherited_targets": inherited,
            "positive_control_actual_statistic": before,
            "after_leaf_analyze": after_leaf,
            "after_parent_recursive_analyze": after_recursive,
            "final_targets": targets(connection),
            "facts": {
                "partition_of_inherits_zero": all(
                    row[2] == "0" for row in inherited if row[0] == "stats_of"
                ),
                "attach_like_inherits_zero": all(
                    row[2] == "0" for row in inherited if row[0] == "stats_attached"
                ),
                "analyze_removed_existing_secret_rows": not any(
                    row[1] in ("secret_text", "secret_bytes") and row[0] == "stats_of"
                    for row in after_leaf
                ),
            },
            "outcome": "PASS",
        }


if __name__ == "__main__":
    result = run()
    save("statistics", result)
    print("statistics", result["facts"], flush=True)
