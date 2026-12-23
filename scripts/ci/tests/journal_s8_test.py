#!/usr/bin/env python3
"""2-01 S8: compose registration, the unchanged control counts, and E8."""
from __future__ import annotations

import contextlib
import importlib.util
import inspect
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import call, patch

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = Path(__file__).resolve().parents[1]


def load(name: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPT / f"{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


acl = load("journal_acl")
schema = load("journal_schema")
e8 = load("journal_e8")
# The journal_e5 that e8 itself imported: both volume names come from that module.
e5 = e8.sibling("journal_e5")


class DevComposeTests(unittest.TestCase):
    def test_version_keeps_the_control_counts(self) -> None:
        policy = acl.load()
        self.assertRegex(policy["version"], r"^(?:4-08-S16-|3-03-S[134]-|3-02-S[15]-|2-40-|2-01-S8-|2-31-)")
        self.assertEqual(schema.red_controls(), 150)
        self.assertEqual(len(policy["sampler_queries"]), 76)
        self.assertEqual(sum(path in {acl.SAMPLER_MODULE + "sql.rs", acl.SAMPLER_MODULE + "sql/upkeep.rs"}
                             for path, _ in policy["sampler_queries"]), 36)
        self.assertEqual(len(policy["cleanup_queries"]), 18)
        self.assertEqual(len(policy["init_queries"]), 4)
        owners = {entry["name"]: entry["owner"] for entry in policy["functions"]}
        for name in acl.CLEANUP:
            self.assertEqual(owners[name], "journal_owner", name)

    def test_s7_strings_stay(self) -> None:
        source = (SCRIPT / "tests/journal_s7_test.py").read_text()
        self.assertIn('r"^(?:4-08-S16-|3-03-S[134]-|3-02-S[15]-|2-40-|2-01-S[78]-|2-31-)"', source)
        for name in (
            "cleanup_revoke_execute", "cleanup_public_execute", "cleanup_search_path",
            "cleanup_meta_update", "cleanup_allocator", "cleanup_overload",
        ):
            self.assertIn(f'"{name}"', source)

    def test_schema_runs_e8_after_e7_inside_the_live_step(self) -> None:
        main = inspect.getsource(schema.live)
        self.assertIn("e8.run()", main)
        self.assertLess(main.index("e7.run_tests(nodes)"), main.index("e8.run()"))
        compiled = inspect.getsource(schema.selftests)
        self.assertIn("tests/journal_s8_test.py", compiled)
        self.assertIn("journal_e8.py", compiled)
        self.assertIn("load_ci_env", (ROOT / "scripts/ci/steps.sh").read_text().split("step_journal_live()", 1)[1].split("\n}", 1)[0])
        self.assertIn("METRILARK_DEV_JOURNAL_STANDBY_PORT=25434", (ROOT / "scripts/ci/lib.sh").read_text())

    def test_e8_names_match_the_ignored_rust_tests(self) -> None:
        text = (ROOT / "crates/ingestion/tests/journal_e8/main.rs").read_text()
        names = set(re.findall(r"#\[tokio::test\]\s*#\[ignore\]\s*async fn (\w+)", text))
        self.assertEqual(names, set(e8.EXPECTED_TESTS))
        self.assertGreaterEqual(len(names), 1)
        self.assertEqual(e8.CARGO[-4:], ["--features", "test-hooks", "--test", "journal_e8"])
        manifest = (ROOT / "crates/ingestion/Cargo.toml").read_text()
        self.assertIn('name = "journal_e8"', manifest)
        self.assertIn('name = "metrilark-journal-init"', manifest)
        compose = (ROOT / "docker-compose.dev.yml").read_text()
        self.assertIn("mem_limit: 3g", compose)
        self.assertIn("mem_limit: 1g", compose)
        self.assertIn("journal-pg-standby:", compose)
        self.assertIn("journal-guard-standby:", compose)
        runner = (SCRIPT / "journal_e8.py").read_text()
        self.assertIn("if kept and not e5_volume_exists()", runner)
        self.assertNotIn("volume rm", runner)


class CargoCacheVolumeTests(unittest.TestCase):
    """2-39: every worktree builds into its own cargo cache volume.

    One volume for all worktrees let cargo weigh this branch's sources against
    another worktree's newer build of the same crate and skip the rebuild: a
    false red, or a false green on foreign code.
    """

    SHARED = ("metrilark-journal-e5-cargo", "metrilark-journal-s8-cargo")
    RUNNERS = ("journal_e3.py", "journal_e5.py", "journal_e8.py")

    def worktree(self, name: str) -> Path:
        """The runners under another absolute root, as a second worktree holds them."""
        base = Path(tempfile.mkdtemp()).resolve()
        self.addCleanup(shutil.rmtree, base)
        root = base / name
        (root / "scripts/ci").mkdir(parents=True)
        for runner in self.RUNNERS:
            shutil.copy(SCRIPT / runner, root / "scripts/ci" / runner)
        return root

    def volume_at(self, root: Path, module: str, attribute: str = "CACHE_VOLUME", seed: str = "0") -> str:
        """A runner's volume constant as a fresh process at `root` computes it."""
        code = (
            "import importlib.util, sys;"
            f"spec = importlib.util.spec_from_file_location({module!r}, {str(root / 'scripts/ci' / (module + '.py'))!r});"
            "loaded = importlib.util.module_from_spec(spec); sys.modules[spec.name] = loaded;"
            f"spec.loader.exec_module(loaded); print(getattr(loaded, {attribute!r}))"
        )
        result = subprocess.run(
            [sys.executable, "-c", code], capture_output=True, text=True,
            env={**os.environ, "PYTHONHASHSEED": seed}, check=True,
        )
        return result.stdout.strip()

    def target_mount(self, argv: list[str]) -> str:
        """The volume `docker run -v` puts on /target, where CARGO_TARGET_DIR points."""
        mounts = [value for flag, value in zip(argv, argv[1:]) if flag == "-v"]
        cached = [value.removesuffix(":/target") for value in mounts if value.endswith(":/target")]
        self.assertEqual(len(cached), 1, mounts)
        self.assertIn("CARGO_TARGET_DIR=/target", argv)
        return cached[0]

    def test_two_roots_never_share_a_volume(self) -> None:
        here, there = self.worktree("worktree-one"), self.worktree("worktree-two")
        for module in ("journal_e5", "journal_e8"):
            self.assertNotEqual(self.volume_at(here, module), self.volume_at(there, module), module)
        self.assertNotEqual(self.volume_at(here, "journal_e8", "E5_VOLUME"),
                            self.volume_at(there, "journal_e8", "E5_VOLUME"))

    def test_one_root_keeps_its_volume_between_runs(self) -> None:
        root = self.worktree("worktree-one")
        for module, step in (("journal_e5", "e5"), ("journal_e8", "s8")):
            names = {self.volume_at(root, module, seed=seed) for seed in ("0", "12345")}
            self.assertEqual(names, {e5.cache_volume(step, root)}, module)

    def test_a_step_and_a_root_make_the_whole_name(self) -> None:
        root = Path("/another/worktree")
        self.assertNotEqual(e5.cache_volume("e5", root), e5.cache_volume("s8", root))
        self.assertEqual(e5.CACHE_VOLUME, e5.cache_volume("e5"))
        self.assertEqual(e8.CACHE_VOLUME, e5.cache_volume("s8"))
        for volume in (e5.CACHE_VOLUME, e8.CACHE_VOLUME, e5.cache_volume("e5", root)):
            self.assertRegex(volume, r"^[a-z0-9][a-z0-9_.-]{0,62}$")
            self.assertNotIn(volume, self.SHARED)

    def test_the_build_mounts_the_volume_of_this_worktree(self) -> None:
        registry, out = Path("/registry"), Path("/out")
        self.assertEqual(self.target_mount(e5.build_argv("e5-build", registry, out)), e5.cache_volume("e5"))
        self.assertEqual(self.target_mount(e8.build_argv("s8-build", registry, out)), e5.cache_volume("s8"))

    def test_drop_cache_removes_only_this_step_of_this_worktree(self) -> None:
        with patch.object(e5, "docker") as docker, contextlib.redirect_stdout(io.StringIO()) as printed:
            self.assertEqual(e5.main(["--drop-cache"]), 0)
        self.assertEqual(docker.call_args_list, [call("volume", "rm", e5.cache_volume("e5"), check=False)])
        self.assertIn(e5.CACHE_VOLUME, printed.getvalue())

    def test_e8_watches_the_e5_volume_of_this_worktree(self) -> None:
        self.assertEqual(e8.E5_VOLUME, e5.cache_volume("e5"))
        foreign = [*self.SHARED, e5.cache_volume("e5", Path("/another/worktree"))]
        for listing, present in ((foreign, False), ([*foreign, e8.E5_VOLUME], True)):
            answer = subprocess.CompletedProcess([], 0, "\n".join(listing).encode(), b"")
            with patch.object(e8, "docker", return_value=answer):
                self.assertIs(e8.e5_volume_exists(), present, listing)

    def test_the_shared_volumes_are_gone_from_the_runners(self) -> None:
        for runner in ("journal_e5.py", "journal_e8.py"):
            source = (SCRIPT / runner).read_text()
            for shared in self.SHARED:
                self.assertFalse(shared in source, f"{runner} still names the shared volume {shared}")


if __name__ == "__main__":
    unittest.main()
