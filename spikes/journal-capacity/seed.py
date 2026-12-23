"""Full original retained corpus, exact integer timestamps, streamed FULL hashes."""

from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import subprocess
import time
from typing import Any

from runtime import ROOT, disk_guard, execute, owned, save, wait_sync
from wire import Pg

TABLES = (
    ("dedup_event_key", 96, ("event_id", "fp_tag")),
    ("dedup_business_key", 168, ("name", "bk_tag", "original_event_id")),
    ("bench_event", 72, ("event_id", "payload")),
)


def zero(connection: Pg, table: str, columns: tuple[str, ...]) -> None:
    execute(
        connection,
        f"ALTER TABLE journal.{table} "
        + ",".join(f"ALTER COLUMN {column} SET STATISTICS 0" for column in columns),
    )


def full_hash(table: str, order: str) -> dict[str, Any]:
    # COPY reads ALL stored values. Binary file bytes never hit disk or terminal.
    started = time.monotonic()
    process = subprocess.Popen(
        [
            "docker",
            "exec",
            owned("primary"),
            "psql",
            "-X",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "postgres",
            "-d",
            "journal",
            "-c",
            f"COPY (SELECT * FROM journal.{table} ORDER BY {order}) TO STDOUT WITH (FORMAT csv)",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert process.stdout is not None
    hasher = hashlib.sha256()
    size = 0
    for block in iter(lambda: process.stdout.read(1024 * 1024), b""):
        hasher.update(block)
        size += len(block)
    _, error = process.communicate()
    if process.returncode:
        raise RuntimeError(error.decode())
    return {
        "sha256": hasher.hexdigest(),
        "bytes": size,
        "seconds": time.monotonic() - started,
        "format": "PostgreSQL COPY CSV, UTC",
        "order": order,
        "coverage": "every row, every column; no sample",
    }


def run() -> None:
    disk_guard()
    started = time.monotonic()
    with Pg() as connection:
        connection.sock.settimeout(300)
        base = connection.scalar("SELECT date_trunc('hour',clock_timestamp())::text")
        assert base is not None
        execute(connection, "SET timezone='UTC'; SET statement_timeout=0")
        definitions = (
            'dedup_event_key(environment_id uuid,source_class smallint,event_id text COLLATE "C",accepted_at timestamptz,organization_id uuid,fp_tag bytea,kid smallint,fp_v smallint,cleaner_version smallint)',
            'dedup_business_key(environment_id uuid,name text COLLATE "C",bk_tag bytea,kid smallint,accepted_at timestamptz,organization_id uuid,original_event_id text COLLATE "C")',
            'bench_event(txid xid8 DEFAULT pg_current_xact_id(),seq bigint GENERATED ALWAYS AS IDENTITY,accepted_at timestamptz,environment_id uuid,organization_id uuid,event_id text COLLATE "C",payload bytea,record_bytes int,batch_index smallint)',
        )
        for definition in definitions:
            execute(
                connection,
                f"CREATE TABLE journal.{definition} PARTITION BY RANGE(accepted_at)",
            )
        for table, columns in (
            ("dedup_event_key", "environment_id,source_class,event_id"),
            ("dedup_business_key", "environment_id,name,bk_tag"),
            ("bench_event", "txid,seq"),
        ):
            execute(connection, f"CREATE INDEX ON journal.{table}({columns})")
        for table, history, columns in TABLES:
            zero(connection, table, columns)
            for hour in range(-history, 73):
                suffix = f"m{-hour}" if hour < 0 else f"p{hour}"
                leaf = f"{table}_{suffix}"
                execute(
                    connection,
                    f"CREATE TABLE journal.{leaf} PARTITION OF journal.{table} "
                    f"FOR VALUES FROM ('{base}'::timestamptz+interval '{hour} hours') "
                    f"TO ('{base}'::timestamptz+interval '{hour + 1} hours')",
                )
                zero(connection, leaf, columns)
            print(f"topology+stats0 {table}", flush=True)
        stats = execute(
            connection,
            "SELECT c.relname,a.attname,a.attstattarget FROM pg_attribute a "
            "JOIN pg_class c ON c.oid=a.attrelid JOIN pg_namespace n ON n.oid=c.relnamespace "
            "WHERE n.nspname='journal' AND a.attstattarget=0 ORDER BY c.relname,a.attnum",
        )["rows"]
        before = save(
            "stats-before-data",
            {
                "rows": stats,
                "count": len(stats),
                "empty_counts": execute(
                    connection,
                    "SELECT (SELECT count(*) FROM journal.dedup_event_key),"
                    "(SELECT count(*) FROM journal.dedup_business_key)",
                )["rows"],
                "utc_us": time.time_ns() // 1000,
            },
        )
        timings = []
        for hour in range(-168, 0):
            tick = time.monotonic()
            if hour >= -96:
                first, last = (hour + 96) * 144000, (hour + 97) * 144000 - 1
                execute(
                    connection,
                    f"INSERT INTO journal.dedup_event_key SELECT md5((i%400)::text)::uuid,2,"
                    f"md5('event_'||i::text),'{base}'::timestamptz+interval '{hour} hours'"
                    f"+(i-{first})*interval '25000 microseconds',md5((i%50)::text)::uuid,"
                    f"decode(md5('fp_'||i::text),'hex'),1,1,1 FROM generate_series({first},{last})i",
                )
            first, last = (hour + 168) * 14400, (hour + 169) * 14400 - 1
            execute(
                connection,
                f"INSERT INTO journal.dedup_business_key SELECT md5((i%400)::text)::uuid,"
                f"'purchase',decode(md5('business_'||i::text||'_'||kid::text),'hex'),kid,"
                f"'{base}'::timestamptz+interval '{hour} hours'+(i-{first})*interval '250000 microseconds',"
                f"md5((i%50)::text)::uuid,md5('original_'||i::text) "
                f"FROM generate_series({first},{last})i CROSS JOIN generate_series(1,2)kid",
            )
            timings.append({"hour": hour, "seconds": time.monotonic() - tick})
            if hour % 12 == 0:
                print(
                    f"seed hour={hour} elapsed={time.monotonic() - started:.1f}s",
                    flush=True,
                )
        load_seconds = time.monotonic() - started
        execute(
            connection,
            "GRANT SELECT,INSERT ON journal.dedup_event_key,journal.dedup_business_key,"
            "journal.bench_event TO ingest_writer; GRANT USAGE,SELECT ON ALL SEQUENCES IN SCHEMA journal TO ingest_writer",
        )
        execute(
            connection,
            "ANALYZE journal.dedup_event_key; ANALYZE journal.dedup_business_key",
        )
        counts = execute(
            connection,
            "SELECT (SELECT count(*) FROM journal.dedup_event_key),"
            "(SELECT count(*) FROM journal.dedup_business_key),"
            "(SELECT count(DISTINCT environment_id) FROM journal.dedup_event_key),"
            "(SELECT count(DISTINCT organization_id) FROM journal.dedup_event_key)",
        )["rows"][0]
        assert counts == ["13824000", "4838400", "400", "50"], counts
        sizes = execute(
            connection,
            "SELECT p.relname,sum(pg_total_relation_size(c.oid)) FROM pg_inherits i "
            "JOIN pg_class p ON p.oid=i.inhparent JOIN pg_class c ON c.oid=i.inhrelid "
            "WHERE p.relnamespace='journal'::regnamespace GROUP BY p.relname ORDER BY p.relname",
        )["rows"]
    disk_guard()
    hashes = {
        table: full_hash(table, order)
        for table, order in (
            ("dedup_event_key", "accepted_at,environment_id,source_class,event_id"),
            ("dedup_business_key", "accepted_at,environment_id,name,bk_tag,kid"),
        )
    }
    manifest = {
        "status": "FULL_SEED_LOADED",
        "base_hour": base,
        "counts": counts,
        "sizes": sizes,
        "load_seconds_including_topology": load_seconds,
        "timings": timings,
        "full_tables": hashes,
        "combined_sha256": hashlib.sha256(
            "".join(hashes[t]["sha256"] for t in sorted(hashes)).encode()
        ).hexdigest(),
        "stats_before_data": str(before.relative_to(ROOT)),
        "total_seconds": time.monotonic() - started,
        "corpus": "original seed v1: 40 event EPS/96h, 4 business EPS/168h x two kids; MD5 hashed ordinals",
        "traffic": "10% existing events; 10% business events with two live kid tags; no UUIDv7",
        "sync": wait_sync(),
        "finished_utc": datetime.now(timezone.utc).isoformat(),
    }
    save("seed-manifest", manifest)
    print(
        f"FULL seed counts={counts}, elapsed={manifest['total_seconds']:.1f}s",
        flush=True,
    )


if __name__ == "__main__":
    run()
