"""Offline tests of infra/tofu.sh and the OpenTofu pins (4-09 S1): no tofu, no network.

The wrapper runs against a fake `tofu` that reports its arguments and the
environment a provider would see; a fake `curl` fails the test if anything
tries to download. infra/check.sh, with the real binary, is the live half.
"""
from __future__ import annotations

import json
import os
import re
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
WRAPPER = ROOT / "infra/tofu.sh"
ROOTS = {"staging": ROOT / "infra/envs/staging", "production": ROOT / "infra/envs/production",
         "probe": ROOT / "infra/probe"}
PLACEHOLDER_TOKEN = "0" * 64


def pinned_version() -> str:
    match = re.search(r'^OPENTOFU_VERSION="([0-9.]+)"$', (ROOT / "infra/versions.sh").read_text(), re.M)
    assert match is not None
    return match.group(1)


FAKE_TOFU = """#!/bin/sh
if [ "$1" = version ]; then echo "OpenTofu v{version}"; exit 0; fi
python3 -I -c 'import json, os, sys; print(json.dumps({{"args": sys.argv[1:], "env": dict(os.environ)}}))' "$@"
"""

FAKE_CURL = """#!/bin/sh
echo "curl called: $*" >&2
exit 97
"""


class Sandbox:
    """A tools dir with a fake tofu, and a PATH whose curl refuses."""

    def __init__(self, with_tofu: bool = True) -> None:
        self.dir = tempfile.TemporaryDirectory()
        base = Path(self.dir.name)
        self.tools = base / "tools"
        self.bin = base / "bin"
        self.tools.mkdir()
        self.bin.mkdir()
        if with_tofu:
            self.write(self.tools / "tofu", FAKE_TOFU.format(version=pinned_version()))
        self.write(self.bin / "curl", FAKE_CURL)

    @staticmethod
    def write(path: Path, text: str) -> None:
        path.write_text(text)
        path.chmod(path.stat().st_mode | stat.S_IXUSR)

    def run(self, *args: str, extra_env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        env = {"PATH": f"{self.bin}:/usr/bin:/bin", "HOME": self.dir.name,
               "METRILARK_TOOLS_BIN": str(self.tools),
               "METRILARK_TOFU_PLUGIN_CACHE": str(Path(self.dir.name) / "plugins"),
               **(extra_env or {})}
        return subprocess.run(["bash", str(WRAPPER), *args], env=env, capture_output=True, text=True,
                              cwd=ROOT, check=False, timeout=30)

    def close(self) -> None:
        self.dir.cleanup()


class RefusalTests(unittest.TestCase):
    """Refused calls stop before the install: nothing is downloaded or run."""

    def setUp(self) -> None:
        self.sandbox = Sandbox(with_tofu=False)

    def tearDown(self) -> None:
        self.sandbox.close()

    def assert_refused(self, *args: str, message: str) -> None:
        result = self.sandbox.run(*args)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn(message, result.stderr)
        self.assertNotIn("curl called", result.stderr)
        self.assertEqual(list(self.sandbox.tools.iterdir()), [])

    def test_mutating_commands_are_refused(self) -> None:
        for command in ("apply", "destroy", "import", "refresh", "state", "taint", "untaint",
                        "workspace", "console", "force-unlock", "login"):
            with self.subTest(command=command):
                self.assert_refused("staging", command, message="is not allowed in 4-09")

    def test_backend_arguments_are_refused(self) -> None:
        for argument in ("-backend=true", "-backend-config=bucket=x", "-reconfigure", "-migrate-state"):
            with self.subTest(argument=argument):
                self.assert_refused("production", "init", argument, message="never configures a backend")

    def test_refreshing_or_destroying_plans_are_refused(self) -> None:
        for argument in ("-refresh=true", "-refresh-only", "-destroy", "-target=hcloud_server.x",
                         "-replace=hcloud_server.x"):
            with self.subTest(argument=argument):
                self.assert_refused("probe", "plan", argument, message="without refresh")

    def test_only_lock_and_schema_providers_subcommands(self) -> None:
        self.assert_refused("probe", "providers", "mirror", "/tmp/x", message="only 'providers lock'")

    def test_unknown_root_is_refused(self) -> None:
        self.assert_refused("prod", "validate", message="unknown root")


class WrapperEnvironmentTests(unittest.TestCase):
    """What the fake tofu sees: placeholders only, a dead proxy, fixed flags."""

    def setUp(self) -> None:
        self.sandbox = Sandbox()

    def tearDown(self) -> None:
        self.sandbox.close()

    def call(self, *args: str) -> dict:
        caller = {"HCLOUD_TOKEN": "a" * 64, "TF_VAR_hcloud_token": "b" * 64, "TF_VAR_hcloud_dns_token": "c" * 64,
                  "TF_VAR_s3_keys": '{"exports": {"access_key": "real", "secret_key": "real"}}',
                  "TF_VAR_s3_secret_key": "real-looking-secret", "TF_VAR_anything": "x",
                  "AWS_ACCESS_KEY_ID": "AKIAREALLOOKING", "AWS_SECRET_ACCESS_KEY": "s3cr3t",
                  "HTTPS_PROXY": "", "NO_PROXY": "*"}
        result = self.sandbox.run(*args, extra_env=caller)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("curl called", result.stderr)
        return json.loads(result.stdout)

    def test_caller_credentials_never_reach_a_provider(self) -> None:
        env = self.call("staging", "plan")["env"]
        self.assertEqual(env["TF_VAR_hcloud_token"], PLACEHOLDER_TOKEN)
        self.assertEqual(env["TF_VAR_hcloud_dns_token"], PLACEHOLDER_TOKEN)
        self.assertEqual(env["TF_VAR_s3_secret_key"], "placeholder-not-a-key")
        keys = json.loads(env["TF_VAR_s3_keys"])
        self.assertEqual(set(keys), {"backup", "exports", "evidence", "repo2"})
        self.assertEqual({value for key in keys.values() for value in key.values()}, {"placeholder-not-a-key"})
        for name in ("HCLOUD_TOKEN", "AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "TF_VAR_anything"):
            self.assertNotIn(name, env)

    def test_plan_validate_and_show_run_behind_the_dead_proxy(self) -> None:
        for command in ("plan", "validate", "show"):
            with self.subTest(command=command):
                env = self.call("probe", command)["env"]
                self.assertEqual(env["HTTPS_PROXY"], "http://127.0.0.1:9")
                self.assertEqual(env["https_proxy"], "http://127.0.0.1:9")
                self.assertEqual(env["NO_PROXY"], "")

    def test_plan_never_refreshes_and_init_never_configures_a_backend(self) -> None:
        plan = self.call("production", "plan", "-out=/dev/null")["args"]
        self.assertEqual(plan[:5], [f"-chdir={ROOTS['production']}", "plan", "-refresh=false",
                                    "-lock=false", "-input=false"])
        init = self.call("production", "init")["args"]
        self.assertEqual(init[:3], [f"-chdir={ROOTS['production']}", "init", "-backend=false"])

    def test_data_dir_stays_out_of_the_roots(self) -> None:
        env = self.call("staging", "validate")["env"]
        self.assertEqual(env["TF_DATA_DIR"], str(ROOT / "build/infra/tofu/staging"))


class PinTests(unittest.TestCase):
    def test_release_sums_for_every_platform(self) -> None:
        text = (ROOT / "infra/versions.sh").read_text()
        for platform in ("darwin_arm64", "darwin_amd64", "linux_amd64", "linux_arm64"):
            with self.subTest(platform=platform):
                self.assertRegex(text, rf'^OPENTOFU_SHA256_{platform}="[0-9a-f]{{64}}"$'.replace("^", "(?m)^"))

    def test_every_root_requires_the_pinned_binary_and_exact_providers(self) -> None:
        version = pinned_version()
        providers = {}
        for name, path in ROOTS.items():
            with self.subTest(root=name):
                text = (path / "versions.tf").read_text()
                self.assertIn(f'required_version = "= {version}"', text)
                found = dict(re.findall(r'source\s*=\s*"([^"]+)"\s*\n\s*version\s*=\s*"= ([0-9.]+)"', text))
                self.assertEqual(set(found), {"hetznercloud/hcloud", "hashicorp/aws"})
                providers[name] = found
        self.assertEqual(len({json.dumps(found, sort_keys=True) for found in providers.values()}), 1)

    def test_lock_files_hold_the_pinned_providers_for_two_platforms(self) -> None:
        for name, path in ROOTS.items():
            text = (path / ".terraform.lock.hcl").read_text()
            versions = (path / "versions.tf").read_text()
            for source, version in re.findall(r'source\s*=\s*"([^"]+)"\s*\n\s*version\s*=\s*"= ([0-9.]+)"',
                                              versions):
                with self.subTest(root=name, provider=source):
                    block = text.split(f'provider "registry.opentofu.org/{source}"', 1)[1].split("\n}", 1)[0]
                    self.assertIn(f'version     = "{version}"', block)
                    self.assertGreaterEqual(block.count('"h1:'), 2)
                    self.assertGreater(block.count('"zh:'), 0)

    def test_no_root_configures_a_backend(self) -> None:
        for name, path in ROOTS.items():
            for file in path.glob("*.tf"):
                with self.subTest(root=name, file=file.name):
                    self.assertNotRegex(file.read_text(), r"\bbackend\s+\"|\bcloud\s*\{")


class GitignoreTests(unittest.TestCase):
    def test_state_plans_and_provider_dirs_are_ignored(self) -> None:
        paths = ["infra/envs/staging/terraform.tfstate", "infra/envs/staging/terraform.tfstate.backup",
                 "infra/probe/x.tfplan", "infra/envs/production/.terraform/providers/x",
                 "build/infra/plans/probe.json"]
        result = subprocess.run(["git", "check-ignore", "--no-index", *paths], cwd=ROOT,
                                capture_output=True, text=True, check=False)
        self.assertEqual(result.stdout.split(), paths, result.stderr)

    def test_lock_files_are_not_ignored(self) -> None:
        result = subprocess.run(["git", "check-ignore", "--no-index", "infra/probe/.terraform.lock.hcl"],
                                cwd=ROOT, capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 1, result.stdout)


if __name__ == "__main__":
    unittest.main()
