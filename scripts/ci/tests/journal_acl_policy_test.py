#!/usr/bin/env python3
"""Full audit regression: exact function policy survives both ACL comparators."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import json
from pathlib import Path
from subprocess import CompletedProcess
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("acl_tests", Path(__file__).with_name("journal_acl_test.py"))
assert spec and spec.loader
fixtures = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixtures)
acl = fixtures.acl
RAW = "{postgres=X/postgres,journal_guard=X/postgres}"
SIGNATURE = "pg_catalog.pg_reload_conf()"


class FullPolicyTests(unittest.TestCase):
    def audit(self, policy: dict, *, granted: str = "pg_reload_conf()", owner: str = "postgres", raw: str | None = RAW) -> None:
        snapshot = fixtures.CatalogSnapshot()
        snapshot.current = [{**row, "acl": raw} if row["signature"] == granted else row for row in snapshot.current]
        snapshot.grants = {("journal_guard", granted)}
        snapshot.shared_catalog_acl = {"objects": {}, "parameters": []}
        def inventory(rows: list[dict], *, actual: bool) -> dict:
            functions = {("pg_proc.proacl", (row["signature"],)): {
                "acl": row["acl"], "owner": owner if actual and row["signature"] == granted else "postgres",
                "shared": False, "public": ["EXECUTE"] if row["public_execute"] else [], "rights": ["EXECUTE"],
                "effective": sorted([[role, "EXECUTE", row["public_execute"] or (actual and (role, row["signature"]) in snapshot.grants | snapshot.inherited | {r for r in snapshot.direct if r[1] != "pg_reload_conf()"})] for role in policy["roles"]]),
            } for row in rows}
            # S4: the exact pg_parameter_acl row of the guard (shared catalog).
            parameters = {("pg_parameter_acl.paracl", (name,)): {
                "acl": raw_acl, "owner": "postgres", "shared": True, "public": [], "rights": ["SET", "ALTER SYSTEM"],
                "effective": sorted([[role, right, (role, name, right) in {tuple(r) for r in policy["catalog_parameter_privileges"]}]
                                     for role in policy["roles"] for right in ("SET", "ALTER SYSTEM")]),
            } for name, raw_acl in policy["catalog_parameter_acl"]} if actual else {}
            return {**functions, **parameters}
        with contextlib.ExitStack() as stack:
            for name in ("check_roles", "check_objects", "check_capabilities", "check_functions", "check_advisory_functions", "check_system_relations", "check_defaults", "check_seed_domain", "check_counted_domain", "check_window_domain", "check_partition_schema", "check_database_settings"):
                stack.enter_context(patch.object(acl, name))
            stack.enter_context(patch.object(acl.subprocess, "run", return_value=CompletedProcess([], 0, json.dumps(snapshot.baseline), "")))
            stack.enter_context(patch.object(acl.catalog, "inventory", side_effect=[inventory(snapshot.current, actual=True), inventory(snapshot.baseline, actual=False)]))
            stack.enter_context(patch.object(acl.catalog, "policy_exclusions", return_value=set()))
            stack.enter_context(patch.object(acl.catalog, "parameter_capabilities", return_value=[]))
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            acl.check(snapshot, policy)

    def policy(self) -> dict:
        """The S4 policy with the qualified spelling of its reload grant."""
        live = acl.load()
        return {**live, "catalog_function_acl": [[SIGNATURE, RAW], *[row for row in live["catalog_function_acl"] if row[0] != "pg_reload_conf()"]],
                "catalog_function_execute": [[role, SIGNATURE if signature == "pg_reload_conf()" else signature]
                                             for role, signature in live["catalog_function_execute"]]}

    def test_exact_qualified_reload_grant_passes_full_check(self) -> None:
        self.audit(self.policy())

    def test_existing_unqualified_reload_policy_passes_full_check(self) -> None:
        self.assertEqual(acl.load()["catalog_function_acl"][0], ["pg_reload_conf()", RAW])
        self.audit(acl.load())

    def test_grant_without_policy_fails_full_check(self) -> None:
        live = acl.load()
        without = {**live, "catalog_function_acl": [],
                   "catalog_function_execute": [row for row in live["catalog_function_execute"] if row[1] != "pg_reload_conf()"]}
        with self.assertRaisesRegex(AssertionError, "function ACL differs from template1"):
            self.audit(without)

    def test_reload_policy_does_not_allow_other_function(self) -> None:
        with self.assertRaisesRegex(AssertionError, "function ACL differs from template1"):
            self.audit(self.policy(), granted="pg_rotate_logfile()")

    def test_exact_function_policy_preserves_generic_owner_check(self) -> None:
        with self.assertRaisesRegex(AssertionError, "catalog ACL differs from baseline"):
            self.audit(self.policy(), owner="journal_guard")

    def test_complete_raw_acl_remains_exact(self) -> None:
        for raw in (None, "{}", RAW.replace("guard=X", "guard=X*"), RAW.replace("}", ",outsider=X/postgres}")):
            with self.subTest(raw=raw), self.assertRaisesRegex(AssertionError, "function ACL differs from template1"):
                self.audit(self.policy(), raw=raw)


if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(FullPolicyTests)
    assert suite.countTestCases() == 6, "full policy selftest discovery silently changed"
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)
