#!/usr/bin/env python3
"""DB-free S3 regressions: ingest allowlist policy, E3 registry, runner parsing, migrations."""
from __future__ import annotations

import copy
import importlib.util
import json
import re
import sys
import unittest
from pathlib import Path
from types import ModuleType

SCRIPTS = Path(__file__).resolve().parents[1]
ROOT = SCRIPTS.parents[1]
MIGRATIONS = ROOT / "migrations/journal"


def load(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


acl = load("journal_acl")
e3 = load("journal_e3")


class IngestPolicyTests(unittest.TestCase):
    def test_ingest_allowlist_is_exactly_the_model(self) -> None:
        policy = acl.load()
        manifest = json.loads((MIGRATIONS / "schema_manifest.json").read_text())
        event_columns = [column for column in manifest["tables"]["event"]["columns"] if column not in ("seq", "txid")]
        # ADR-0001 §12 / model: column INSERT without seq/txid, keys SELECT+INSERT, meta and budget snapshot SELECT.
        self.assertEqual(policy["column_grants"]["ingest_writer"], {"event": {"INSERT": event_columns}})
        self.assertEqual(policy["table_grants"]["ingest_writer"], {"budget_snapshot": ["SELECT"], "dedup_business_key": ["INSERT", "SELECT"],
                                                                   "dedup_event_key": ["INSERT", "SELECT"], "journal_meta": ["SELECT"]})
        # S4 adds journal_guard, S6 budget_sampler (journal_s4/s6_test.py), 4-07 S4 failover; the ingest allowlist is unchanged.
        self.assertEqual(set(policy["table_grants"]), {
            "ingest_writer", "journal_guard", "budget_sampler", "worker_reader", "ledger_journal", "failover"})
        self.assertIn("ingest_writer", policy["login"])
        self.assertIn("ingest_writer", policy["connect"])
        self.assertIn("ingest_writer", policy["schema_usage"])
        self.assertNotIn("ingest_writer", policy["future_roles"])
        functions = {entry["name"]: entry for entry in policy["functions"]}
        self.assertEqual((functions["lock_keys"]["security_definer"], functions["lock_keys"]["search_path"]), (False, "pg_catalog, pg_temp"))
        self.assertEqual((functions["standby_flush_lsn"]["security_definer"], functions["standby_flush_lsn"]["owner"]), (True, "journal_owner"))
        # К-2: worker_reader EXECUTE on standby_flush_lsn is product state from 3-02 S1.
        self.assertIn("worker_reader", functions["standby_flush_lsn"]["acl"])

    def test_loader_rejects_widened_or_premature_runtime_grants(self) -> None:
        base = acl.load()
        cases = {
            "seq insert": lambda p: p["column_grants"]["ingest_writer"]["event"]["INSERT"].append("seq"),
            "operator table grant": lambda p: p["table_grants"].update({"journal_operator": {"event": ["SELECT"]}}),
            "duplicate operator login": lambda p: p["login"].append("journal_operator"),
            "operator extra column": lambda p: p["column_grants"]["journal_operator"]["journal_meta"]["SELECT"].append("maint_pause_reason"),
            "operator missing column": lambda p: p["column_grants"]["journal_operator"]["journal_meta"]["SELECT"].pop(),
            "operator builtin membership": lambda p: p["memberships"].append(["pg_monitor", "journal_operator", "postgres", True, False, False]),
            "unknown right": lambda p: p["table_grants"]["ingest_writer"].update({"journal_meta": ["SELECT", "WRITE"]}),
            "unknown table": lambda p: p["table_grants"]["ingest_writer"].update({"nonexistent": ["SELECT"]}),
            "malformed membership": lambda p: p["memberships"].append(["pg_monitor", "journal_owner"]),
            "foreign EXECUTE on standby_flush_lsn": lambda p: next(f for f in p["functions"] if f["name"] == "standby_flush_lsn").update(
                acl="{journal_owner=X/journal_owner,ingest_writer=X/journal_owner,worker_reader=X/journal_owner,budget_sampler=X/journal_owner}"),
            "SECURITY DEFINER lock_keys": lambda p: next(f for f in p["functions"] if f["name"] == "lock_keys").update(security_definer=True),
        }
        for label, mutate in cases.items():
            policy = copy.deepcopy(base)
            mutate(policy)
            with self.subTest(label), self.assertRaises(ValueError):
                acl.product_functions(policy)
                acl.runtime_grants(policy)

    def test_writer_query_registry_matches_engine_literals(self) -> None:
        registry = sorted(tuple(row) for row in acl.load()["writer_queries"])
        source = (ROOT / "crates/ingestion/src/journal_pg/sql.rs").read_text()
        literals = sorted(("crates/ingestion/src/journal_pg/sql.rs", sql) for sql in re.findall(r'sqlx::query\(\s*"([^"\\]*)"\s*\)', source))
        self.assertEqual(registry, literals)
        joined = " ".join(sql for _, sql in registry)
        for forbidden in ("OVERRIDING", "COPY", "setval", "nextval", " seq", "txid"):
            self.assertNotIn(forbidden, joined.replace("pg_current_xact", "").replace("counted_txid", "").replace("seed_cut_txid", ""), forbidden)
        self.assertNotRegex(joined, r"name = ANY", "no Cartesian business lookup")
        self.assertNotRegex(joined, r"k\.kid =", "no stored-kid predicate")


class LockHashTests(unittest.TestCase):
    def test_pinned_lock_hashes_are_recomputed_independently(self) -> None:
        """ADR-0001 §5 encoding v1 recomputed with hashlib/struct from the keys.rs inputs."""
        import hashlib
        import struct
        import uuid
        source = (ROOT / "crates/ingestion/src/journal_pg/keys.rs").read_text()
        tests = source.split("mod tests", 1)[1]
        environment = uuid.UUID(int=int(re.search(r"Uuid::from_u128\((0x[0-9a-fA-F_]+)\)", tests).group(1).replace("_", ""), 16)).bytes
        source_class, event_id = re.search(r'event_lock_hash\(environment\(\), (\d+), "([^"]+)"\)', tests).groups()
        name, byte = re.search(r'business_lock_hash\(environment\(\), "([^"]+)", &\[(\d+)_u8; 16\]\)', tests).groups()
        constants = {key: int(value.replace("_", "")) for key, value in re.findall(r"const (EXPECTED_EVENT|EXPECTED_BUSINESS): i64 = (-?[0-9_]+);", tests)}
        def first_eight(data: bytes) -> int:
            return struct.unpack(">q", hashlib.sha256(data).digest()[:8])[0]
        event = first_eight(b"e" + environment + struct.pack(">h", int(source_class)) + event_id.encode())
        business = first_eight(b"b" + environment + name.encode() + bytes([int(byte)] * 16))
        self.assertEqual(constants, {"EXPECTED_EVENT": event, "EXPECTED_BUSINESS": business})


class RunnerTests(unittest.TestCase):
    def test_registered_e3_names_equal_the_ignored_rust_tests(self) -> None:
        names = set()
        for path in (ROOT / "crates/ingestion/tests/journal_e3").glob("*.rs"):
            text = path.read_text()
            names |= {f"{path.stem}::{name}" for name in re.findall(r'#\[ignore = "[^"]+"\]\s*async fn (\w+)', text)}
            self.assertEqual(len(re.findall(r"#\[tokio::test", text)), len(re.findall(r"#\[ignore = ", text)), path.name)
        self.assertEqual(names, set(e3.EXPECTED_TESTS))
        self.assertGreaterEqual(len(names), 20)

    def test_summary_requires_one_complete_result(self) -> None:
        ok = "test result: ok. 24 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 30s\n"
        self.assertEqual(e3.parse_summary(ok), (24, 0, 0, 0))
        self.assertIsNone(e3.parse_summary(""))
        self.assertIsNone(e3.parse_summary(ok + ok))
        self.assertEqual(e3.parse_summary(ok.replace("0 filtered", "3 filtered")), (24, 0, 0, 3))

    def test_cargo_command_selects_feature_and_target(self) -> None:
        self.assertEqual(e3.CARGO[-4:], ["--features", "test-hooks", "--test", "journal_e3"])
        self.assertIn("synchronous_standby_names = 'journal_standby'", Path(e3.__file__).read_text())
        self.assertIn("rm", Path(e3.__file__).read_text().split("def close", 1)[1].split("def psql", 1)[0])


class MigrationTests(unittest.TestCase):
    def test_s3_migration_activates_only_ingest_writer(self) -> None:
        sql = (MIGRATIONS / "202611170001_journal_ingest_writer.up.sql").read_text()
        statements = [line for line in sql.splitlines() if re.match(r"\s*(GRANT|ALTER ROLE|REVOKE)", line)]
        self.assertTrue(all("worker_reader" not in line and "ledger_journal" not in line and "failover" not in line for line in statements))
        self.assertIn("GRANT pg_monitor TO journal_owner WITH INHERIT TRUE, SET FALSE;", sql)
        self.assertNotRegex(sql, r"GRANT\s+INSERT\s+ON\s+journal\.event", "no table-wide INSERT")
        self.assertNotRegex(sql, r"PASSWORD", "credentials never live in a migration")

    def test_s2_follow_ups_replace_bodies_in_a_new_migration(self) -> None:
        sql = (MIGRATIONS / "202611170002_journal_s2_followups.up.sql").read_text()
        self.assertIn("NOT isfinite(v_next_at) OR NOT isfinite(v_until)", sql)
        self.assertIn("v_next_at > clock_timestamp() OR v_until > clock_timestamp()", sql)
        self.assertIn("current_setting('transaction_isolation') <> 'read committed'", sql)
        self.assertEqual(sql.count("CREATE OR REPLACE FUNCTION"), 2)
        for merged in ("202611160001", "202611160002", "202611160003"):
            self.assertNotIn(merged + "_", sql)


if __name__ == "__main__":
    suite = unittest.TestSuite(unittest.defaultTestLoader.loadTestsFromTestCase(case)
                               for case in (IngestPolicyTests, LockHashTests, RunnerTests, MigrationTests))
    assert suite.countTestCases() == 9, "S3 selftest discovery silently changed"
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)
