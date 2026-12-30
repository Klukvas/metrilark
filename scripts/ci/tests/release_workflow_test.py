"""The release workflow and its scripts (stage 6, docs/plans/stage-6/single-host.md
§4, §5, §7): the workflow's triggers, condition, gate verbs and exit-code
handling, and scripts/deploy/bundle.sh packing a fake repository offline.
Needs PyYAML (the CI venv) and, for the packing test, zstd."""
from __future__ import annotations

import hashlib
import io
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = ROOT / ".github/workflows/release.yml"
SHA = "0123456789abcdef0123456789abcdef01234567"
NAMESPACE = "example-namespace"
DIGEST = "sha256:" + "a" * 64
GATE_TARGET = "metrilark-deploy-target"
# Everything the workflow may say to the deploy gate (contract §7): one verb, nothing else.
GATE_ARGUMENTS = {"status", "issued", '"upload $SHA"', '"$command"', '"rollback $PREVIOUS"'}
OVERRIDES = {
    "METRILARK_OVERRIDE__DOMAINS_APP": "DOMAIN_APP",
    "METRILARK_OVERRIDE__DOMAINS_INGEST": "DOMAIN_INGEST",
    "METRILARK_OVERRIDE__APP_MAIL_FROM": "MAIL_FROM",
    "METRILARK_OVERRIDE__APP_SMTP_HOST": "SMTP_HOST",
    "METRILARK_OVERRIDE__BUCKETS_PG": "BUCKET_PG",
    "METRILARK_OVERRIDE__BUCKETS_CH": "BUCKET_CH",
    "METRILARK_OVERRIDE__BUCKETS_EXPORTS": "BUCKET_EXPORTS",
    "METRILARK_OVERRIDE__BUCKETS_EVIDENCE": "BUCKET_EVIDENCE",
    "METRILARK_OVERRIDE__SINGLE_REGISTRY_NAMESPACE": "DOCKERHUB_NAMESPACE",
}
# Overrides from a secret that may be absent from the Environment.
OPTIONAL_OVERRIDES = {"METRILARK_OVERRIDE__SENTRY_DSN_BACKEND": "SENTRY_DSN_BACKEND",
                      "METRILARK_OVERRIDE__GOOGLE_CLIENT_ID": "GOOGLE_OAUTH_CLIENT_ID"}
GOOGLE_STEP = "Google sign-in has both secrets or neither"
GOOGLE_ID = "123456-abc9.apps.googleusercontent.com"
GOOGLE_SECRET = "fixture-client-secret-0123"
FAKE_DSN = "https://public@o0.ingest.de.sentry.io/1"
ISSUED_SECRETS = {"SMTP_USERNAME", "SMTP_PASSWORD", "S3_EXPORTS_ACCESS_KEY_ID", "S3_EXPORTS_SECRET_KEY",
                  "S3_EVIDENCE_ACCESS_KEY_ID", "S3_EVIDENCE_SECRET_KEY", "S3_BACKUP_ACCESS_KEY_ID",
                  "S3_BACKUP_SECRET_KEY", "DNS_ACME_TOKEN"}


def load_workflow() -> dict:
    return yaml.safe_load(WORKFLOW.read_text())


def steps(job: str) -> list[dict]:
    return load_workflow()["jobs"][job]["steps"]


def step(job: str, name: str) -> dict:
    return next(item for item in steps(job) if item.get("name") == name)


class ReleaseWorkflow(unittest.TestCase):
    def test_triggers_are_ci_on_main_and_dispatch_only(self) -> None:
        triggers = load_workflow()[True]
        self.assertEqual(set(triggers), {"workflow_run", "workflow_dispatch"})
        self.assertEqual(triggers["workflow_run"], {"workflows": ["ci"], "types": ["completed"], "branches": ["main"]})
        self.assertEqual(set(triggers["workflow_dispatch"]["inputs"]), {"rollback_sha", "restart_control_plane", "without_ci"})

    def test_first_job_condition_is_m8_exactly(self) -> None:
        condition = " ".join(load_workflow()["jobs"]["release"]["if"].split())
        self.assertEqual(condition, "(github.event_name == 'workflow_run' && "
                         "github.event.workflow_run.conclusion == 'success' && "
                         "github.event.workflow_run.event == 'push' && "
                         "github.event.workflow_run.head_repository.full_name == github.repository) || "
                         "github.event_name == 'workflow_dispatch'")

    def test_every_job_runs_in_production_and_reads_only(self) -> None:
        workflow = load_workflow()
        self.assertEqual(workflow["permissions"], {"contents": "read"})
        self.assertEqual(workflow["concurrency"], {"group": "deploy-production", "cancel-in-progress": False})
        for name, job in workflow["jobs"].items():
            self.assertEqual(job["environment"], "production", name)
            self.assertNotIn("permissions", job, name)

    def test_checkout_is_the_ci_tested_sha(self) -> None:
        checkout = next(item for item in steps("release") if str(item.get("uses", "")).startswith("actions/checkout@"))
        self.assertEqual(checkout["with"]["ref"], "${{ github.event.workflow_run.head_sha || github.sha }}")
        self.assertIs(checkout["with"]["persist-credentials"], False)

    def test_gate_hears_only_its_verbs(self) -> None:
        text = WORKFLOW.read_text()
        calls = re.findall(r'ssh -F "\$SSH_CONFIG" (\S+) ("[^"]*"|[a-z]+)', text)
        self.assertEqual(len(calls), 7)
        for target, argument in calls:
            self.assertEqual(target, GATE_TARGET)
            self.assertIn(argument, GATE_ARGUMENTS)
        # No wrapper forwards "$@": every gate call names its verb.
        self.assertNotIn('metrilark-deploy-target "$@"', text)
        # Every status read, in every step, is time-limited.
        status_reads = re.findall(r'(timeout "\$STATUS_LIMIT_S" )?ssh -F "\$SSH_CONFIG" metrilark-deploy-target status', text)
        self.assertEqual(status_reads, ['timeout "$STATUS_LIMIT_S" '] * 3)
        self.assertEqual(step("release", "Current release on the host")["timeout-minutes"], 2)
        self.assertEqual(set(re.findall(r'command="([^"]+)"', text)),
                         {"rollback $SHA", "deploy $SHA$RESTART", "rollback $PREVIOUS"})
        self.assertNotRegex(text, r"\bscp\b")

    def test_ssh_pins_the_host_key(self) -> None:
        text = WORKFLOW.read_text()
        self.assertEqual(set(re.findall(r"StrictHostKeyChecking ([A-Za-z-]+)", text)), {"yes"})
        self.assertNotIn("ssh-keyscan", text)
        self.assertNotIn("accept-new", text)

    def test_overrides_are_the_contract_names(self) -> None:
        env = step("release", "Render the single profile with the real names")["env"]
        overrides = {key: value for key, value in env.items() if key.startswith("METRILARK_OVERRIDE__")}
        self.assertEqual(overrides, {
            **{key: f"${{{{ vars.{name} }}}}" for key, name in OVERRIDES.items()},
            **{key: f"${{{{ secrets.{name} }}}}" for key, name in OPTIONAL_OVERRIDES.items()}})

    def test_secrets_reach_steps_only_through_env(self) -> None:
        for job in load_workflow()["jobs"].values():
            for item in job["steps"]:
                self.assertNotIn("${{", item.get("run", ""))
        issued = step("release", "Hand over the issued secrets")["env"]
        self.assertEqual({key for key, value in issued.items() if "secrets." in value},
                         ISSUED_SECRETS | {"GOOGLE_OAUTH_CLIENT_SECRET"})
        self.assertEqual(issued["OWNER_RECOVERY_AGE_RECIPIENT"], "${{ vars.OWNER_RECOVERY_AGE_RECIPIENT }}")

    def test_exit_codes_four_and_five_never_trigger_a_rollback(self) -> None:
        rollback = load_workflow()["jobs"]["rollback"]
        self.assertEqual(rollback["needs"], ["release", "smoke"])
        self.assertIn("needs.release.result == 'success'", rollback["if"])
        self.assertIn("needs.smoke.result == 'failure'", rollback["if"])
        self.assertIn("needs.release.outputs.mode == 'deploy'", rollback["if"])
        deploy = step("release", "Deploy or roll back")["run"]
        for code in ("0", "2", "3", "4", "5"):
            self.assertRegex(deploy, rf"\n\s*{code}\) ")
        self.assertIn('exit "$code"', deploy)

    def test_credentials_removed_always(self) -> None:
        for job in ("release", "rollback"):
            cleanup = step(job, "Remove credentials")
            self.assertEqual(cleanup["if"], "always()")
            self.assertIn('"$RUNNER_TEMP/deploy-ssh"', cleanup["run"])


