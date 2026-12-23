"""Full CLI propagates expected validator outcomes without starting Docker in tests."""

from __future__ import annotations

import subprocess
import unittest
from unittest.mock import DEFAULT, patch
import run


class FullExitTests(unittest.TestCase):
    def test_full_preserves_validator_exit_after_cleanup(self) -> None:
        for code in (0, 1, 2):
            with (
                self.subTest(code=code),
                patch("builtins.print"),
                patch.multiple(
                    "run", start=DEFAULT, cleanup=DEFAULT, invoke=DEFAULT, Pg=DEFAULT
                ) as mocks,
            ):
                mocks["Pg"].return_value.__enter__.return_value.query.return_value = {
                    "errors": []
                }
                events = []
                mocks["cleanup"].side_effect = lambda: events.append("cleanup")

                def validate(
                    *args: object, **kwargs: object
                ) -> subprocess.CompletedProcess:
                    events.append("validate")
                    self.assertFalse(kwargs["check"])
                    return subprocess.CompletedProcess([], code)

                with patch("run.subprocess.run", side_effect=validate):
                    self.assertEqual(run.full(), code)
                self.assertEqual(events, ["cleanup", "validate"])
                phases = [call.args for call in mocks["invoke"].call_args_list]
                self.assertEqual(
                    phases[len(run.MODULES) :],
                    [
                        ("seed",),
                        ("lock_capacity",),
                        ("strict_setup",),
                        ("strict_benchmark", "hourly"),
                        ("repartition",),
                        ("strict_benchmark", "4h"),
                        ("diagnose_benchmark",),
                        ("sanitize",),
                        ("promote",),
                        ("replay_policy",),
                    ],
                )
                queries = mocks[
                    "Pg"
                ].return_value.__enter__.return_value.query.call_args_list
                self.assertIn("CREATE FUNCTION journal.lock_keys", queries[0].args[0])
                self.assertTrue(
                    queries[1].args[0].startswith("TRUNCATE journal.bench_event_p0,")
                )

    def test_main_returns_full_status_for_system_exit(self) -> None:
        for code in (0, 1, 2):
            with self.subTest(code=code), patch("run.full", return_value=code):
                self.assertEqual(run.main(["full"]), code)


if __name__ == "__main__":
    unittest.main()
