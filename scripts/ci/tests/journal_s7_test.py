#!/usr/bin/env python3
"""2-01 S7: cleanup policy, the six new red controls, and E7 registration."""
from __future__ import annotations

import importlib.util
import inspect
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = Path(__file__).resolve().parents[1]


def load(name: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPT / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


acl = load("journal_acl")
schema = load("journal_schema")
e7 = load("journal_e7")


class CleanupPolicyTests(unittest.TestCase):
    def test_version_and_the_new_red_control_count(self) -> None:
        policy = acl.load()
        self.assertRegex(policy["version"], r"^(?:4-08-S16-|3-03-S[134]-|3-02-S[15]-|2-40-|2-01-S[78]-|2-31-)")
        self.assertEqual(schema.red_controls(), 150)
        self.assertEqual(len(policy["sampler_queries"]), 76)
        self.assertEqual(sum(path in {acl.SAMPLER_MODULE + "sql.rs", acl.SAMPLER_MODULE + "sql/upkeep.rs"}
                             for path, _ in policy["sampler_queries"]), 36)
        self.assertEqual(len(policy["cleanup_queries"]), 18)
        self.assertEqual({path for path, _ in policy["cleanup_queries"]}, {"crates/ingestion/src/journal_cleanup/sql.rs"})
        owners = {entry["name"]: entry["owner"] for entry in policy["functions"]}
        for name in acl.CLEANUP:
            self.assertEqual(owners[name], "journal_owner", name)
            self.assertFalse(next(entry["security_definer"] for entry in policy["functions"] if entry["name"] == name))

    def test_schema_runs_e7_after_e6_and_registers_the_selftest(self) -> None:
        main = inspect.getsource(schema.live)
        self.assertIn("e7.run_tests(nodes)", main)
        self.assertLess(main.index("e6.run_tests(nodes)"), main.index("e7.run_tests(nodes)"))
        self.assertIn("tests/journal_s7_test.py", inspect.getsource(schema.selftests))
        controls = inspect.getsource(schema.negative_controls)
        names = re.findall(r'^        \("(cleanup_[a-z_]+)", ', controls, re.M)
        self.assertEqual(names, [
            "cleanup_revoke_execute", "cleanup_public_execute", "cleanup_search_path",
            "cleanup_meta_update", "cleanup_allocator", "cleanup_overload"])
        self.assertIn('"cleanup_revoke_execute"', controls.split("missing_failures", 1)[1].split("}", 1)[0])

    def test_e7_names_match_the_ignored_rust_tests(self) -> None:
        text = (ROOT / "crates/ingestion/tests/journal_e7/main.rs").read_text()
        names = set(re.findall(r"#\[tokio::test\]\s*#\[ignore\]\s*async fn (\w+)", text))
        self.assertEqual(names, set(e7.EXPECTED_TESTS))
        self.assertEqual(len(names), 21)
        self.assertEqual(e7.CARGO[-4:], ["--features", "test-hooks", "--test", "journal_e7"])
        manifest = (ROOT / "crates/ingestion/Cargo.toml").read_text()
        self.assertIn('name = "journal_e7"', manifest)
        self.assertIn('required-features = ["test-hooks"]', manifest)


if __name__ == "__main__":
    unittest.main()
