#!/usr/bin/env python3
"""Offline cut migration/ACL proof regressions (no PostgreSQL required)."""
from __future__ import annotations

import importlib.util
import json
import re
import sqlite3
import sys
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
SCRIPTS = ROOT / "scripts/ci"
sys.path.insert(0, str(SCRIPTS))
import journal_acl as acl
import cp_source_checks as source

CODECS = "crates/ingestion/src/budget_sampler/mirror_rows.rs"


class Domain:
    def __init__(self, altered: str = "") -> None:
        self.altered = altered

    def run(self, sql: str) -> str:
        if "pg_attribute" in sql:
            return "1" if self.altered == "columns" else "2"
        name = next(name for name in acl.COUNTED_CHECKS if f"counted_{name}_check" in sql)
        return "t\ttrue" if name == self.altered else "t\t" + acl.COUNTED_CHECKS[name]


class CountedTests(unittest.TestCase):
    def test_budget_read_transfers_only_current_quota_cells(self) -> None:
        rust = (ROOT / "crates/ingestion/src/journal_pg/sql.rs").read_text()
        query = next(query for query in re.findall(r'sqlx::query\("([^"\n]+)"\)', rust)
                     if query.startswith("SELECT b.scope,"))
        predicate = query.split(" WHERE b.scope IN ", 1)[1]
        with closing(sqlite3.connect(":memory:")) as db:
            db.execute("ATTACH DATABASE ':memory:' AS journal")
            db.execute("CREATE TABLE journal.budget_snapshot (scope,organization_id,written_at)")
            db.executemany("INSERT INTO journal.budget_snapshot VALUES (?,?,?)",
                           [("quota", org, 1) for org in range(2501) for _ in range(12)]
                           + [("quota", 9999, 2)] * 12
                           + [("global", None, 2), ("organization", 9999, 2)])
            rows = db.execute("SELECT b.scope,b.organization_id FROM journal.budget_snapshot b WHERE b.scope IN " + predicate).fetchall()
            self.assertEqual(len(rows), 14)
            self.assertEqual(sum(scope == "quota" for scope, _ in rows), 12)
            db.execute("DELETE FROM journal.budget_snapshot WHERE scope='global'")
            self.assertEqual(db.execute("SELECT count(*) FROM journal.budget_snapshot b WHERE b.scope IN " + predicate).fetchone()[0], 1)

    def test_verified_epoch_readiness_does_not_require_clearing_its_operation(self) -> None:
        source = (ROOT / "crates/ingestion/src/journal_pg/sql.rs").read_text()
        expression = source.split("COALESCE(m.phase =", 1)[1].split(", b.written_at FROM", 1)[0]
        expression = "COALESCE(m.phase =" + expression
        columns = {alias: sorted(set(re.findall(rf"\b{alias}\.(\w+)", expression)))
                   for alias in ("m", "b")}
        with closing(sqlite3.connect(":memory:")) as db:
            for alias, names in columns.items():
                db.execute(f"CREATE TABLE {alias} ({','.join(names)})")

            def ready(meta: dict[str, object], seed: dict[str, object]) -> bool:
                for alias, values in (("m", meta), ("b", seed)):
                    names = columns[alias]
                    db.execute(f"DELETE FROM {alias}")
                    db.execute(f"INSERT INTO {alias} VALUES ({','.join('?' for _ in names)})",
                               [values.get(name) for name in names])
                return bool(db.execute(f"SELECT {expression} FROM m,b").fetchone()[0])

            genesis = dict(phase="active", operation_id=None, generation=1, epoch=1,
                           dataset_id="dataset", activation_id="activation")
            self.assertTrue(ready(genesis, {}))
            self.assertFalse(ready(dict(genesis, generation=2), {}))
            self.assertFalse(ready(dict(genesis, operation_id="operation"), {}))
            for field in columns["b"]:
                self.assertFalse(ready(genesis, {field: "unexpected"}), field)
            meta = dict(genesis, generation=2, epoch=2, operation_id="operation")
            seed = dict(seed_phase="verified", seeded_epoch=2, seed_target_epoch=2,
                        seed_target_dataset_id="dataset", seed_target_activation_id="activation",
                        seed_cut_epoch=2, seed_cut_dataset_id="dataset", seed_cut_activation_id="activation",
                        seed_op_id="operation")
            self.assertTrue(ready(meta, seed))
            for field in ("seeded_epoch", "seed_target_epoch", "seed_target_dataset_id",
                          "seed_target_activation_id", "seed_cut_epoch", "seed_cut_dataset_id",
                          "seed_cut_activation_id", "seed_phase"):
                self.assertFalse(ready(meta, dict(seed, **{field: "foreign"})), field)

    def test_exact_domain_detects_every_missing_or_weakened_constraint(self) -> None:
        acl.check_counted_domain(Domain())
        for name in [*acl.COUNTED_CHECKS, "columns"]:
            with self.subTest(name=name), self.assertRaises(AssertionError):
                acl.check_counted_domain(Domain(name))

    def test_migration_is_nullable_global_reversible_and_no_grants(self) -> None:
        base = ROOT / "migrations/journal/202612010001_journal_counted_cursor"
        up = base.with_suffix(".up.sql").read_text()
        down = base.with_suffix(".down.sql").read_text()
        self.assertEqual(re.findall(r"ADD COLUMN (\w+)", up), ["counted_epoch", "counted_txid"])
        self.assertNotRegex(re.sub(r"--[^\n]*", "", up), r"\b(?:GRANT|REVOKE|DEFAULT)\b")
        for source in (up, down):
            self.assertTrue(source.rstrip().endswith("RESET ROLE;"))
        for name in ("scope", "origin"):
            self.assertIn(f"DROP CONSTRAINT budget_snapshot_counted_{name}_check", down)
        manifest = json.loads((ROOT / "migrations/journal/schema_manifest.json").read_text())
        columns = manifest["tables"]["budget_snapshot"]["columns"]
        self.assertEqual({name: columns[name]["type"] for name in ("counted_epoch", "counted_txid")},
                         {"counted_epoch": "integer", "counted_txid": "xid8"})

    def test_publication_binds_exact_cycle_cut_with_cursor_in_same_transaction(self) -> None:
        cycle = (ROOT / "crates/ingestion/src/budget_sampler/cycle.rs").read_text()
        sql = (ROOT / "crates/ingestion/src/budget_sampler/sql.rs").read_text()
        self.assertLess(cycle.index("sql::move_cursor"), cycle.index("sql::publish"))
        self.assertIn("position: read.to", cycle)
        for text in (".bind(published.counted.origin.epoch)", "published.counted.position.map(|position| position.txid.to_string())",
                     "counted_epoch = EXCLUDED.counted_epoch", "counted_txid = EXCLUDED.counted_txid"):
            self.assertIn(re.sub(r"\s+", "", text), re.sub(r"\s+", "", sql))

    def test_anomaly_reads_use_existing_organization_leading_index_and_bounded_raw_probe(self) -> None:
        rust = (ROOT / "crates/ingestion/src/budget_sampler/anomaly.rs").read_text()
        queries = re.findall(r'sqlx::query\("([^"\n]+)"\)', rust)
        organizations = [query for query in queries if query.startswith("SELECT organization_id FROM journal.quota_usage")]
        self.assertEqual(len(organizations), 2)
        self.assertTrue(all("ORDER BY organization_id LIMIT 1" in query for query in organizations))
        self.assertTrue(any("organization_id > $1" in query for query in organizations))
        hourly = next(query for query in queries if query.startswith("WITH genuine AS MATERIALIZED"))
        self.assertIn("q.organization_id=ANY($1::uuid[]) AND q.hour_utc=ANY($2::timestamptz[])", hourly)
        self.assertIn("earlier.organization_id=p.organization_id AND earlier.project_id=p.project_id", hourly)
        self.assertIn("NOT earlier.seeded AND earlier.hour_utc<$3::timestamptz LIMIT 1", hourly)
        self.assertNotIn("min(", hourly.lower())
        self.assertIn("HAVING bool_or(q.env_kind=1) AND NOT bool_or(q.seeded)", hourly)
        self.assertLess(hourly.index("NOT bool_or(q.seeded)"), hourly.index("sum(q.count)"))
        self.assertNotIn("::bigint", hourly)
        self.assertIn("raw_projects AS MATERIALIZED", hourly)
        schema = (ROOT / "migrations/journal/202611160001_journal_schema.up.sql").read_text()
        self.assertIn("PRIMARY KEY (organization_id, project_id, env_kind, source_class, bill_class, hour_utc)", schema)

    def test_actual_anomaly_query_recognizes_raw_sentinel_older_than_eight_days(self) -> None:
        rust = (ROOT / "crates/ingestion/src/budget_sampler/anomaly.rs").read_text()
        query = next(query for query in re.findall(r'sqlx::query\("([^"\n]+)"\)', rust)
                     if query.startswith("WITH genuine AS MATERIALIZED"))
        # Execute the production SQL with only PostgreSQL-to-SQLite dialect
        # adaptation. Integer UTC hours retain every ordering/equality boundary.
        query = query.replace("q.organization_id=ANY($1::uuid[])", "q.organization_id IN ('org')")
        query = query.replace("q.hour_utc=ANY($2::timestamptz[])",
                              "q.hour_utc IN (0,-24,-48,-72,-96,-120,-144,-168)")
        query = query.replace("$3::timestamptz", "-168").replace("::text", "")
        query = query.replace("bool_or(", "max(")
        with closing(sqlite3.connect(":memory:")) as db:
            db.execute("CREATE TABLE quota_usage (organization_id,project_id,hour_utc,env_kind,bill_class,count,seeded)")
            db.execute("CREATE TABLE budget_snapshot (scope,seeded_epoch)")
            db.execute("INSERT INTO budget_snapshot VALUES ('global',2)")
            query = query.replace("journal.quota_usage", "quota_usage")
            query = query.replace("journal.budget_snapshot", "budget_snapshot")
            db.executemany("INSERT INTO quota_usage VALUES ('org','project',?,1,1,7,0)",
                           [(-24 * day,) for day in range(8)])
            self.assertEqual([row[5] for row in db.execute(query)], [1] * 8,
                             "partial first raw hour cannot establish eight complete samples")
            db.execute("INSERT INTO quota_usage VALUES ('org','project',-240,1,1,1,1)")
            self.assertEqual([row[5] for row in db.execute(query)], [1] * 8,
                             "folded old evidence cannot establish the baseline")
            db.execute("UPDATE quota_usage SET seeded=0 WHERE hour_utc=-240")
            self.assertEqual([row[5] for row in db.execute(query)], [0] * 8,
                             "a raw day -10 sentinel establishes all eight samples after restart")

    def test_seeded_groups_are_excluded_before_exact_sums_and_overflow_is_local(self) -> None:
        rust = (ROOT / "crates/ingestion/src/budget_sampler/anomaly.rs").read_text()
        query = next(query for query in re.findall(r'sqlx::query\("([^"\n]+)"\)', rust)
                     if query.startswith("WITH genuine AS MATERIALIZED"))
        query = query.replace("q.organization_id=ANY($1::uuid[])", "q.organization_id IN ('org')")
        query = query.replace("q.hour_utc=ANY($2::timestamptz[])", "q.hour_utc IN (0,-24)")
        query = query.replace("$3::timestamptz", "-168").replace("::text", "")
        query = query.replace("bool_or(", "max(")
        query = query.replace("journal.quota_usage", "quota_usage").replace("journal.budget_snapshot", "budget_snapshot")

        class ExactSum:
            def __init__(self) -> None:
                self.total: int = 0

            def step(self, value: int | str) -> None:
                self.total += int(value)

            def finalize(self) -> str:
                return str(self.total)

        with closing(sqlite3.connect(":memory:")) as db:
            db.create_aggregate("sum", 1, ExactSum)
            db.execute("CREATE TABLE quota_usage (organization_id,project_id,hour_utc,env_kind,bill_class,count,seeded)")
            db.execute("CREATE TABLE budget_snapshot (scope,seeded_epoch)")
            db.execute("INSERT INTO budget_snapshot VALUES ('global',NULL)")
            maximum = 2**63 - 1
            db.executemany("INSERT INTO quota_usage VALUES ('org',?,0,1,1,?,?)", [
                ('seeded',maximum,1), ('seeded',maximum,0),
                ('overflow',maximum,0), ('overflow',1,0), ('healthy',50001,0),
            ])
            rows = {row[0]: row for row in db.execute(query)}
            self.assertNotIn('seeded', rows, "mixed seed/raw group is excluded in its entirety")
            self.assertEqual(rows['overflow'][2], str(2**63), "numeric overflow reaches per-group Rust validation")
            self.assertEqual(rows['healthy'][2], '50001', "healthy group survives another group's overflow")


