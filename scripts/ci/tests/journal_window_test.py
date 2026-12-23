#!/usr/bin/env python3
"""Offline window-in-quota-rows migration/ACL/SQL regressions (2-38, no PostgreSQL)."""
from __future__ import annotations

import hashlib
import json
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SCRIPTS = ROOT / "scripts/ci"
sys.path.insert(0, str(SCRIPTS))
import journal_acl as acl

MIGRATION = ROOT / "migrations/journal/202612030001_journal_quota_window"
PUBLISH = ROOT / "crates/ingestion/src/budget_sampler/quota.rs"
READER = ROOT / "crates/ingestion/src/journal_pg/sql.rs"
MIRROR = ROOT / "crates/ingestion/src/budget_sampler/mirror_rows.rs"
SAMPLER = ROOT / "crates/ingestion/src/budget_sampler"


class Domain:
    """The two window probes of journal_acl.check_window_domain."""

    def __init__(self, altered: str = "") -> None:
        self.altered = altered

    def run(self, sql: str) -> str:
        if "pg_attribute" in sql:
            return "0" if self.altered == "column" else "1"
        return "t\ttrue" if self.altered == "constraint" else "t\t" + acl.WINDOW_CHECK


class WindowMigrationTests(unittest.TestCase):
    def test_migration_adds_one_nullable_column_both_ways_checked_and_reversible(self) -> None:
        up = MIGRATION.with_suffix(".up.sql").read_text()
        down = MIGRATION.with_suffix(".down.sql").read_text()
        self.assertEqual(re.findall(r"ADD COLUMN (\w+)", up), ["window_start"])
        self.assertIn("window_start timestamptz", up)
        body = re.sub(r"--[^\n]*", "", up)
        self.assertNotRegex(body, r"\b(?:GRANT|REVOKE|DEFAULT)\b")
        # Nullable: the next sampler cycle fills it, the CHECK keeps it honest.
        self.assertNotIn("SET NOT NULL", body)
        # Both directions in one constraint: only a quota row carries a window,
        # and every quota row carries one.
        self.assertIn("CHECK ((scope = 'quota') = (window_start IS NOT NULL))", up)
        # The rows of 2-03 name no window, so they cannot survive the check.
        self.assertIn("DELETE FROM journal.budget_snapshot WHERE scope = 'quota';", up)
        self.assertLess(up.index("DELETE FROM"), up.index("ADD CONSTRAINT"))
        self.assertIn("DROP CONSTRAINT budget_snapshot_window_start_scope_check", down)
        self.assertIn("DROP COLUMN window_start", down)
        for source in (up, down):
            self.assertIn("SET LOCAL ROLE journal_owner;", source)
            self.assertIn("SET LOCAL lock_timeout = '1s';", source)
            self.assertTrue(source.rstrip().endswith("RESET ROLE;"))

    def test_manifest_carries_the_new_column(self) -> None:
        manifest = json.loads((ROOT / "migrations/journal/schema_manifest.json").read_text())
        columns = manifest["tables"]["budget_snapshot"]["columns"]
        self.assertEqual(columns["window_start"], {"type": "timestamp with time zone"})

    def test_exact_domain_detects_a_weakened_check_or_a_guessed_default(self) -> None:
        acl.check_window_domain(Domain())
        for name in ("constraint", "column"):
            with self.subTest(name=name), self.assertRaises(AssertionError):
                acl.check_window_domain(Domain(name))

    def test_dropping_the_check_is_a_registered_red_control(self) -> None:
        schema = (SCRIPTS / "journal_schema.py").read_text()
        self.assertIn('("window_scope", "ALTER TABLE journal.budget_snapshot '
                      'DROP CONSTRAINT budget_snapshot_window_start_scope_check"', schema)
        self.assertEqual(schema.count("journal_window_test.py"), 2,
                         "this offline set runs and compiles inside journal-schema")


