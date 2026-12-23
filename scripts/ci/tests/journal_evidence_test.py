"""Evidence composition stays deterministic and includes all migration directions."""
from __future__ import annotations

import importlib.util
import json
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
spec = importlib.util.spec_from_file_location("journal_evidence", ROOT / "scripts/ci/journal_evidence.py")
assert spec and spec.loader
evidence = importlib.util.module_from_spec(spec)
spec.loader.exec_module(evidence)


class EvidenceTests(unittest.TestCase):
    def test_composition_fields(self) -> None:
        payload = evidence.compose(ROOT, "abc", False, "utc", {"e2": 40, "executed_red_controls": 92})
        self.assertEqual(payload["commit"], "abc")
        self.assertFalse(payload["tree_clean"])
        self.assertEqual(payload["policy_version"], json.loads((ROOT / "scripts/ci/journal_policy.json").read_text())["version"])
        self.assertEqual(set(payload["migration_sha256"]), {str(path.relative_to(ROOT)) for path in (ROOT / "migrations/journal").glob("*.sql")})
        self.assertTrue(all(len(value) == 64 for value in payload["migration_sha256"].values()))

    def test_determinism_excluding_time(self) -> None:
        first = evidence.compose(ROOT, "abc", True, "first", {"runtime": 7, "e3": 12})
        second = evidence.compose(ROOT, "abc", True, "second", {"e3": 12, "runtime": 7})
        self.assertEqual(evidence.encoded({**first, "utc_time": None}), evidence.encoded({**second, "utc_time": None}))


if __name__ == "__main__":
    unittest.main()