class MirrorBoundaryTests(unittest.TestCase):
    def scan(self, text: str, target: str = CODECS) -> tuple[list, list]:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            files = {path: f'pub fn f() {{ sqlx::migrate!("{relative}"); }}'
                     for path, relative in source.REGISTERED_MIGRATORS}
            for path, content in {**files, target: text}.items():
                destination = root / path
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_text(content)
            with patch.object(source.policy_module, "ROOT", root):
                return source.scan_queries()

    def test_only_exact_composite_derive_is_admitted(self) -> None:
        self.assertEqual(self.scan("#[derive(Clone, sqlx::Type)] struct State {}"), ([], []))
        for text, path in [
            ("#[derive(sqlx::Type)] struct State {}", "crates/storage/src/foreign.rs"),
            ("fn f() { sqlx::Type::execute(); }", CODECS),
            ("fn f() { sqlx::query_scalar(\"SELECT 1\"); }", CODECS),
            ("use sqlx::Type;", CODECS),
        ]:
            with self.subTest(text=text, path=path), self.assertRaisesRegex(ValueError, "unsupported SQLx"):
                self.scan(text, path)

    def test_reporting_error_classifier_is_exact_file_and_metadata_only(self) -> None:
        classifier = "crates/ingestion/src/budget_sampler/error.rs"
        for variant in ("Io", "Protocol", "Tls", "Database", "RowNotFound"):
            text = f"fn inspect() {{ let _ = sqlx::Error::{variant}; }}"
            self.assertEqual(self.scan(text, classifier), ([], []))
            with self.assertRaisesRegex(ValueError, "unsupported SQLx"):
                self.scan(text, "crates/ingestion/src/budget_sampler/anomaly.rs")
        for text in ("fn f() { sqlx::Error::PoolTimedOut; }",
                     "fn f() { sqlx::query_scalar(\"SELECT 1\"); }",
                     "fn f() { sqlx::error::Other; }"):
            with self.subTest(text=text), self.assertRaisesRegex(ValueError, "unsupported SQLx"):
                self.scan(text, classifier)

    def test_real_path_registry_contains_both_product_fixtures(self) -> None:
        spec = importlib.util.spec_from_file_location("ingest_real_path_quota", SCRIPTS / "ingest_real_path.py")
        assert spec and spec.loader
        runner = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(runner)
        for module in ("quota_mirror", "quota_anomaly"):
            rust = (ROOT / f"crates/ingest/tests/real_path/{module}.rs").read_text()
            names = {f"{module}::{name}" for name in re.findall(r"async fn (\w+)\(\) \{", rust)
                     if name.startswith(("binary_", "actual_"))}
            self.assertTrue(names)
            self.assertLessEqual(names, runner.EXPECTED_TESTS)


if __name__ == "__main__":
    unittest.main()
