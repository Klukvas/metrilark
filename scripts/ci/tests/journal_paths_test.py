"""Offline classifier boundary and git failure tests."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("journal_paths", SCRIPT / "journal_paths.py")
assert spec and spec.loader
paths = importlib.util.module_from_spec(spec)
spec.loader.exec_module(paths)


class JournalPathsTests(unittest.TestCase):
    def test_every_trigger(self) -> None:
        for path in (*paths.EXACT, *(prefix + "probe.rs" for prefix in paths.PREFIXES)):
            with self.subTest(path=path):
                self.assertTrue(paths.classify([path], "abc").startswith("required:"))

    def test_nontriggers_and_empty(self) -> None:
        for changed in ([], ["README.md"], ["docs/process/workflow.md"], ["crates/core/src/lib.rs"],
                        ["scripts/ci/tests/journal_paths_test.py"], ["migrations/control/a.sql"]):
            self.assertEqual(paths.classify(changed, "abc"), "deferred: no journal paths changed since abc")

    def test_missing_base_fails_closed(self) -> None:
        with patch.dict(paths.os.environ, {}, clear=True), patch.object(paths, "resolves", return_value=False):
            self.assertTrue(paths.decision().startswith("required: base ref unresolved"))

    def test_bad_explicit_base_fails_closed(self) -> None:
        with patch.dict(paths.os.environ, {"CI_BASE_REF": "bad"}, clear=True), patch.object(paths, "resolves", return_value=False):
            self.assertTrue(paths.decision().startswith("required:"))

    def test_git_failure_requires_live_and_single_line(self) -> None:
        output = io.StringIO()
        with patch.object(paths, "decision", side_effect=paths.GitError()), contextlib.redirect_stdout(output):
            self.assertEqual(paths.main(), 0)
        self.assertEqual(len(output.getvalue().splitlines()), 1)
        self.assertTrue(output.getvalue().startswith("required:"))

    def test_untracked_and_worktree_are_included(self) -> None:
        with patch.dict(paths.os.environ, {"CI_BASE_REF": "main"}, clear=True), patch.object(paths, "resolves", return_value=True), patch.object(paths, "git", side_effect=["abc\n", "head\n", "README.md\0", "scripts/ci/journal_new.py\0"]) as git:
            self.assertTrue(paths.decision().startswith("required:"))
        self.assertEqual(git.call_args_list[2].args, ("diff", "--no-renames", "--name-only", "-z", "abc", "--"))
        self.assertEqual(git.call_args_list[3].args, ("ls-files", "--others", "--exclude-standard", "-z"))

    def test_on_the_base_itself_the_landed_commit_is_judged(self) -> None:
        answers = {"merge-base": "abc\n", "rev-parse": "abc\n", "diff": "migrations/journal/new.up.sql\0", "ls-files": ""}
        with patch.dict(paths.os.environ, {"CI_BASE_REF": "main"}, clear=True), patch.object(paths, "resolves", return_value=True), patch.object(paths, "git", side_effect=lambda *args: answers[args[0]]) as git:
            self.assertTrue(paths.decision().startswith("required:"))
        self.assertIn(("rev-parse", "HEAD^1"), [call.args for call in git.call_args_list])

    def test_on_a_root_commit_the_gate_fails_closed(self) -> None:
        with patch.dict(paths.os.environ, {"CI_BASE_REF": "main"}, clear=True), patch.object(paths, "resolves", side_effect=lambda ref: ref != "HEAD^1"), patch.object(paths, "git", return_value="abc\n"):
            self.assertTrue(paths.decision().startswith("required: no parent commit"))

    def test_own_error_is_exit_two(self) -> None:
        with patch.object(paths, "decision", side_effect=ValueError("invalid state")), contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(paths.main(), 2)

    def test_staged_or_worktree_rename_outside_journal_requires_live(self) -> None:
        def changed(*args: str) -> str:
            if args[0] == "merge-base":
                return "abc\n"
            if args[0] == "diff":
                self.assertIn("--no-renames", args)
                return "migrations/journal/old.sql\0other/new.sql\0"
            return ""

        with patch.dict(paths.os.environ, {"CI_BASE_REF": "main"}, clear=True), patch.object(paths, "resolves", return_value=True), patch.object(paths, "git", side_effect=changed):
            self.assertTrue(paths.decision().startswith("required:"))


if __name__ == "__main__":
    unittest.main()