HOST_DEPLOY_PARTS = ("common", "preflight", "prepare", "journal", "rollout")
# Stands in for the shared scanner the host package owns: it reacts to its own
# marker only, so these tests pin how bundle.sh treats the scanner's answer,
# not what counts as a placeholder.
STUB_SCANNER = """#!/bin/sh
[ -d "$1" ] || { echo "usage: placeholder-scan.sh <rendered single dir>" >&2; exit 2; }
[ -z "$STUB_SCAN_EXIT" ] || exit "$STUB_SCAN_EXIT"
found=$(cd "$1" && grep -rl STUB-PLACEHOLDER . || true)
[ -z "$found" ] || { echo "$found" >&2; exit 1; }
exit 0
"""


class FakeRepository:
    """A checkout with exactly the files bundle.sh reads, plus a secret it must never pack."""

    def __init__(self, base: Path) -> None:
        self.root = base / "repo"
        self.render = base / "render"
        self.lock = base / "images.lock"
        self.out = base / "out/bundle.tar.zst"
        files = {
            "scripts/release_secrets.py": "# release secrets\n",
            "scripts/release_control_plane_guard.py": "# control-plane guard\n",
            "scripts/release_clickhouse_guard.py": "# clickhouse guard\n",
            "scripts/deploy/host-deploy.sh": "#!/bin/sh\n",
            "scripts/deploy/deploy-gate.sh": "#!/bin/sh\n",
            "scripts/deploy/host_secrets.py": "# host secrets\n",
            "scripts/deploy/placeholder-scan.sh": STUB_SCANNER,
            **{f"scripts/deploy/host-deploy.d/{part}.sh": f"# {part}\n" for part in HOST_DEPLOY_PARTS},
            "deploy/secrets/manifest.toml": "secrets = []\n",
            "deploy/secrets/production.enc.env": "NEVER=packed\n",
            "deploy/local-staging/bootstrap/sdk_release.sql": "select 1;\n",
            "sdk/browser/package.json": json.dumps({"version": "0.1.0"}),
            "sdk/browser/dist/js/v0.1.0/script.js": "tracker();\n",
        }
        for path, text in files.items():
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            (self.root / path).write_text(text)
        for name in ("metrilark-journal-readback", "metrilark-seed-sink", "metrilark-host"):
            binary = self.root / "build/images/host-bin" / name
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_text("binary\n")
            binary.chmod(0o755)
        (self.root / "scripts/deploy/bundle.sh").write_bytes((ROOT / "scripts/deploy/bundle.sh").read_bytes())
        refs = {key: f"{NAMESPACE}/metrilark-{key.replace('_', '-')}:{SHA}"
                for key in ("app", "journal", "web", "ch_backup")}
        refs |= {key: f"{NAMESPACE}/metrilark-{key.replace('_', '-')}:content-{'b' * 24}"
                 for key in ("caddy", "control_pg")}
        single = self.render / "single"
        (single / "host").mkdir(parents=True)
        (single / "compose.json").write_text(json.dumps({"services": {key: {"image": ref} for key, ref in refs.items()}}))
        for name in ("single-escrow.sh", "apply.sh", "compose.sh", "backup.sh"):
            (single / "host" / name).write_text("#!/bin/sh\n")
        (single / "host/backup.env").write_text("PG_BUCKET=example-bucket\n")
        self.lock.write_text("".join(f"images.{key} {ref}@{DIGEST}\n" for key, ref in refs.items()))

    def run(self, *extra: str, dry_run: bool = True, size: tuple[str, str] = ("full", "28672"),
            **env: str) -> subprocess.CompletedProcess:
        args = ["bash", str(self.root / "scripts/deploy/bundle.sh")]
        if dry_run:
            args.append("--dry-run")
        args += [*extra, "--sha", SHA, "--render", str(self.render), "--images-lock", str(self.lock),
                 "--out", str(self.out), "--host-size", size[0], "--memory-budget-mib", size[1]]
        return subprocess.run(args, capture_output=True, text=True, check=False, env=os.environ | env)


EXPECTED_MEMBERS = sorted([
    "deploy/local-staging/bootstrap/sdk_release.sql",
    "deploy/secrets/manifest.toml",
    "host-bin/metrilark-host",
    "host-bin/metrilark-journal-readback",
    "host-bin/metrilark-seed-sink",
    "images.lock",
    "release.json",
    "scripts/deploy/deploy-gate.sh",
    "scripts/deploy/host-deploy.sh",
    "scripts/deploy/host_secrets.py",
    "scripts/deploy/placeholder-scan.sh",
    *[f"scripts/deploy/host-deploy.d/{part}.sh" for part in HOST_DEPLOY_PARTS],
    "scripts/release_clickhouse_guard.py",
    "scripts/release_control_plane_guard.py",
    "scripts/release_secrets.py",
    "sdk/browser/package.json",
    "single/compose.json",
    "single/host/backup.env",
    "single/host/single-escrow.sh",
    "single/host/apply.sh",
    "single/host/compose.sh",
    "single/host/backup.sh",
    "tracker-version",
    "tracker/v0.1.0/script.js",
])


