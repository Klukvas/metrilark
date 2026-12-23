#!/usr/bin/env python3
"""DB-free 3-03 S1 regressions: ledger_journal allowlist, policy, migration and registration."""
from __future__ import annotations

import importlib.util
import inspect
import re
import sys
import unittest
from unittest import mock
from pathlib import Path
from types import ModuleType

SCRIPTS = Path(__file__).resolve().parents[1]
ROOT = SCRIPTS.parents[1]
MIGRATIONS = ROOT / "migrations/journal"
UP = MIGRATIONS / "202612080100_journal_ledger_journal.up.sql"
DOWN = MIGRATIONS / "202612080100_journal_ledger_journal.down.sql"
LEDGER = "ledger_journal"
HOURLY = (
    "journal.quota_usage_hourly(timestamp with time zone, timestamp with time zone, uuid)"
)
# A GRANT that can give EXECUTE on journal.quota_usage_hourly, in any spelling
# PostgreSQL accepts: case, FUNCTION/ROUTINE, quoted or unqualified names, a
# list of routines, or every routine of the journal schema at once.
HOURLY_GRANT = re.compile(
    r"\bGRANT\s+(?:EXECUTE|ALL)\b[^;]*?\bON\s+(?:"
    r"(?:FUNCTION|ROUTINE)\b[^;]*?(?:\"?journal\"?\s*\.\s*)?\"?quota_usage_hourly\"?\s*\("
    r"|ALL\s+(?:FUNCTIONS|ROUTINES)\s+IN\s+SCHEMA\s+[^;]*?\"?\bjournal\b\"?)",
    re.I | re.S,
)


def grants_hourly_execute(sql: str) -> bool:
    return HOURLY_GRANT.search(sql) is not None


EVENT_COLUMNS = [
    "txid", "seq", "accepted_at", "organization_id", "project_id", "environment_id",
    "env_kind", "source_class", "bill_class", "tariff_rules_version",
]


