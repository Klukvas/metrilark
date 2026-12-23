#!/usr/bin/env python3
"""Ticket 3-01: ClickHouse migrations, catalog, and per-user allow/deny ACL."""
from __future__ import annotations

import hashlib
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
COMPOSE = [
    "docker",
    "compose",
    "--env-file",
    os.environ["CI_ENV_FILE"],
    "-f",
    str(ROOT / "docker-compose.dev.yml"),
]


def load_env() -> dict[str, str]:
    env = dict(os.environ)
    path = Path(env["CI_ENV_FILE"])
    for line in path.read_text().splitlines():
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        env.setdefault(key, value)
    return env


ENV = load_env()
DB = ENV.get("METRILARK__CLICKHOUSE__DATABASE", "metrilark")
URL = ENV.get("METRILARK__CLICKHOUSE__URL", "http://127.0.0.1:28123")
PASSWORDS = {
    "metrilark": ENV["METRILARK_DEV_CLICKHOUSE_MIGRATION_PASSWORD"],
    "worker": ENV["METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD"],
    "builder": ENV["METRILARK_DEV_CLICKHOUSE_BUILDER_PASSWORD"],
    "query_ro": ENV["METRILARK_DEV_CLICKHOUSE_QUERY_RO_PASSWORD"],
    "maint": ENV["METRILARK_DEV_CLICKHOUSE_MAINT_PASSWORD"],
    "reprocess": ENV["METRILARK_DEV_CLICKHOUSE_REPROCESS_PASSWORD"],
    "backup": ENV["METRILARK_DEV_CLICKHOUSE_BACKUP_PASSWORD"],
}


