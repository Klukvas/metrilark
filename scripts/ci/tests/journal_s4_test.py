#!/usr/bin/env python3
"""DB-free S4 regressions: journal_guard allowlist, parameter ACL policy, guard SQL
registry and the no-cancel source check, E4 registry and binaries, migration."""
from __future__ import annotations

import copy
import importlib.util
import re
import sys
import unittest
from pathlib import Path
from types import ModuleType

SCRIPTS = Path(__file__).resolve().parents[1]
ROOT = SCRIPTS.parents[1]
MIGRATIONS = ROOT / "migrations/journal"
GUARD_SQL = "crates/ingestion/src/journal_guard/sql.rs"
RAW = "{postgres=sA/postgres,journal_guard=A/postgres}"


def load(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


acl = load("journal_acl")
e4 = load("journal_e4")
source_checks = load("cp_source_checks")


class GuardPolicyTests(unittest.TestCase):
    def test_guard_allowlist_is_exactly_adr_section_three_and_twelve(self) -> None:
        policy = acl.load()
        # The policy version moves with later S (S6: journal_s6_test.py); the guard rows do not.
        self.assertRegex(policy["version"], r"^(?:4-08-S16-|3-03-S[134]-|3-02-S[15]-|2-40-|2-01-S[4-8]-|2-31-)")
        self.assertEqual(policy["table_grants"]["journal_guard"],
                         {"durability_log": ["DELETE", "INSERT", "SELECT"], "guard_disk": ["INSERT", "UPDATE"]})
        self.assertNotIn("journal_guard", policy["column_grants"])
        for key in ("login", "connect", "schema_usage"):
            self.assertIn("journal_guard", policy[key], key)
        self.assertEqual([row for row in policy["memberships"] if row[1] == "journal_guard"],
                         [["pg_monitor", "journal_guard", "postgres", True, False, False],
                          ["pg_signal_backend", "journal_guard", "postgres", True, False, False]])
        self.assertEqual(policy["catalog_parameter_acl"], [["synchronous_standby_names", RAW]])
        self.assertEqual(policy["catalog_parameter_privileges"], [["journal_guard", "synchronous_standby_names", "ALTER SYSTEM"]])
        self.assertEqual(policy["database_settings"], {"idle_in_transaction_session_timeout": "10s", "journal.allow_degraded": "on"})
        functions = {entry["name"]: acl.acl_grantees(entry) for entry in policy["functions"]}
        self.assertFalse(any("journal_guard" in roles for roles in functions.values()), "no journal routine EXECUTE")

    def test_parameter_policy_rejects_widening_and_inconsistency(self) -> None:
        base = acl.load()
        cases = {
            "unknown role": lambda p: p["catalog_parameter_privileges"].append(["outsider", "synchronous_standby_names", "SET"]),
            "future role": lambda p: p["catalog_parameter_privileges"].append(["failover", "synchronous_standby_names", "ALTER SYSTEM"]),
            "privilege without raw row": lambda p: p["catalog_parameter_privileges"].append(["journal_guard", "work_mem", "ALTER SYSTEM"]),
            "privilege without raw item": lambda p: p["catalog_parameter_privileges"].append(["journal_guard", "synchronous_standby_names", "SET"]),
            "raw row without privilege": lambda p: p["catalog_parameter_acl"].append(["work_mem", "{postgres=sA/postgres}"]),
            "unknown privilege": lambda p: p["catalog_parameter_privileges"].__setitem__(0, ["journal_guard", "synchronous_standby_names", "ALL"]),
            "malformed raw": lambda p: p["catalog_parameter_acl"].__setitem__(0, ["synchronous_standby_names", None]),
            "duplicate": lambda p: p["catalog_parameter_privileges"].append(list(p["catalog_parameter_privileges"][0])),
            "invalid database setting": lambda p: p["database_settings"].update({"journal.allow_degraded; DROP": "on"}),
        }
        for label, mutate in cases.items():
            policy = copy.deepcopy(base)
            mutate(policy)
            with self.subTest(label), self.assertRaises(ValueError):
                acl.parameter_allowances(policy)
                acl.database_settings(policy)

    def compare(self, current: dict, *, rights: set | None = None) -> None:
        roles = ["journal_guard", "journal_maint"]
        policy = ({"synchronous_standby_names": RAW}, rights if rights is not None else {("journal_guard", "synchronous_standby_names", "ALTER SYSTEM")})
        acl.catalog.compare(current, {}, set(), roles, parameter_policy=policy)

    def row(self, *, raw: str = RAW, extra: tuple[str, str] | None = None) -> dict:
        allowed = {("journal_guard", "ALTER SYSTEM")} | ({extra} if extra else set())
        effective = sorted([[role, right, (role, right) in allowed] for role in ("journal_guard", "journal_maint") for right in ("SET", "ALTER SYSTEM")])
        return {("pg_parameter_acl.paracl", ("synchronous_standby_names",)): {
            "acl": raw, "owner": "postgres", "shared": True, "public": [], "rights": ["SET", "ALTER SYSTEM"], "effective": effective}}

    def test_parameter_row_is_exact_raw_and_effective(self) -> None:
        self.compare(self.row())
        failures = {
            "missing row": ({}, "ACL object inventory differs"),
            "raw drift": (self.row(raw=RAW.replace("A/postgres}", "sA/postgres}")), "catalog ACL differs"),
            "extra effective": (self.row(extra=("journal_maint", "ALTER SYSTEM")), "effective catalog privileges"),
        }
        for label, (current, reason) in failures.items():
            with self.subTest(label), self.assertRaisesRegex(AssertionError, reason):
                self.compare(current)
        with self.assertRaisesRegex(AssertionError, "effective catalog privileges"):
            self.compare(self.row(), rights=set())


class GuardSourceTests(unittest.TestCase):
    def test_guard_registry_matches_literals_and_stays_narrow(self) -> None:
        registry = sorted(tuple(row) for row in acl.load()["guard_queries"])
        source = (ROOT / GUARD_SQL).read_text()
        literals = sorted((GUARD_SQL, sql) for sql in re.findall(r'sqlx::query\(\s*"([^"\\]*)"\s*\)', source))
        self.assertEqual(registry, literals)
        joined = " ".join(sql for _, sql in registry)
        self.assertIn("pg_catalog.pg_terminate_backend(t.pid)", joined)
        for forbidden in ("cancel", "UPDATE journal.durability_log", "budget_snapshot", "journal.event", "dedup_", "journal_meta"):
            self.assertNotIn(forbidden, joined, forbidden)
        alters = re.findall(r"ALTER SYSTEM SET (\w+) = '([^']*)'", joined)
        self.assertEqual(alters, [("synchronous_standby_names", ""), ("synchronous_standby_names", "journal_standby")])
        # Reaper targets of ADR-0001 §7, terminate only.
        reaper = next(sql for _, sql in registry if sql.startswith("WITH targets"))
        self.assertIn("a.usename = 'ingest_writer' AND a.wait_event = 'SyncRep'", reaper)
        self.assertIn("a.usename IN ('journal_maint', 'ledger_journal', 'budget_sampler', 'failover') AND a.backend_xid IS NOT NULL", reaper)

    def test_no_cancel_check_passes_the_tree_and_rejects_cancel_paths(self) -> None:
        self.assertGreaterEqual(source_checks.check_no_cancel(), 20)
        source_checks.no_cancel_controls()
        self.assertEqual(source_checks.JOURNAL_MODULES[source_checks.JOURNAL_GUARD_MODULE], "guard_queries")


class E4RunnerTests(unittest.TestCase):
    def test_registered_e4_names_equal_the_ignored_rust_tests(self) -> None:
        names = set()
        for path in (ROOT / "crates/ingestion/tests/journal_e4").glob("*.rs"):
            text = path.read_text()
            names |= {f"{path.stem}::{name}" for name in re.findall(r'#\[ignore = "[^"]+"\]\s*async fn (\w+)', text)}
            self.assertEqual(len(re.findall(r"#\[tokio::test", text)), len(re.findall(r"#\[ignore = ", text)), path.name)
        self.assertEqual(names, set(e4.EXPECTED_TESTS))
        self.assertEqual(len(names), 16)

    def test_cargo_selects_the_e4_target_with_test_hooks(self) -> None:
        self.assertEqual(e4.CARGO[-4:], ["--features", "test-hooks", "--test", "journal_e4"])
        manifest = (ROOT / "crates/ingestion/Cargo.toml").read_text()
        self.assertRegex(manifest, r'name = "journal_e4"\npath = "tests/journal_e4/main.rs"\nrequired-features = \["test-hooks"\]')
        cli = (ROOT / "crates/cli/Cargo.toml").read_text()
        # G-26: the hooks build also carries the core refusal of production/unset env.
        # metrilark-ops joined with the restore stand's ssh fixture (S23c, 9cc81e1b7).
        self.assertIn('test-hooks = ["metrilark-core/test-hooks", "metrilark-ingestion/test-hooks", '
                      '"metrilark-processing/test-hooks", "metrilark-ops/test-hooks"]', cli)
        self.assertNotRegex(cli, r"default\s*=", "test-hooks is never a default feature")

    def test_guard_builds_ignore_an_inherited_target_dir(self) -> None:
        from unittest.mock import patch
        calls = []
        with patch.dict(e4.os.environ, {"CARGO_TARGET_DIR": "/elsewhere"}), \
                patch.object(e4.subprocess, "run", side_effect=lambda *a, **k: calls.append(k["env"])), \
                patch.object(e4.shutil, "copy2"), patch.object(e4, "check_marker"), \
                patch.object(e4.Path, "mkdir"), patch.object(e4.Path, "read_bytes", return_value=b""), \
                patch("builtins.print"):
            e4.build_guards()
        self.assertEqual(len(calls), 2)
        self.assertTrue(all("CARGO_TARGET_DIR" not in env for env in calls))

    def test_only_the_hooks_build_may_carry_the_timing_hook(self) -> None:
        e4.check_marker(b"x" + e4.HOOK_MARKER, b"plain")
        for hooks, plain in ((b"plain", b"plain"), (e4.HOOK_MARKER, e4.HOOK_MARKER)):
            with self.subTest(hooks=hooks, plain=plain), self.assertRaises(RuntimeError):
                e4.check_marker(hooks, plain)
        timings = (ROOT / "crates/ingestion/src/journal_guard/timings.rs").read_text()
        self.assertIn(e4.HOOK_MARKER.decode(), timings.split('#[cfg(feature = "test-hooks")]\nfn scaled', 1)[1])


class MigrationTests(unittest.TestCase):
    def test_s4_migration_grants_exactly_the_guard_allowlist(self) -> None:
        sql = (MIGRATIONS / "202611170003_journal_guard.up.sql").read_text()
        statements = [line.strip() for line in sql.splitlines() if re.match(r"\s*(GRANT|REVOKE|ALTER ROLE|EXECUTE)", line)]
        self.assertEqual(statements, [
            "GRANT ALTER SYSTEM ON PARAMETER synchronous_standby_names TO journal_guard;",
            "GRANT EXECUTE ON FUNCTION pg_catalog.pg_reload_conf() TO journal_guard;",
            "GRANT pg_signal_backend TO journal_guard WITH INHERIT TRUE, SET FALSE;",
            "GRANT pg_monitor TO journal_guard WITH INHERIT TRUE, SET FALSE;",
            "ALTER ROLE journal_guard LOGIN;",
            "EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO journal_guard', pg_catalog.current_database());",
            "EXECUTE pg_catalog.format('ALTER DATABASE %I SET journal.allow_degraded = %L', pg_catalog.current_database(), 'on');",
            "GRANT USAGE ON SCHEMA journal TO journal_guard;",
            "GRANT SELECT, INSERT, DELETE ON journal.durability_log TO journal_guard;",
            "GRANT INSERT, UPDATE ON journal.guard_disk TO journal_guard;",
        ])
        self.assertNotRegex(sql, r"PASSWORD")
        down = (MIGRATIONS / "202611170003_journal_guard.down.sql").read_text()
        for undo in ("RESET journal.allow_degraded", "REVOKE ALTER SYSTEM ON PARAMETER synchronous_standby_names FROM journal_guard",
                     "REVOKE EXECUTE ON FUNCTION pg_catalog.pg_reload_conf() FROM journal_guard", "ALTER ROLE journal_guard NOLOGIN",
                     "REVOKE pg_monitor FROM journal_guard", "REVOKE pg_signal_backend FROM journal_guard"):
            self.assertIn(undo, down)
        for merged in ("202611160001", "202611160002", "202611160003", "202611170001", "202611170002"):
            self.assertNotIn(merged + "_", sql)


if __name__ == "__main__":
    suite = unittest.TestSuite(unittest.defaultTestLoader.loadTestsFromTestCase(case)
                               for case in (GuardPolicyTests, GuardSourceTests, E4RunnerTests, MigrationTests))
    assert suite.countTestCases() == 10, "S4 selftest discovery silently changed"
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)
