"""Full retained key population; synthetic values only, no dataset committed."""

from __future__ import annotations

import time
from typing import Any
from runtime import docker, save, sync_ready
from partitions import execute
from wire import Pg

EVENT_ROWS = 13_824_000
BUSINESS_ROWS = 4_838_400


def zero(connection: Pg, table: str, columns: tuple[str, ...]) -> None:
    execute(
        connection,
        f"ALTER TABLE journal.{table} "
        + ",".join(f"ALTER COLUMN {column} SET STATISTICS 0" for column in columns),
    )


def run() -> dict[str, Any]:
    started = time.monotonic()
    with Pg() as admin:
        admin.sock.settimeout(300)
        base = admin.scalar("SELECT date_trunc('hour',clock_timestamp())::text")
        execute(
            admin,
            'CREATE TABLE journal.dedup_event_key(environment_id uuid,source_class smallint,event_id text COLLATE "C",accepted_at timestamptz,organization_id uuid,fp_tag bytea,kid smallint,fp_v smallint,cleaner_version smallint) PARTITION BY RANGE(accepted_at)',
        )
        execute(
            admin,
            "CREATE INDEX dedup_event_lookup ON journal.dedup_event_key(environment_id,source_class,event_id)",
        )
        execute(
            admin,
            'CREATE TABLE journal.dedup_business_key(environment_id uuid,name text COLLATE "C",bk_tag bytea,kid smallint,accepted_at timestamptz,organization_id uuid,original_event_id text COLLATE "C") PARTITION BY RANGE(accepted_at)',
        )
        execute(
            admin,
            "CREATE INDEX dedup_business_lookup ON journal.dedup_business_key(environment_id,name,bk_tag)",
        )
        execute(
            admin,
            'CREATE TABLE journal.bench_event(txid xid8 DEFAULT pg_current_xact_id(),seq bigint GENERATED ALWAYS AS IDENTITY,accepted_at timestamptz,environment_id uuid,organization_id uuid,event_id text COLLATE "C",payload bytea,record_bytes int,batch_index smallint) PARTITION BY RANGE(accepted_at)',
        )
        execute(admin, "CREATE INDEX ON journal.bench_event(txid,seq)")
        tables = (
            ("dedup_event_key", 96, ("event_id", "fp_tag")),
            ("dedup_business_key", 168, ("name", "bk_tag", "original_event_id")),
            ("bench_event", 72, ("event_id", "payload")),
        )
        for table, history, columns in tables:
            zero(admin, table, columns)
            for hour in range(-history, 73):
                suffix = f"m{-hour}" if hour < 0 else f"p{hour}"
                leaf = f"{table}_{suffix}"
                execute(
                    admin,
                    f"CREATE TABLE journal.{leaf} PARTITION OF journal.{table} FOR VALUES FROM ('{base}'::timestamptz+interval '{hour} hours') TO ('{base}'::timestamptz+interval '{hour + 1} hours')",
                )
                zero(admin, leaf, columns)
            print(f"seed topology {table} complete", flush=True)
        seed_timings = []
        for hour in range(-168, 0):
            tick = time.monotonic()
            if hour >= -96:
                execute(
                    admin,
                    f"INSERT INTO journal.dedup_event_key SELECT md5((i%400)::text)::uuid,2,md5('event_'||i::text),'{base}'::timestamptz+interval '{hour} hours'+((i-{(hour + 96) * 144000})::double precision/40)*interval '1 second',md5((i%50)::text)::uuid,decode(md5('fp_'||i::text),'hex'),1,1,1 FROM generate_series({(hour + 96) * 144000},{(hour + 97) * 144000 - 1})i",
                )
            execute(
                admin,
                f"INSERT INTO journal.dedup_business_key SELECT md5((i%400)::text)::uuid,'purchase',decode(md5('business_'||i::text||'_'||kid::text),'hex'),kid,'{base}'::timestamptz+interval '{hour} hours'+((i-{(hour + 168) * 14400})::double precision/4)*interval '1 second',md5((i%50)::text)::uuid,md5('original_'||i::text) FROM generate_series({(hour + 168) * 14400},{(hour + 169) * 14400 - 1})i CROSS JOIN generate_series(1,2)kid",
            )
            seed_timings.append({"hour": hour, "seconds": time.monotonic() - tick})
            if hour % 12 == 0:
                print(
                    f"seed retained_hour={hour} elapsed={time.monotonic() - started:.1f}s",
                    flush=True,
                )
        execute(
            admin,
            "GRANT SELECT,INSERT ON journal.dedup_event_key,journal.dedup_business_key,journal.bench_event TO ingest_writer",
        )
        execute(
            admin,
            "GRANT USAGE,SELECT ON ALL SEQUENCES IN SCHEMA journal TO ingest_writer",
        )
        execute(
            admin, "ANALYZE journal.dedup_event_key; ANALYZE journal.dedup_business_key"
        )
        counts = admin.query(
            "SELECT (SELECT count(*) FROM journal.dedup_event_key)::text,(SELECT count(*) FROM journal.dedup_business_key)::text"
        )["rows"][0]
        sizes = admin.query(
            "SELECT p.relname,sum(pg_total_relation_size(c.oid))::text FROM pg_inherits i JOIN pg_class p ON p.oid=i.inhparent JOIN pg_class c ON c.oid=i.inhrelid WHERE p.relnamespace='journal'::regnamespace AND p.relname IN('dedup_event_key','dedup_business_key') GROUP BY p.relname"
        )["rows"]
        settings = admin.query(
            "SELECT name,setting,unit FROM pg_settings WHERE name IN('server_version','max_connections','max_locks_per_transaction','fsync','synchronous_commit','shared_buffers','work_mem','maintenance_work_mem','wal_compression','max_wal_size','checkpoint_timeout','max_slot_wal_keep_size','archive_mode','max_prepared_transactions','hot_standby_feedback') ORDER BY name"
        )["rows"]
        assert counts == [str(EVENT_ROWS), str(BUSINESS_ROWS)], counts
        assert sum(int(row[1]) for row in sizes) < 6 * 1024**3
    sync_ready()
    return {
        "run_id": time.time_ns(),
        "version": "180006",
        "base_hour": base,
        "rows": {"event": int(counts[0]), "business": int(counts[1])},
        "key_bytes": sizes,
        "resources": settings,
        "seed_seconds": time.monotonic() - started,
        "seed_timings": seed_timings,
        "distribution": {
            "event_eps": 40,
            "event_hours": 96,
            "business_fraction": 0.1,
            "business_hours": 168,
            "live_kids": 2,
            "organizations": 50,
            "environments": 400,
            "future_hours": 72,
            "id_generation": "PostgreSQL md5 pseudorandom hashed ordinal, not UUIDv7",
        },
        "docker_info": docker("info", "--format", "{{json .}}"),
        "docker_stats": docker("stats", "--no-stream", "--format", "{{json .}}"),
        "outcome": "PASS",
    }


if __name__ == "__main__":
    result = run()
    save("seed", result)
    print("seed PASS", result["rows"], result["key_bytes"], flush=True)