def http_query(user: str, sql: str, params: dict[str, str] | None = None) -> str:
    query = {"database": DB, "default_format": "TabSeparated", "user": user, "password": PASSWORDS[user]}
    if params:
        for key, value in params.items():
            query[f"param_{key}"] = value
    body = sql.encode()
    request = urllib.request.Request(
        URL + "/?" + urllib.parse.urlencode(query),
        data=body,
        method="POST",
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.read().decode()
    except urllib.error.HTTPError as error:
        detail = error.read().decode(errors="replace")
        raise RuntimeError(f"{user}: HTTP {error.code}: {detail[:400]}") from error


def expect_ok(user: str, sql: str, params: dict[str, str] | None = None) -> str:
    return http_query(user, sql, params)


_TSV_ESCAPES = {"t": "\t", "n": "\n", "r": "\r", "b": "\b", "f": "\f", "a": "\a", "v": "\v", "0": "\0"}


def tsv_unescape(field: str) -> str:
    """Undo TabSeparated escaping: a type like DateTime('UTC') arrives as DateTime(\\'UTC\\')."""
    return re.sub(r"\\(.)", lambda match: _TSV_ESCAPES.get(match.group(1), match.group(1)), field)


def parse_tsv_rows(text: str) -> list[tuple[str, ...]]:
    """Split TabSeparated output into rows of unescaped fields."""
    return [
        tuple(tsv_unescape(field) for field in line.split("\t"))
        for line in text.strip().splitlines()
    ]


def expect_denied(user: str, sql: str) -> None:
    try:
        http_query(user, sql)
    except RuntimeError as error:
        text = str(error).lower()
        if "code: 497" in text or "not enough privileges" in text or "access denied" in text or "http 403" in text:
            return
        if "http 500" in text and ("privilege" in text or "denied" in text or "ACCESS_DENIED" in text):
            return
        raise AssertionError(f"{user} expected deny for {sql!r}, got: {error}") from error
    raise AssertionError(f"{user} unexpectedly allowed: {sql}")


def wait_ready(timeout: float = 60.0) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(URL + "/ping", timeout=2) as response:
                if response.status == 200:
                    return
        except Exception:
            time.sleep(0.5)
    raise RuntimeError("clickhouse did not become ready")


def ensure_clickhouse() -> None:
    subprocess.run([*COMPOSE, "up", "-d", "--wait", "--quiet-pull", "clickhouse"], check=True, cwd=ROOT)
    wait_ready()


def migrate_twice() -> None:
    binary = ROOT / "target/debug/metrilark"
    if not binary.exists():
        subprocess.run(["cargo", "build", "-p", "metrilark-cli", "--locked"], check=True, cwd=ROOT)
    env = dict(ENV)
    env["METRILARK__CLICKHOUSE__PASSWORD"] = PASSWORDS["metrilark"]
    env["METRILARK__CLICKHOUSE__USER"] = "metrilark"
    env["METRILARK__CLICKHOUSE__DATABASE"] = DB
    env["METRILARK__CLICKHOUSE__URL"] = URL
    for _ in range(2):
        result = subprocess.run(
            [str(binary), "migrate-clickhouse"],
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
        )
        assert result.returncode == 0, (result.stdout, result.stderr)
        assert result.stdout == "clickhouse migrations applied\n", result.stdout
        assert not result.stderr, result.stderr
    print("clickhouse-migrations: native CLI up + idempotent redrive PASS")


def checksum_source() -> dict[int, str]:
    out: dict[int, str] = {}
    for path in sorted((ROOT / "migrations/clickhouse").glob("*.sql")):
        version = int(path.name.split("_", 1)[0])
        out[version] = hashlib.sha384(path.read_bytes()).hexdigest()
    return out


def check_ledger() -> None:
    expected = checksum_source()
    rows = expect_ok(
        "metrilark",
        "SELECT version, checksum FROM _metrilark_ch_migrations FINAL WHERE success = 1 ORDER BY version",
    ).strip().splitlines()
    actual = {}
    for line in rows:
        version_s, checksum = line.split("\t", 1)
        actual[int(version_s)] = checksum
    assert actual == expected, (actual, expected)
    print("clickhouse-migrations: embedded checksums match source PASS")


# Sorting / partition / TTL literals match docs/architecture/data-model.md
# (ClickHouse — аналитика) and migrations/clickhouse/0001_analytics_tables.sql.
EXPECTED_TABLES = {
    "events_raw": {
        "engine": "ReplacingMergeTree",
        "sorting": "(project_id, environment_id, analytic_date, ifNull(visitor_id, 0), accepted_at, batch_index, event_id, source_class)",
        "partition": "analytic_date",
        "ttl": "analytic_date + toIntervalMonth(13)",
    },
    "events_raw_staging": {
        "engine": "ReplacingMergeTree",
        "sorting": "(project_id, environment_id, analytic_date, ifNull(visitor_id, 0), accepted_at, batch_index, event_id, source_class)",
        "partition": "analytic_date",
        "ttl": "analytic_date + toIntervalDay(7)",
    },
    "visits": {
        "engine": "MergeTree",
        "sorting": "(project_id, environment_id, analytic_date, visitor_id, visit_no)",
        "partition": "analytic_date",
        "ttl": "analytic_date + toIntervalMonth(13)",
    },
    "agg_day": {
        "engine": "MergeTree",
        "sorting": "(project_id, environment_id, analytic_date)",
        "partition": "analytic_date",
        "ttl": "analytic_date + toIntervalMonth(25)",
    },
    "agg_15m": {
        "engine": "MergeTree",
        "sorting": "(project_id, environment_id, bucket_utc)",
        "partition": "analytic_date",
        "ttl": "analytic_date + toIntervalMonth(25)",
    },
    "agg_dim_daily": {
        "engine": "MergeTree",
        "sorting": "(project_id, environment_id, dimension, analytic_date, source_class, value)",
        "partition": "analytic_date",
        "ttl": "analytic_date + toIntervalMonth(25)",
    },
    "diag_daily": {
        "engine": "MergeTree",
        "sorting": "(project_id, environment_id, analytic_date, kind, key)",
        "partition": "analytic_date",
        "ttl": "analytic_date + toIntervalDay(90)",
    },
    "diag_purge": {
        "engine": "MergeTree",
        "sorting": "(project_id, environment_id, analytic_date, kind)",
        "partition": "analytic_date",
        "ttl": "analytic_date + toIntervalDay(90)",
    },
    "dirty_days": {
        "engine": "MergeTree",
        "sorting": "(project_id, environment_id, analytic_date)",
        "partition": "toDate(inserted_at)",
        "ttl": "inserted_at + toIntervalDay(7)",
    },
    "ingest_checkpoint": {
        "engine": "MergeTree",
        "sorting": "(stream, written_at)",
        "partition": "toDate(written_at)",
        "ttl": "toDateTime(written_at) + toIntervalDay(7)",
    },
    "quarantine": {
        "engine": "ReplacingMergeTree",
        "sorting": "(project_id, environment_id, source_class, event_id, accepted_at)",
        "partition": "toDate(accepted_at)",
        "ttl": "toDate(accepted_at) + toIntervalDay(14)",
    },
}

WORKER_TABLES = {
    "events_raw",
    "events_raw_staging",
    "quarantine",
    "dirty_days",
    "ingest_checkpoint",
}
DEDUP_TABLES = {"events_raw", "events_raw_staging", "quarantine"}


def _norm(value: str) -> str:
    return value.replace(" ", "").replace("`", "")


def check_catalog() -> None:
    create_db = expect_ok("metrilark", "SELECT name FROM system.databases WHERE name = 'build_tmp'").strip()
    assert create_db == "build_tmp", create_db

    for table, expect in EXPECTED_TABLES.items():
        row = expect_ok(
            "metrilark",
            "SELECT engine, sorting_key, partition_key, create_table_query "
            "FROM system.tables WHERE database = currentDatabase() AND name = {t:String}",
            {"t": table},
        ).strip().split("\t")
        assert len(row) >= 4, (table, row)
        engine, sorting, partition, create_sql = row[0], row[1], row[2], "\t".join(row[3:])
        assert expect["engine"] in engine, (table, engine)
        assert _norm(expect["sorting"]) in _norm(sorting) or _norm(expect["sorting"]) in _norm(
            create_sql
        ), (table, "sorting", sorting, create_sql[:240])
        assert _norm(expect["partition"]) in _norm(partition) or _norm(expect["partition"]) in _norm(
            create_sql
        ), (table, "partition", partition, create_sql[:240])
        # Catalog rewrites `INTERVAL N MONTH` as `toIntervalMonth(N)`; accept both.
        ttl_forms = {expect["ttl"]}
        month = re.search(r"toIntervalMonth\((\d+)\)", expect["ttl"])
        day = re.search(r"toIntervalDay\((\d+)\)", expect["ttl"])
        if month:
            ttl_forms.add(re.sub(r"toIntervalMonth\(\d+\)", f"INTERVAL {month.group(1)} MONTH", expect["ttl"]))
        if day:
            ttl_forms.add(re.sub(r"toIntervalDay\(\d+\)", f"INTERVAL {day.group(1)} DAY", expect["ttl"]))
        assert any(_norm(form) in _norm(create_sql) for form in ttl_forms), (
            table,
            "ttl",
            expect["ttl"],
            create_sql[:300],
        )

        # CH 26.8 has no system.table_settings; read SETTINGS from CREATE TEXT.
        create_l = create_sql.lower()
        assert "ttl_only_drop_parts" in create_l and re.search(
            r"ttl_only_drop_parts\s*=\s*1\b", create_l
        ), (table, create_sql[-400:])
        if table in DEDUP_TABLES:
            assert re.search(r"non_replicated_deduplication_window\s*=\s*0\b", create_l), (
                table,
                create_sql[-400:],
            )
        if table in WORKER_TABLES:
            assert re.search(r"fsync_after_insert\s*=\s*1\b", create_l), (table, create_sql[-400:])
            assert re.search(r"fsync_part_directory\s*=\s*1\b", create_l), (
                table,
                create_sql[-400:],
            )

    cols = expect_ok(
        "metrilark",
        "SELECT name FROM system.columns WHERE database = currentDatabase() "
        "AND table = 'diag_purge' AND name = 'generation'",
    ).strip()
    assert cols == "generation", cols

    # 3-13: quarantine stores journal fields required by g(j) for reprocess.
    quarantine_cols = {
        name
        for name in expect_ok(
            "metrilark",
            "SELECT name FROM system.columns WHERE database = currentDatabase() "
            "AND table = 'quarantine'",
        )
        .strip()
        .split("\n")
        if name
    }
    for required in (
        "batch_index",
        "schema_version",
        "cleaner_version",
        "payload_format",
        "late",
        "clock_skew",
        "has_business_key",
        "env_kind",
    ):
        assert required in quarantine_cols, (required, quarantine_cols)

    # Offline assert reads the 12 GiB literal in server.xml. Live value may be
    # clamped by the container cgroup (Docker Desktop / CI without mem_limit),
    # so require a positive cap at most the configured 12 GiB — not equality.
    mem = int(
        expect_ok(
            "metrilark",
            "SELECT value FROM system.server_settings WHERE name = 'max_server_memory_usage'",
        ).strip()
    )
    assert 0 < mem <= 12884901888, mem
    mark = expect_ok(
        "metrilark",
        "SELECT value FROM system.server_settings WHERE name = 'mark_cache_size'",
    ).strip()
    assert int(mark) <= 1073741824, mark
    finished = expect_ok(
        "metrilark",
        "SELECT value FROM system.merge_tree_settings WHERE name = 'finished_mutations_to_keep'",
    ).strip()
    assert finished == "20", finished
    text_log = expect_ok(
        "metrilark",
        "SELECT count() FROM system.tables WHERE database = 'system' AND name = 'text_log'",
    ).strip()
    assert text_log == "0", text_log
    print("clickhouse-catalog: engines/keys/partitions/TTL/settings PASS")


def expect_builder_lightweight_delete_denied() -> None:
    """DELETE FROM must fail for builder (enable_lightweight_delete=0, readonly)."""
    try:
        http_query("builder", "DELETE FROM visits WHERE 1")
    except RuntimeError as error:
        text = str(error).lower()
        if any(
            token in text
            for token in (
                "lightweight",
                "enable_lightweight_delete",
                "not enough privileges",
                "access denied",
                "code: 497",
                "code: 115",
                "readonly",
                "cannot modify",
            )
        ):
            return
        raise AssertionError(
            f"builder expected lightweight DELETE deny, got: {error}"
        ) from error
    raise AssertionError("builder unexpectedly allowed DELETE FROM visits")


def check_builder_replace_partition() -> None:
    """Positive ACL: builder may REPLACE PARTITION from build_tmp into visits."""
    # DROP+CREATE (not TRUNCATE): builder has CREATE/DROP/INSERT on build_tmp.*, not TRUNCATE.
    expect_ok("builder", "DROP TABLE IF EXISTS build_tmp.visits_replace_smoke")
    expect_ok(
        "builder",
        """
        CREATE TABLE build_tmp.visits_replace_smoke
        (
          organization_id UUID,
          project_id UUID,
          environment_id UUID,
          generation UInt64,
          analytic_date Date,
          metrics_v UInt16,
          visitor_id UInt64,
          visit_no UInt16,
          t_first DateTime64(6, 'UTC'),
          t_last DateTime64(6, 'UTC'),
          events UInt32,
          pageviews UInt32,
          is_bounce Bool,
          duration_us UInt64,
          entry_path String,
          exit_path String,
          referrer_host LowCardinality(String),
          referrer_source LowCardinality(String),
          utm_source LowCardinality(String),
          utm_medium LowCardinality(String),
          utm_campaign LowCardinality(String),
          utm_term String,
          utm_content String,
          ref String,
          browser LowCardinality(String),
          os LowCardinality(String),
          device_type Enum8('unknown' = 0, 'desktop' = 1, 'mobile' = 2, 'tablet' = 3, 'bot' = 4),
          paths Array(String),
          event_names Array(LowCardinality(String))
        )
        ENGINE = MergeTree
        PARTITION BY analytic_date
        ORDER BY (project_id, environment_id, analytic_date, visitor_id, visit_no)
        """,
    )
    expect_ok(
        "builder",
        """
        INSERT INTO build_tmp.visits_replace_smoke VALUES
        (
          '00000000-0000-4000-8000-000000000001',
          '00000000-0000-4000-8000-000000000002',
          '00000000-0000-4000-8000-000000000003',
          1, '2099-01-01', 1, 1, 1,
          '2099-01-01 00:00:00.000000', '2099-01-01 00:00:01.000000',
          1, 1, 0, 0, '/', '/', '', '', '', '', '', '', '', '', '', '', 'unknown',
          [], []
        )
        """,
    )
    expect_ok(
        "builder",
        "ALTER TABLE visits REPLACE PARTITION '2099-01-01' FROM build_tmp.visits_replace_smoke",
    )
    count = expect_ok(
        "builder",
        "SELECT count() FROM visits WHERE analytic_date = '2099-01-01'",
    ).strip()
    assert count == "1", count
    expect_ok("maint", "ALTER TABLE visits DELETE WHERE analytic_date = '2099-01-01'")
    expect_ok("builder", "DROP TABLE IF EXISTS build_tmp.visits_replace_smoke")
    print("clickhouse-acl: builder REPLACE PARTITION PASS")


def check_migration_checksum_mismatch() -> None:
    """Live: a replaced applied checksum must refuse the next migrate."""
    expected = checksum_source()
    version = min(expected)
    good = expected[version]
    # ReplacingMergeTree(applied_at): a newer row wins under FINAL.
    expect_ok(
        "metrilark",
        "INSERT INTO _metrilark_ch_migrations "
        "(version, name, checksum, applied_at, success) "
        "SELECT version, name, {bad:String}, now64(3), 1 "
        "FROM _metrilark_ch_migrations FINAL "
        "WHERE version = {v:UInt64} AND success = 1",
        {"bad": "0" * 96, "v": str(version)},
    )
    current = expect_ok(
        "metrilark",
        "SELECT checksum FROM _metrilark_ch_migrations FINAL "
        "WHERE version = {v:UInt64} AND success = 1",
        {"v": str(version)},
    ).strip()
    assert current == "0" * 96, current

    binary = ROOT / "target/debug/metrilark"
    env = dict(ENV)
    env["METRILARK__CLICKHOUSE__PASSWORD"] = PASSWORDS["metrilark"]
    env["METRILARK__CLICKHOUSE__USER"] = "metrilark"
    env["METRILARK__CLICKHOUSE__DATABASE"] = DB
    env["METRILARK__CLICKHOUSE__URL"] = URL
    result = subprocess.run(
        [str(binary), "migrate-clickhouse"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert result.returncode != 0, (result.stdout, result.stderr)
    combined = (result.stdout + result.stderr).lower()
    assert "clickhouse_migration_checksum_mismatch" in combined, (result.stdout, result.stderr)

    expect_ok(
        "metrilark",
        "INSERT INTO _metrilark_ch_migrations "
        "(version, name, checksum, applied_at, success) "
        "SELECT version, name, {good:String}, now64(3), 1 "
        "FROM _metrilark_ch_migrations FINAL "
        "WHERE version = {v:UInt64} AND success = 1",
        {"good": good, "v": str(version)},
    )
    current = expect_ok(
        "metrilark",
        "SELECT checksum FROM _metrilark_ch_migrations FINAL "
        "WHERE version = {v:UInt64} AND success = 1",
        {"v": str(version)},
    ).strip()
    assert current == good, current
    result = subprocess.run(
        [str(binary), "migrate-clickhouse"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert result.returncode == 0, (result.stdout, result.stderr)
    print("clickhouse-migrations: checksum_mismatch live PASS")


# 4-07 S20 (ADR-0006, «Дополнение 3-10 S10c»): the columns of system.part_log
# query_ro and maint may read for the staging raw floor, and nothing else.
PART_LOG_COLUMNS = "database, table, event_type, merge_reason, partition_id, event_time"
STAGING_FLOOR_COLUMNS = [
    ("floor_date", "Date"),
    ("observed_at", "DateTime('UTC')"),
    ("unknown_since", "Nullable(DateTime('UTC'))"),
]
# Appends nothing (WHERE 0) and needs INSERT alone: no floor reaches a shared server.
EMPTY_FLOOR_INSERT = (
    "INSERT INTO staging_raw_floor (floor_date, observed_at) "
    "SELECT toDate(0), toDateTime(0) WHERE 0"
)


def ensure_part_log() -> None:
    """system.part_log appears at its first flush; a scratch part makes one."""
    probe = "build_tmp.part_log_probe"
    expect_ok("metrilark", f"CREATE TABLE IF NOT EXISTS {probe} (x UInt8) ENGINE = MergeTree ORDER BY x")
    try:
        expect_ok("metrilark", f"INSERT INTO {probe} VALUES (1)")
        expect_ok("metrilark", "SYSTEM FLUSH LOGS")
    finally:
        expect_ok("metrilark", f"DROP TABLE IF EXISTS {probe} SYNC")


def check_staging_floor_catalog() -> None:
    ensure_part_log()
    engine = expect_ok(
        "metrilark",
        "SELECT engine_full FROM system.tables WHERE database = 'system' AND name = 'part_log'",
    ).strip()
    days = re.search(r"toIntervalDay\((\d+)\)", engine)
    assert days and int(days.group(1)) >= 30, ("part_log must keep >= 30 days", engine)
    columns = parse_tsv_rows(
        expect_ok(
            "metrilark",
            "SELECT name, type FROM system.columns WHERE database = currentDatabase() "
            "AND table = 'staging_raw_floor' ORDER BY position",
        )
    )
    assert columns == STAGING_FLOOR_COLUMNS, columns
    table_engine = expect_ok(
        "metrilark",
        "SELECT engine FROM system.tables WHERE database = currentDatabase() AND name = 'staging_raw_floor'",
    ).strip()
    assert table_engine == "MergeTree", table_engine
    print("clickhouse-catalog: part_log >= 30 days, staging_raw_floor shape PASS")


def check_staging_floor_acl() -> None:
    for role in ("query_ro", "maint"):
        expect_ok(role, f"SELECT {PART_LOG_COLUMNS} FROM system.part_log LIMIT 0")
        expect_denied(role, "SELECT rows FROM system.part_log LIMIT 0")
        expect_denied(role, "SELECT query_id FROM system.part_log LIMIT 0")
    expect_ok("query_ro", "SELECT count() FROM staging_raw_floor")
    expect_denied("query_ro", EMPTY_FLOOR_INSERT)
    expect_ok("maint", EMPTY_FLOOR_INSERT)
    expect_denied("maint", "SELECT count() FROM staging_raw_floor")
    for role in ("worker", "builder", "reprocess"):
        expect_denied(role, f"SELECT {PART_LOG_COLUMNS} FROM system.part_log LIMIT 0")
        expect_denied(role, "SELECT count() FROM staging_raw_floor")
        expect_denied(role, EMPTY_FLOOR_INSERT)
    print("clickhouse-acl: staging floor — part_log columns and staging_raw_floor for query_ro/maint only PASS")


def check_acl() -> None:
    expect_ok("worker", "SELECT count() FROM ingest_checkpoint")
    expect_ok("worker", "SELECT max(mapping_v) FROM events_raw")
    expect_ok("worker", "SELECT max(mapping_v) FROM quarantine")
    expect_denied("worker", "ALTER TABLE events_raw DELETE WHERE 1")
    expect_denied("worker", "SELECT count() FROM visits")

    for table in ("visits", "agg_15m", "agg_dim_daily", "diag_daily", "agg_day", "diag_purge"):
        expect_ok("builder", f"SELECT count() FROM {table}")
    # ALTER DELETE / DELETE IN PARTITION only on rebuildable aggregates (REPLACE).
    # Raw, staging, quarantine and service tables stay denied (ADR-0006 Дополнение 3-01).
    no_builder_delete = (
        "events_raw",
        "events_raw_staging",
        "quarantine",
        "dirty_days",
        "ingest_checkpoint",
        "diag_purge",
    )
    for table in no_builder_delete:
        expect_denied("builder", f"ALTER TABLE {table} DELETE WHERE 1")
        expect_denied(
            "builder",
            f"ALTER TABLE {table} DELETE IN PARTITION tuple(toDate('2099-01-01')) WHERE 1",
        )
    expect_denied("builder", "INSERT INTO events_raw SELECT * FROM events_raw LIMIT 0")
    # Lightweight DELETE FROM is profile-disabled even where ALTER DELETE is granted.
    expect_builder_lightweight_delete_denied()
    lw = expect_ok(
        "builder",
        "SELECT value FROM system.settings WHERE name = 'enable_lightweight_delete'",
    ).strip()
    assert lw in ("0", "false"), lw
    check_builder_replace_partition()

    expect_ok("query_ro", "SELECT count() FROM events_raw")
    expect_ok("query_ro", "SELECT count() FROM quarantine")
    expect_denied("query_ro", "SELECT payload FROM quarantine")
    expect_denied("query_ro", "INSERT INTO dirty_days SELECT * FROM dirty_days LIMIT 0")
    profile = expect_ok(
        "query_ro",
        "SELECT value FROM system.settings WHERE name = 'readonly'",
    ).strip()
    assert profile == "2", profile
    cache = expect_ok(
        "query_ro",
        "SELECT value FROM system.settings WHERE name = 'use_query_cache'",
    ).strip()
    assert cache == "0", cache

    verifying = [
        "events_raw",
        "events_raw_staging",
        "visits",
        "agg_day",
        "agg_15m",
        "agg_dim_daily",
        "diag_daily",
        "diag_purge",
        "dirty_days",
        "quarantine",
    ]
    for table in verifying:
        expect_ok("maint", f"SELECT count() FROM {table}")
    expect_ok("maint", "SELECT count() FROM quarantine WHERE length(payload) >= 0")
    expect_ok("maint", "SELECT count() FROM system.mutations")
    expect_ok("maint", "SELECT count() FROM system.parts")
    # 4-06 S16 (A-10): detached parts for verifying; the worker's zombie
    # INSERTs are found and killed before a mutation (ADR-0007 п. 5).
    expect_ok("maint", "SELECT count() FROM system.detached_parts")
    expect_ok("maint", "SELECT count() FROM system.processes")
    expect_ok("maint", "KILL QUERY WHERE query_id = 'metrilark-none' SYNC")
    expect_ok("maint", "KILL MUTATION WHERE mutation_id = 'metrilark-none' SYNC")
    for role in ("worker", "builder", "query_ro"):
        expect_denied(role, "SELECT count() FROM system.processes")
        expect_denied(role, "KILL QUERY WHERE query_id = 'metrilark-none' SYNC")
        expect_denied(role, "KILL MUTATION WHERE mutation_id = 'metrilark-none' SYNC")
    expect_denied("maint", "INSERT INTO events_raw SELECT * FROM events_raw LIMIT 0")

    expect_ok("reprocess", "SELECT count() FROM quarantine WHERE length(payload) >= 0")
    expect_denied("reprocess", "SELECT count() FROM visits")
    expect_denied("reprocess", "ALTER TABLE events_raw DELETE WHERE 1")

    expect_ok("backup", "SELECT count() FROM events_raw")
    expect_denied("backup", "ALTER TABLE events_raw DELETE WHERE 1")

    for password in ("", "wrong", "metrilark-default-disabled"):
        try:
            query = {"database": DB, "user": "default", "password": password}
            request = urllib.request.Request(
                URL + "/?" + urllib.parse.urlencode(query), data=b"SELECT 1", method="POST"
            )
            with urllib.request.urlopen(request, timeout=10):
                raise AssertionError(f"default user must be denied (password={password!r})")
        except AssertionError:
            raise
        except Exception as error:
            text = str(error).lower()
            assert any(
                token in text
                for token in (
                    "default",
                    "auth",
                    "password",
                    "http error",
                    "403",
                    "516",
                    "code:",
                    "network",
                    "address",
                )
            ), error

    print("clickhouse-acl: own work allowed / foreign denied PASS")


def main() -> int:
    ensure_clickhouse()
    migrate_twice()
    check_ledger()
    check_migration_checksum_mismatch()
    check_catalog()
    check_staging_floor_catalog()
    check_acl()
    check_staging_floor_acl()
    print("clickhouse-schema: all PASS")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:
        print(f"clickhouse-schema: FAILED: {error}", file=sys.stderr)
        raise