def load(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


acl = load("journal_acl")
schema = load("journal_schema")
ledger = load("journal_ledger")


class LedgerPolicyTests(unittest.TestCase):
    def test_allowlist_is_exactly_adr_section_twelve(self) -> None:
        policy = acl.load()
        self.assertEqual(policy["version"], "4-08-S16-journal-operator-v1")
        self.assertEqual(policy["table_grants"][LEDGER], {
            "generation_lineage": ["SELECT"],
            "journal_cursor": ["SELECT"],
            "journal_meta": ["SELECT"],
            "ledger_position": ["SELECT", "UPDATE"],
            "ledger_position_history": ["DELETE", "INSERT", "SELECT"],
            "processing_highwater": ["SELECT"],
        })
        self.assertEqual(policy["column_grants"][LEDGER], {"event": {"SELECT": EVENT_COLUMNS}})
        for key in ("login", "connect", "schema_usage"):
            self.assertIn(LEDGER, policy[key], key)
        self.assertNotIn(LEDGER, policy["future_roles"])
        self.assertFalse([row for row in policy["memberships"] if LEDGER in row[:2]])
        self.assertNotIn(LEDGER, policy["inherited_roles"])

    def test_no_payload_keys_cursor_h_or_meta_writes(self) -> None:
        tables = acl.load()["table_grants"][LEDGER]
        self.assertNotIn("event", tables)
        self.assertTrue({"UPDATE", "DELETE", "TRUNCATE", "INSERT"}.isdisjoint(tables.get("journal_cursor", [])))
        self.assertTrue({"UPDATE", "DELETE", "TRUNCATE", "INSERT"}.isdisjoint(
            tables.get("processing_highwater", [])))
        self.assertTrue({"UPDATE", "DELETE", "TRUNCATE", "INSERT"}.isdisjoint(tables.get("journal_meta", [])))
        self.assertTrue({"dedup_event_key", "dedup_business_key", "quota_usage", "durability_log",
                         "org_processed_bytes", "worker_restart"}.isdisjoint(tables))
        self.assertEqual(set(tables["ledger_position"]), {"SELECT", "UPDATE"})
        self.assertEqual(set(tables["ledger_position_history"]), {"DELETE", "INSERT", "SELECT"})
        self.assertNotIn("payload", acl.load()["column_grants"][LEDGER]["event"]["SELECT"])
        self.assertNotIn("event_id", acl.load()["column_grants"][LEDGER]["event"]["SELECT"])

    def test_hourly_execute_only_for_ledger_journal_and_failover(self) -> None:
        # 4-07 S4: failover counts restore_gap through the same provider (decision 0-27).
        entry = next(f for f in acl.load()["functions"] if f["name"] == "quota_usage_hourly")
        self.assertEqual(acl.acl_grantees(entry), [entry["owner"], LEDGER, "failover"])
        self.assertEqual(acl.RUNTIME_EXECUTE["quota_usage_hourly"], (entry["owner"], [LEDGER, "failover"]))
        self.assertEqual(entry["extra_config"][-1:], [acl.ROW_SECURITY_OFF])


class LedgerChecksTests(unittest.TestCase):
    def test_schema_registers_ledger_checks_controls_and_selftest(self) -> None:
        quick = inspect.getsource(schema.quick_cluster)
        self.assertIn('sibling("journal_ledger").run(pg, acl)', quick)
        self.assertIn('sibling("journal_ledger").run_cycle_live(pg)', inspect.getsource(schema.quick_suites))
        self.assertIn("tests/journal_ledger_test.py", inspect.getsource(schema.selftests))
        controls = inspect.getsource(schema.negative_controls)
        for name in ("ledger_revoke_hourly", "ledger_nologin", "ledger_payload", "ledger_cursor_update",
                     "login_row_security_ledger"):
            self.assertIn(f'"{name}"', controls)
        missing = controls.split("missing_failures", 1)[1].split("}", 1)[0]
        for name in ("ledger_revoke_hourly", "ledger_nologin"):
            self.assertIn(f'"{name}"', missing)
        self.assertEqual(schema.red_controls(), 150)

    def test_runtime_checks_cover_login_matrix_and_foreign_execute(self) -> None:
        source = inspect.getsource(ledger.sessions)
        for needle in ("permission denied", "quota_usage_hourly", "payload", "CREATE TEMP TABLE",
                       "nextval('journal.event_seq')", "FOREIGN_ROLES"):
            self.assertIn(needle, source)
        self.assertIn("acl.check(pg)", inspect.getsource(ledger.down_up))

    def test_down_up_asks_postgres_only_valid_privilege_types(self) -> None:
        # has_column_privilege rejects DELETE ("unrecognized privilege type"),
        # which stopped journal-live; the granted DELETE is checked per table.
        queries: list[str] = []

        class Recorder:
            def run(self, sql: str, *_: object) -> str:
                queries.append(sql)
                return "0" if "count(*)" in sql else "f" if "rolcanlogin" in sql or "has_database" in sql else ""

        class Acl:
            def check(self, _: object) -> None:
                pass

        ledger.down_up(Recorder(), Acl())
        column = [sql for sql in queries if "has_column_privilege" in sql]
        self.assertEqual(len(column), 1)
        privileges = set(re.findall(r"'([A-Z]+)'", column[0].split("ARRAY[", 1)[1].split("]", 1)[0]))
        self.assertLessEqual(privileges, {"SELECT", "INSERT", "UPDATE", "REFERENCES"})
        self.assertTrue(any("has_table_privilege" in sql and "'DELETE'" in sql for sql in queries))

    def test_down_up_rolls_back_later_hourly_grants_newest_first(self) -> None:
        # journal-live failed with quota_usage_hourly proacl
        # {owner,failover,ledger_journal}: a down/up of 202612080100 alone
        # re-appends ledger_journal after the 4-07 failover grant.
        files: list[str] = []

        class Pg:
            def run(self, sql: str, *_: object) -> str:
                return "0" if "count(*)" in sql else "f" if "rolcanlogin" in sql or "has_database" in sql else ""

        class Acl:
            def check(self, _: object) -> None:
                pass

        with mock.patch.object(ledger, "run_file", lambda _, path: files.append(path.name)):
            ledger.down_up(Pg(), Acl())
        later = [path.name for path in ledger.LATER_GRANT_MIGRATIONS]
        own = ledger.MIGRATION.name
        self.assertEqual(files, [f"{name}.down.sql" for name in later] + [f"{own}.down.sql", f"{own}.up.sql"]
                         + [f"{name}.up.sql" for name in reversed(later)])

    def test_hourly_grant_matcher_catches_every_spelling(self) -> None:
        cases = [
            ("upper qualified", "GRANT EXECUTE ON FUNCTION journal.quota_usage_hourly(timestamptz, timestamptz, uuid) TO failover;", True),
            ("lower case", "grant execute on function journal.quota_usage_hourly(timestamptz, timestamptz, uuid) to failover;", True),
            ("mixed case", "Grant Execute On Function Journal.Quota_Usage_Hourly(timestamptz, timestamptz, uuid) To failover;", True),
            ("routine", "GRANT EXECUTE ON ROUTINE journal.quota_usage_hourly(timestamptz, timestamptz, uuid) TO failover;", True),
            ("list", "GRANT EXECUTE ON FUNCTION journal.db_size(),\n  journal.quota_usage_hourly(timestamptz, timestamptz, uuid) TO x;", True),
            ("all functions", "GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA journal TO failover;", True),
            ("all routines", "grant execute on all routines in schema journal to failover;", True),
            ("all quoted schema", 'GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA "journal" TO failover;', True),
            ("quoted", 'GRANT EXECUTE ON FUNCTION "journal"."quota_usage_hourly"(timestamptz, timestamptz, uuid) TO failover;', True),
            ("unqualified", "GRANT EXECUTE ON FUNCTION quota_usage_hourly(timestamptz, timestamptz, uuid) TO failover;", True),
            ("all privileges", "GRANT ALL PRIVILEGES ON FUNCTION journal.quota_usage_hourly(timestamptz, timestamptz, uuid) TO x;", True),
            ("other routine", "GRANT EXECUTE ON FUNCTION journal.db_size() TO budget_sampler;", False),
            ("other schema", "GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO failover;", False),
            ("revoke", "REVOKE EXECUTE ON FUNCTION journal.quota_usage_hourly(timestamptz, timestamptz, uuid) FROM failover;", False),
        ]
        for label, sql, expected in cases:
            with self.subTest(label):
                self.assertIs(grants_hourly_execute(sql), expected)

    def test_every_later_hourly_grant_is_rolled_back_around_the_ledger_down(self) -> None:
        own = ledger.MIGRATION.name
        granting = sorted(path.name.removesuffix(".up.sql") for path in MIGRATIONS.glob("*.up.sql")
                          if path.name > f"{own}.up.sql" and grants_hourly_execute(path.read_text()))
        self.assertTrue(granting)
        self.assertEqual(sorted(path.name for path in ledger.LATER_GRANT_MIGRATIONS), granting)
        names = [path.name for path in ledger.LATER_GRANT_MIGRATIONS]
        self.assertEqual(names, sorted(names, reverse=True), "newest first")

    def test_full_run_hands_cycle_live_a_bootstrapped_clone_and_drops_it(self) -> None:
        # journal-live failed with "meta: RowNotFound": run() passed the fresh,
        # never-bootstrapped source to cycle_live.
        events: list[tuple[str, str]] = []

        class Cluster:
            def run(self, sql: str) -> str:
                events.append(("cluster", sql))
                return ""

        class Database:
            def __init__(self, name: str) -> None:
                self.name, self.cluster, self.harness_databases = name, Cluster(), set()

            def clone(self, name: str) -> "Database":
                self.harness_databases.add(name)
                return Database(name)

        class Highwater:
            @staticmethod
            def ready(db: Database) -> None:
                events.append(("ready", db.name))

        class Acl:
            def load(self) -> dict[str, object]:
                return {}

        source = Database("journal_s1")
        with mock.patch.object(ledger, "down_up"), \
                mock.patch.object(ledger, "sessions", return_value=(0, 0)), \
                mock.patch.object(ledger, "sibling", return_value=Highwater), \
                mock.patch.object(ledger, "run_cycle_live",
                                  side_effect=lambda db: events.append(("cycle_live", db.name))):
            ledger.run(source, Acl())
        self.assertEqual(events[:2], [("ready", "journal_ledger_cycle_base"),
                                      ("cycle_live", "journal_ledger_cycle_base")])
        self.assertIn(("cluster", 'DROP DATABASE "journal_ledger_cycle_base" WITH (FORCE)'), events)
        self.assertNotIn("journal_ledger_cycle_base", source.harness_databases)

    def test_cycle_live_e3_registered_in_journal_ledger_driver(self) -> None:
        source = (
            inspect.getsource(ledger.run_cycle_live)
            + inspect.getsource(ledger.run)
            + inspect.getsource(ledger)
        )
        self.assertIn("run_cycle_live(base)", inspect.getsource(ledger.run))
        self.assertEqual(
            tuple(ledger.CYCLE_LIVE_TESTS),
            (
                "bootstrap::cursor_bootstrap_from_journal_receipt_starts_the_ledger",
                "bootstrap::cursor_bootstrap_refuses_other_epochs_and_foreign_callers",
                "lag_after_cp_downtime_catches_full_tail",
                "batch_over_limit_matches_single_pass_total",
                "replay_of_same_tail_does_not_change_usage",
                "foreign_epoch_stops_without_cp_dml",
                "late_row_into_sealed_hour_writes_adjustment",
                "mirror_writes_only_after_commit_and_purges_old_history",
                "hourly_invalid_interval_maps_to_invalid_interval",
                "window_close_insert_path",
                "reconcile_job_pass_and_window_close",
                "expire_step_monthly_live",
            ),
        )
        for name in ledger.CYCLE_LIVE_TESTS:
            self.assertIn(name, source)
        self.assertIn("metrilark-metering", source)
        self.assertIn("cycle_live", source)
        self.assertIn('sibling("journal_ledger").run_cycle_live(pg)', inspect.getsource(schema.quick_suites))


class MigrationTests(unittest.TestCase):
    def test_migration_grants_exactly_the_ledger_allowlist(self) -> None:
        sql = UP.read_text()
        statements = [" ".join(line.split()) for line in re.findall(
            r"^(?:GRANT|REVOKE|ALTER ROLE)[^;]*;", sql, re.M | re.S)]
        self.assertEqual(statements, [
            "ALTER ROLE ledger_journal LOGIN;",
            "ALTER ROLE ledger_journal SET row_security = off;",
            "GRANT USAGE ON SCHEMA journal TO ledger_journal;",
            "GRANT SELECT ( txid, seq, accepted_at, organization_id, project_id, environment_id, "
            "env_kind, source_class, bill_class, tariff_rules_version ) ON journal.event TO ledger_journal;",
            "GRANT SELECT ON journal.journal_meta, journal.journal_cursor, "
            "journal.processing_highwater, journal.generation_lineage TO ledger_journal;",
            "GRANT SELECT, UPDATE ON journal.ledger_position TO ledger_journal;",
            "GRANT SELECT, INSERT, DELETE ON journal.ledger_position_history TO ledger_journal;",
            f"GRANT EXECUTE ON FUNCTION {HOURLY} TO ledger_journal;",
        ])
        self.assertIn("GRANT CONNECT ON DATABASE %I TO ledger_journal", sql)
        code = re.sub(r"--[^\n]*", "", sql)
        self.assertNotRegex(code, r"PASSWORD|TRUNCATE|TRIGGER|REFERENCES|CREATE FUNCTION|CREATE OR REPLACE")
        self.assertNotIn("payload", code)

    def test_down_reverts_exactly_the_up_statements(self) -> None:
        up = [" ".join(line.split()) for line in re.findall(
            r"^(?:GRANT|ALTER ROLE)[^;]*;", UP.read_text(), re.M | re.S)]
        down = " ".join(DOWN.read_text().split())
        for statement in up:
            if statement.startswith("ALTER ROLE ledger_journal LOGIN"):
                self.assertIn("ALTER ROLE ledger_journal NOLOGIN;", down)
                continue
            if statement.startswith("ALTER ROLE ledger_journal SET row_security"):
                self.assertIn("ALTER ROLE ledger_journal RESET row_security;", down)
                continue
            undo = statement.replace("GRANT", "REVOKE", 1).replace(" TO ", " FROM ")
            self.assertIn(undo, down, statement)
        self.assertIn("REVOKE CONNECT ON DATABASE %I FROM ledger_journal", down)

    def test_migration_number_is_in_reserved_3_03_range(self) -> None:
        numbers = sorted(path.name.split("_")[0] for path in MIGRATIONS.glob("*.up.sql"))
        self.assertIn("202612080100", numbers)
        self.assertIn("202612080105", numbers)
        self.assertGreater("202612080100", "202612071001")
        self.assertTrue("202612080100" >= "202612080100")
        self.assertTrue("202612080100" < "202612080200")
        self.assertTrue("202612080103" < "202612080105" < "202612080200")

    def test_ledger_position_backfill_is_idempotent_and_down_keeps_rows(self) -> None:
        up = (MIGRATIONS / "202612080105_journal_ledger_position_backfill.up.sql").read_text()
        down = (MIGRATIONS / "202612080105_journal_ledger_position_backfill.down.sql").read_text()
        self.assertIn("INSERT INTO journal.ledger_position", up)
        self.assertIn("FROM journal.journal_meta", up)
        self.assertIn("NOT EXISTS (SELECT FROM journal.ledger_position)", up)
        self.assertRegex(up, r"txid,\s*seq,\s*at")
        self.assertIn("NULL, NULL", up)
        code = re.sub(r"--[^\n]*", "", down)
        self.assertNotRegex(code, r"\bDELETE\b|\bTRUNCATE\b|\bDROP\b")
        self.assertIn("Do not DELETE", down)


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)
