"""The ci job release-build (scripts/ci/release_rehearsal.py): it rehearses the
build half of release.yml's job `release` from the release's own step scripts,
in release order, with every value those steps read, and never a step that
logs in, reaches the host or reads a secret. Offline; needs PyYAML (the CI venv)."""
from __future__ import annotations

import importlib.util
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
CI = ROOT / ".github/workflows/ci.yml"
RELEASE = ROOT / ".github/workflows/release.yml"
JOB = "release-build"
REHEARSED = ["The checkout is the planned sha", "Free runner disk", "Build tools",
             "Render the single profile with the real names", "Build images",
             "Push images and pin their digests", "Bundle"]
NEVER = {"Mask the server, the domains and the names in this public log", "Plan",
         "Every Environment value the run needs is set", "Google sign-in has both secrets or neither",
         "Docker Hub login", "SSH to the host",
         "Current release on the host", "Upload the bundle", "Hand over the issued secrets",
         "Deploy or roll back", "Remove credentials"}
CALL = re.compile(r'\$REHEARSE "([^"]+)"')
DIGEST = "sha256:" + "b" * 64

spec = importlib.util.spec_from_file_location("release_rehearsal", ROOT / "scripts/ci/release_rehearsal.py")
rehearsal = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rehearsal)


def ci_job() -> dict:
    return yaml.safe_load(CI.read_text())["jobs"][JOB]


def release_steps() -> list[dict]:
    return yaml.safe_load(RELEASE.read_text())["jobs"]["release"]["steps"]


def rehearsed_calls() -> list[tuple[str, dict]]:
    """(release step name, the ci step that runs it) in ci order."""
    return [(name, item) for item in ci_job()["steps"] for name in CALL.findall(item.get("run", ""))]


