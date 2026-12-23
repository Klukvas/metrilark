"""Offline regressions for ClickHouse migration scripts and ACL expectations (3-01)."""
from __future__ import annotations

import ast
import hashlib
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
MIGRATIONS = ROOT / "migrations" / "clickhouse"
USERS = ROOT / "config" / "clickhouse" / "users.xml"
SERVER = ROOT / "config" / "clickhouse" / "server.xml"
SCHEMA_PY = ROOT / "scripts" / "ci" / "clickhouse_schema.py"


def expected_tables_from_schema_py() -> dict[str, dict[str, str]]:
    """Read EXPECTED_TABLES without executing the live module (it needs CI env)."""
    tree = ast.parse(SCHEMA_PY.read_text())
    for node in tree.body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == "EXPECTED_TABLES":
                    value = ast.literal_eval(node.value)
                    assert isinstance(value, dict)
                    return value
    raise AssertionError("EXPECTED_TABLES not found in clickhouse_schema.py")


def tsv_helpers_from_schema_py() -> dict[str, object]:
    """Compile the pure TSV helpers without importing the live module (it needs CI env)."""
    tree = ast.parse(SCHEMA_PY.read_text())
    wanted = {"_TSV_ESCAPES", "tsv_unescape", "parse_tsv_rows"}
    nodes = []
    for node in tree.body:
        name = node.name if isinstance(node, ast.FunctionDef) else None
        if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name):
            name = node.targets[0].id
        if name in wanted:
            nodes.append(node)
    scope: dict[str, object] = {"re": re}
    exec(compile(ast.Module(body=nodes, type_ignores=[]), str(SCHEMA_PY), "exec"), scope)
    return scope


def staging_floor_columns_from_schema_py() -> list[tuple[str, str]]:
    tree = ast.parse(SCHEMA_PY.read_text())
    for node in tree.body:
        if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Name):
            if node.targets[0].id == "STAGING_FLOOR_COLUMNS":
                return ast.literal_eval(node.value)
    raise AssertionError("STAGING_FLOOR_COLUMNS not found in clickhouse_schema.py")