class Bundle(unittest.TestCase):
    def setUp(self) -> None:
        self.base = Path(tempfile.mkdtemp())
        self.repo = FakeRepository(self.base)

    def tearDown(self) -> None:
        shutil.rmtree(self.base)

    def assert_refused(self, result: subprocess.CompletedProcess, fragment: str) -> None:
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn(fragment, result.stderr)
        self.assertFalse(self.repo.out.exists())

    def test_dry_run_lists_exactly_the_members_and_writes_nothing(self) -> None:
        result = self.repo.run()
        self.assertEqual(result.returncode, 0, result.stderr)
        members = [line.removeprefix("bundle: ") for line in result.stdout.splitlines()
                   if line.startswith("bundle: ") and "dry run" not in line]
        self.assertEqual(members, EXPECTED_MEMBERS)
        self.assertFalse(self.repo.out.exists())

    @unittest.skipUnless(shutil.which("zstd"), "zstd is not installed")
    def test_pack_keeps_the_repository_layout_and_digests(self) -> None:
        result = self.repo.run(dry_run=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        raw = subprocess.run(["zstd", "-q", "-d", "-c", str(self.repo.out)], capture_output=True, check=True).stdout
        with tarfile.open(fileobj=io.BytesIO(raw)) as archive:
            contents = {member.name.removeprefix("./"): archive.extractfile(member).read()
                        for member in archive.getmembers() if member.isfile()}
        self.assertEqual(sorted(contents), EXPECTED_MEMBERS)
        release = json.loads(contents["release.json"])
        self.assertEqual(release["sha"], SHA)
        self.assertEqual(release["tracker_version"], "0.1.0")
        self.assertEqual((release["host_size"], release["memory_budget_mib"]), ("full", 28672))
        self.assertEqual(sorted(release["files"]), [name for name in EXPECTED_MEMBERS if name != "release.json"])
        for name, digest in release["files"].items():
            self.assertEqual(hashlib.sha256(contents[name]).hexdigest(), digest, name)
        self.assertEqual(contents["tracker-version"], b"0.1.0\n")
        self.assertNotIn(b"NEVER=packed", b"".join(contents.values()))

    def test_placeholders_found_by_the_shared_scanner_refused_unless_allowed(self) -> None:
        (self.repo.render / "single/host/backup.env").write_text("PG_BUCKET=STUB-PLACEHOLDER\n")
        result = self.repo.run()
        self.assert_refused(result, "the render still holds placeholders")
        self.assertIn("host/backup.env", result.stderr)
        self.assertEqual(self.repo.run("--allow-placeholders").returncode, 0)

    def test_bundle_does_not_scan_on_its_own(self) -> None:
        # A real render carries the word in its own text; only the shared scanner decides.
        (self.repo.render / "single/host/installimage.conf").write_text("IMAGE PENDING-6-01\n")
        result = self.repo.run()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_scanner_failure_refused(self) -> None:
        self.assert_refused(self.repo.run(STUB_SCAN_EXIT="2"), "could not scan")
        self.assert_refused(self.repo.run(STUB_SCAN_EXIT="3"), "could not scan")

    def test_missing_scanner_refused(self) -> None:
        (self.repo.root / "scripts/deploy/placeholder-scan.sh").unlink()
        self.assert_refused(self.repo.run(), "missing scripts/deploy/placeholder-scan.sh")

    def test_missing_host_deploy_part_refused(self) -> None:
        for part in HOST_DEPLOY_PARTS:
            with self.subTest(part=part):
                path = self.repo.root / f"scripts/deploy/host-deploy.d/{part}.sh"
                text = path.read_text()
                path.unlink()
                self.assert_refused(self.repo.run(), f"missing scripts/deploy/host-deploy.d/{part}.sh")
                path.write_text(text)

    def test_render_without_a_host_script_refused(self) -> None:
        for name in ("apply.sh", "compose.sh", "backup.sh"):
            with self.subTest(name=name):
                path = self.repo.render / "single/host" / name
                path.unlink()
                self.assert_refused(self.repo.run(), f"the render lacks single/host/{name}")
                path.write_text("#!/bin/sh\n")

    def test_unpacked_size_over_the_gate_limit_refused(self) -> None:
        self.assert_refused(self.repo.run(BUNDLE_TEST_MAX_UNPACKED_BYTES="100"), "over the gate's limit")

    @unittest.skipUnless(shutil.which("zstd"), "zstd is not installed")
    def test_packed_size_over_the_gate_limit_refused(self) -> None:
        self.assert_refused(self.repo.run(dry_run=False, BUNDLE_TEST_MAX_PACKED_BYTES="10"), "bytes compressed")

    def test_limits_mirror_the_gate_and_tests_can_only_lower_them(self) -> None:
        text = (ROOT / "scripts/deploy/bundle.sh").read_text()
        self.assertIn("MAX_PACKED_BYTES=$((256 * 1024 * 1024))", text)
        self.assertIn("MAX_UNPACKED_BYTES=$((1024 * 1024 * 1024))", text)
        for name in ("PACKED", "UNPACKED"):
            self.assertIn(f"((BUNDLE_TEST_MAX_{name}_BYTES < MAX_{name}_BYTES))", text)

    def test_lock_without_digest_refused(self) -> None:
        self.repo.lock.write_text(self.repo.lock.read_text().replace(f"@{DIGEST}", "", 1))
        self.assert_refused(self.repo.run(), "malformed line")

    def test_lock_with_other_sha_refused(self) -> None:
        self.repo.lock.write_text(self.repo.lock.read_text().replace(f"metrilark-app:{SHA}", "metrilark-app:" + "f" * 40))
        self.assert_refused(self.repo.run(), "is not tagged")

    def test_lock_naming_another_image_than_the_render_refused(self) -> None:
        compose = self.repo.render / "single/compose.json"
        compose.write_text(compose.read_text().replace("metrilark-web", "metrilark-other"))
        self.assert_refused(self.repo.run(), "is not the image the render runs")

    def test_lock_missing_a_key_refused(self) -> None:
        lines = [line for line in self.repo.lock.read_text().splitlines() if not line.startswith("images.caddy ")]
        self.repo.lock.write_text("\n".join(lines) + "\n")
        self.assert_refused(self.repo.run(), "must hold 6 lines")

    def test_render_without_escrow_refused(self) -> None:
        (self.repo.render / "single/host/single-escrow.sh").unlink()
        self.assert_refused(self.repo.run(), "single/host/single-escrow.sh")

    def test_missing_host_binary_refused(self) -> None:
        (self.repo.root / "build/images/host-bin/metrilark-host").unlink()
        self.assert_refused(self.repo.run(), "missing host binary")

    def test_missing_gate_refused(self) -> None:
        (self.repo.root / "scripts/deploy/deploy-gate.sh").unlink()
        self.assert_refused(self.repo.run(), "missing scripts/deploy/deploy-gate.sh")

    def test_short_sha_refused(self) -> None:
        result = subprocess.run(["bash", str(self.repo.root / "scripts/deploy/bundle.sh"), "--dry-run",
                                 "--sha", SHA[:12], "--render", str(self.repo.render),
                                 "--images-lock", str(self.repo.lock), "--out", str(self.repo.out),
                                 "--host-size", "full", "--memory-budget-mib", "28672"],
                                capture_output=True, text=True, check=False)
        self.assert_refused(result, "full lowercase git sha")

    def test_size_and_budget_are_required_and_checked(self) -> None:
        for size in (("Full", "28672"), ("full", "0"), ("full", "-1"), ("full", "13.5"), ("full", "x")):
            with self.subTest(size=size):
                self.assert_refused(self.repo.run(size=size), "takes")
        without = subprocess.run(["bash", str(self.repo.root / "scripts/deploy/bundle.sh"), "--dry-run",
                                  "--sha", SHA, "--render", str(self.repo.render), "--images-lock",
                                  str(self.repo.lock), "--out", str(self.repo.out)],
                                 capture_output=True, text=True, check=False)
        self.assert_refused(without, "usage")


class BuildTools(unittest.TestCase):
    def test_dry_run_names_the_pinned_versions(self) -> None:
        versions = (ROOT / "scripts/ci/versions.sh").read_text()
        zigbuild = re.search(r'^CARGO_ZIGBUILD_VERSION="([^"]+)"', versions, re.MULTILINE).group(1)
        zig = re.search(r'^ZIG_VERSION="([^"]+)"', versions, re.MULTILINE).group(1)
        result = subprocess.run(["bash", str(ROOT / "scripts/deploy/install-build-tools.sh"), "--dry-run"],
                                capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"cargo-zigbuild {zigbuild}", result.stdout)
        self.assertIn(f"zig {zig}", result.stdout)
        self.assertIn(f"https://ziglang.org/download/{zig} ", result.stdout)


INSTALL_SCRIPT = "scripts/deploy/install-build-tools.sh"
COMMITTED_PIN = re.compile(r'^ZIG_SHA256_x86_64_linux="([^"]*)"$', re.MULTILINE)
# A Linux x86_64 runner, whatever machine runs the test.
FAKE_UNAME = '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n'


class BuildToolsFailClosed(unittest.TestCase):
    """Runs a copy of install-build-tools.sh whose pin the test sets, on a fake
    Linux x86_64 with stubbed tools: nothing reaches the network."""

    def setUp(self) -> None:
        self.scratch = Path(tempfile.mkdtemp())
        self.marker = self.scratch / "called"
        self.bin = self.scratch / "bin"
        self.bin.mkdir()

    def tearDown(self) -> None:
        shutil.rmtree(self.scratch)

    def stub(self, tool: str, body: str) -> None:
        path = self.bin / tool
        path.write_text(f'#!/bin/sh\necho {tool} >> "{self.marker}"\n{body}\n')
        path.chmod(0o755)

    def staged(self, pin: str) -> Path:
        """A repository copy holding the script with `pin` committed and versions.sh."""
        repo = self.scratch / "repo"
        for relative in (INSTALL_SCRIPT, "scripts/ci/versions.sh"):
            (repo / relative).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / relative, repo / relative)
        script = repo / INSTALL_SCRIPT
        text, count = COMMITTED_PIN.subn(f'ZIG_SHA256_x86_64_linux="{pin}"', script.read_text())
        self.assertEqual(count, 1)
        script.write_text(text)
        (self.bin / "uname").write_text(FAKE_UNAME)
        (self.bin / "uname").chmod(0o755)
        return script

    def run_script(self, script: Path, *args: str) -> subprocess.CompletedProcess:
        # A digest in the environment must not count: only the repository pins it.
        env = {"PATH": f"{self.bin}:/usr/bin:/bin", "HOME": str(self.scratch),
               "METRILARK_ZIG_HOME": str(self.scratch / "zig"),
               **{f"ZIG_SHA256_{platform}": "a" * 64 for platform in
                  ("x86_64_linux", "aarch64_linux", "aarch64_macos", "x86_64_macos")}}
        return subprocess.run(["bash", str(script), *args], capture_output=True, text=True, check=False, env=env)

    def calls(self) -> list[str]:
        return self.marker.read_text().split() if self.marker.exists() else []

    def test_committed_pin_is_a_sha256(self) -> None:
        pins = COMMITTED_PIN.findall((ROOT / INSTALL_SCRIPT).read_text())
        self.assertEqual(len(pins), 1)
        self.assertRegex(pins[0], r"^[0-9a-f]{64}$")

    def test_empty_or_malformed_pin_is_refused_before_anything_is_installed(self) -> None:
        for pin, message in (("", "zig digest not pinned"), ("ABC", "is not a sha256"),
                             ("A" * 64, "is not a sha256")):
            with self.subTest(pin=pin):
                self.marker.unlink(missing_ok=True)
                for tool in ("rustup", "cargo", "curl"):
                    self.stub(tool, "exit 1")
                result = self.run_script(self.staged(pin))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertEqual(self.calls(), [])

    def test_dry_run_names_the_pin_or_says_not_pinned(self) -> None:
        result = self.run_script(self.staged(""), "--dry-run")
        self.assertIn("(x86_64-linux, sha256 NOT PINNED)", result.stdout)
        pin = COMMITTED_PIN.search((ROOT / INSTALL_SCRIPT).read_text()).group(1)
        result = self.run_script(self.staged(pin), "--dry-run")
        self.assertIn(f"(x86_64-linux, sha256 {pin})", result.stdout)

    def test_tarball_with_another_digest_is_refused_before_unpacking(self) -> None:
        versions = (ROOT / "scripts/ci/versions.sh").read_text()
        zigbuild = re.search(r'^CARGO_ZIGBUILD_VERSION="([^"]+)"', versions, re.MULTILINE).group(1)
        self.stub("rustup", "exit 0")
        self.stub("cargo-zigbuild", f'echo "cargo-zigbuild {zigbuild}"')
        self.stub("cargo", "exit 1")
        # Writes a tarball that is not the pinned one wherever -o points.
        self.stub("curl", 'while [ $# -gt 0 ]; do [ "$1" = -o ] && out="$2"; shift; done\n'
                          'printf "not the vendor tarball" > "$out"')
        self.stub("tar", "exit 1")
        result = self.run_script(self.staged(COMMITTED_PIN.search((ROOT / INSTALL_SCRIPT).read_text()).group(1)))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("sha256 mismatch", result.stderr)
        self.assertIn("curl", self.calls())
        self.assertNotIn("tar", self.calls())
        self.assertFalse((self.scratch / "zig").exists())


