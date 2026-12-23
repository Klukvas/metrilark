"""The deploy's placeholder scan against the real single render (stage 6).

scripts/deploy/placeholder-scan.sh keeps its own list of the files the render
copies from the repository; this file keeps that list, a real release render
and the scanner's verdict together, so a change on one side fails here. The
render needs PyYAML: the infra-policy step runs this file in the CI venv.
"""
from __future__ import annotations

import importlib.util
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
SCANNER = ROOT / "scripts/deploy/placeholder-scan.sh"
HAS_YAML = importlib.util.find_spec("yaml") is not None
RELEASE = "a" * 40
OWNER = {
    "domains.app": "app.example.org", "domains.ingest": "ingest.example.org",
    "app.mail_from": "robot@example.org", "app.smtp_host": "smtp.example.org",
    "buckets.pg": "owner-pg", "buckets.ch": "owner-ch", "buckets.exports": "owner-exports",
    "buckets.evidence": "owner-evidence", "single.registry_namespace": "ownerspace",
}
PLANTED_MARK = "PENDING-6-01"
NOT_SCANNED = ("compose.json", "host/installimage.conf")


def load_renderer() -> ModuleType:
    sys.dont_write_bytecode = True  # infra-secrets refuses binary files under infra/
    spec = importlib.util.spec_from_file_location("placeholder_scan_render_test_render", ROOT / "infra/render.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def scanner_copied_files() -> set[str]:
    text = SCANNER.read_text()
    block = re.search(r"^COPIED_FILES=\(\n(.*?)^\)", text, re.MULTILINE | re.DOTALL)
    if block is None:
        raise AssertionError("COPIED_FILES array not found in placeholder-scan.sh")
    return {line.strip() for line in block.group(1).splitlines() if line.strip()}


def scan(directory: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["bash", str(SCANNER), str(directory)], capture_output=True, text=True, check=False)


@unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML: the infra-policy step runs this in the CI venv")
class PlaceholderScanRenderTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.render = load_renderer()
        overrides = {cls.render.override_name(key): value for key, value in OWNER.items()}
        cls.files = cls.render.render(cls.render.profile_values(cls.render.SINGLE, RELEASE, overrides),
                                      profile=cls.render.SINGLE)

    def test_the_scanner_lists_exactly_the_files_the_render_copies(self) -> None:
        prefix = f"{self.render.SINGLE}/"
        copied = {path.removeprefix(prefix) for path in self.render.single_copies(ROOT)}
        self.assertEqual(scanner_copied_files(), copied)

    def test_a_real_release_render_passes_the_scan(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            self.render.write(self.files, Path(scratch))
            result = scan(Path(scratch) / self.render.SINGLE)
        self.assertEqual((result.returncode, result.stderr), (0, ""))

    def test_a_planted_placeholder_in_a_rendered_config_is_named(self) -> None:
        prefix = f"{self.render.SINGLE}/"
        copied = {path.removeprefix(prefix) for path in self.render.single_copies(ROOT)}
        target = next(path for path in sorted(self.files)
                      if path.startswith(prefix) and path.removeprefix(prefix) not in copied | set(NOT_SCANNED))
        with tempfile.TemporaryDirectory() as scratch:
            self.render.write(self.files, Path(scratch))
            planted = Path(scratch) / target
            planted.write_text(planted.read_text() + f"\n# {PLANTED_MARK}\n")
            result = scan(Path(scratch) / self.render.SINGLE)
        self.assertEqual(result.returncode, 1)
        self.assertIn(target.removeprefix(prefix), result.stderr.splitlines())


if __name__ == "__main__":
    unittest.main()
