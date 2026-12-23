#!/usr/bin/env python3
"""DB-free 3-02 S1 regressions: worker_reader allowlist, policy, migration and registration."""
from __future__ import annotations

import importlib.util
import inspect
import re
import sys
import unittest
from pathlib import Path
from types import ModuleType
from typing import Any

SCRIPTS = Path(__file__).resolve().parents[1]
ROOT = SCRIPTS.parents[1]
MIGRATIONS = ROOT / "migrations/journal"
UP = MIGRATIONS / "202612070001_journal_worker_reader.up.sql"
DOWN = MIGRATIONS / "202612070001_journal_worker_reader.down.sql"
BUDGET_UP = MIGRATIONS / "202612071001_worker_budget_snapshot.up.sql"
BUDGET_DOWN = MIGRATIONS / "202612071001_worker_budget_snapshot.down.sql"
WORKER = "worker_reader"
COMMIT = ("journal.commit_processing(uuid, uuid, integer, xid8, bigint, xid8, bigint, "
          "timestamptz, timestamptz, bigint, xid8, uuid, jsonb)")


def load(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


acl = load("journal_acl")
schema = load("journal_schema")
worker = load("journal_worker")


class WorkerPolicyTests(unittest.TestCase):
    def test_allowlist_is_exactly_adr_section_twelve_plus_leader(self) -> None:
        policy = acl.load()
        # S5 (#11): SELECT budget_snapshot for published degradation (same predicate
        # as ingest_writer); base §12 tables stay as S1 LOGIN grant.
        self.assertRegex(policy["version"], r"^(?:4-08-S16-|3-03-S[134]-|3-02-S[15]-)")
        self.assertEqual(policy["table_grants"][WORKER], {
            "budget_snapshot": ["SELECT"],
            "event": ["SELECT"],
            "generation_lineage": ["SELECT"],
            "journal_cursor": ["SELECT"],
            "journal_meta": ["SELECT"],
            "org_processed_bytes": ["INSERT", "SELECT", "UPDATE"],
            "processing_highwater": ["SELECT"],
            "worker_restart": ["INSERT", "SELECT", "UPDATE"],
        })
        self.assertNotIn(WORKER, policy["column_grants"])
        for key in ("login", "connect", "schema_usage"):
            self.assertIn(WORKER, policy[key], key)
        self.assertNotIn(WORKER, policy["future_roles"])
        self.assertFalse([row for row in policy["memberships"] if WORKER in row[:2]])
        self.assertNotIn(WORKER, policy["inherited_roles"])

    def test_no_direct_cursor_h_event_dml_keys_or_meta_writes(self) -> None:
        tables = acl.load()["table_grants"][WORKER]
        self.assertTrue({"UPDATE", "DELETE", "TRUNCATE", "INSERT"}.isdisjoint(tables.get("journal_cursor", [])))
        self.assertTrue({"UPDATE", "DELETE", "TRUNCATE", "INSERT"}.isdisjoint(tables.get("processing_highwater", [])))
        self.assertTrue({"UPDATE", "DELETE", "TRUNCATE", "INSERT"}.isdisjoint(tables.get("event", [])))
        self.assertTrue({"UPDATE", "DELETE", "TRUNCATE", "INSERT"}.isdisjoint(tables.get("journal_meta", [])))
        self.assertTrue({"UPDATE", "DELETE", "TRUNCATE", "INSERT"}.isdisjoint(tables.get("budget_snapshot", [])))
        self.assertTrue({"dedup_event_key", "dedup_business_key", "quota_usage", "durability_log"}.isdisjoint(tables))
        self.assertEqual(set(tables["org_processed_bytes"]), {"INSERT", "SELECT", "UPDATE"})
        self.assertEqual(set(tables["worker_restart"]), {"INSERT", "SELECT", "UPDATE"})
        self.assertEqual(set(tables["budget_snapshot"]), {"SELECT"})

    def test_helpers_execute_only_for_worker_reader(self) -> None:
        functions = {entry["name"]: entry for entry in acl.load()["functions"]}
        for name, extras in (
            ("commit_processing", ["worker_reader"]),
            ("processing_leader_try", ["worker_reader"]),
            ("standby_flush_lsn", ["ingest_writer", "worker_reader"]),
        ):
            entry = functions[name]
            self.assertEqual(acl.acl_grantees(entry), [entry["owner"], *extras], name)
            self.assertEqual(acl.RUNTIME_EXECUTE[name], (entry["owner"], extras), name)
            self.assertEqual(entry["extra_config"][-1:], [acl.ROW_SECURITY_OFF], name)


class WorkerChecksTests(unittest.TestCase):
    def test_schema_registers_worker_checks_controls_and_selftest(self) -> None:
        self.assertIn('sibling("journal_worker").run(pg, acl)', inspect.getsource(schema.quick_cluster))
        self.assertIn("tests/journal_worker_test.py", inspect.getsource(schema.selftests))
        self.assertIn("worker_lsn", inspect.getsource(schema.quick))
        controls = inspect.getsource(schema.negative_controls)
        for name in ("grant_execute", "leader_processing_worker", "worker_revoke_standby", "worker_nologin",
                     "worker_cursor_update", "worker_bytes_delete", "worker_restart_delete",
                     "login_row_security_worker"):
            self.assertIn(f'"{name}"', controls)
        missing = controls.split("missing_failures", 1)[1].split("}", 1)[0]
        for name in ("grant_execute", "leader_processing_worker", "worker_revoke_standby", "worker_nologin"):
            self.assertIn(f'"{name}"', missing)
        self.assertEqual(schema.red_controls(), 150)
        self.assertIn("commit_without_lock(pg)", inspect.getsource(schema.quick_suites))
        self.assertIn("leader lock is not held", inspect.getsource(worker.commit_without_lock))

    def test_runtime_checks_cover_login_matrix_and_lsn(self) -> None:
        source = inspect.getsource(worker.sessions)
        for needle in ("permission denied", "processing_leader_try", "standby_flush_lsn", "pg_advisory_lock",
                       "CREATE TEMP TABLE", "nextval('journal.event_seq')"):
            self.assertIn(needle, source)
        self.assertIn("standby_flush_lsn() IS NULL", inspect.getsource(worker.worker_lsn))
        self.assertIn("acl.check(pg)", inspect.getsource(worker.down_up))

    def test_down_up_reverts_every_later_worker_grant_before_s1(self) -> None:
        # The zero-rights assertion only holds once every later worker_reader
        # grant (S5 budget_snapshot) is undone too, in reverse migration order.
        files = {path.read_text(): path.name for path in (UP, DOWN, BUDGET_UP, BUDGET_DOWN)}
        applied: list[str] = []
        checked: list[bool] = []

        class Recorder:
            def run(self, sql: str, *_: Any) -> str:
                if sql.startswith("BEGIN;\n"):
                    applied.append(files[sql.removeprefix("BEGIN;\n").removesuffix("\nCOMMIT;")])
                    return ""
                return "0" if "count(*)" in sql else "f" if "rolcanlogin" in sql or "has_database" in sql else ""

        class Acl:
            def check(self, _: Any) -> None:
                checked.append(True)

        worker.down_up(Recorder(), Acl())
        self.assertEqual(applied, [BUDGET_DOWN.name, DOWN.name, UP.name, BUDGET_UP.name])
        self.assertEqual(checked, [True])


class MigrationTests(unittest.TestCase):
    def test_migration_grants_exactly_the_worker_allowlist(self) -> None:
        sql = UP.read_text()
        statements = [" ".join(line.split()) for line in re.findall(r"^(?:GRANT|REVOKE|ALTER ROLE)[^;]*;", sql, re.M | re.S)]
        self.assertEqual(statements, [
            "ALTER ROLE worker_reader LOGIN;",
            "ALTER ROLE worker_reader SET row_security = off;",
            "GRANT USAGE ON SCHEMA journal TO worker_reader;",
            "GRANT SELECT ON journal.event, journal.journal_meta, journal.journal_cursor, journal.processing_highwater, journal.generation_lineage TO worker_reader;",
            "GRANT SELECT, INSERT, UPDATE ON journal.org_processed_bytes, journal.worker_restart TO worker_reader;",
            f"GRANT EXECUTE ON FUNCTION {COMMIT} TO worker_reader;",
            "GRANT EXECUTE ON FUNCTION journal.standby_flush_lsn() TO worker_reader;",
            "GRANT EXECUTE ON FUNCTION journal.processing_leader_try() TO worker_reader;",
        ])
        self.assertIn("GRANT CONNECT ON DATABASE %I TO worker_reader", sql)
        code = re.sub(r"--[^\n]*", "", sql)
        self.assertNotRegex(code, r"PASSWORD|TRUNCATE|TRIGGER|REFERENCES|CREATE FUNCTION|CREATE OR REPLACE")

    def test_down_reverts_exactly_the_up_statements(self) -> None:
        up = [" ".join(line.split()) for line in re.findall(r"^(?:GRANT|ALTER ROLE)[^;]*;", UP.read_text(), re.M | re.S)]
        down = " ".join(DOWN.read_text().split())
        for statement in up:
            if statement.startswith("ALTER ROLE worker_reader LOGIN"):
                self.assertIn("ALTER ROLE worker_reader NOLOGIN;", down)
                continue
            if statement.startswith("ALTER ROLE worker_reader SET row_security"):
                self.assertIn("ALTER ROLE worker_reader RESET row_security;", down)
                continue
            undo = statement.replace("GRANT", "REVOKE", 1).replace(" TO ", " FROM ")
            self.assertIn(undo, down, statement)
        self.assertIn("REVOKE CONNECT ON DATABASE %I FROM worker_reader", down)

    def test_migration_number_is_after_role_row_security(self) -> None:
        numbers = sorted(path.name.split("_")[0] for path in MIGRATIONS.glob("*.up.sql"))
        self.assertIn("202612070001", numbers)
        self.assertGreater("202612070001", "202612060001")

    def test_s5_budget_snapshot_select_grant(self) -> None:
        up = " ".join(BUDGET_UP.read_text().split())
        down = " ".join(BUDGET_DOWN.read_text().split())
        self.assertIn(
            "GRANT SELECT ON journal.budget_snapshot TO worker_reader;",
            up,
        )
        self.assertIn(
            "REVOKE SELECT ON journal.budget_snapshot FROM worker_reader;",
            down,
        )
        self.assertGreater(
            BUDGET_UP.name.split("_")[0],
            "202612070001",
        )


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)
