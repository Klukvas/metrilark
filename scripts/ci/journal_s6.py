"""2-01 S6 SQL-level checks on real journal PostgreSQL (registered in journal_schema.py).

key_stats()/db_size() on real key leaves under the actual budget_sampler LOGIN,
the actual-session allowlist matrix of budget_sampler, and a down/up roundtrip
of migration 202611172001. Every check runs in a disposable clone; the Rust
sampler loop and the E6 integration tests are a later stage.
"""
from __future__ import annotations

import json
import re
import subprocess
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
MIGRATION = ROOT / "migrations/journal/202611172001_journal_budget_sampler"
ROW_SECURITY = ROOT / "migrations/journal/202611250001_journal_definer_row_security"
SAMPLER = "budget_sampler"
H0 = "2026-03-01 10:00:00+00"
ORG_A = "70000000-0000-4000-8000-00000000000a"
ORG_B = "70000000-0000-4000-8000-00000000000b"
SECRET = "S6SECRET"
TAG = "c0ffee" * 5 + "c0"
# (leaf, parent, kind, lower bound offset in hours or None for DEFAULT)
LEAVES = (
    ("s6_ek_0", "dedup_event_key", 1, 0),
    ("s6_ek_1", "dedup_event_key", 1, 1),
    ("s6_ek_2", "dedup_event_key", 1, 2),
    ("s6_bk_0", "dedup_business_key", 2, 0),
    ("s6_bk_1", "dedup_business_key", 2, 1),
    ("s6_bk_default", "dedup_business_key", 2, None),
)
# (kind, hour offset, organization, rows); hour 5 lands in the DEFAULT leaf.
ROWS = ((1, 0, ORG_A, 3), (1, 0, ORG_B, 2), (1, 1, ORG_A, 4), (2, 0, ORG_A, 2), (2, 1, ORG_B, 1), (2, 5, ORG_A, 1))
INVALID_INTERVALS = (
    ("NULL", "'2026-03-01 11:00+00'"),
    ("'2026-03-01 10:00+00'", "NULL"),
    ("'2026-03-01 10:30+00'", "'2026-03-01 11:00+00'"),
    ("'2026-03-01 10:00+00'", "'2026-03-01 11:00:01+00'"),
    ("'2026-03-01 10:00+00'", "'2026-03-01 13:00+00'"),
    ("'2026-03-01 11:00+00'", "'2026-03-01 10:00+00'"),
    ("'2026-03-01 10:00+00'", "'2026-03-01 10:00+00'"),
    ("'-infinity'", "'2026-03-01 10:00+00'"),
    ("'2026-03-01 15:00+05:30'", "'2026-03-01 16:00+05:30'"),
)
FOREIGN_ROLES = ("ingest_writer", "journal_guard")


def hour(offset: int) -> str:
    return f"('{H0}'::timestamptz + interval '{offset} hours')"


def outcome(pg: Any, role: str, sql: str) -> tuple[int, str]:
    """Run as an actual LOGIN; return (exit code, stderr) without asserting."""
    result = subprocess.run(pg.cluster.command(role, pg.name), input=sql, text=True, capture_output=True, timeout=35)
    return result.returncode, result.stderr


def leaves(pg: Any) -> None:
    for name, parent, _, offset in LEAVES:
        bound = "DEFAULT" if offset is None else f"FOR VALUES FROM {hour(offset)} TO {hour(offset + 1)}"
        pg.run(f"CREATE TABLE journal.{name} PARTITION OF journal.{parent} {bound} "
               "WITH (autovacuum_enabled = false, toast.autovacuum_enabled = false); "
               f"ALTER TABLE journal.{name} OWNER TO journal_maint")
        sensitive = ("event_id", "fp_tag") if parent == "dedup_event_key" else ("name", "bk_tag", "original_event_id")
        pg.run("; ".join(f"ALTER TABLE journal.{name} ALTER COLUMN {column} SET STATISTICS 0" for column in sensitive))
    for kind, offset, organization, count in ROWS:
        at = f"{hour(offset)} + g * interval '1 second'"
        if kind == 1:
            pg.run("INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) "
                   f"SELECT gen_random_uuid(), 1, '{SECRET}-event-' || lpad(g::text, 8, '0') || '{offset}', {at}, '{organization}', decode('{TAG}', 'hex'), 1, 1, 1 "
                   f"FROM generate_series(1, {count}) g")
        else:
            pg.run("INSERT INTO journal.dedup_business_key (environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id) "
                   f"SELECT gen_random_uuid(), '{SECRET}-name', decode('{TAG}', 'hex'), 1, {at}, '{organization}', '{SECRET}-original-' || g "
                   f"FROM generate_series(1, {count}) g")