class BundleLinks(unittest.TestCase):
    def test_symlink_in_the_stage_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            repo = FakeRepository(Path(scratch))
            (repo.render / "single/host/escape").symlink_to("/etc/hostname")
            result = repo.run()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("symbolic links are not packed: single/host/escape", result.stderr)


class ReviewRoundOne(unittest.TestCase):
    def test_docker_hub_login_comes_after_the_build_right_before_the_push(self) -> None:
        names = [item.get("name") for item in steps("release")]
        login = names.index("Docker Hub login")
        self.assertGreater(login, names.index("Build images"))
        self.assertEqual(names[login + 1], "Push images and pin their digests")

    def test_every_job_masks_first_and_the_lock_is_not_printed(self) -> None:
        for job in ("release", "smoke", "rollback"):
            first = steps(job)[0]
            self.assertTrue(first["name"].startswith("Mask"), job)
            self.assertIn("::add-mask::", first["run"])
            self.assertIn("DEPLOY_HOST", first["env"])
            self.assertIn("DOMAIN_APP", first["env"])
            self.assertIn("DOMAIN_INGEST", first["env"])
        self.assertNotIn('cat "$lock"', WORKFLOW.read_text())


RENDER_STEP = "Render the single profile with the real names"
OWNER_NAMES = {
    "DOMAIN_APP": "app.example.org", "DOMAIN_INGEST": "ingest.example.org", "MAIL_FROM": "robot@example.org",
    "SMTP_HOST": "smtp.example.org", "BUCKET_PG": "owner-pg", "BUCKET_CH": "owner-ch",
    "BUCKET_EXPORTS": "owner-exports", "BUCKET_EVIDENCE": "owner-evidence", "DOCKERHUB_NAMESPACE": "ownerspace",
}


