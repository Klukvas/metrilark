"""Offline tests of cache_prune.py: Docker and git are faked, nothing real runs."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import subprocess
import sys
import unittest
from pathlib import Path
from typing import Sequence
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("cache_prune_under_test", SCRIPT / "cache_prune.py")
assert spec and spec.loader
prune = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = prune
spec.loader.exec_module(prune)
journal = prune.sibling("journal_e5")

GIB = 2**30
LIVE_ROOT = Path("/work/live")
GONE_ROOT = Path("/work/deleted")
LIVE_VOLUME = journal.cache_volume("e5", LIVE_ROOT)
GONE_VOLUME = journal.cache_volume("s8", GONE_ROOT)
GONE_STAND_VOLUME = journal.cache_volume("stand", GONE_ROOT)
FOREIGN_NAMES = (
    "metrilark-dev_journal-pg-data", "metrilark-stand-journal-data", "metrilark-spike-pg",
    "other-e2e-node", "other-app_pgdata", "a" * 64,
    f"metrilark-journal-e5-cargo-{'a' * 11}", f"metrilark-journal-e5-cargo-{'a' * 13}",
    f"metrilark-journal-e5-cargo-{'A' * 12}", f"metrilark-journal-other-cargo-{'a' * 12}",
    f"xmetrilark-journal-e5-cargo-{'a' * 12}", f"metrilark-journal-e5-cargo-{'a' * 12}-old",
    "metrilark-journal-e5-cargo",
)


def done(stdout: str = "", returncode: int = 0, stderr: str = "") -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess([], returncode, stdout, stderr)


def df_table(sizes: dict[str, str]) -> str:
    rows = "".join(f"{name}   1   {size}\n" for name, size in sizes.items())
    return f"Images space usage:\n\nREPOSITORY TAG\n\nLocal Volumes space usage:\n\nVOLUME NAME   LINKS   SIZE\n{rows}\nBuild cache usage: 0B\n"


class FakeDocker:
    def __init__(self, names: Sequence[str], sizes: dict[str, str] | None = None,
                 in_use: Sequence[str] = (), broken: Sequence[str] = ()) -> None:
        self.names, self.sizes, self.in_use, self.broken = list(names), sizes or {}, set(in_use), set(broken)
        self.calls: list[list[str]] = []

    def __call__(self, argv: Sequence[str]) -> subprocess.CompletedProcess[str]:
        self.calls.append(list(argv))
        if argv[:2] == ["volume", "ls"]:
            return done("\n".join(self.names) + "\n")
        if argv[:2] == ["system", "df"]:
            return done(df_table(self.sizes))
        if argv[:2] == ["volume", "rm"]:
            name = argv[2]
            if name in self.in_use:
                return done(returncode=1, stderr=f"Error response from daemon: remove {name}: volume is in use - [abc]")
            if name in self.broken:
                return done(returncode=1, stderr="Error: permission denied")
            self.names.remove(name)
            return done(name + "\n")
        raise AssertionError(f"unexpected docker call {argv}")

    def removals(self) -> list[str]:
        return [call[2] for call in self.calls if call[:2] == ["volume", "rm"]]


def fake_git(*roots: Path):
    def run(argv: Sequence[str]) -> subprocess.CompletedProcess[str]:
        assert list(argv) == ["worktree", "list", "--porcelain"]
        return done("".join(f"worktree {root}\nHEAD abc\nbranch refs/heads/x\n\n" for root in roots))
    return run


def present(*roots: Path):
    return lambda path: path in roots


class CachePruneTests(unittest.TestCase):
    def setUp(self) -> None:
        # The runners look at the real filesystem; only LIVE_ROOT exists for them.
        for patcher in (patch.object(prune.Path, "is_dir", lambda path: path == LIVE_ROOT),
                        patch.object(prune, "ROOT", LIVE_ROOT),
                        patch.object(prune, "docker", side_effect=AssertionError("real docker call")),
                        patch.object(prune, "git", side_effect=AssertionError("real git call"))):
            patcher.start()
            self.addCleanup(patcher.stop)
        self.live_tags = prune.live_worktree_tags(fake_git(LIVE_ROOT, GONE_ROOT), present(LIVE_ROOT))

    def test_pattern_comes_from_the_one_naming_function(self) -> None:
        pattern = prune.cache_pattern()
        for step in prune.cache_steps():
            self.assertIsNotNone(pattern.match(journal.cache_volume(step, GONE_ROOT)), step)
        self.assertEqual(set(prune.cache_steps()), {"e5", "s8", "stand"})
        self.assertEqual(pattern.match(journal.cache_volume("e5", GONE_ROOT)).group(1), journal.root_tag(GONE_ROOT))

    def test_other_volumes_are_never_matched(self) -> None:
        pattern = prune.cache_pattern()
        for name in FOREIGN_NAMES:
            with self.subTest(name=name):
                self.assertIsNone(pattern.match(name))

    def test_orphans_only_and_existing_worktrees_are_kept(self) -> None:
        docker = FakeDocker([LIVE_VOLUME, GONE_VOLUME, GONE_STAND_VOLUME, *FOREIGN_NAMES])
        found = prune.orphans(prune.cache_volumes(docker), self.live_tags)
        self.assertEqual([volume.name for volume in found], sorted([GONE_VOLUME, GONE_STAND_VOLUME]))

    def test_a_worktree_with_a_missing_directory_does_not_keep_its_volume(self) -> None:
        self.assertNotIn(journal.root_tag(GONE_ROOT), self.live_tags)
        self.assertIn(journal.root_tag(LIVE_ROOT), self.live_tags)

    def test_sizes_are_read_from_the_volume_table(self) -> None:
        docker = FakeDocker([GONE_VOLUME, LIVE_VOLUME], {GONE_VOLUME: "6.5GB", LIVE_VOLUME: "512MB", "other": "9GB"})
        sizes = {volume.name: volume.size_bytes for volume in prune.cache_volumes(docker)}
        self.assertEqual(sizes, {GONE_VOLUME: 6_500_000_000, LIVE_VOLUME: 512_000_000})

    def test_dry_run_removes_nothing(self) -> None:
        docker = FakeDocker([LIVE_VOLUME, GONE_VOLUME], {GONE_VOLUME: "2GB"})
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            code = prune.run_prune(False, docker, fake_git(LIVE_ROOT))
        self.assertEqual(code, 0)
        self.assertEqual(docker.removals(), [])
        self.assertIn(GONE_VOLUME, output.getvalue())
        self.assertIn("dry run", output.getvalue())
        self.assertNotIn(LIVE_VOLUME, output.getvalue())

    def test_apply_removes_only_orphans_without_force_or_prune(self) -> None:
        docker = FakeDocker([LIVE_VOLUME, GONE_VOLUME, *FOREIGN_NAMES])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(prune.run_prune(True, docker, fake_git(LIVE_ROOT)), 0)
        self.assertEqual(docker.removals(), [GONE_VOLUME])
        for call in docker.calls:
            self.assertNotIn("-f", call)
            self.assertNotIn("prune", call)
        self.assertIn(LIVE_VOLUME, docker.names)

    def test_a_volume_in_use_is_reported_and_skipped(self) -> None:
        docker = FakeDocker([GONE_VOLUME, GONE_STAND_VOLUME], in_use=[GONE_VOLUME])
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(prune.run_prune(True, docker, fake_git(LIVE_ROOT)), 0)
        self.assertEqual(sorted(docker.removals()), sorted([GONE_VOLUME, GONE_STAND_VOLUME]))
        self.assertIn(f"{GONE_VOLUME} is in use, kept", output.getvalue())
        self.assertEqual(docker.names, [GONE_VOLUME])

    def test_an_unexpected_docker_error_is_a_failure(self) -> None:
        docker = FakeDocker([GONE_VOLUME], broken=[GONE_VOLUME])
        with patch.object(prune, "docker", docker), patch.object(prune, "git", fake_git(LIVE_ROOT)), \
                contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(prune.main(["--apply"]), 1)

    def test_warn_is_silent_for_few_known_small_orphans(self) -> None:
        docker = FakeDocker([GONE_VOLUME], {GONE_VOLUME: "3GB"})
        self.assertIsNone(prune.warning_line(docker, fake_git(LIVE_ROOT)))

    def test_warn_names_heavy_or_unmeasured_orphans(self) -> None:
        heavy = FakeDocker([GONE_VOLUME, GONE_STAND_VOLUME], {GONE_VOLUME: "15GB", GONE_STAND_VOLUME: "15GB"})
        line = prune.warning_line(heavy, fake_git(LIVE_ROOT))
        self.assertIn(GONE_VOLUME, line)
        self.assertIn("cache_prune.py --apply", line)
        unmeasured = FakeDocker([GONE_VOLUME])
        self.assertIn("sizes unknown", prune.warning_line(unmeasured, fake_git(LIVE_ROOT)))

    def test_warn_never_fails_when_docker_is_gone(self) -> None:
        def no_docker(argv: Sequence[str]) -> subprocess.CompletedProcess[str]:
            raise FileNotFoundError("docker")
        errors = io.StringIO()
        with contextlib.redirect_stderr(errors):
            self.assertEqual(prune.run_warn(no_docker, fake_git(LIVE_ROOT)), 0)
        self.assertIn("cannot check", errors.getvalue())

    def test_an_unrecognised_worktree_listing_refuses_instead_of_orphaning_everything(self) -> None:
        for listing in (lambda argv: done(""), lambda argv: done("something else\n"),
                        fake_git(Path("/work/other"))):
            for apply in (False, True):
                docker = FakeDocker([LIVE_VOLUME, GONE_VOLUME])
                output = io.StringIO()
                with self.subTest(apply=apply), contextlib.redirect_stdout(output), \
                        self.assertRaisesRegex(RuntimeError, "refusing"):
                    prune.run_prune(apply, docker, listing)
                self.assertEqual(docker.removals(), [])
                self.assertNotIn(GONE_VOLUME, output.getvalue())

    def test_main_exits_non_zero_with_a_message_on_an_unrecognised_listing(self) -> None:
        docker = FakeDocker([GONE_VOLUME])
        errors = io.StringIO()
        with patch.object(prune, "docker", docker), patch.object(prune, "git", lambda argv: done("")), \
                contextlib.redirect_stderr(errors):
            self.assertEqual(prune.main(["--apply"]), 1)
        self.assertEqual(docker.removals(), [])
        self.assertIn("refusing", errors.getvalue())

    def test_warn_in_that_state_prints_one_line_and_exits_zero(self) -> None:
        errors = io.StringIO()
        with contextlib.redirect_stderr(errors):
            self.assertEqual(prune.run_warn(FakeDocker([GONE_VOLUME]), lambda argv: done("")), 0)
        self.assertEqual(len(errors.getvalue().splitlines()), 1)
        self.assertIn("refusing", errors.getvalue())

    def test_dry_run_says_other_clones_look_orphaned(self) -> None:
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            prune.run_prune(False, FakeDocker([GONE_VOLUME]), fake_git(LIVE_ROOT))
        self.assertIn("OTHER clones", output.getvalue())

    def test_warn_calls_share_one_time_budget(self) -> None:
        now = [100.0]
        seen: list[float] = []

        def run(argv: Sequence[str], timeout: float) -> subprocess.CompletedProcess[str]:
            seen.append(timeout)
            now[0] += 10
            return done()
        first, second = prune.within_budget((run, run), 15.0, clock=lambda: now[0])
        first(["a"])
        second(["b"])
        self.assertEqual(seen, [15.0, 5.0])
        with self.assertRaises(subprocess.TimeoutExpired):
            first(["c"])

    def test_warn_on_a_timeout_prints_one_line_and_exits_zero(self) -> None:
        def slow(argv: Sequence[str]) -> subprocess.CompletedProcess[str]:
            raise subprocess.TimeoutExpired(list(argv), 15)
        errors = io.StringIO()
        with contextlib.redirect_stderr(errors):
            self.assertEqual(prune.run_warn(slow, fake_git(LIVE_ROOT)), 0)
        self.assertEqual(len(errors.getvalue().splitlines()), 1)


if __name__ == "__main__":
    unittest.main()