def key_stats(pg: Any) -> int:
    """Leaf rows by bound, exact sizes, interval counts, no key values, 22023, foreign EXECUTE."""
    leaves(pg)
    expected = sorted([str(kind), "" if offset is None else pg.run(f"SELECT {hour(offset)}"),
                       pg.run(f"SELECT pg_total_relation_size('journal.{name}'::regclass)")]
                      for name, _, kind, offset in LEAVES)
    actual = sorted(row.split("\t") for row in pg.run(
        "SELECT kind, COALESCE(hour_utc::text, ''), total_bytes FROM journal.key_stats() ORDER BY 1, 2, 3", SAMPLER).splitlines())
    assert actual == expected, f"key_stats leaf rows by bound: {actual} != {expected}"
    assert len(actual) == len(LEAVES), actual
    # No key rows without an interval: organization/keys stay NULL on leaf rows.
    assert pg.run("SELECT count(*) FROM journal.key_stats() WHERE organization_id IS NOT NULL OR keys IS NOT NULL OR total_bytes IS NULL", SAMPLER) == "0"
    names = ",".join(f"'journal.{name}'" for name, *_ in LEAVES)
    total = pg.run(f"SELECT sum(pg_total_relation_size(x::regclass)) FROM unnest(ARRAY[{names}]) x")
    assert pg.run("SELECT sum(total_bytes) FROM journal.key_stats()", SAMPLER) == total, "sum total_bytes = sum pg_total_relation_size"
    # Session TimeZone/DateStyle do not change the bound parsing or the UTC hours.
    # key_stats pins UTC and ISO/MDY, so another zone and DateStyle stay on the
    # same UTC hours. POSIX and IST are not valid TimeZone values.
    plain = pg.run("SELECT kind, COALESCE(extract(epoch FROM hour_utc)::bigint::text, ''), total_bytes FROM journal.key_stats() ORDER BY 1, 2, 3", SAMPLER)
    for zone, style in (("Asia/Kolkata", "SQL, DMY"), ("America/New_York", "ISO, YMD"), ("Europe/Paris", "Postgres, DMY")):
        shifted = pg.run(f"SET TimeZone = '{zone}'; SET DateStyle = '{style}'; "
                         "SELECT kind, COALESCE(extract(epoch FROM hour_utc)::bigint::text, ''), total_bytes FROM journal.key_stats() ORDER BY 1, 2, 3", SAMPLER)
        assert shifted.splitlines()[-len(LEAVES):] == plain.splitlines(), (zone, style, shifted, plain)
    interval = f"journal.key_stats({hour(0)}, {hour(2)})"
    counted = sorted(row.split("\t") for row in pg.run(
        f"SELECT kind, extract(epoch FROM hour_utc)::bigint, organization_id, keys FROM {interval} WHERE total_bytes IS NULL", SAMPLER).splitlines())
    wanted = sorted([str(kind), pg.run(f"SELECT extract(epoch FROM {hour(offset)})::bigint"), organization, str(count)]
                    for kind, offset, organization, count in ROWS if offset < 2)
    assert counted == wanted, f"key_stats interval counts: {counted} != {wanted}"
    dump = pg.run(f"SELECT json_agg(s) FROM {interval} s", SAMPLER) + pg.run("SELECT json_agg(s) FROM journal.key_stats() s", SAMPLER)
    assert SECRET not in dump and TAG not in dump.lower(), "key_stats returns no key values"
    assert set(json.loads(pg.run(f"SELECT json_agg(s) FROM {interval} s", SAMPLER))[0]) == {"kind", "hour_utc", "organization_id", "keys", "total_bytes"}
    for low, high in INVALID_INTERVALS:
        code, error = outcome(pg, SAMPLER, f"\\set VERBOSITY verbose\nSELECT * FROM journal.key_stats({low}::timestamptz, {high}::timestamptz)")
        assert code != 0 and re.search(r"^ERROR:\s+22023:", error, re.M), (low, high, error)
    for role in FOREIGN_ROLES:
        for call in ("journal.key_stats()", "journal.db_size()"):
            code, error = outcome(pg, role, f"SELECT * FROM {call}")
            assert code != 0 and "permission denied for function" in error, (role, call, error)
    return len(LEAVES)


def db_size(pg: Any) -> None:
    sampled = pg.run("SELECT database_bytes, wal_bytes FROM journal.db_size()", SAMPLER).split("\t")
    assert all(int(value) > 0 for value in sampled), sampled
    # Independent superuser reading in one statement.
    assert pg.run("SELECT d.database_bytes = pg_database_size(current_database()) AND d.wal_bytes = (SELECT sum(size) FROM pg_ls_waldir()) "
                  "AND d.wal_bytes % pg_size_bytes(current_setting('wal_segment_size')) = 0 FROM journal.db_size() d") == "t"
    # The volume figures come only through the SD helper.
    code, error = outcome(pg, SAMPLER, "SELECT count(*) FROM pg_ls_waldir()")
    assert code != 0 and "permission denied for function pg_ls_waldir" in error, error


