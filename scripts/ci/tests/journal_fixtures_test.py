#!/usr/bin/env python3
"""Offline regression coverage for emitted journal fixture SQL and diagnostics."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import re
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "journal_fixtures.py"
spec = importlib.util.spec_from_file_location("journal_fixtures", SCRIPT)
assert spec is not None and spec.loader is not None
fixtures = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixtures)


def sql_values(body: str) -> list[str]:
    """Split the fixed fixture VALUES list, respecting nested calls and strings."""
    values: list[str] = []
    start = depth = 0
    quoted = False
    for index, char in enumerate(body):
        if char == "'":
            quoted = not quoted
        elif not quoted:
            if char == "(":
                depth += 1
            elif char == ")":
                depth -= 1
            elif char == "," and depth == 0:
                values.append(body[start:index].strip())
                start = index + 1
    return [*values, body[start:].strip()]


class FixtureSnapshot:
    def __init__(self, error: str = "") -> None:
        self.error = error
        self.queries: list[str] = []

    def run(self, sql: str, *, fail: bool = False) -> str:
        self.queries.append(sql)
        return self.error if fail else "0"


class JournalFixtureTests(unittest.TestCase):
    def test_emitted_tuple_and_seed_values_have_explicit_xid8_casts(self) -> None:
        statements: list[str] = []
        constraints: list[str] = []

        def capture(pg: object, sql: str, *args: object, **kwargs: object) -> None:
            statements.append(sql)

        def capture_negative(pg: object, sql: str, constraint: str) -> None:
            capture(pg, sql)
            constraints.append(constraint)

        # Run the real fixture builders, without pretending to execute PostgreSQL.
        with patch.object(fixtures, "accepted", side_effect=capture), patch.object(fixtures, "rejected", side_effect=capture_negative), patch.object(fixtures, "first_event"), patch.object(fixtures, "signed"), patch.object(fixtures, "readback_phases"), contextlib.redirect_stdout(io.StringIO()):
            fixtures.ddl(FixtureSnapshot())
        self.assertGreater(len(statements), 50)
        migration = "\n".join(path.read_text() for path in (SCRIPT.parents[2] / "migrations/journal").glob("*.up.sql"))
        self.assertGreater(len(constraints), 20)
        for constraint in constraints:
            self.assertRegex(migration, rf"CONSTRAINT {constraint} CHECK \(")
        manifest = json.loads((SCRIPT.parents[2] / "migrations/journal/schema_manifest.json").read_text())
        xid_columns: set[tuple[str, str]] = set()
        for sql in statements:
            with self.subTest(sql=sql):
                insert = sql.split(";", 1)[0]
                match = re.fullmatch(r"INSERT INTO journal\.(\w+)\s*\(([^)]+)\) VALUES \((.*)\)", insert)
                self.assertIsNotNone(match)
                table, columns, body = match.groups()
                values = sql_values(body)
                self.assertEqual(len(columns.split(",")), len(values))
                for column, value in zip(columns.split(","), values):
                    if manifest["tables"][table]["columns"][column]["type"] == "xid8":
                        xid_columns.add((table, column))
                        self.assertRegex(value, r"^(?:NULL|'[0-9]+'::xid8)$")
        self.assertEqual(xid_columns, {
            ("worker_restart", "txid"), ("ledger_position", "txid"),
            ("ledger_position_history", "txid"), ("sampler_cursor", "txid"),
            ("journal_cursor", "txid"), ("journal_cursor", "closed_h"),
            ("processing_highwater", "txid"), ("processing_highwater", "closed_h"),
            ("processing_highwater", "exposure_txid"),
            ("generation_lineage", "surviving_txid"), ("generation_lineage", "closed_h"),
            ("budget_snapshot", "seed_cut_txid"),
        })
        self.assertTrue(any("'101'::xid8,101" in sql for sql in statements))
        self.assertTrue(any("'101'::xid8,-9223372036854775808" in sql for sql in statements))
        self.assertTrue(any("'101'::xid8,9223372036854775807" in sql for sql in statements))
        self.assertTrue(any("NULL,NULL" in sql for sql in statements))

    def test_first_event_partition_uses_utc_bounds(self) -> None:
        class EventSnapshot(FixtureSnapshot):
            def run(self, sql: str, *, fail: bool = False) -> str:
                self.queries.append(sql)
                if "last_value,is_called" in sql:
                    return "1\tf"
                if "generate_series(1,100)" in sql:
                    return "\n".join(str(value) for value in range(1, 101))
                if "RETURNING seq,payload_format" in sql:
                    return "101\t1"
                return "101\t101\t101"

        pg = EventSnapshot()
        fixtures.first_event(pg)
        self.assertIn("FROM ('2026-01-01 00:00:00+00'::timestamptz) TO ('2026-01-02 00:00:00+00'::timestamptz)", pg.queries[0])

    def test_rejected_requires_sqlstate_and_the_intended_constraint(self) -> None:
        valid = 'ERROR:  23514: new row for relation "worker_restart" violates check constraint "worker_restart_position_pair_check"\n'
        for error in (valid.replace("23514", "42804"), valid.replace("worker_restart_position_pair_check", "unrelated_check"), 'ERROR: violates not-null constraint\n'):
            with self.subTest(error=error), self.assertRaises(AssertionError):
                fixtures.rejected(FixtureSnapshot(error), "INSERT INTO journal.worker_restart(txid,seq) VALUES (NULL,101)", "worker_restart_position_pair_check")
        pg = FixtureSnapshot(valid)
        fixtures.rejected(pg, "INSERT INTO journal.worker_restart(txid,seq) VALUES (NULL,101)", "worker_restart_position_pair_check")
        self.assertTrue(pg.queries[0].startswith("\\set VERBOSITY verbose\nBEGIN; "))

    def test_rejection_proves_no_second_constraint_is_violated(self) -> None:
        constraint = "worker_restart_position_pair_check"
        error = f'ERROR:  23514: violates check constraint "{constraint}"\n'
        sql = "INSERT INTO journal.worker_restart(txid,seq) VALUES (NULL,101)"
        pg = FixtureSnapshot(error)
        fixtures.rejected(pg, sql, constraint)
        self.assertEqual(pg.queries[1], f'BEGIN; ALTER TABLE journal."worker_restart" DROP CONSTRAINT "{constraint}"; {sql}; ROLLBACK')

        class OverlappingViolation(FixtureSnapshot):
            def run(self, sql: str, *, fail: bool = False) -> str:
                if not fail:
                    raise AssertionError("another CHECK or NOT NULL still rejects this row")
                return self.error

        with self.assertRaisesRegex(AssertionError, "another CHECK or NOT NULL"):
            fixtures.rejected(OverlappingViolation(error), sql, constraint)

    def test_every_migration_check_has_a_stable_table_scoped_name(self) -> None:
        migration_dir = SCRIPT.parents[2] / "migrations/journal"
        for path in sorted(migration_dir.glob("*.up.sql")):
            table = ""
            names: set[str] = set()
            for line in path.read_text().splitlines():
                match = re.match(r"CREATE TABLE journal\.(\w+) \(", line)
                if match:
                    table = match.group(1)
                altered = re.search(r"\bALTER TABLE journal\.(\w+)\b", line)
                if altered:
                    table = altered.group(1)
                # S5: the transient ATTACH bound of a leaf is named by its leaf in format().
                if "CHECK (" not in line or "ADD CONSTRAINT %I CHECK (accepted_at >= %L::timestamptz" in line:
                    continue
                with self.subTest(path=path.name, line=line):
                    match = re.search(r"CONSTRAINT (\w+) CHECK \(", line)
                    self.assertIsNotNone(match)
                    name = match.group(1)
                    self.assertRegex(name, rf"^{table}_[a-z0-9_]+_check$")
                    self.assertLessEqual(len(name.encode()), 63)
                    self.assertNotIn(name, names)
                    names.add(name)

    def test_lineage_pair_negatives_keep_bottom_and_certificate_valid(self) -> None:
        negatives: list[tuple[str, str]] = []
        with patch.object(fixtures, "accepted"), patch.object(fixtures, "rejected", side_effect=lambda pg, sql, constraint: negatives.append((sql, constraint))):
            fixtures.tuple_pairs(FixtureSnapshot())
        lineage = [(sql, name) for sql, name in negatives if "INSERT INTO journal.generation_lineage" in sql]
        self.assertEqual(len(lineage), 2)
        for sql, name in lineage:
            match = re.fullmatch(r"INSERT INTO journal\.generation_lineage\(([^)]+)\) VALUES \((.*)\)", sql)
            row = dict(zip(match.group(1).split(","), sql_values(match.group(2))))
            with self.subTest(row=row):
                self.assertEqual(name, "generation_lineage_surviving_pair_check")
                self.assertNotEqual(row["surviving_txid"] == "NULL", row["surviving_seq"] == "NULL")
                self.assertEqual(row["surviving_bottom"] == "true", row["surviving_txid"] == "NULL")
                self.assertEqual(row["certificate_kind"], "'monotone_processed'")
                self.assertEqual(row["closed_h"], fixtures.CLOSED_H)

    def test_unique_rejection_does_not_accept_an_unrelated_constraint(self) -> None:
        valid = 'ERROR:  23505: duplicate key value violates unique constraint "readback_phase_pkey"\n'
        pg = FixtureSnapshot(valid)
        with contextlib.redirect_stdout(io.StringIO()):
            fixtures.readback_phases(pg)
        self.assertIn('ALTER TABLE journal."readback_phase" DROP CONSTRAINT "readback_phase_pkey"', pg.queries[2])
        with self.assertRaises(AssertionError):
            fixtures.rejected(FixtureSnapshot(valid.replace("readback_phase_pkey", "readback_manifest_pkey")), "INSERT INTO journal.readback_manifest VALUES (1); INSERT INTO journal.readback_phase VALUES (1)", "readback_phase_pkey", sqlstate="23505")


if __name__ == "__main__":
    unittest.main(verbosity=2)