class HostSize(unittest.TestCase):
    """The optional Environment variable HOST_SIZE (stage 6, п. 16): empty or
    absent renders the full host; a known size renders it; anything else
    fails the render step, which comes before any image is built."""

    def render_step(self, host_size: str | None,
                    extra: dict[str, str] | None = None) -> tuple[subprocess.CompletedProcess, Path]:
        scratch = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, scratch)
        (scratch / "bin").mkdir()
        # Not a symlink: an interpreter started through a link named python3 runs as the base
        # interpreter and loses the virtual environment's packages (PyYAML on the CI runner).
        interpreter = scratch / "bin/python3"
        interpreter.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} \"$@\"\n")
        interpreter.chmod(0o755)
        env = {"PATH": f"{scratch / 'bin'}{os.pathsep}{os.environ.get('PATH', '')}", "SHA": SHA,
               "RUNNER_TEMP": str(scratch), **{key: OWNER_NAMES[name] for key, name in OVERRIDES.items()},
               **(extra or {})}
        if host_size is not None:
            env["HOST_SIZE"] = host_size
        result = subprocess.run(["bash", "-c", step("release", RENDER_STEP)["run"]], cwd=ROOT, env=env,
                                capture_output=True, text=True, check=False)
        return result, scratch / "render/single/compose.json"

    def test_host_size_comes_from_the_environment_through_env_only(self) -> None:
        render = step("release", RENDER_STEP)
        self.assertEqual(render["env"]["HOST_SIZE"], "${{ vars.HOST_SIZE }}")
        self.assertIn('${HOST_SIZE:+--size "$HOST_SIZE"}', render["run"])
        names = [item.get("name") for item in steps("release")]
        self.assertLess(names.index(RENDER_STEP), names.index("Build images"))

    def test_empty_or_absent_renders_the_full_host_and_small_the_small_one(self) -> None:
        for host_size, clickhouse in ((None, "14g"), ("", "14g"), ("small", "6g")):
            with self.subTest(host_size=host_size):
                result, compose = self.render_step(host_size)
                self.assertEqual(result.returncode, 0, result.stderr)
                limit = json.loads(compose.read_text())["services"]["clickhouse"]["mem_limit"]
                self.assertEqual(limit, clickhouse)
                # The size and its budget go to the bundle step, which writes them into release.json.
                recorded = (compose.parents[2] / "host-size").read_text()
                self.assertEqual(recorded, "full 28672\n" if clickhouse == "14g" and not host_size else
                                 "small 13312\n")

    def test_an_unknown_size_fails_the_render_step_with_a_clear_error(self) -> None:
        for host_size in ("medium", "Small", "small "):
            with self.subTest(host_size=host_size):
                result, compose = self.render_step(host_size)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("is not a size of the single profile", result.stderr)
                self.assertFalse(compose.exists())


class SentryDsn(unittest.TestCase):
    """The optional Environment secret SENTRY_DSN_BACKEND (ADR-0012): unset or
    empty renders `off`; a set value is never printed by the render."""

    def render_step(self, dsn: str | None) -> tuple[subprocess.CompletedProcess, Path]:
        env = {} if dsn is None else {"METRILARK_OVERRIDE__SENTRY_DSN_BACKEND": dsn}
        return HostSize.render_step(self, None, env)

    def test_unset_empty_and_set_all_render(self) -> None:
        for dsn, rendered in ((None, "off"), ("", "off"), (FAKE_DSN, FAKE_DSN)):
            with self.subTest(dsn=dsn):
                result, compose = self.render_step(dsn)
                self.assertEqual(result.returncode, 0, result.stderr)
                environment = json.loads(compose.read_text())["services"]["api"]["environment"]
                self.assertEqual(environment["METRILARK__SENTRY__DSN"], rendered)
                self.assertEqual(environment["METRILARK__SENTRY__RELEASE"], f"metrilark@{SHA}")
                self.assertNotIn(FAKE_DSN, result.stdout + result.stderr)

    def test_a_refused_value_is_not_printed(self) -> None:
        result, compose = self.render_step("https://publickey@o0.ingest.us.sentry.io/1")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("publickey", result.stdout + result.stderr)
        self.assertFalse(compose.exists())

    def test_it_is_a_secret_never_a_variable(self) -> None:
        # GitHub masks a secret everywhere; a variable would show in a step's env header.
        self.assertNotIn("vars.SENTRY_DSN_BACKEND", WORKFLOW.read_text())
        self.assertEqual(step("release", RENDER_STEP)["env"]["METRILARK_OVERRIDE__SENTRY_DSN_BACKEND"],
                         "${{ secrets.SENTRY_DSN_BACKEND }}")

    def test_only_the_render_step_reads_it(self) -> None:
        readers = [(job, item["name"]) for job, body in load_workflow()["jobs"].items() for item in body["steps"]
                   if "SENTRY_DSN_BACKEND" in str(item)]
        self.assertEqual(readers, [("release", RENDER_STEP)])