class ReleaseBuildJob(unittest.TestCase):
    def test_runs_with_the_other_ci_jobs_outside_any_environment(self) -> None:
        workflow = yaml.safe_load(CI.read_text())
        job = ci_job()
        self.assertEqual(job["if"], workflow["jobs"]["ci"]["if"])
        self.assertEqual(job["timeout-minutes"], 90)
        self.assertEqual(job["runs-on"], "ubuntu-24.04")
        self.assertNotIn("environment", job)
        self.assertNotIn("permissions", job)
        self.assertNotIn("secrets", CI.read_text().split(f"\n  {JOB}:\n", 1)[1].split("\n  advisories:\n", 1)[0])

    def test_the_job_limit_covers_every_step_limit(self) -> None:
        # Short steps without a limit get a few minutes of the remainder.
        step_limits = [item["timeout-minutes"] for item in ci_job()["steps"] if "timeout-minutes" in item]
        self.assertEqual(step_limits, [15, 45, 10, 5, 10])
        self.assertGreaterEqual(ci_job()["timeout-minutes"], sum(step_limits) + 5)

    def test_rehearses_the_build_steps_in_release_order(self) -> None:
        self.assertEqual([name for name, _ in rehearsed_calls()], REHEARSED)
        release_names = [item.get("name") for item in release_steps()]
        positions = [release_names.index(name) for name in REHEARSED]
        self.assertEqual(positions, sorted(positions))

    def test_the_first_install_runs_last_on_the_packed_bundle(self) -> None:
        last = ci_job()["steps"][-1]
        self.assertIn('first_install_rehearsal.sh "$RUNNER_TEMP/bundle.tar.zst"', last["run"])
        self.assertNotIn("continue-on-error", last)
        self.assertNotIn("if", last)

    def test_the_first_install_refuses_any_machine_but_a_runner(self) -> None:
        with tempfile.NamedTemporaryFile() as bundle:
            result = subprocess.run(["bash", str(ROOT / "scripts/ci/first_install_rehearsal.sh"), bundle.name],
                                    capture_output=True, text=True, timeout=30, check=False,
                                    env={"PATH": "/usr/bin:/bin"})
        self.assertEqual(result.returncode, 1)
        self.assertIn("only on a throwaway CI runner", result.stderr)

    def run_check(self, function: str, call: str, docker: str) -> subprocess.CompletedProcess[str]:
        """One check of the first-install rehearsal, against a stub docker."""
        script = (ROOT / "scripts/ci/first_install_rehearsal.sh").read_text()
        body = re.search(rf"(?ms)^{function}\(\) \{{.*?^\}}\n", script)
        assert body is not None
        stubs = f'set -euo pipefail; PROJECT=metrilark; SETTLE_S=0; fail() {{ echo "$*" >&2; exit 1; }}; docker() {{ {docker}; }}'
        return subprocess.run(["bash", "-c", f"{stubs}\n{body.group()}\n{call}"], capture_output=True, text=True,
                              timeout=30, check=False, env={"PATH": "/usr/bin:/bin"})

    def test_the_first_install_checks_fail_on_what_they_cannot_see(self) -> None:
        running = 'case "$1" in ps) echo metrilark-control-pg-1 ;; inspect) echo "true 0" ;; esac'
        self.assertEqual(self.run_check("all_running", "all_running", running).returncode, 0)
        for case, docker, message in (("no container", ":", "there is nothing to check"),
                                      ("ps fails", "return 1", "cannot be listed"),
                                      ("inspect fails", 'case "$1" in ps) echo gone ;; *) return 1 ;; esac',
                                       "cannot be inspected")):
            with self.subTest(case=case):
                result = self.run_check("all_running", "all_running", docker)
                self.assertEqual(result.returncode, 1)
                self.assertIn(message, result.stderr)

    def test_the_first_install_starts_every_application_in_the_order_of_the_deploy(self) -> None:
        # A step added to the deploy after the databases is rehearsed too, or this fails.
        plan = (ROOT / "scripts/deploy/host-deploy.sh").read_text().split("\nrelease_plan() {\n", 1)[1].split("\n}\n", 1)[0]
        steps = [line.split()[-1] for line in plan.splitlines() if line.startswith("  step ")]
        rollout = steps[steps.index("migrate_clickhouse") + 1:]
        self.assertEqual(rollout[0], "worker")
        script = (ROOT / "scripts/ci/first_install_rehearsal.sh").read_text()
        self.assertIn(f"  for step in {' '.join(rollout)}; do\n    run \"$step\"\n", script)
        both_passes = script.split("\nfor pass in first second; do\n", 1)[1].split("\ndone\n", 1)[0]
        self.assertRegex(both_passes, r"  run migrate_clickhouse\n  applications$")

    def test_a_change_of_the_render_that_no_longer_applies_stops_the_rehearsal(self) -> None:
        with tempfile.NamedTemporaryFile("w", suffix=".conf") as rendered:
            for case, sed, status in (("applied", "echo verify=n >\"$3\"", 0), ("nothing matched", ":", 1)):
                with self.subTest(case=case):
                    call = f"sed() {{ {sed}; }}; changed {rendered.name} s/^verify=y/verify=n/ verify=n"
                    self.assertEqual(self.run_check("changed", call, ":").returncode, status)
                    Path(rendered.name).write_text("verify-tls=y\n")

    def test_the_first_install_wants_one_more_copy_from_step_backup(self) -> None:
        for after, status in ((1, 0), (0, 1)):
            with self.subTest(after=after):
                call = f"made=0; copies() {{ echo $made; }}; run() {{ made={after}; }}; copied"
                self.assertEqual(self.run_check("copied", call, ":").returncode, status)

    def test_the_first_install_reads_the_log_before_it_says_no_restart(self) -> None:
        call = "never_restarted metrilark-control-pg-1"
        self.assertEqual(self.run_check("never_restarted", call, "echo ready").returncode, 0)
        for case, docker, message in (("docker logs fails", "return 1", "its log cannot be read"),
                                      ("restarted", "echo all server processes terminated", "restarted itself")):
            with self.subTest(case=case):
                result = self.run_check("never_restarted", call, docker)
                self.assertEqual(result.returncode, 1)
                self.assertIn(message, result.stderr)

    def test_never_rehearses_a_login_a_host_step_or_a_secret(self) -> None:
        self.assertFalse(NEVER & {name for name, _ in rehearsed_calls()})
        # The action steps are compared by test_action_steps_match_the_release_job.
        covered = set(REHEARSED) | NEVER | {"Checkout the commit ci tested", "Set up Node", "Set up Python"}
        self.assertEqual({item["name"] for item in release_steps() if "name" in item}, covered)

    def test_every_release_step_has_a_name(self) -> None:
        # An unnamed step would escape the coverage check above.
        unnamed = [item.get("uses") or item.get("run", "")[:40] for item in release_steps() if not item.get("name")]
        self.assertEqual(unnamed, [])

    def test_every_value_a_rehearsed_step_reads_is_provided(self) -> None:
        job_env = set(ci_job().get("env", {}))
        by_name = {item.get("name"): item for item in release_steps()}
        for name, ci_step in rehearsed_calls():
            with self.subTest(step=name):
                wanted = set(by_name[name].get("env", {}))
                self.assertEqual(wanted - job_env - set(ci_step.get("env", {})), set())

    def test_action_steps_match_the_release_job(self) -> None:
        release_uses = [(item["uses"], item.get("with")) for item in release_steps() if "uses" in item]
        ci_uses = [(item["uses"], item.get("with")) for item in ci_job()["steps"] if "uses" in item]
        self.assertEqual(ci_uses[0][0], release_uses[0][0])  # the same checkout action
        self.assertEqual(ci_uses[1:], release_uses[1:])  # setup-node, setup-python, same pins and versions

    def test_placeholder_names_and_a_registry_pinned_by_digest(self) -> None:
        render = next(item for name, item in rehearsed_calls() if name.startswith("Render"))
        for key, value in render["env"].items():
            if key.endswith(("DOMAINS_APP", "DOMAINS_INGEST", "MAIL_FROM", "SMTP_HOST")):
                self.assertTrue(value.endswith("example.test"), key)
        versions = (ROOT / "scripts/ci/versions.sh").read_text()
        self.assertRegex(versions, r'(?m)^REHEARSAL_REGISTRY_IMAGE="registry:[0-9.]+@sha256:[0-9a-f]{64}"$')
        push = next(item for name, item in rehearsed_calls() if name.startswith("Push"))
        self.assertEqual(push["env"]["NAMESPACE"],
                         f"{ci_job()['env']['REHEARSAL_REGISTRY']}/"
                         f"{render['env']['METRILARK_OVERRIDE__SINGLE_REGISTRY_NAMESPACE']}")