class WindowSqlTests(unittest.TestCase):
    def publish(self) -> str:
        queries = re.findall(r'sqlx::query\("([^"\n]+)"\)', PUBLISH.read_text())
        return next(query for query in queries if "INSERT INTO journal.budget_snapshot" in query)

    def registered_publish(self) -> list[str]:
        policy = json.loads((SCRIPTS / "journal_policy.json").read_text())
        return [sql for path, sql in policy["sampler_queries"]
                if path.endswith("budget_sampler/quota.rs") and "INSERT INTO journal.budget_snapshot" in sql]

    def test_publication_stamps_the_window_it_summed_and_refreshes_it_on_conflict(self) -> None:
        sql = self.publish()
        # The counts CTE sums from w.start_at, so w.start_at is the window of
        # the published row; anything else would label a count with a window
        # it was not summed over.
        self.assertIn("q.hour_utc >= w.start_at", sql)
        self.assertIn("bill_class, window_count, window_start, unprocessed_bytes", sql)
        self.assertIn("COALESCE(q.count, 0), w.start_at, g.unprocessed_bytes", sql)
        self.assertIn("window_count = EXCLUDED.window_count, window_start = EXCLUDED.window_start", sql)
        # One row per cell: the sampler has no DELETE here, so the window must
        # not enter the conflict target.
        self.assertIn("ON CONFLICT (scope, organization_id, env_kind, source_class, bill_class)", sql)
        self.assertNotIn("window_start)", sql.split("ON CONFLICT", 1)[1].split("DO UPDATE", 1)[0])

    def test_a_window_that_ended_is_still_published_with_its_own_sum(self) -> None:
        sql = self.publish()
        # The bridge of 2-38: the gate asks only that the window started before
        # this publication, so the one that ended while the CP read is behind
        # keeps its own grid instead of leaving admission an unknown count.
        windows = sql.split("WITH windows AS MATERIALIZED (", 1)[1].split("), counts AS", 1)[0]
        gate = windows.split(" WHERE ", 1)[1]
        self.assertIn("w.start_at <= g.written_at", gate)
        self.assertNotIn("w.end_at", gate, "an ended window is published too")
        # Its sum stops at its own end: the hours of the next window are not its.
        counts = sql.split("counts AS MATERIALIZED (", 1)[1].split(") INSERT INTO", 1)[0]
        self.assertIn("q.hour_utc >= w.start_at", counts)
        self.assertIn("q.hour_utc < w.end_at", counts)
        # Retention stays with the active window: it is driven by `retention`,
        # which answers None once the window ended.
        rust = PUBLISH.read_text()
        self.assertIn("window.published(delta.observed_at).is_some()", rust)
        self.assertIn("if let (Some(before), Some(end)) = (window.retention(now), window.end)", rust)
        predicate = (SAMPLER / "quota_windows.rs").read_text()
        body = predicate.split("fn published(", 1)[1].split("\n    }", 1)[0]
        self.assertIn("start <= now && start < end", body)
        self.assertNotIn("now < end", body)

    def test_the_mirror_sees_the_windows_this_publication_wrote(self) -> None:
        mirror = next(query for query in re.findall(r'sqlx::query\("([^"\n]+)"\)', MIRROR.read_text())
                      if query.startswith("WITH windows AS MATERIALIZED"))
        windows = mirror.split("WITH windows AS MATERIALIZED (", 1)[1].split("), grids AS", 1)[0]
        gate = windows.split(" WHERE ", 1)[1]
        self.assertIn("w.start_at<=g.written_at", gate)
        self.assertNotIn("w.end_at", gate, "same gate as the publication")
        # The grid it labels must be the grid that window published, and the
        # project sums must stop where the published count stops.
        grids = mirror.split("grids AS MATERIALIZED (", 1)[1].split("), projects AS", 1)[0]
        self.assertIn("q.window_start=w.start_at", grids)
        projects = mirror.split("projects AS (", 1)[1].split(") SELECT", 1)[0]
        self.assertIn("q.hour_utc<w.end_at", projects)
        evidence = (SAMPLER / "quota_cache.rs").read_text()
        self.assertIn("window.published(wall).is_some()", evidence)

    def test_reader_transfers_the_window_with_the_count(self) -> None:
        rust = READER.read_text()
        query = next(query for query in re.findall(r'sqlx::query\("([^"\n]+)"\)', rust)
                     if query.startswith("SELECT b.scope,"))
        self.assertIn("b.window_count, b.window_start,", query)
        # The window joins the all-or-nothing group: a count without a window
        # is a protocol error, never a count placed in the current window.
        group = rust.split("fn quota_row(", 1)[1].split("}\n", 1)[0]
        self.assertIn("Some(window_count),\n        Some(window_start),", group)

    def test_registries_hold_the_changed_statements(self) -> None:
        policy = json.loads((SCRIPTS / "journal_policy.json").read_text())
        self.assertEqual(self.registered_publish(), [self.publish()])
        writer = [sql for _, sql in policy["writer_queries"] if sql.startswith("SELECT b.scope,")]
        self.assertEqual(len(writer), 1)
        self.assertIn("b.window_count, b.window_start,", writer[0])


class LegacyWindowTests(unittest.TestCase):
    """N-1 sampler inserts omit window_start; only that role gets a stamp."""

    def test_trigger_stamps_only_a_null_quota_window_for_the_sampler(self) -> None:
        migration = ROOT / "migrations/journal/202612040001_journal_quota_window_legacy"
        up = migration.with_suffix(".up.sql").read_text()
        down = migration.with_suffix(".down.sql").read_text()
        body = acl.migration_function_bodies()["budget_snapshot_legacy_window"]
        self.assertIn("session_user", body)
        self.assertIn("'budget_sampler'", body)
        self.assertIn("NEW.scope", body)
        self.assertIn("'quota'", body)
        self.assertIn("NEW.window_start IS NULL", body)
        self.assertIn("NEW.window_start := NEW.written_at", body)
        self.assertIn("BEFORE INSERT OR UPDATE ON journal.budget_snapshot", up)
        self.assertIn("EXECUTE FUNCTION journal.budget_snapshot_legacy_window()", up)
        self.assertLess(down.index("DROP TRIGGER"), down.index("DROP FUNCTION"))
        policy = json.loads((SCRIPTS / "journal_policy.json").read_text())
        entry = next(item for item in policy["functions"] if item["name"] == "budget_snapshot_legacy_window")
        self.assertEqual(entry["body_sha256"], hashlib.sha256(body.encode()).hexdigest())
        self.assertFalse(entry["security_definer"])
        self.assertEqual(entry["acl"], "{journal_owner=X/journal_owner,budget_sampler=X/journal_owner}")


if __name__ == "__main__":
    unittest.main()