class GoogleSignIn(unittest.TestCase):
    """The optional pair GOOGLE_OAUTH_CLIENT_ID and GOOGLE_OAUTH_CLIENT_SECRET (ADR-0014): neither is `off`,
    one alone stops the run before a build, the secret never reaches the render."""

    def pair_step(self, client_id: str, secret: str) -> subprocess.CompletedProcess:
        env = {"PATH": os.environ.get("PATH", ""), "GOOGLE_OAUTH_CLIENT_ID": client_id,
               "GOOGLE_OAUTH_CLIENT_SECRET": secret}
        return subprocess.run(["bash", "-e", "-c", step("release", GOOGLE_STEP)["run"]], env=env,
                              capture_output=True, text=True, check=False)

    def test_neither_and_both_pass(self) -> None:
        for client_id, secret, state in (("", "", "off"), (GOOGLE_ID, GOOGLE_SECRET, "on")):
            with self.subTest(state=state):
                result = self.pair_step(client_id, secret)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(f"Google sign-in: {state}", result.stdout)
                self.assertNotIn(GOOGLE_ID, result.stdout + result.stderr)
                self.assertNotIn(GOOGLE_SECRET, result.stdout + result.stderr)

    def test_one_alone_fails_naming_the_missing_one(self) -> None:
        for client_id, secret, missing in ((GOOGLE_ID, "", "GOOGLE_OAUTH_CLIENT_SECRET"),
                                           ("", GOOGLE_SECRET, "GOOGLE_OAUTH_CLIENT_ID")):
            with self.subTest(missing=missing):
                result = self.pair_step(client_id, secret)
                self.assertEqual(result.returncode, 1)
                self.assertIn(f"lacks {missing}:", result.stdout)
                self.assertNotIn(GOOGLE_ID, result.stdout + result.stderr)
                self.assertNotIn(GOOGLE_SECRET, result.stdout + result.stderr)

    def test_a_malformed_value_fails_without_being_printed(self) -> None:
        cases = [(value, GOOGLE_SECRET) for value in ("off", "OddValue", GOOGLE_ID + "\n", GOOGLE_ID + ".example.test")]
        cases += [(GOOGLE_ID, value) for value in ("OddValue", "OddValue with spaces in it", "OddValue-0123456\nOddValue")]
        for client_id, secret in cases:
            with self.subTest(client_id=client_id, secret=secret):
                result = self.pair_step(client_id, secret)
                self.assertEqual(result.returncode, 1)
                self.assertNotIn("OddValue", result.stdout + result.stderr)
                self.assertNotIn(GOOGLE_SECRET, result.stdout + result.stderr)

    def test_the_pair_is_checked_before_every_build_and_only_for_a_deploy(self) -> None:
        names = [item.get("name") for item in steps("release")]
        self.assertEqual(names.index(GOOGLE_STEP), names.index(EARLY_STEP) + 1)
        self.assertEqual(step("release", GOOGLE_STEP)["if"], "steps.plan.outputs.mode == 'deploy'")

    def test_unset_and_empty_render_off_and_a_set_id_is_rendered(self) -> None:
        for client_id, rendered in ((None, "off"), ("", "off"), (GOOGLE_ID, GOOGLE_ID)):
            with self.subTest(client_id=client_id):
                env = {} if client_id is None else {"METRILARK_OVERRIDE__GOOGLE_CLIENT_ID": client_id}
                result, compose = HostSize.render_step(self, None, env)
                self.assertEqual(result.returncode, 0, result.stderr)
                environment = json.loads(compose.read_text())["services"]["api"]["environment"]
                self.assertEqual(environment["METRILARK__AUTH__GOOGLE__CLIENT_ID"], rendered)
                self.assertNotIn(GOOGLE_ID, result.stdout + result.stderr)

    def test_the_secret_reaches_only_the_pair_check_and_the_gate(self) -> None:
        readers = {name: [item["name"] for body in load_workflow()["jobs"].values() for item in body["steps"]
                          if f"secrets.{name}" in str(item)]
                   for name in ("GOOGLE_OAUTH_CLIENT_ID", "GOOGLE_OAUTH_CLIENT_SECRET")}
        self.assertEqual(readers, {"GOOGLE_OAUTH_CLIENT_ID": [GOOGLE_STEP, RENDER_STEP],
                                   "GOOGLE_OAUTH_CLIENT_SECRET": [GOOGLE_STEP, "Hand over the issued secrets"]})
        self.assertNotRegex(WORKFLOW.read_text(), r"vars\.GOOGLE_")


EARLY_STEP = "Every Environment value the run needs is set"
OPTIONAL_VALUES = {"HOST_SIZE", "SENTRY_DSN_BACKEND", "GOOGLE_OAUTH_CLIENT_ID", "GOOGLE_OAUTH_CLIENT_SECRET"}
SECRET_VALUE = "canary-secret-value-4c1e"


class EarlyEnvironmentCheck(unittest.TestCase):
    """One step before any build names every empty Environment value of the run, never a value."""

    @staticmethod
    def referenced() -> dict[str, set[str]]:
        text = WORKFLOW.read_text()
        return {kind: set(re.findall(rf"\b{kind}\.([A-Z][A-Z0-9_]*)\b", text)) - OPTIONAL_VALUES
                for kind in ("vars", "secrets")}

    def run_step(self, mode: str, empty: set[str]) -> subprocess.CompletedProcess:
        env = {"PATH": os.environ.get("PATH", ""), "MODE": mode}
        for name in step("release", EARLY_STEP)["env"]:
            if name != "MODE":
                env[name] = "" if name in empty else SECRET_VALUE
        return subprocess.run(["bash", "-c", step("release", EARLY_STEP)["run"]], env=env, capture_output=True,
                              text=True, check=False)

    def test_the_step_comes_before_every_build_and_upload(self) -> None:
        names = [item.get("name") for item in steps("release")]
        position = names.index(EARLY_STEP)
        self.assertEqual(position, names.index("Plan") + 1)
        for later in ("Build tools", RENDER_STEP, "Build images", "Docker Hub login", "Bundle", "SSH to the host",
                      "Upload the bundle", "Hand over the issued secrets"):
            self.assertLess(position, names.index(later), later)

    def test_it_covers_every_variable_and_secret_the_workflow_references(self) -> None:
        referenced = self.referenced()
        self.assertEqual(len(referenced["vars"]), 15)
        self.assertEqual(len(referenced["secrets"]), 11)
        env = step("release", EARLY_STEP)["env"]
        for kind, names in referenced.items():
            for name in names:
                self.assertEqual(env.get(name), "${{ %s.%s }}" % (kind, name), name)
        self.assertEqual(set(env) & OPTIONAL_VALUES, set())
        script = step("release", EARLY_STEP)["run"]
        for name in {*referenced["vars"], *referenced["secrets"]} - {"DEPLOY_HOST", "DEPLOY_PORT", "DEPLOY_USER",
                                                                    "DEPLOY_KNOWN_HOSTS", "DEPLOY_SSH_KEY"}:
            self.assertIn(name, script.split("fi\n", 1)[0], name)

    def test_secrets_reach_it_through_env_only_and_no_value_is_echoed(self) -> None:
        script = step("release", EARLY_STEP)["run"]
        self.assertNotIn("${{", script)
        self.assertNotIn("set -x", script)
        self.assertEqual(re.findall(r'\$\{?!?\w+\}?', " ".join(line for line in script.splitlines()
                                                              if "echo" in line)),
                         ["$missing"])
        self.assertIn('[ -z "${!name}" ]', script)

    def test_each_empty_value_is_named_and_no_value_is_printed(self) -> None:
        referenced = self.referenced()
        every = {*referenced["vars"], *referenced["secrets"]}
        for mode, required in (("deploy", every), ("rollback", HOST_AND_DOMAINS)):
            with self.subTest(mode=mode, case="all empty"):
                result = self.run_step(mode, every)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(set(re.findall(r"[A-Z][A-Z0-9_]{3,}", result.stdout.split("production):", 1)[1])),
                                 required)
            with self.subTest(mode=mode, case="one empty"):
                for name in sorted(required):
                    result = self.run_step(mode, {name})
                    self.assertEqual(result.returncode, 1, name)
                    self.assertTrue(result.stdout.rstrip().endswith(f" {name}"), result.stdout)
        with self.subTest(case="all set"):
            result = self.run_step("deploy", set())
            self.assertEqual(result.returncode, 0, result.stdout)
        with self.subTest(case="a rollback needs the host and the two domains of the smoke job, nothing else"):
            self.assertEqual(self.run_step("rollback", every - HOST_AND_DOMAINS).returncode, 0)
        for result in (self.run_step("deploy", every), self.run_step("deploy", set())):
            self.assertNotIn(SECRET_VALUE, result.stdout + result.stderr)

    def test_it_is_skipped_only_when_the_run_deploys_nothing(self) -> None:
        self.assertEqual(step("release", EARLY_STEP)["if"], "steps.plan.outputs.mode != 'skip'")


HOST_AND_DOMAINS = {"DEPLOY_HOST", "DEPLOY_PORT", "DEPLOY_USER", "DEPLOY_KNOWN_HOSTS", "DEPLOY_SSH_KEY",
                    "DOMAIN_APP", "DOMAIN_INGEST"}
