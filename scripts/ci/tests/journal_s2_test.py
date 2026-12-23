#!/usr/bin/env python3
"""DB-free S2 regressions: routine policy, catalog exclusions, closed JSON shapes, E2 registry."""
from __future__ import annotations

import contextlib
import copy
import importlib.util
import io
import json
import re
import sys
import unittest
from pathlib import Path
from types import ModuleType
from typing import Any
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]
MIGRATION = SCRIPTS.parents[1] / "migrations/journal/202611160002_journal_allocator_highwater.up.sql"


def load(name: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


acl = load("journal_acl")
schema = load("journal_schema")
support = load("journal_e2_support")


class RoutineSnapshot:
    """Replay the two journal routine queries of check_functions."""

    def __init__(self, policy: dict[str, Any]) -> None:
        self.rows = [[entry["name"], entry["arguments"], entry["call_arguments"], entry["result"], entry["owner"],
                      "t" if entry["security_definer"] else "f", entry["volatility"], entry["language"], "f",
                      acl.function_proconfig(entry), entry["acl"], entry["body_sha256"]]
                     for entry in policy["functions"]]
        self.grants = {(role, entry["name"]) for entry in policy["functions"] for role in acl.acl_grantees(entry)}
        self.functions = policy["functions"]
        self.roles = policy["roles"]
        # has_function_privilege counts inherited memberships (journal_installer, 4-07 S4).
        self.holders = {role: acl.effective_roles(policy, role) for role in policy["roles"]}

    def run(self, sql: str) -> str:
        if "has_function_privilege" in sql:
            rows = sorted([role, entry["name"], entry["arguments"], "t" if any((holder, entry["name"]) in self.grants for holder in self.holders[role]) else "f"]
                          for role in self.roles for entry in self.functions)
        else:
            rows = self.rows
        return "\n".join("\t".join(row) for row in rows)


class RoutinePolicyTests(unittest.TestCase):
    def test_policy_bodies_match_the_reviewed_migration_source(self) -> None:
        bodies = acl.migration_function_bodies()
        policy = acl.load()
        self.assertEqual(sorted(bodies), sorted(entry["name"] for entry in policy["functions"]))
        import hashlib
        for entry in policy["functions"]:
            self.assertEqual(hashlib.sha256(bodies[entry["name"]].encode()).hexdigest(), entry["body_sha256"], entry["name"])

    def test_policy_keeps_every_runtime_execute_closed(self) -> None:
        policy = acl.load()
        owners = {entry["name"]: entry["owner"] for entry in policy["functions"]}
        # S5 readback routines and the 2-33 open-round listing beside them.
        s5 = ("lifecycle_create_leaf", "lifecycle_stage_leaf", "privacy_close", "privacy_reopen", "readback_append",
              "readback_capture", "readback_export", "readback_open_operations", "readback_reader_state", "readback_sql_witness",
              "readback_writer_horizon")
        # 2-31 leader functions; processing_leader_try EXECUTE opens with 3-02 S1.
        leaders = ("lifecycle_leader_try", "cleanup_leader_try", "cleanup_leader_release", "sampler_leader_try", "processing_leader_try")
        self.assertEqual(owners, {"bootstrap_dataset": "journal_owner", "budget_snapshot_legacy_window": "journal_owner", "commit_processing": "journal_owner", "db_size": "journal_owner", "install_generation_bounds": "journal_installer",
                                  "key_stats": "journal_owner", "lock_keys": "journal_owner", "publish_generation": "journal_owner", "quota_usage_hourly": "journal_owner",
                                  "register_candidate": "journal_owner", "reserve_generation": "journal_owner", "standby_flush_lsn": "journal_owner",
                                  # 4-07 S4: failover's function of the processing leader key (D-3).
                                  "processing_leader_try_failover": "journal_owner",
                                  # 4-06 S7 journal_purge (acl.PURGE) beside the cleanup routines.
                                  **{name: "journal_owner" for name in (*s5, *acl.CLEANUP, *acl.PURGE, *leaders)}})
        grants = {entry["name"]: acl.acl_grantees(entry) for entry in policy["functions"]}
        # S3 ingest_writer, S5 journal_maint, S6 budget_sampler, 3-02 worker_reader, 3-03 ledger_journal,
        # 4-07 S4 failover (reserve_generation once journal_installer owns the installer, K-12).
        self.assertEqual({name: roles[1:] for name, roles in grants.items() if roles[1:]}, {
            "db_size": ["budget_sampler"], "install_generation_bounds": ["journal_owner"], "key_stats": ["budget_sampler"],
            "lock_keys": ["ingest_writer"], "standby_flush_lsn": ["ingest_writer", "worker_reader"],
            "commit_processing": ["worker_reader"], "processing_leader_try": ["worker_reader"],
            "quota_usage_hourly": ["ledger_journal", "failover"],
            "register_candidate": ["failover"], "reserve_generation": ["failover"], "publish_generation": ["failover"],
            "processing_leader_try_failover": ["failover"],
            "sampler_leader_try": ["budget_sampler"],
            "budget_snapshot_legacy_window": ["budget_sampler"],
            **{name: ["journal_maint"] for name in (*s5, *acl.CLEANUP, *acl.PURGE, *leaders[:3]) if name not in ("readback_reader_state", "privacy_reopen")}})
        bootstrap = next(entry for entry in policy["functions"] if entry["name"] == "bootstrap_dataset")
        self.assertEqual((bootstrap["security_definer"], bootstrap["acl"], bootstrap["search_path"]), (False, "{}", "pg_catalog, pg_temp"))

    def test_policy_loader_rejects_grants_shapes_and_order(self) -> None:
        base = acl.load()
        def mutate(index: int, **changes: Any) -> dict[str, Any]:
            policy = copy.deepcopy(base)
            policy["functions"][index] = {**policy["functions"][index], **changes}
            return policy
        index = {entry["name"]: i for i, entry in enumerate(base["functions"])}
        commit, installer, reserve, boot = (index[name] for name in ("commit_processing", "install_generation_bounds", "reserve_generation", "bootstrap_dataset"))
        owner = "{journal_owner=X/journal_owner"
        cases = {
            "foreign EXECUTE on commit_processing": mutate(commit, acl=owner + ",worker_reader=X/journal_owner,ingest_writer=X/journal_owner}"),
            "installer owned by the LOGIN journal_maint again": mutate(installer, owner="journal_maint", acl="{journal_maint=X/journal_maint,journal_owner=X/journal_maint}"),
            "reserve_generation EXECUTE beyond failover": mutate(reserve, acl=owner + ",failover=X/journal_owner,journal_maint=X/journal_owner}"),
            "PUBLIC EXECUTE": mutate(commit, acl=owner + ",=X/journal_owner}"),
            "grant option": mutate(commit, acl="{journal_owner=X*/journal_owner}"),
            "installer granted to maint runtime twice": mutate(installer, acl="{journal_installer=X/journal_installer,journal_owner=X/journal_installer,ingest_writer=X/journal_installer}"),
            "SECURITY INVOKER helper": mutate(commit, security_definer=False),
            "mutable search_path": mutate(commit, search_path="journal, pg_temp"),
            "foreign owner": mutate(commit, owner="postgres"),
            "bootstrap executable by its owner": mutate(boot, acl=owner + "}"),
            "bootstrap as SECURITY DEFINER": mutate(boot, security_definer=True),
            "bootstrap with journal on its path": mutate(boot, search_path="pg_catalog, journal, pg_temp"),
            "definer routine without row_security=off": mutate(commit, extra_config=[]),
            "row_security=off not last": mutate(commit, extra_config=["row_security=off", "TimeZone=UTC"]),
            "row_security=off twice": mutate(commit, extra_config=["row_security=off", "row_security=off"]),
            "invoker routine with row_security=off": mutate(boot, extra_config=["row_security=off"]),
        }
        extra = copy.deepcopy(base)
        extra["functions"][0] = {**extra["functions"][0], "comment": "x"}
        cases["extra key"] = extra
        unsorted = copy.deepcopy(base)
        unsorted["functions"].reverse()
        cases["unsorted overloads"] = unsorted
        duplicate = copy.deepcopy(base)
        duplicate["functions"].insert(1, duplicate["functions"][0])
        cases["duplicate overload"] = duplicate
        for label, policy in cases.items():
            with self.subTest(label), self.assertRaises(ValueError):
                acl.product_functions(policy)

    def test_exact_routine_catalog_passes(self) -> None:
        policy = acl.load()
        acl.check_functions(RoutineSnapshot(policy), policy)

    def test_routine_catalog_drift_is_red(self) -> None:
        policy = acl.load()
        def drift(edit: Any, reason: str) -> None:
            snapshot = RoutineSnapshot(policy)
            edit(snapshot)
            with self.assertRaisesRegex(AssertionError, reason):
                acl.check_functions(snapshot, policy)
        raw = "journal routine owner/SD/search_path/raw ACL/body"
        effective = "exact effective journal EXECUTE"
        commit_row = next(i for i, row in enumerate(RoutineSnapshot(policy).rows) if row[0] == "commit_processing")
        drift(lambda snap: snap.rows[commit_row].__setitem__(10, "{journal_owner=X/journal_owner,=X/journal_owner}"), raw)
        drift(lambda snap: snap.rows[commit_row].__setitem__(10, "{journal_owner=X*/journal_owner}"), raw)
        drift(lambda snap: snap.rows[commit_row].__setitem__(9, "null"), raw)
        drift(lambda snap: snap.rows[commit_row].__setitem__(11, "0" * 64), raw)
        drift(lambda snap: snap.rows[commit_row].__setitem__(5, "f"), raw)
        quota = next(i for i, row in enumerate(RoutineSnapshot(policy).rows) if row[0] == "quota_usage_hourly")
        boot = next(i for i, row in enumerate(RoutineSnapshot(policy).rows) if row[0] == "bootstrap_dataset")
        drift(lambda snap: snap.rows[quota].__setitem__(2, snap.rows[quota][1]), raw)  # DEFAULT removed
        drift(lambda snap: snap.rows[boot].__setitem__(5, "t"), raw)  # bootstrap became SECURITY DEFINER
        drift(lambda snap: snap.rows[boot].__setitem__(10, "{journal_owner=X/journal_owner}"), raw)
        drift(lambda snap: snap.grants.add(("journal_maint", "bootstrap_dataset")), effective)
        drift(lambda snap: snap.rows.append(["commit_processing", "x integer", "x integer", "boolean", "journal_owner", "t", "v", "sql", "f", "null", "null", "0" * 64]), raw)
        drift(lambda snap: snap.grants.add(("ingest_writer", "commit_processing")), effective)
        drift(lambda snap: snap.grants.add(("failover", "install_generation_bounds")), effective)
        drift(lambda snap: snap.grants.add(("journal_maint", "install_generation_bounds")), effective)
        drift(lambda snap: snap.grants.discard(("journal_owner", "install_generation_bounds")), effective)

    def test_catalog_exclusions_name_exact_policy_overloads_only(self) -> None:
        catalog = acl.catalog
        policy = acl.load()
        with patch.object(catalog, "query", return_value=[]) as query:
            catalog.policy_exclusions(None, policy)
        sql = query.call_args.args[1]
        for entry in policy["functions"]:
            self.assertIn(f"p.proname='{entry['name']}' AND pg_get_function_identity_arguments(p.oid)='{entry['arguments']}'", sql)
        with patch.object(catalog, "query", return_value=[]) as query:
            catalog.policy_exclusions(None, {**policy, "functions": []})
        self.assertIn("pronamespace='journal'::regnamespace AND (false)", query.call_args.args[1])


class ClosedShapeTests(unittest.TestCase):
    def migration_keys(self, function: str) -> list[str]:
        text = MIGRATION.read_text()
        body = text.split(f"CREATE FUNCTION journal.{function}(", 1)[1]
        block = re.search(r"ARRAY\[('[a-z0-9_]+'(?:,\s*'[a-z0-9_]+')*)\] THEN", body, re.S)
        assert block is not None
        return re.findall(r"'([a-z0-9_]+)'", block.group(1))

    def test_fixture_exposure_has_exactly_the_closed_v1_keys(self) -> None:
        body = support.exposure("advancing", cut=None, to=("5", 1), rows=1, min_at="2026-01-01T00:00:00+00:00",
                                observed_h="9", cycle="00000000-0000-4000-8000-000000000000", dataset="d", activation="a")
        keys = self.migration_keys("commit_processing")
        self.assertEqual(sorted(body), keys)
        self.assertEqual(keys, sorted(keys))
        self.assertLessEqual(len(json.dumps(body)), 4096)

    def test_fixture_evidence_has_exactly_the_closed_v1_keys(self) -> None:
        meta = {"dataset_id": "d", "activation_id": "a", "assignment_id": "s", "designated_target": "slot_b",
                "target_incarnation": "i", "generation": 1}
        high = {"txid": None, "seq": None, "closed_h": None}
        with patch.object(support, "record", side_effect=[meta, high]), patch.object(support, "value", return_value="0/3000060"):
            body = support.evidence(None, operation="o", receipt="r", coverage="c")
        keys = self.migration_keys("reserve_generation")
        self.assertEqual(sorted(body), keys)
        self.assertEqual(keys, sorted(keys))

    def test_generation_ranges_use_checked_wide_bounds(self) -> None:
        width = support.WIDTH
        self.assertEqual(support.bounds(1), (1, width))
        self.assertEqual(support.bounds(2), (width + 1, 2 * width))
        self.assertEqual(support.bounds(support.MAX_GENERATION)[1], support.LAST_MAX_SEQ)
        self.assertLess(support.LAST_MAX_SEQ, support.MAX_I64)
        for generation in (0, support.MAX_GENERATION + 1):
            with self.subTest(generation=generation), self.assertRaises(AssertionError):
                support.bounds(generation)


class E2RegistryTests(unittest.TestCase):
    def test_every_case_function_is_registered_once(self) -> None:
        cases = schema.e2_cases()
        names = [name for name, _ in cases]
        self.assertEqual(len(names), len(set(names)))
        for module_name in schema.E2_MODULES:
            module = sys.modules[module_name]
            defined = sorted(name.removeprefix("case_") for name in vars(module) if name.startswith("case_"))
            self.assertEqual(sorted(name for name, _ in module.CASES), defined, module_name)
        for required in ("reserve_first_e1_e2_seqstart1", "cache_gt1_no_overlap", "aborted_allocations_gap",
                         "exhaustion_last_range_overflow", "uncertain_crash_retry", "durable_offsets_unchanged",
                         "reserve_same_operation_other_evidence", "raw_rights_negatives", "commit_atomic_outer_rollback",
                         "commit_unbound_foreign_sibling_closed", "exposure_int64_checked", "signed_int64_mappings",
                         "commit_bottom_to_first101", "r7_clock_regression_1159_after_old_b12", "r7_below_new_not_old_floor",
                         "r7_poison_sticky_expiry_and_fork", "commit_retry_stale_rerun_after_crash", "r7_init_clear_missing",
                         "r7_full_gap_unknown", "r7_lineage_forged_sibling_missing_closed", "r7_retry_accounting_without_certificate",
                         "bootstrap_dataset_receipt", "bootstrap_dataset_refusals", "ledger_position_backfill",
                         "commit_retry_session_datestyle_timezone",
                         "r5_future_to_hour_unavailable",
                         "r5_cp40h_j30h_full_hourly", "r5_hourly_distribution_not_total", "r5_folded_only_seed",
                         "r5_two_seeds_generation", "r5_missing_body_gap", "r5_window_not_applicable_or_unavailable", "r5_scope_all_one",
                         "r5_retention_boundary_utc_hours", "commit_retry_exposure_timestamp_forms", "commit_processed_until_floor_rule"):
            self.assertIn(required, names)
        self.assertIn("E2 {executed} cases", Path(schema.__file__).read_text())
        # m-f: the redrive snapshot covers journal routines (owner/ACL/SD/config/body).
        import inspect
        migrate = inspect.getsource(schema.migrate)
        for contract in ("pg_proc p WHERE p.pronamespace='journal'::regnamespace", "p.proacl", "p.prosecdef", "p.proconfig", "sha256(convert_to(p.prosrc"):
            self.assertIn(contract, migrate)

    def test_run_cases_isolates_clones_and_restores_nologin_on_failure(self) -> None:
        class Cluster:
            def __init__(self) -> None:
                self.sql: list[str] = []
            def run(self, sql: str) -> str:
                self.sql.append(sql)
                return ""
        class Database:
            def __init__(self, name: str, cluster: Cluster) -> None:
                self.name, self.cluster = name, cluster
                self.harness_databases = {name}
                self.statements: list[str] = []
            def clone(self, name: str) -> Database:
                self.harness_databases.add(name)
                return Database(name, self.cluster)
            def run(self, sql: str) -> str:
                self.statements.append(sql)
                return "0" if sql.startswith("SELECT count(*)") else ""
        pg = Database("journal_s1", Cluster())
        seen: list[str] = []
        def broken(db: Any) -> None:
            seen.append(db.name)
            raise AssertionError("case failed")
        with patch.object(support, "grant_future") as grant, contextlib.redirect_stdout(io.StringIO()):
            with self.assertRaisesRegex(AssertionError, "case failed"):
                support.run_cases(pg, [("first_case", lambda db: seen.append(db.name)), ("broken_case", broken)])
        self.assertEqual(seen, ["journal_e2_first_case", "journal_e2_broken_case"])
        self.assertEqual(grant.call_count, 2)
        self.assertEqual(pg.harness_databases, {"journal_s1"})
        self.assertEqual([sql for sql in pg.cluster.sql if sql.startswith("DROP DATABASE")],
                         ['DROP DATABASE "journal_e2_first_case" WITH (FORCE)', 'DROP DATABASE "journal_e2_broken_case" WITH (FORCE)'])
        self.assertEqual([sql for sql in pg.statements if "NOLOGIN" in sql],
                         [f"ALTER ROLE {role} NOLOGIN" for role in support.FUTURE_ROLES])

    def test_future_grants_never_reach_the_product_database(self) -> None:
        statements: list[str] = []
        clone = type("Clone", (), {"name": "journal_e2_probe"})()
        with patch.object(support, "run", side_effect=lambda db, sql, *a, **k: statements.append(sql) or ""):
            support.grant_future(clone)
        self.assertEqual(len(statements), 1)
        self.assertIn('GRANT CONNECT ON DATABASE "journal_e2_probe"', statements[0])
        self.assertNotIn("journal_s1", statements[0])


if __name__ == "__main__":
    suite = unittest.TestSuite(unittest.defaultTestLoader.loadTestsFromTestCase(case)
                               for case in (RoutinePolicyTests, ClosedShapeTests, E2RegistryTests))
    assert suite.countTestCases() == 12, "S2 selftest discovery silently changed"
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)
