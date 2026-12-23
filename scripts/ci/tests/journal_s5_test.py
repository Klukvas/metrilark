#!/usr/bin/env python3
"""DB-free tests of the 2-01 S5 CI additions (readback checks, E5 fixture helpers, policy)."""
from __future__ import annotations

import copy
import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

CI = Path(__file__).resolve().parents[1]


def load(name: str) -> Any:
    spec = importlib.util.spec_from_file_location(name, CI / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules.setdefault(name, module)
    spec.loader.exec_module(module)
    return module


checks = load("journal_readback_checks")
e5 = load("journal_e5")
acl = load("journal_acl")


class ForcedCheckpoint(unittest.TestCase):
    def tree(self, files: dict[str, str]) -> Path:
        root = Path(tempfile.mkdtemp())
        for path, text in files.items():
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            (root / path).write_text(text)
        self.addCleanup(lambda: __import__("shutil").rmtree(root))
        return root

    def test_clean_tree_and_comments_pass(self) -> None:
        root = self.tree({
            "crates/ingestion/src/a.rs": '// never CHECKPOINT or pg_checkpoint()\nfn f() { let _ = "SELECT pg_catalog.current_setting(\'checkpoint_timeout\')"; }\n',
            "migrations/journal/1.up.sql": "-- no CHECKPOINT here\nSELECT 1;\n",
        })
        self.assertEqual(checks.forced_checkpoint_paths(root), [])

    def test_each_forced_path_is_found(self) -> None:
        for text in ('fn f() { let _ = "CHECKPOINT"; }', 'fn f() { let _ = "SELECT pg_checkpoint()"; }',
                     "fn f() { let _ = \"SELECT set_config('checkpoint_timeout', '30s', false)\"; }",
                     'fn f() { let _ = "SET checkpoint_timeout = 30"; }'):
            root = self.tree({"crates/ingestion/src/journal_lifecycle/x.rs": text})
            self.assertEqual(checks.forced_checkpoint_paths(root), ["crates/ingestion/src/journal_lifecycle/x.rs"], text)
        root = self.tree({"migrations/journal/2.up.sql": "CHECKPOINT;\n"})
        self.assertEqual(checks.forced_checkpoint_paths(root), ["migrations/journal/2.up.sql"])


class Registration(unittest.TestCase):
    def test_e5_list_matches_the_sources(self) -> None:
        self.assertEqual(checks.e5_tests(checks.ROOT), set(e5.EXPECTED_TESTS))
        self.assertEqual(checks.registration(checks.ROOT), [])
        self.assertEqual(checks.actor_contract(checks.ROOT), [])

    def test_leader_ownership_is_read_only_on_the_current_session(self) -> None:
        policy = json.loads(acl.POLICY.read_text())
        query = "SELECT EXISTS (SELECT FROM pg_catalog.pg_locks AS l WHERE l.locktype = 'advisory' AND l.pid = pg_catalog.pg_backend_pid() AND l.classid = 10601::oid AND l.objid = 3::oid AND l.objsubid = 2::int2 AND l.mode = 'ExclusiveLock' AND l.granted)"
        self.assertEqual(len(policy["lifecycle_queries"]), 31)
        self.assertEqual(len(policy["sampler_queries"]), 76)
        self.assertEqual(sum(path in {acl.SAMPLER_MODULE + "sql.rs", acl.SAMPLER_MODULE + "sql/upkeep.rs"}
                             for path, _ in policy["sampler_queries"]), 36)
        self.assertIn(["crates/ingestion/src/journal_lifecycle/sql.rs", query], policy["lifecycle_queries"])
        source = (checks.ROOT / "crates/ingestion/src/journal_lifecycle/sql.rs").read_text()
        ownership = source.split("pub async fn owns_leader", 1)[1].split("/// Primary clock", 1)[0]
        self.assertIn(query, ownership)
        self.assertNotIn("pg_try_advisory_lock", ownership)
        # 2-31: the lock is taken only through the journal_maint leader function.
        leader = source.split("pub async fn leader", 1)[1].split("pub async fn owns_leader", 1)[0]
        self.assertIn('"SELECT journal.lifecycle_leader_try()"', leader)
        self.assertNotRegex(leader, r"pg_\w*advisory")

    def test_an_unregistered_test_is_reported(self) -> None:
        root = Path(tempfile.mkdtemp())
        self.addCleanup(lambda: __import__("shutil").rmtree(root))
        suite = root / "crates/ingestion/tests/journal_e5"
        suite.mkdir(parents=True)
        (suite / "extra.rs").write_text("#[tokio::test]\n#[ignore]\nasync fn surprise() {}\n")
        self.assertEqual(checks.e5_tests(root), {"extra::surprise"})
        self.assertTrue(checks.registration(root))


class Fixture(unittest.TestCase):
    def test_release_actor_carries_no_test_hook(self) -> None:
        e5.check_markers(b"\x7fELF ... journal_readback ...")
        for marker in e5.HOOK_MARKERS:
            with self.assertRaises(RuntimeError):
                e5.check_markers(b"prefix" + marker + b"suffix")

    def test_config_text_has_exactly_the_closed_keys(self) -> None:
        text = e5.config_text("slot_b", "11111111-1111-4111-8111-111111111111", e5.STANDBY_RECEIPTS)
        keys = [line.split("=", 1)[0] for line in text.splitlines() if line and not line.startswith("#")]
        self.assertEqual(keys, ["pgdata", "node_slot", "node_incarnation", "receipts_dir", "socket_dir", "database"])
        self.assertIn("pgdata=/var/lib/postgresql/18/docker\n", text)

    def test_pinned_rust_image_matches_the_toolchain(self) -> None:
        toolchain = (checks.ROOT / "rust-toolchain.toml").read_text()
        version = e5.RUST_IMAGE.split(":", 1)[1].split("-", 1)[0]
        self.assertIn(f'channel = "{version}"', toolchain)
        self.assertRegex(e5.RUST_IMAGE, r"@sha256:[0-9a-f]{64}$")

    def test_only_owned_container_names(self) -> None:
        import re
        pattern = r"metrilark-journal-e5-[0-9a-f]{12}(-primary|-standby)?"
        self.assertTrue(re.fullmatch(pattern, "metrilark-journal-e5-0123456789ab-primary"))
        self.assertFalse(re.fullmatch(pattern, "metrilark-journal-e3-0123456789ab-primary"))
        self.assertFalse(re.fullmatch(pattern, "cp-ci-1"))


class Policy(unittest.TestCase):
    def test_s5_policy_shape(self) -> None:
        policy = acl.load()
        # The policy version moves with later S; the S5 rows stay.
        self.assertRegex(policy["version"], r"^(?:4-08-S16-|3-03-S[134]-|3-02-S[15]-|2-40-|2-01-S[5-8]-|2-31-)")
        self.assertIn("journal_maint", policy["login"])
        self.assertEqual(policy["partition_schema"]["create"], ["journal_maint"])
        names = {entry["name"]: entry for entry in policy["functions"]}
        for name in ("readback_append", "readback_capture", "readback_export", "readback_sql_witness", "readback_writer_horizon",
                     "lifecycle_create_leaf", "lifecycle_stage_leaf", "readback_open_operations"):
            self.assertEqual(names[name]["acl"], "{journal_owner=X/journal_owner,journal_maint=X/journal_owner}", name)
        self.assertEqual(names["readback_reader_state"]["acl"], "{journal_owner=X/journal_owner}")
        self.assertIn(["journal_owner", "pg_stat_file(text,boolean)"], policy["catalog_function_execute"])
        self.assertNotIn(["journal_maint", "pg_stat_file(text,boolean)"], policy["catalog_function_execute"])

    def test_invalid_partition_or_language_policy_is_refused(self) -> None:
        base = json.loads(acl.POLICY.read_text())
        variants = []
        broken = copy.deepcopy(base)
        del broken["partition_schema"]["create"]
        variants.append(broken)
        broken = copy.deepcopy(base)
        broken["partition_schema"]["create"] = ["failover"]
        variants.append(broken)
        broken = copy.deepcopy(base)
        broken["language_acl"]["sql"] = "{=U/postgres,postgres=U/postgres}"
        variants.append(broken)
        broken = copy.deepcopy(base)
        broken["functions"] = [dict(entry, acl="{journal_owner=X/journal_owner,ingest_writer=X/journal_owner}") if entry["name"] == "readback_capture" else entry for entry in base["functions"]]
        variants.append(broken)
        for policy in variants:
            with self.assertRaises((ValueError, KeyError)):
                acl.product_functions(policy)
                acl.partition_schema(policy)


if __name__ == "__main__":
    unittest.main(verbosity=1)