PREVIOUS = "1" * 40
FAKE_SSH = """#!/usr/bin/env bash
# The deploy gate as the workflow sees it: verb on the command line, scripted answers.
verb="${@: -1}"
echo "$verb" >>"$FAKE/calls"
next() {  # $1 scenario file: one answer per call, the last one repeats
  local count
  count=$(( $(cat "$FAKE/$1.n" 2>/dev/null || echo 0) + 1 ))
  echo "$count" >"$FAKE/$1.n"
  sed -n "${count}p" "$FAKE/$1" | grep . || tail -1 "$FAKE/$1"
}
case "$verb" in
  status)  # a status_exit file makes the read fail silently, as a timed-out one does
    if [ -f "$FAKE/status_exit" ]; then exit "$(cat "$FAKE/status_exit")"; fi
    echo "current=$(next status)"; echo "kept=%s" ;;
  issued) cat >"$FAKE/issued"; exit "$(next codes)" ;;
  *) exit "$(next codes)" ;;
esac
""" % PREVIOUS


class GateScenarios(unittest.TestCase):
    """Runs the workflow's own step scripts against a scripted gate."""

    def setUp(self) -> None:
        self.fake = Path(tempfile.mkdtemp())
        (self.fake / "bin").mkdir()
        stubs = (("ssh", FAKE_SSH), ("sleep", "#!/bin/sh\nexit 0\n"),
                 # macOS has no timeout(1); the workflow's runner does. The limit itself is not under test.
                 ("timeout", '#!/bin/sh\nshift\nexec "$@"\n'))
        for name, body in stubs:
            (self.fake / "bin" / name).write_text(body)
            (self.fake / "bin" / name).chmod(0o755)
        (self.fake / "output").write_text("")
        (self.fake / "bundle.tar.zst").write_bytes(b"bundle")

    def tearDown(self) -> None:
        shutil.rmtree(self.fake)

    def run_step(self, job: str, name: str, codes: list[int], status: list[str], **env: str) -> subprocess.CompletedProcess:
        (self.fake / "codes").write_text("".join(f"{code}\n" for code in codes))
        (self.fake / "status").write_text("".join(f"{line}\n" for line in status))
        script = step(job, name)["run"]
        base = {"PATH": f"{self.fake / 'bin'}:/usr/bin:/bin", "FAKE": str(self.fake), "SSH_CONFIG": "unused",
                "GITHUB_OUTPUT": str(self.fake / "output"), "RUNNER_TEMP": str(self.fake), "BUSY_TRIES": "3",
                "BUSY_WAIT_S": "0", "GATE_LIMIT_S": "60", "STATUS_LIMIT_S": "30", "STATUS_POLLS": "3", "STATUS_WAIT_S": "0"}
        return subprocess.run(["bash", "-c", script], capture_output=True, text=True, check=False, env=base | env)

    def calls(self) -> list[str]:
        path = self.fake / "calls"
        return path.read_text().splitlines() if path.exists() else []

    def outputs(self) -> list[str]:
        return (self.fake / "output").read_text().splitlines()

    def deploy(self, codes: list[int], status: list[str]) -> subprocess.CompletedProcess:
        return self.run_step("release", "Deploy or roll back", codes, status, MODE="deploy", SHA=SHA, RESTART="")

    def rollback(self, codes: list[int], status: list[str], previous: str = PREVIOUS) -> subprocess.CompletedProcess:
        return self.run_step("rollback", "Roll back once to the previous release", codes, status,
                             PREVIOUS=previous, SHA=SHA)

    def test_ok(self) -> None:
        result = self.deploy([0], [PREVIOUS])
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}"])

    def test_status_is_read_again_right_before_the_deploy(self) -> None:
        # The release job's `previous` (the smoke rollback's target) comes from this read.
        other = "2" * 40
        result = self.deploy([0], [other])
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}"])
        self.assertIn(f"previous={other}", self.outputs())
        self.assertEqual(load_workflow()["jobs"]["release"]["outputs"]["previous"],
                         "${{ steps.deploy.outputs.previous }}")

    def test_status_is_read_again_before_every_busy_retry(self) -> None:
        other = "2" * 40
        result = self.deploy([75, 0], [PREVIOUS, other])
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}"] * 2)
        self.assertEqual([line for line in self.outputs() if line.startswith("previous=")][-1], f"previous={other}")

    def test_lost_session_succeeds_once_status_shows_the_target(self) -> None:
        result = self.deploy([255], [PREVIOUS, PREVIOUS, SHA])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}", "status", "status"])
        self.assertIn("exit=0", self.outputs())

    def test_cut_session_is_decided_from_status_too(self) -> None:
        result = self.deploy([124], [PREVIOUS, SHA])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}", "status"])

    def test_lost_session_without_the_target_ends_red_and_unknown(self) -> None:
        result = self.deploy([255], [PREVIOUS])
        self.assertEqual(result.returncode, 1)
        self.assertIn("the outcome is unknown", result.stdout)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}", "status", "status", "status"])
        self.assertIn("exit=lost", self.outputs())

    def test_lost_session_on_a_redeploy_is_not_decided_from_status(self) -> None:
        result = self.deploy([255], [SHA])
        self.assertEqual(result.returncode, 1)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}"])

    def test_busy_gate_75_is_asked_again_never_overridden(self) -> None:
        result = self.deploy([75, 75, 0], [PREVIOUS])
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}"] * 3)

    def test_busy_gate_bounded(self) -> None:
        result = self.deploy([75], [PREVIOUS])
        self.assertEqual(result.returncode, 75)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}"] * 3)

    def test_refusal_2_ends_red_at_once(self) -> None:
        result = self.deploy([2, 0], [PREVIOUS])
        self.assertEqual(result.returncode, 2)
        self.assertEqual(self.calls(), ["status", f"deploy {SHA}"])

    def test_exit_two_and_three_end_red_with_one_call_and_no_rollback(self) -> None:
        expected = {2: "nothing changed, the host runs its previous release; no rollback is sent",
                    3: "host state may be partly prepared, the apps still run the previous release; no rollback is sent"}
        for code, message in expected.items():
            with self.subTest(code=code):
                for name in ("calls", "codes.n", "status.n"):
                    (self.fake / name).unlink(missing_ok=True)
                result = self.deploy([code], [PREVIOUS])
                self.assertEqual(result.returncode, code)
                self.assertIn(message, result.stdout)
                self.assertEqual(self.calls(), ["status", f"deploy {SHA}"])
        # A red release job never reaches the rollback job.
        self.assertIn("needs.release.result == 'success'", load_workflow()["jobs"]["rollback"]["if"])

    def test_exit_four_and_five_end_red_with_one_call(self) -> None:
        for code in (4, 5):
            with self.subTest(code=code):
                for name in ("calls", "codes.n", "status.n"):
                    (self.fake / name).unlink(missing_ok=True)
                result = self.deploy([code], [PREVIOUS])
                self.assertEqual(result.returncode, code)
                self.assertEqual(self.calls(), ["status", f"deploy {SHA}"])

    def test_upload_retries_only_on_75(self) -> None:
        result = self.run_step("release", "Upload the bundle", [75, 0], [PREVIOUS], SHA=SHA)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertEqual(self.calls(), [f"upload {SHA}"] * 2)
        for name in ("calls", "codes.n"):
            (self.fake / name).unlink()
        result = self.run_step("release", "Upload the bundle", [2, 0], [PREVIOUS], SHA=SHA)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(self.calls(), [f"upload {SHA}"])

    def test_rollback_to_the_same_release_ends_red_without_a_call(self) -> None:
        result = self.rollback([0], [SHA], previous=SHA)
        self.assertEqual(result.returncode, 1)
        self.assertIn("nothing to roll back to", result.stdout)
        self.assertEqual(self.calls(), [])

    def test_rollback_runs_once_and_ends_red(self) -> None:
        result = self.rollback([0], [SHA])
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"the host is back on {PREVIOUS}", result.stdout)
        self.assertEqual(self.calls(), ["status", f"rollback {PREVIOUS}"])

    def test_rollback_refused_when_the_host_no_longer_runs_the_release(self) -> None:
        result = self.rollback([0], ["2" * 40])
        self.assertEqual(result.returncode, 1)
        self.assertIn("nothing sent", result.stdout)
        self.assertEqual(self.calls(), ["status"])

    def test_docker_hub_logout_right_after_the_push(self) -> None:
        push = step("release", "Push images and pin their digests")["run"]
        self.assertIn("docker logout", push)
        self.assertIn('rm -f "$DOCKER_CONFIG/config.json"', push)
        self.assertLess(push.index("images pinned by digest"), push.index("docker logout"))

    def test_deploy_budget_fits_the_step_timeout(self) -> None:
        deploy = step("release", "Deploy or roll back")
        env = deploy["env"]
        busy = (int(env["BUSY_TRIES"]) - 1) * int(env["BUSY_WAIT_S"]) / 60
        status_reads = int(env["BUSY_TRIES"]) * int(env["STATUS_LIMIT_S"]) / 60
        polls = int(env["STATUS_POLLS"]) * (int(env["STATUS_WAIT_S"]) + int(env["STATUS_LIMIT_S"])) / 60
        total = busy + status_reads + int(env["GATE_LIMIT_S"]) / 60 + polls
        self.assertEqual(total, 119)
        self.assertLess(total, deploy["timeout-minutes"])
        rollback_env = step("rollback", "Roll back once to the previous release")["env"]
        for name in ("BUSY_TRIES", "BUSY_WAIT_S", "GATE_LIMIT_S", "STATUS_LIMIT_S", "STATUS_POLLS", "STATUS_WAIT_S"):
            self.assertEqual(rollback_env[name], env[name], name)

    def test_step_limits_fit_the_job_limit(self) -> None:
        # The job limit must never cut the deploy step before it resolves from status.
        for job_name in ("release", "rollback"):
            with self.subTest(job=job_name):
                job = load_workflow()["jobs"][job_name]
                self.assertLess(sum(entry.get("timeout-minutes", 0) for entry in job["steps"]), job["timeout-minutes"])
        limited = {entry["name"] for entry in load_workflow()["jobs"]["release"]["steps"] if "timeout-minutes" in entry}
        self.assertLessEqual({"Push images and pin their digests", "Bundle", "Hand over the issued secrets",
                              "Upload the bundle", "Deploy or roll back"}, limited)

    def test_first_status_read_cut_or_empty_ends_red(self) -> None:
        for exit_code, status in (("124", [PREVIOUS]), (None, [""])):
            with self.subTest(exit_code=exit_code):
                for name in ("calls", "codes.n", "status.n", "status_exit"):
                    (self.fake / name).unlink(missing_ok=True)
                if exit_code:
                    (self.fake / "status_exit").write_text(exit_code)
                result = self.run_step("release", "Current release on the host", [0], status)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(self.calls(), ["status"])
        (self.fake / "status_exit").unlink(missing_ok=True)
        result = self.run_step("release", "Current release on the host", [0], [PREVIOUS])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"previous={PREVIOUS}", self.outputs())

    def test_timed_out_status_read_is_unknown_and_sends_nothing(self) -> None:
        # The fake ssh answers status with nothing, as a read cut by the time limit does.
        result = self.deploy([0], [""])
        self.assertEqual(result.returncode, 1)
        self.assertIn("current release is unknown", result.stdout)
        self.assertEqual(self.calls(), ["status"])

    def issued_env(self, recipient: str) -> dict[str, str]:
        env = {name: f"value-{name.lower()}" for name in ISSUED_SECRETS} | {"GOOGLE_OAUTH_CLIENT_SECRET": ""}
        return env | {"OWNER_RECOVERY_AGE_RECIPIENT": recipient}

    def test_bad_age_recipient_refused_before_the_gate(self) -> None:
        for recipient in ("age1short", "AGE1" + "q" * 58, "age1" + "b" * 58, "age1pq1" + "q" * 60):
            with self.subTest(recipient=recipient):
                result = self.run_step("release", "Hand over the issued secrets", [0], [PREVIOUS],
                                       **self.issued_env(recipient))
                self.assertEqual(result.returncode, 1)
                self.assertIn("classic age recipient", result.stdout)
                self.assertEqual(self.calls(), [])

    def test_issued_sends_manifest_names(self) -> None:
        recipient = "age1" + "q" * 58
        result = self.run_step("release", "Hand over the issued secrets", [0], [PREVIOUS],
                               **self.issued_env(recipient))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        sent = dict(line.split("=", 1) for line in (self.fake / "issued").read_text().splitlines())
        self.assertEqual(sent["dns-acme-token"], "value-dns_acme_token")
        self.assertEqual(sent["clickhouse-backup-age-recipient"], recipient)
        self.assertEqual(sent["smtp-username"], "value-smtp_username")
        # Without the Google secret a gate installed before it still takes the file.
        self.assertEqual(len(sent), 10)

    def test_issued_sends_the_google_secret_only_when_it_is_set(self) -> None:
        env = self.issued_env("age1" + "q" * 58) | {"GOOGLE_OAUTH_CLIENT_SECRET": GOOGLE_SECRET}
        result = self.run_step("release", "Hand over the issued secrets", [0], [PREVIOUS], **env)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        sent = (self.fake / "issued").read_text().splitlines()
        self.assertIn(f"google-oauth-client-secret={GOOGLE_SECRET}", sent)
        self.assertEqual(len(sent), 11)
        self.assertNotIn(GOOGLE_SECRET, result.stdout + result.stderr)

    def test_a_gate_that_refuses_the_google_secret_points_at_its_reinstall(self) -> None:
        for secret, hinted in ((GOOGLE_SECRET, True), ("", False)):
            with self.subTest(hinted=hinted):
                env = self.issued_env("age1" + "q" * 58) | {"GOOGLE_OAUTH_CLIENT_SECRET": secret}
                result = self.run_step("release", "Hand over the issued secrets", [2], [PREVIOUS], **env)
                self.assertEqual(result.returncode, 2)
                # Exit 2 has other causes too: the hint names both, and asserts neither.
                for part in ("older than this release", "install it again", "not printable ASCII or is over 4096"):
                    self.assertEqual(part in result.stdout, hinted, part)


if __name__ == "__main__":
    unittest.main()
