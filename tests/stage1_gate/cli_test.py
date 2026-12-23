"""CLI discovery must work without a stack, Docker, or a network connection."""
from __future__ import annotations

import contextlib
import io
import json
import runpy
import sys
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent


class OfflineCli(unittest.TestCase):
    def test_help_and_list_never_touch_stack_or_network(self) -> None:
        for module in ("chains", "race", "enumeration"):
            for flag in ("--help", "--list"):
                with self.subTest(module=module, flag=flag):
                    output = io.StringIO()
                    def forbidden(*args: object, **kwargs: object) -> None:
                        self.fail("offline CLI attempted subprocess/network access")
                    with mock.patch.object(sys, "argv", [module + ".py", flag]), \
                         mock.patch("subprocess.Popen", forbidden), mock.patch("subprocess.run", forbidden), \
                         mock.patch("subprocess.check_output", forbidden), mock.patch("socket.socket", forbidden), \
                         contextlib.redirect_stdout(output):
                        with self.assertRaises(SystemExit) as exit_result:
                            runpy.run_path(str(HERE / (module + ".py")), run_name="__main__")
                    self.assertEqual(exit_result.exception.code, 0)
                    if flag == "--list":
                        self.assertTrue(json.loads(output.getvalue())["fresh_stack_required"])

    def test_live_execution_requires_explicit_paths(self) -> None:
        for module in ("chains", "race", "enumeration"):
            with self.subTest(module=module), mock.patch.object(sys, "argv", [module + ".py"]), \
                 contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as result:
                    runpy.run_path(str(HERE / (module + ".py")), run_name="__main__")
                self.assertEqual(result.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
