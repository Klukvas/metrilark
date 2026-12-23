"""Invalid parent gates must fail before any runner/backup preparation write."""

from __future__ import annotations

import argparse
import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import prepare_backup_candidate  # noqa: E402
import run  # noqa: E402
from harness import ROOT  # noqa: E402
from vm.control import Blocked, require_gate  # noqa: E402


class GateIntegration(unittest.TestCase):
    def setUp(self) -> None:
        (ROOT / "runtime").mkdir(exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=ROOT / "runtime")
        self.directory = Path(self.temporary.name)

    def tearDown(self) -> None:
        self.temporary.cleanup()

    def invalid_paths(self, profile: str) -> list[Path]:
        values = [
            {"ticket": "3-00", "profile": profile, "authorized": 1},
            {"ticket": "3-00", "profile": profile, "authorized": True, "extra": 1},
            {"ticket": "3-00", "profile": "different", "authorized": True},
            {"ticket": "3-00", "profile": profile, "authorized": False},
        ]
        paths = []
        for index, value in enumerate(values):
            path = self.directory / f"{profile}-{index}.json"
            path.write_text(json.dumps(value))
            paths.append(path)
        external = self.directory / f"{profile}-outside.json"
        external.symlink_to("/etc/hosts")
        return paths + [Path("/etc/hosts"), external, self.directory / "absent.json"]

    def test_heavy_runner_rejects_before_manifest_or_output(self) -> None:
        for profile in ["full", "powercut"]:
            for index, gate in enumerate(self.invalid_paths(profile)):
                output = self.directory / f"out-{profile}-{index}"
                argv = [
                    "run.py",
                    "--profile",
                    profile,
                    "--parent-gate",
                    str(gate),
                    "--output",
                    str(output),
                ]
                with (
                    self.subTest(profile=profile, gate=gate),
                    patch.object(sys, "argv", argv),
                    patch.object(run, "Manifest") as manifest,
                    contextlib.redirect_stderr(io.StringIO()),
                    self.assertRaises(SystemExit),
                ):
                    run.main()
                manifest.assert_not_called()
                self.assertFalse(output.exists())

    def test_backup_preparation_rejects_before_runtime_or_output(self) -> None:
        for index, gate in enumerate(self.invalid_paths("backup")):
            output = self.directory / f"backup-out-{index}"
            with (
                self.subTest(gate=gate),
                patch.object(prepare_backup_candidate, "container") as runtime,
                self.assertRaises(Blocked),
            ):
                prepare_backup_candidate.prepare(gate, output)
            runtime.assert_not_called()
            self.assertFalse(output.exists())

    def test_exact_backup_gate_does_not_authorize_powercut(self) -> None:
        gate = self.directory / "valid-backup.json"
        gate.write_text(
            json.dumps({"ticket": "3-00", "profile": "backup", "authorized": True})
        )
        args = argparse.Namespace(parent_gate=gate)
        require_gate(args, "backup")
        for profile in ["full", "powercut"]:
            with self.subTest(profile=profile), self.assertRaises(Blocked):
                require_gate(args, profile)


if __name__ == "__main__":
    unittest.main()
