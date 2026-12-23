"""Offline controls for the runtime runner's exact, fail-closed acceptance."""
from __future__ import annotations

import contextlib
import importlib.util
import io
import subprocess
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import MagicMock, patch

PATH = Path(__file__).resolve().parents[1] / "journal_runtime.py"
SPEC = importlib.util.spec_from_file_location("journal_runtime", PATH)
assert SPEC is not None and SPEC.loader is not None
runtime = importlib.util.module_from_spec(SPEC)
sys.modules["journal_runtime"] = runtime
SPEC.loader.exec_module(runtime)


class RuntimeRunnerTests(unittest.TestCase):
    def run_fixture(self, summary: str, names: frozenset[str] | None = None, code: int = 0) -> int:
        selected = runtime.EXPECTED_TESTS if names is None else names
        listing = "\n".join(f"{name}: test" for name in sorted(selected))
        results = [subprocess.CompletedProcess([], 0, "", ""),
                   subprocess.CompletedProcess([], 0, listing, ""),
                   subprocess.CompletedProcess([], code, summary, "")]
        nodes = SimpleNamespace(port=5433)
        context = MagicMock()
        context.__enter__.return_value = nodes
        fixture = SimpleNamespace(build_actor=lambda: Path("actor"), E5Nodes=lambda: context,
                                  prepare=lambda *_: {"CARGO_TARGET_DIR": "outside"}, DATABASE="runtime")
        with patch.object(runtime, "e5_module", return_value=fixture), patch.object(runtime.subprocess, "run", side_effect=results) as command:
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                count = runtime.run()
        invocation = command.call_args_list[-1]
        self.assertEqual(invocation.args[0][-3:], ["--", "--ignored", "--test-threads=1"])
        self.assertNotIn("CARGO_TARGET_DIR", invocation.kwargs["env"])
        self.assertEqual(invocation.kwargs["env"]["METRILARK_RUNTIME_SAMPLER_URL"], "postgres://budget_sampler@127.0.0.1:5433/runtime")
        self.assertTrue(context.__exit__.called)
        return count

    def test_exact_eight_tests_are_required(self) -> None:
        self.assertEqual(len(runtime.EXPECTED_TESTS), 8)
        self.assertEqual(self.run_fixture("test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"), 8)
        with self.assertRaisesRegex(RuntimeError, "registry mismatch"):
            self.run_fixture("", frozenset())

    def test_partial_filtered_ignored_skip_and_failed_runs_are_rejected(self) -> None:
        for summary, code in [
            ("test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out", 0),
            ("test result: ok. 8 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out", 0),
            ("test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out", 0),
            ("SKIP fixture\ntest result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out", 0),
            ("test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out", 1),
            ("", 0),
        ]:
            with self.subTest(summary=summary, code=code), self.assertRaisesRegex(RuntimeError, "failed or incomplete"):
                self.run_fixture(summary, code=code)

    def test_cli_result_is_an_exit_status(self) -> None:
        with patch.object(runtime, "run", return_value=8):
            self.assertEqual(runtime.main(), 0)
        with patch.object(runtime, "run", return_value=0):
            self.assertEqual(runtime.main(), 1)
        with patch.object(runtime, "run", side_effect=RuntimeError("fixture unavailable")), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(runtime.main(), 1)


if __name__ == "__main__":
    unittest.main()
