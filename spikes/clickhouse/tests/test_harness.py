"""Manifest acceptance cannot turn missing experiments or missing evidence green."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
import uuid
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from harness import REQUIRED, ROOT, Manifest  # noqa: E402


class ManifestAcceptance(unittest.TestCase):
    def setUp(self) -> None:
        runtime = ROOT / "runtime"
        runtime.mkdir(exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=runtime)
        self.directory = Path(self.temporary.name) / "run"
        self.manifest = Manifest(self.directory)
        self.raw = self.directory / "raw.json"
        self.raw.write_text('{"exit_code":0,"rows":1}\n')
        self.reference = str(self.raw.relative_to(ROOT))

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def document(self) -> dict:
        return json.loads(self.manifest.path.read_text())

    def test_missing_experiment_is_partial(self) -> None:
        self.manifest.record(
            "map-update", "PASS", "one row", {"rows": 1}, evidence=[self.reference]
        )
        self.assertEqual("PARTIAL", self.document()["overall"])
        self.assertFalse(self.document()["experiments_complete"])

    def test_empty_observation_or_evidence_cannot_pass(self) -> None:
        for observed, evidence in [
            (None, [self.reference]),
            ({"rows": 0}, []),
            ({}, [self.reference]),
        ]:
            with (
                self.subTest(observed=observed, evidence=evidence),
                self.assertRaises(ValueError),
            ):
                self.manifest.record(
                    "map-update", "PASS", "one row", observed, evidence=evidence
                )

    def test_nonexistent_or_external_evidence_cannot_pass(self) -> None:
        for reference in ["runtime/missing.json", "/etc/hosts"]:
            with self.subTest(reference=reference), self.assertRaises(ValueError):
                self.manifest.record(
                    "map-update", "PASS", "one row", {"rows": 1}, evidence=[reference]
                )

    def test_completed_counterexample_is_fail_not_incomplete(self) -> None:
        for identifier in REQUIRED:
            self.manifest.record(
                identifier,
                "REFUTED" if identifier == "replace-empty" else "PASS",
                "test expectation",
                {
                    "actual": "counterexample"
                    if identifier == "replace-empty"
                    else "observed"
                },
                evidence=[self.reference],
            )
        self.assertTrue(self.document()["experiments_complete"])
        self.assertEqual("FAIL", self.document()["overall"])

    def test_unquantified_measurement_is_never_all_pass(self) -> None:
        for identifier in REQUIRED:
            self.manifest.record(
                identifier,
                "MEASURED_UNQUANTIFIED" if identifier == "fsync-throughput" else "PASS",
                "test expectation",
                {"claim_not_validated": True, "samples": [0.1]},
                evidence=[self.reference],
            )
        self.assertTrue(self.document()["experiments_complete"])
        self.assertEqual("MEASURED_WITH_DOCUMENTATION_GAP", self.document()["overall"])

    def test_parent_gate_keeps_whole_result_partial(self) -> None:
        for identifier, profile in REQUIRED.items():
            if profile == "functional":
                self.manifest.record(
                    identifier,
                    "PASS",
                    "functional observation",
                    {"rows": 1},
                    evidence=[self.reference],
                )
            else:
                self.manifest.record(
                    identifier,
                    "NOT_RUN_PARENT_GATE",
                    "actual heavy experiment",
                    None,
                    blocker="parent hold",
                )
        self.assertEqual("PARTIAL", self.document()["overall"])

    def test_existing_counterexample_cannot_be_overwritten(self) -> None:
        self.manifest.record(
            "replace-empty",
            "REFUTED",
            "empty source clears target",
            {"target_rows": 509},
            evidence=[self.reference],
        )
        before = self.manifest.path.read_bytes()
        files_before = sorted(path.name for path in self.directory.iterdir())
        with self.assertRaises(FileExistsError):
            Manifest(self.directory)
        self.assertEqual(before, self.manifest.path.read_bytes())
        self.assertEqual(
            files_before, sorted(path.name for path in self.directory.iterdir())
        )

    def test_existing_nonmanifest_file_refuses_before_writes(self) -> None:
        output = Path(self.temporary.name) / "occupied"
        output.mkdir()
        prior = output / "raw.txt"
        prior.write_bytes(b"prior raw evidence\n")
        with self.assertRaises(FileExistsError):
            Manifest(output)
        self.assertEqual(["raw.txt"], sorted(path.name for path in output.iterdir()))
        self.assertEqual(b"prior raw evidence\n", prior.read_bytes())

    def test_unquantified_measurement_requires_explicit_unvalidated_claim(self) -> None:
        with self.assertRaises(ValueError):
            self.manifest.record(
                "fsync-throughput",
                "MEASURED_UNQUANTIFIED",
                "negligible cost",
                {"samples": [0.1]},
                evidence=[self.reference],
            )

    def test_constructor_rejects_external_output_before_any_mutation(self) -> None:
        outside = ROOT.parent / ("not-created-" + uuid.uuid4().hex)
        self.assertFalse(outside.exists())
        with patch.object(
            Path, "mkdir", side_effect=AssertionError("external mutation attempted")
        ):
            with self.assertRaises(ValueError):
                Manifest(outside)
        self.assertFalse(outside.exists())


if __name__ == "__main__":
    unittest.main()
