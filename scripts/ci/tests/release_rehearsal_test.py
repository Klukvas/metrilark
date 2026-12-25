"""The ci job release-build (scripts/ci/release_rehearsal.py): it rehearses the
build half of release.yml's job `release` from the release's own step scripts,
in release order, with every value those steps read, and never a step that
logs in, reaches the host or reads a secret. Offline; needs PyYAML (the CI venv)."""
from __future__ import annotations

import importlib.util
import re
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
         "Every Environment value the run needs is set", "Docker Hub login", "SSH to the host",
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

    def test_rehearses_the_build_steps_in_release_order(self) -> None:
        self.assertEqual([name for name, _ in rehearsed_calls()], REHEARSED)
        release_names = [item.get("name") for item in release_steps()]
        positions = [release_names.index(name) for name in REHEARSED]
        self.assertEqual(positions, sorted(positions))

    def test_never_rehearses_a_login_a_host_step_or_a_secret(self) -> None:
        self.assertFalse(NEVER & {name for name, _ in rehearsed_calls()})
        # The checkout is an action step: test_action_steps_match_the_release_job.
        covered = set(REHEARSED) | NEVER | {"Checkout the commit ci tested"}
        self.assertEqual({item["name"] for item in release_steps() if "name" in item}, covered)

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
