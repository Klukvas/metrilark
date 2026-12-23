"""Acceptance cannot silently pass wrong versions, missing IDs or skipped facts."""

from __future__ import annotations

import unittest
from unittest.mock import patch
import validate
import subprocess
import sys
from runtime import ROOT
from validate import validate_one
from manifest import REQUIREMENTS


class ValidatorTests(unittest.TestCase):
    def test_wrong_version_fails_before_predicate(self) -> None:
        with self.assertRaises(ValueError):
            validate_one("SYNC_VISIBILITY", {"version": "170009", "run_id": 1})

    def test_missing_run_identity_fails(self) -> None:
        with self.assertRaises(ValueError):
            validate_one("SYNC_VISIBILITY", {"version": "180006"})

    def test_skip_never_passes(self) -> None:
        with self.assertRaises(ValueError):
            validate_one(
                "SYNC_VISIBILITY", {"version": "180006", "run_id": 1, "outcome": "SKIP"}
            )

    def test_missing_precondition_is_invalid(self) -> None:
        with self.assertRaises(KeyError):
            validate_one(
                "SYNC_VISIBILITY", {"version": "180006", "run_id": 1, "outcome": "PASS"}
            )

    def test_asserted_pass_cannot_override_contradiction(self) -> None:
        import json

        observed = json.loads(
            (ROOT / "evidence/sync-statement_timeout.json").read_text()
        )
        observed["outcome"] = "PASS"
        self.assertEqual(
            validate_one("SYNC_STATEMENT_TIMEOUT", observed), "CONTRADICTED"
        )

    def test_check_mode_does_not_write_evidence(self) -> None:
        paths = [ROOT / "evidence/validation.json", ROOT / "requirements.json"]
        before = {path: path.read_bytes() for path in paths}
        history = sorted((ROOT / "evidence/history").glob("*"))
        result = subprocess.run(
            [sys.executable, "-B", str(ROOT / "coordinator/validate.py"), "--check"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(result.returncode, 2)
        self.assertEqual(before, {path: path.read_bytes() for path in paths})
        self.assertEqual(history, sorted((ROOT / "evidence/history").glob("*")))

    def test_gap_only_cli_uses_gate_without_any_contradiction(self) -> None:
        for gate, code in (("PASS", 0), ("INCOMPLETE", 1), ("ADR_REVIEW_REQUIRED", 2)):
            result = {
                "gate": gate,
                "harness_success": gate != "INCOMPLETE",
                "invalid_ids": [],
                "contradicted_ids": [],
                "manifest_count": 55,
                "coverage_gaps": [{"status": "NOT_TESTED", "owner": "3-07"}]
                if gate == "ADR_REVIEW_REQUIRED"
                else [],
            }
            with (
                self.subTest(gate=gate),
                patch("validate.run", return_value=result),
                patch("validate.save") as saved,
                patch("builtins.print"),
            ):
                self.assertEqual(validate.main(["--check"]), code)
                saved.assert_not_called()

    def test_inventory_unique_and_complete(self) -> None:
        ids = {item.identifier for item in REQUIREMENTS}
        self.assertEqual(len(ids), len(REQUIREMENTS))
        self.assertTrue(
            {"SYNC_STATEMENT_TIMEOUT", "BENCH_BATCH100", "STATS_FRESH", "PROMOTE_FENCE"}
            <= ids
        )


if __name__ == "__main__":
    unittest.main()
