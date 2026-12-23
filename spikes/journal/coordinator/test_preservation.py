"""A rerun cannot replace earlier negative evidence or its freeze provenance."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from preserve import preserve_before_write
from runtime import ROOT


class PreservationTests(unittest.TestCase):
    def test_archives_exact_results_stderr_and_freeze(self) -> None:
        scratch = ROOT / ".scratch"
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            root = Path(temporary)
            values = {
                "measured.json": b'{"outcome":"CONTRADICTED"}\n',
                "measured.stderr.txt": b"previous stderr\n",
                "freeze.json": b'{"binary":"old"}\n',
            }
            for name, raw in values.items():
                (root / name).write_bytes(raw)
            directory = preserve_before_write(
                (root / "measured.json", root / "measured.stderr.txt"),
                root / "freeze.json",
            )
            self.assertIsNotNone(directory)
            assert directory is not None
            (root / "measured.json").write_text('{"outcome":"PASS"}\n')
            (root / "freeze.json").write_text('{"binary":"new"}\n')
            manifest = json.loads((directory / "preservation.json").read_text())
            for entry in manifest["files"]:
                self.assertEqual(
                    (directory / entry["archive_name"]).read_bytes(),
                    values[entry["archive_name"]],
                )
                self.assertEqual(
                    entry["sha256"],
                    hashlib.sha256(values[entry["archive_name"]]).hexdigest(),
                )

    def test_preserves_original_freeze_after_new_setup(self) -> None:
        scratch = ROOT / ".scratch"
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            root = Path(temporary)
            (root / "history").mkdir()
            (root / "result.json").write_text('{"binary_sha256":"old"}')
            (root / "strict-freeze.json").write_text('{"binary_sha256":"new"}')
            original = root / "history/strict-freeze-previous.json"
            original.write_text('{"binary_sha256":"old","provenance":"reference"}')
            archived = preserve_before_write(
                (root / "result.json",), root / "strict-freeze.json"
            )
            assert archived is not None
            self.assertEqual(
                (archived / original.name).read_bytes(), original.read_bytes()
            )
            self.assertFalse((archived / "strict-freeze.json").exists())

    def test_same_binary_new_setup_keeps_exact_original_freeze(self) -> None:
        scratch = ROOT / ".scratch"
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            root = Path(temporary)
            (root / "history").mkdir()
            old = root / "history/strict-freeze-old.json"
            old.write_text('{"binary_sha256":"same","run_id":1}')
            current = root / "strict-freeze.json"
            current.write_text('{"binary_sha256":"same","run_id":2}')
            artifact = root / "result.json"
            artifact.write_text(
                json.dumps(
                    {
                        "binary_sha256": "same",
                        "freeze_run_id": 1,
                        "freeze_sha256": hashlib.sha256(old.read_bytes()).hexdigest(),
                    }
                )
            )
            archived = preserve_before_write((artifact,), current)
            assert archived is not None
            self.assertEqual((archived / old.name).read_bytes(), old.read_bytes())
            self.assertFalse((archived / current.name).exists())

    def test_legacy_same_binary_candidates_are_all_preserved_as_ambiguous(self) -> None:
        scratch = ROOT / ".scratch"
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            root = Path(temporary)
            (root / "history").mkdir()
            old = root / "history/strict-freeze-old.json"
            old.write_text('{"binary_sha256":"same","run_id":1}')
            current = root / "strict-freeze.json"
            current.write_text('{"binary_sha256":"same","run_id":2}')
            artifact = root / "result.json"
            artifact.write_text('{"binary_sha256":"same"}')
            archived = preserve_before_write((artifact,), current)
            assert archived is not None
            self.assertTrue(
                (archived / old.name).exists() and (archived / current.name).exists()
            )
            self.assertIn(
                "ambiguous",
                json.loads((archived / "preservation.json").read_text())[
                    "freeze_resolution"
                ],
            )

    def test_partial_json_archived_as_bytes_before_retry(self) -> None:
        scratch = ROOT / ".scratch"
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            root = Path(temporary)
            artifact = root / "partial.json"
            artifact.write_bytes(b'{"partial":')
            freeze = root / "strict-freeze.json"
            freeze.write_text('{"run_id":1}')
            archived = preserve_before_write((artifact,), freeze)
            assert archived is not None
            self.assertEqual((archived / artifact.name).read_bytes(), b'{"partial":')
            artifact.write_text("{}")
            self.assertEqual((archived / artifact.name).read_bytes(), b'{"partial":')

    def test_missing_exact_freeze_refuses_overwrite_after_archiving(self) -> None:
        scratch = ROOT / ".scratch"
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            root = Path(temporary)
            artifact = root / "old.json"
            artifact.write_text(
                '{"binary_sha256":"same","freeze_sha256":"missing","freeze_run_id":1}'
            )
            freeze = root / "strict-freeze.json"
            freeze.write_text('{"binary_sha256":"same","run_id":2}')
            original = artifact.read_bytes()
            with self.assertRaises(RuntimeError):
                preserve_before_write((artifact,), freeze)
            self.assertEqual(artifact.read_bytes(), original)
            archives = list((root / "history/overwrites").glob("*/old.json"))
            self.assertEqual(len(archives), 1)
            self.assertEqual(archives[0].read_bytes(), original)

    def test_first_run_does_not_archive_nonexistent_files(self) -> None:
        scratch = ROOT / ".scratch"
        scratch.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as temporary:
            root = Path(temporary)
            self.assertIsNone(
                preserve_before_write((root / "new.json", root / "new.stderr"))
            )
            self.assertEqual(list(root.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