class ClickHouseSchemaOffline(unittest.TestCase):
    def test_tsv_rows_unescape_quoted_type_parameters(self) -> None:
        # TabSeparated escapes ' as \' : the live catalog returned DateTime(\'UTC\').
        parse = tsv_helpers_from_schema_py()["parse_tsv_rows"]
        text = (
            "floor_date\tDate\n"
            "observed_at\tDateTime(\\'UTC\\')\n"
            "unknown_since\tNullable(DateTime(\\'UTC\\'))\n"
            "level\tEnum8(\\'a\\' = 1, \\'b\\' = 2)\n"
            "stamp\tDateTime64(3, \\'UTC\\')\n"
        )
        self.assertEqual(
            parse(text),
            [
                ("floor_date", "Date"),
                ("observed_at", "DateTime('UTC')"),
                ("unknown_since", "Nullable(DateTime('UTC'))"),
                ("level", "Enum8('a' = 1, 'b' = 2)"),
                ("stamp", "DateTime64(3, 'UTC')"),
            ],
        )

    def test_tsv_unescape_handles_backslash_tab_and_newline(self) -> None:
        unescape = tsv_helpers_from_schema_py()["tsv_unescape"]
        self.assertEqual(unescape("a\\\\b\\tc\\nd"), "a\\b\tc\nd")

    def test_staging_floor_expectation_is_unescaped_and_parses_from_live_shape(self) -> None:
        parse = tsv_helpers_from_schema_py()["parse_tsv_rows"]
        expected = staging_floor_columns_from_schema_py()
        live = "\n".join(f"{name}\t{kind.replace(chr(39), chr(92) + chr(39))}" for name, kind in expected)
        self.assertEqual(parse(live), expected)
        self.assertTrue(any("'UTC'" in kind and "\\" not in kind for _, kind in expected))

    def test_migration_files_exist_and_cover_required_tables(self) -> None:
        files = sorted(MIGRATIONS.glob("*.sql"))
        self.assertGreaterEqual(len(files), 2)
        body = "\n".join(path.read_text() for path in files)
        for table in (
            "events_raw",
            "events_raw_staging",
            "visits",
            "agg_day",
            "agg_15m",
            "agg_dim_daily",
            "diag_daily",
            "diag_purge",
            "dirty_days",
            "ingest_checkpoint",
            "quarantine",
            "build_tmp",
        ):
            self.assertIn(table, body)
        self.assertIn("bootstrap_bottom", body)
        self.assertIn("restored_missing", body)
        self.assertIn("generation", body)
        self.assertIn("non_replicated_deduplication_window", body)
        self.assertIn("fsync_after_insert", body)
        self.assertIn("fsync_part_directory", body)
        self.assertIn("ttl_only_drop_parts", body)
        self.assertRegex(body, r"ORDER BY\s*\(\s*stream\s*,\s*written_at\s*\)")

    def test_source_checksums_are_sha384_hex(self) -> None:
        for path in MIGRATIONS.glob("*.sql"):
            digest = hashlib.sha384(path.read_bytes()).hexdigest()
            self.assertEqual(len(digest), 96)
            self.assertTrue(re.fullmatch(r"[0-9a-f]{96}", digest))

    def test_users_xml_disables_default_and_covers_roles(self) -> None:
        text = USERS.read_text()
        # default exists (CH requires users.default) but is unreachable: no
        # committed password/preimage, networks are documentation-only.
        users_block = re.search(r"<users>([\s\S]*)</users>", text)
        self.assertIsNotNone(users_block)
        default_user = re.search(
            r"<default>([\s\S]*?)</default>", users_block.group(1)
        )
        self.assertIsNotNone(default_user)
        body = default_user.group(1)
        self.assertIn("<no_password/>", body)
        self.assertIn("192.0.2.1", body)
        self.assertIn("2001:db8::1", body)
        self.assertNotIn("password_sha256_hex", body)
        self.assertNotIn("<password>", body)
        self.assertNotIn("<access_management", text)
        for user in ("worker", "builder", "query_ro", "maint", "reprocess", "backup", "metrilark"):
            self.assertIn(f"<{user}>", text)
        self.assertIn("from_env=", text)
        self.assertIn("METRILARK_DEV_CLICKHOUSE_", text)
        self.assertIn("ALTER DELETE", text)  # maint/reprocess/builder aggregates
        # Consilium 3-01: ALTER DELETE exactly on the five rebuildable tables.
        rebuildable = (
            "visits",
            "agg_day",
            "agg_15m",
            "agg_dim_daily",
            "diag_daily",
        )
        for table in rebuildable:
            self.assertIn(f"GRANT INSERT, ALTER DELETE ON metrilark.{table}", text)
        builder_block = re.search(r"<builder>([\s\S]*?)</builder>", text)
        self.assertIsNotNone(builder_block)
        builder_grants = builder_block.group(1)
        for table in (
            "events_raw",
            "events_raw_staging",
            "quarantine",
            "dirty_days",
            "ingest_checkpoint",
            "diag_purge",
        ):
            self.assertNotRegex(
                builder_grants,
                rf"ALTER DELETE[^<]*\b{re.escape(table)}\b",
            )
        self.assertIn("enable_lightweight_delete", text)
        self.assertIn("readonly", text)
        self.assertIn("use_query_cache", text)
        self.assertIn("receive_timeout", text)
        self.assertIn("async_insert", text)

    def test_server_xml_privacy_and_budget(self) -> None:
        text = SERVER.read_text()
        self.assertIn("12884901888", text)
        self.assertIn("<text_log remove=\"1\"/>", text)
        self.assertIn("query_masking_rules", text)
        self.assertIn("<level>warning</level>", text)
        self.assertIn("finished_mutations_to_keep", text)
        self.assertIn("INTERVAL 7 DAY", text)

    def test_part_log_keeps_thirty_days_for_the_staging_floor(self) -> None:
        # 4-07 S20 (K-4): the staging raw floor reads TTL drops from part_log.
        block = re.search(r"<part_log>([\s\S]*?)</part_log>", SERVER.read_text())
        self.assertIsNotNone(block)
        ttl = re.search(r"<ttl>event_date \+ INTERVAL (\d+) DAY DELETE</ttl>", block.group(1))
        self.assertIsNotNone(ttl)
        self.assertGreaterEqual(int(ttl.group(1)), 30)
        self.assertNotIn('<part_log remove="1"/>', SERVER.read_text())

    def test_staging_floor_grants_only_for_query_ro_and_maint(self) -> None:
        text = USERS.read_text()
        users = re.search(r"<users>([\s\S]*)</users>", text).group(1)
        part_log = (
            "GRANT SELECT(database, table, event_type, merge_reason, partition_id, event_time) "
            "ON system.part_log"
        )
        blocks = {
            user: re.search(rf"<{user}>([\s\S]*?)</{user}>", users).group(1)
            for user in ("worker", "builder", "query_ro", "maint", "reprocess")
        }
        self.assertIn(part_log, blocks["query_ro"])
        self.assertIn("GRANT SELECT ON metrilark.staging_raw_floor", blocks["query_ro"])
        self.assertIn(part_log, blocks["maint"])
        self.assertIn("GRANT INSERT ON metrilark.staging_raw_floor", blocks["maint"])
        for user in ("worker", "builder", "reprocess"):
            self.assertNotIn("part_log", blocks[user])
            self.assertNotIn("staging_raw_floor", blocks[user])
        self.assertEqual(text.count("ON system.part_log"), 2)

    def test_expected_tables_match_source_ddl_order_partition_ttl(self) -> None:
        expected = expected_tables_from_schema_py()
        body = "\n".join(path.read_text() for path in sorted(MIGRATIONS.glob("*.sql")))
        self.assertEqual(
            set(expected),
            {
                "events_raw",
                "events_raw_staging",
                "visits",
                "agg_day",
                "agg_15m",
                "agg_dim_daily",
                "diag_daily",
                "diag_purge",
                "dirty_days",
                "ingest_checkpoint",
                "quarantine",
            },
        )
        for table, expect in expected.items():
            pattern = (
                rf"CREATE TABLE IF NOT EXISTS {re.escape(table)}\b([\s\S]*?)"
                r"(?=CREATE TABLE IF NOT EXISTS|\Z)"
            )
            match = re.search(pattern, body)
            self.assertIsNotNone(match, table)
            block = match.group(0)
            order_at = block.find("ORDER BY")
            self.assertNotEqual(order_at, -1, table)
            after = block[order_at + len("ORDER BY") :].lstrip()
            if after.startswith("("):
                depth = 0
                end = 0
                for index, char in enumerate(after):
                    if char == "(":
                        depth += 1
                    elif char == ")":
                        depth -= 1
                        if depth == 0:
                            end = index + 1
                            break
                order_key = after[:end]
            else:
                order_key = after.split(None, 1)[0]
            self.assertEqual(
                re.sub(r"\s+", "", order_key),
                re.sub(r"\s+", "", expect["sorting"]),
                table,
            )
            part = re.search(r"PARTITION BY\s*([^\n]+)", block)
            self.assertIsNotNone(part, table)
            self.assertEqual(
                re.sub(r"\s+", "", part.group(1).rstrip()),
                re.sub(r"\s+", "", expect["partition"]),
                table,
            )
            ttl = re.search(r"TTL\s+([^\n]+)", block)
            self.assertIsNotNone(ttl, table)
            source_ttl = re.sub(r"\s+", "", ttl.group(1).rstrip())
            catalog_ttl = re.sub(r"\s+", "", expect["ttl"])
            month = re.fullmatch(r"(.+)\+toIntervalMonth\((\d+)\)", catalog_ttl)
            day = re.fullmatch(r"(.+)\+toIntervalDay\((\d+)\)", catalog_ttl)
            if month:
                self.assertEqual(
                    source_ttl, f"{month.group(1)}+INTERVAL{month.group(2)}MONTH", table
                )
            elif day:
                self.assertEqual(
                    source_ttl, f"{day.group(1)}+INTERVAL{day.group(2)}DAY", table
                )
            else:
                self.assertEqual(source_ttl, catalog_ttl, table)
            self.assertIn(expect["engine"], block)


if __name__ == "__main__":
    unittest.main()
