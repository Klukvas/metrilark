"""Offline tests of infra-policy on the single host (stage 6) and of its entry
point's handling of a render error, split from infra_compose_policy_test.py to
keep both files under the project's line limit. The repository case needs
PyYAML and runs in the step (CI venv); here it is skipped without it.
"""
from __future__ import annotations

import contextlib
import importlib.util
import io
import sys
import unittest
from pathlib import Path
from types import ModuleType
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


POLICY = load("infra_compose_policy_single_split_test", "scripts/ci/infra_compose_policy.py")
HAS_YAML = importlib.util.find_spec("yaml") is not None


class SingleNodeTests(unittest.TestCase):
    """The single host (stage 6) as infra-policy sees it."""

    def test_the_server_line_of_a_shell_wrapper_is_read(self) -> None:
        script = "umask 077\nexec postgres -D /srv/j -c 'primary_conninfo=host=a passfile=/tmp/p'"
        self.assertEqual(POLICY.postgres_argv({"entrypoint": ["/bin/bash", "-euo", "pipefail", "-c", script]}),
                         ["postgres", "-D", "/srv/j", "-c", "primary_conninfo=host=a passfile=/tmp/p"])
        self.assertEqual(POLICY.postgres_argv({"entrypoint": ["postgres", "-D", "/srv/j"]}),
                         ["postgres", "-D", "/srv/j"])

    def test_a_wrapper_with_two_server_lines_is_not_guessed(self) -> None:
        wrapper = ["/bin/bash", "-euo", "pipefail", "-c", "exec postgres -D /a\nexec postgres -D /b"]
        self.assertEqual(POLICY.postgres_argv({"entrypoint": wrapper}), wrapper)

    def test_the_single_node_has_main_s_role_and_its_own_label(self) -> None:
        node = POLICY.Node("production", POLICY.SINGLE, {}, {}, profile=POLICY.SINGLE)
        self.assertEqual((node.label, node.role, node.group, node.wireguard_address),
                         ("single/single", "main", "single", "127.0.0.1"))

    def test_the_single_rules_cover_every_rule_but_the_listed_ones(self) -> None:
        self.assertEqual({name for name, _ in POLICY.NODE_RULES} - {name for name, _ in POLICY.SINGLE_NODE_RULES}
                         - POLICY.SINGLE_NOT_APPLICABLE, set())


@unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML: the infra-policy step runs this in the CI venv")
class RenderErrorTests(unittest.TestCase):
    def test_a_render_error_is_one_problem_line_and_a_failure(self) -> None:
        render = POLICY.load_render()
        error = render.RenderError("infra/single-allowlist.yml: networks 'data' is no network")
        stderr = io.StringIO()
        with (mock.patch.object(POLICY, "load_render", return_value=render),
              mock.patch.object(POLICY, "single_node", side_effect=error), contextlib.redirect_stderr(stderr)):
            self.assertEqual(POLICY.main(), 1)
        lines = stderr.getvalue().splitlines()
        self.assertEqual(len(lines), 1)
        self.assertTrue(lines[0].startswith("infra-policy: "))
        self.assertIn("is no network", lines[0])
        self.assertNotIn("Traceback", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