class Rehearsal(unittest.TestCase):
    def workflow(self, text: str) -> Path:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        path = Path(directory.name) / "release.yml"
        path.write_text(text)
        return path

    def test_runs_the_release_script_as_written(self) -> None:
        workflow = self.workflow("jobs:\n  release:\n    steps:\n      - name: Echo\n        env:\n"
                                 "          VALUE: x\n        run: test \"$VALUE\" = given\n")
        self.assertEqual(rehearsal.run_step("Echo", {"PATH": "/usr/bin:/bin", "VALUE": "given"}, workflow), 0)
        self.assertNotEqual(rehearsal.run_step("Echo", {"PATH": "/usr/bin:/bin", "VALUE": "other"}, workflow), 0)

    def test_a_step_with_its_own_shell_or_directory_is_refused(self) -> None:
        for key, value in (("shell", "sh"), ("working-directory", "frontend")):
            with self.subTest(key=key):
                workflow = self.workflow(f"jobs:\n  release:\n    steps:\n      - name: Echo\n        {key}: {value}\n"
                                         "        run: exit 0\n")
                with self.assertRaisesRegex(rehearsal.RehearsalError, f"sets {key}, which the rehearsal"):
                    rehearsal.run_step("Echo", {"PATH": "/usr/bin:/bin"}, workflow)

    def test_no_rehearsed_release_step_sets_a_shell_or_directory(self) -> None:
        for name in REHEARSED:
            with self.subTest(step=name):
                rehearsal.release_step(name)

    def test_a_value_the_step_reads_must_be_provided(self) -> None:
        workflow = self.workflow("jobs:\n  release:\n    steps:\n      - name: Echo\n        env:\n"
                                 "          VALUE: x\n        run: exit 0\n")
        with self.assertRaisesRegex(rehearsal.RehearsalError, "does not provide: VALUE"):
            rehearsal.run_step("Echo", {"PATH": "/usr/bin:/bin"}, workflow)

    def test_an_unknown_or_action_step_is_refused(self) -> None:
        workflow = self.workflow("jobs:\n  release:\n    steps:\n      - name: Action\n        uses: x/y@z\n")
        for name in ("Action", "Missing"):
            with self.subTest(name=name), self.assertRaisesRegex(rehearsal.RehearsalError, "no single run step"):
                rehearsal.run_step(name, {}, workflow)

    def test_refs_go_to_the_runner_registry_and_the_lock_comes_back(self) -> None:
        refs = "app rehearsal/metrilark-app:abc\ncaddy rehearsal/metrilark-caddy:c1\n"
        local = rehearsal.local_refs("localhost:5000", refs)
        self.assertEqual(local, "app localhost:5000/rehearsal/metrilark-app:abc\n"
                                "caddy localhost:5000/rehearsal/metrilark-caddy:c1\n")
        lock = "".join(f"images.{line.split()[0]} {line.split()[1]}@{DIGEST}\n" for line in local.splitlines())
        self.assertEqual(rehearsal.hub_lock("localhost:5000", lock),
                         f"images.app rehearsal/metrilark-app:abc@{DIGEST}\n"
                         f"images.caddy rehearsal/metrilark-caddy:c1@{DIGEST}\n")

    def test_only_a_registry_on_the_runner_and_only_its_lock_lines(self) -> None:
        with self.assertRaisesRegex(rehearsal.RehearsalError, "not a registry on the runner"):
            rehearsal.local_refs("docker.io", "app rehearsal/metrilark-app:abc\n")
        with self.assertRaisesRegex(rehearsal.RehearsalError, "already under"):
            rehearsal.local_refs("localhost:5000", "app localhost:5000/rehearsal/metrilark-app:abc\n")
        with self.assertRaisesRegex(rehearsal.RehearsalError, "not a lock line"):
            rehearsal.hub_lock("localhost:5000", f"images.app rehearsal/metrilark-app:abc@{DIGEST}\n")


if __name__ == "__main__":
    unittest.main()
