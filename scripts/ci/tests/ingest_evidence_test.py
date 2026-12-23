"""The `ingest-stack` suite is counted in journal-live evidence (2-34)."""
from __future__ import annotations

import importlib.util
import unittest
from pathlib import Path
from types import ModuleType, SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, file: str) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts/ci" / file)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


evidence = load("journal_evidence", "journal_evidence.py")


class IngestEvidenceTests(unittest.TestCase):
    def test_live_runs_the_stack_first_and_stops_when_it_is_red(self) -> None:
        schema = load("journal_schema_stack", "journal_schema.py")
        stack = SimpleNamespace(EXPECTED_TESTS={"stack_case"})
        calls: list[str] = []

        def red() -> int:
            calls.append("stack")
            raise RuntimeError("ingest-stack red")

        with patch.object(schema, "sibling", return_value=stack), \
                patch.object(stack, "run", side_effect=red, create=True), \
                patch.object(schema, "build_cli", side_effect=lambda: calls.append("build")):
            with self.assertRaisesRegex(RuntimeError, "ingest-stack red"):
                schema.live()
        self.assertEqual(calls, ["stack"])

    def test_live_refuses_an_incomplete_stack_count(self) -> None:
        schema = load("journal_schema_short", "journal_schema.py")
        stack = SimpleNamespace(EXPECTED_TESTS={"a", "b"})
        with patch.object(schema, "sibling", return_value=stack), \
                patch.object(stack, "run", return_value=1, create=True), \
                patch.object(schema, "build_cli", side_effect=AssertionError("must not build")):
            with self.assertRaisesRegex(AssertionError, "ingest-stack"):
                schema.live()

    def test_live_write_requires_exact_registered_count(self) -> None:
        for counts in ({}, {"ingest-stack": 2}, {"ingest-stack": True}):
            with self.subTest(counts=counts), self.assertRaisesRegex(RuntimeError, "ingest-stack"):
                evidence.write(ROOT, "journal-live", counts)

    def test_evidence_rejects_invalid_ingest_stack_count(self) -> None:
        for value in (0, -1, True, "1"):
            with self.subTest(value=value), self.assertRaisesRegex(RuntimeError, "ingest-stack"):
                evidence.compose(ROOT, "abc", False, "utc", {"ingest-stack": value})


if __name__ == "__main__":
    unittest.main()
