"""The Plan step of release.yml: a manual deploy of main's HEAD needs a green
push `ci` run for that exact sha, and the owner's `without_ci` escape skips
that check only for a manual dispatch on main without rollback_sha. The step's
script runs as written against a stubbed GitHub API (curl). Offline; needs
PyYAML (the CI venv)."""
from __future__ import annotations

import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = ROOT / ".github/workflows/release.yml"
HEAD = "0123456789abcdef0123456789abcdef01234567"
OTHER = "fedcba9876543210fedcba9876543210fedcba98"
BYPASS_WARNING = "::warning::without_ci"


def plan_step() -> dict:
    steps = yaml.safe_load(WORKFLOW.read_text())["jobs"]["release"]["steps"]
    return next(item for item in steps if item.get("name") == "Plan")


class PlanStep(unittest.TestCase):
    def setUp(self) -> None:
        self.scratch = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.scratch)
        bin_dir = self.scratch / "bin"
        bin_dir.mkdir()
        self.calls = self.scratch / "calls"
        # The API answers by URL: main's HEAD, and how many green push ci runs the sha has.
        curl = bin_dir / "curl"
        curl.write_text(f"""#!/bin/sh
cat >/dev/null
for url; do :; done
echo "$url" >> "{self.calls}"
case "$url" in
  */commits/main) echo '{{"sha": "{HEAD}"}}' ;;
  */actions/workflows/ci.yml/runs*) echo "{{\\"total_count\\": $GREEN_RUNS}}" ;;
  *) exit 22 ;;
esac
""")
        curl.chmod(0o755)
        self.path = f"{bin_dir}:/usr/bin:/bin"

    def run_plan(self, *, event: str = "workflow_dispatch", ref: str = "refs/heads/main", rollback: str = "",
                 without_ci: str = "", green_runs: int = 0) -> tuple[subprocess.CompletedProcess, str, str]:
        output = self.scratch / "output"
        summary = self.scratch / "summary"
        for path in (output, summary, self.calls):
            path.write_text("")
        env = {"PATH": self.path, "EVENT_NAME": event, "RUN_HEAD_SHA": HEAD, "RUN_HEAD_BRANCH": "main",
               "DISPATCH_REF": ref, "DISPATCH_SHA": HEAD, "ROLLBACK_SHA": rollback, "RESTART_CONTROL_PLANE": "false",
               "WITHOUT_CI": without_ci, "REPOSITORY": "owner/repo", "GITHUB_TOKEN": "token",
               "GITHUB_OUTPUT": str(output), "GITHUB_STEP_SUMMARY": str(summary), "GREEN_RUNS": str(green_runs)}
        result = subprocess.run(["bash", "-e", "-c", plan_step()["run"]], env=env, capture_output=True, text=True,
                                check=False)
        return result, output.read_text(), summary.read_text()

    def asked_ci(self) -> bool:
        return any("actions/workflows/ci.yml/runs" in line for line in self.calls.read_text().splitlines())

    def test_the_input_is_a_boolean_that_defaults_to_off(self) -> None:
        inputs = yaml.safe_load(WORKFLOW.read_text())[True]["workflow_dispatch"]["inputs"]
        self.assertEqual(inputs["without_ci"]["type"], "boolean")
        self.assertIs(inputs["without_ci"]["default"], False)
        self.assertEqual(plan_step()["env"]["WITHOUT_CI"], "${{ inputs.without_ci }}")

    def test_by_default_a_dispatch_needs_a_green_push_ci_run_for_the_sha(self) -> None:
        for without_ci in ("", "false"):
            with self.subTest(without_ci=without_ci):
                result, output, _ = self.run_plan(without_ci=without_ci)
                self.assertEqual(result.returncode, 1)
                self.assertIn(f"no green ci run for a push of {HEAD}", result.stdout)
                self.assertTrue(self.asked_ci())
                self.assertEqual(output, "")
        result, output, _ = self.run_plan(green_runs=1)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"head_sha={HEAD}&event=push&status=success", self.calls.read_text())
        self.assertIn("mode=deploy", output)
        self.assertNotIn(BYPASS_WARNING, result.stdout)

    def test_without_ci_on_main_deploys_the_head_loudly_without_asking_ci(self) -> None:
        result, output, summary = self.run_plan(without_ci="true")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.asked_ci())
        self.assertIn(f"mode=deploy\nsha={HEAD}\n", output)
        self.assertIn(f"{BYPASS_WARNING}: deploying {HEAD} WITHOUT a green ci run", result.stdout)
        self.assertIn(HEAD, summary)

    def test_without_ci_with_a_rollback_sha_is_a_plain_rollback(self) -> None:
        result, output, summary = self.run_plan(without_ci="true", rollback=OTHER)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"mode=rollback\nsha={OTHER}\n", output)
        self.assertNotIn(BYPASS_WARNING, result.stdout)
        self.assertEqual(summary, "")

    def test_without_ci_never_works_off_main(self) -> None:
        result, output, _ = self.run_plan(without_ci="true", ref="refs/heads/feature", green_runs=1)
        self.assertEqual(result.returncode, 1)
        self.assertIn("dispatch only from main", result.stdout)
        self.assertNotIn(BYPASS_WARNING, result.stdout)
        self.assertEqual(output, "")

    def test_a_workflow_run_never_takes_the_escape(self) -> None:
        # A workflow_run has no inputs; even a value in WITHOUT_CI changes nothing there.
        result, output, summary = self.run_plan(event="workflow_run", without_ci="true")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("mode=deploy", output)
        self.assertNotIn(BYPASS_WARNING, result.stdout)
        self.assertEqual(summary, "")

    def test_the_escape_names_all_four_conditions(self) -> None:
        script = " ".join(plan_step()["run"].replace("\\\n", " ").split())
        self.assertIn('if [ "$EVENT_NAME" = workflow_dispatch ] && [ "$DISPATCH_REF" = refs/heads/main ] '
                      '&& [ -z "$ROLLBACK_SHA" ] && [ "$WITHOUT_CI" = true ]; then', script)
        self.assertEqual(script.count("$WITHOUT_CI"), 1)


if __name__ == "__main__":
    unittest.main()