def statements(table: str, columns: list[str], right: str) -> str:
    return {
        "SELECT": f"SELECT * FROM journal.{table} LIMIT 0",
        "INSERT": f"INSERT INTO journal.{table} DEFAULT VALUES",
        "UPDATE": f'UPDATE journal.{table} SET "{columns[-1]}" = NULL WHERE false',
        "DELETE": f"DELETE FROM journal.{table} WHERE false",
        "TRUNCATE": f"TRUNCATE journal.{table}",
    }[right]


def denied(pg: Any, sql: str) -> bool:
    code, error = outcome(pg, SAMPLER, f"BEGIN; {sql}; ROLLBACK")
    assert code == 0 or "ERROR" in error, error
    return code != 0 and "permission denied" in error


def sessions(pg: Any, policy: dict[str, Any]) -> tuple[int, int]:
    """Every table right and every granted/denied column of the actual LOGIN."""
    assert pg.run("SELECT session_user, current_setting('synchronous_commit')", SAMPLER) == f"{SAMPLER}\tlocal"
    granted = policy["table_grants"][SAMPLER]
    allowed = refused = 0
    for table in sorted(policy["tables"]):
        columns = pg.run(f"SELECT attname FROM pg_attribute WHERE attrelid = 'journal.{table}'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum").splitlines()
        for right in ("SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"):
            expected = right in granted.get(table, [])
            assert denied(pg, statements(table, columns, right)) != expected, (table, right, expected)
            allowed, refused = allowed + expected, refused + (not expected)
        for column in columns:
            readable = "SELECT" in granted.get(table, []) or column in policy["column_grants"][SAMPLER].get(table, {}).get("SELECT", [])
            assert denied(pg, f'SELECT "{column}" FROM journal.{table} LIMIT 0') != readable, (table, column, readable)
            allowed, refused = allowed + readable, refused + (not readable)
    for sql in ("SELECT nextval('journal.event_seq')", "SET ROLE journal_owner", "CREATE TEMP TABLE s6_escape (x integer)",
                "CREATE TABLE journal.s6_escape (x integer)", "SELECT * FROM journal.quota_usage_hourly(now(), now())",
                "SELECT journal.standby_flush_lsn()", "SELECT * FROM pg_catalog.pg_ls_waldir()"):
        assert denied(pg, sql), sql
        refused += 1
    return allowed, refused


def run_file(pg: Any, path: Path) -> None:
    pg.run("BEGIN;\n" + path.read_text() + "\nCOMMIT;")


def down_up(pg: Any, acl: Any) -> None:
    """The down migration removes exactly the S6 objects; up restores the exact policy.

    The 2-31 migration that sets row_security on every definer routine names
    the two S6 routines, so it goes down first and up last, in the order of a
    real rollback: S6 alone would bring them back without the setting.
    """
    run_file(pg, ROW_SECURITY.with_suffix(".down.sql"))
    run_file(pg, MIGRATION.with_suffix(".down.sql"))
    try:
        assert pg.run(f"SELECT rolcanlogin FROM pg_roles WHERE rolname = '{SAMPLER}'") == "f"
        assert pg.run("SELECT count(*) FROM pg_proc WHERE pronamespace = 'journal'::regnamespace AND proname IN ('key_stats', 'db_size')") == "0"
        assert pg.run(f"SELECT has_database_privilege('{SAMPLER}', current_database(), 'CONNECT') OR has_schema_privilege('{SAMPLER}', 'journal', 'USAGE')") == "f"
        rights = pg.run(f"SELECT count(*) FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid CROSS JOIN unnest(ARRAY['SELECT','INSERT','UPDATE']) p "
                        f"WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind IN ('r','p') AND a.attnum > 0 "
                        f"AND (has_column_privilege('{SAMPLER}', c.oid, a.attnum, p) OR (c.relname LIKE 'dedup_%' AND has_column_privilege('journal_owner', c.oid, a.attnum, 'SELECT')))")
        assert rights == "0", f"down left S6 column/table rights: {rights}"
        assert pg.run(f"SELECT count(*) FROM pg_class c WHERE c.relnamespace = 'journal'::regnamespace AND c.relkind IN ('r','p') AND has_table_privilege('{SAMPLER}', c.oid, 'DELETE')") == "0"
    finally:
        run_file(pg, MIGRATION.with_suffix(".up.sql"))
        run_file(pg, ROW_SECURITY.with_suffix(".up.sql"))
    acl.check(pg)


def run(source: Any, acl: Any) -> str:
    policy = acl.load()
    roundtrip = source.clone("journal_s6_down_up")
    down_up(roundtrip, acl)
    clone = source.clone("journal_s6_runtime")
    allowed, refused = sessions(clone, policy)
    leaf_count = key_stats(clone)
    db_size(clone)
    summary = (f"journal-s6: down/up exact; budget_sampler actual LOGIN {allowed} allowed/{refused} denied; key_stats {leaf_count} leaves by bound "
               f"(sizes = pg_total_relation_size), interval counts, no key values, {len(INVALID_INTERVALS)} x 22023, "
               f"{2 * len(FOREIGN_ROLES)} foreign EXECUTE denied; db_size = database + pg_wal PASS")
    print(summary, flush=True)
    return summary
