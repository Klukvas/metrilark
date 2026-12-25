"""The build tools of the release job (stage 6): the job installs them before it
builds, and deploy/images/build.sh and scripts/deploy/install-build-tools.sh
find them the way the real cargo-zigbuild answers. The stubs mirror the real
CLI: `cargo-zigbuild --version` prints the version, while `cargo zigbuild
--version` is refused by the build arguments (exit 2, nothing on stdout),
which is what made the first release run fail. Offline; needs PyYAML (the CI
venv) for the workflow case."""
from __future__ import annotations

import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = ROOT / ".github/workflows/release.yml"
BUILD_SCRIPT = "deploy/images/build.sh"
INSTALL_SCRIPT = "scripts/deploy/install-build-tools.sh"
VERSIONS = "scripts/ci/versions.sh"
SHA = "0123456789abcdef0123456789abcdef01234567"
# A Linux x86_64 runner, whatever machine runs the test.
FAKE_UNAME = '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac\n'


def pinned(name: str) -> str:
    match = re.search(rf'^{name}="([^"]+)"', (ROOT / VERSIONS).read_text(), re.MULTILINE)
    assert match is not None, f"{VERSIONS} pins no {name}"
    return match.group(1)


class ReleaseJobInstallsBuildToolsFirst(unittest.TestCase):
    def test_build_tools_run_the_installer_before_build_images(self) -> None:
        steps = yaml.safe_load(WORKFLOW.read_text())["jobs"]["release"]["steps"]
        names = [item.get("name") for item in steps]
        tools = names.index("Build tools")
        self.assertLess(tools, names.index("Build images"))
        script = steps[tools]["run"]
        self.assertIn("rustup toolchain install", script)
        self.assertIn(INSTALL_SCRIPT, script)
        self.assertIn("corepack enable", script)
        # Same condition as the build: a deploy never builds without its tools.
        self.assertEqual(steps[tools].get("if"), steps[names.index("Build images")].get("if"))

    def test_both_scripts_probe_the_binary_not_the_cargo_subcommand(self) -> None:
        for relative in (BUILD_SCRIPT, INSTALL_SCRIPT):
            with self.subTest(script=relative):
                # Comments may name the refused form; commands must not run it.
                text = "\n".join(line for line in (ROOT / relative).read_text().splitlines()
                                 if not line.lstrip().startswith("#"))
                self.assertNotRegex(text, r"cargo zigbuild (--version|-V)\b")
                self.assertIn("cargo-zigbuild --version", text)


class RealCliStubs(unittest.TestCase):
    """A staged repository copy and a PATH of stubs shaped like the real tools."""

    def setUp(self) -> None:
        self.scratch = Path(tempfile.mkdtemp())
        self.bin = self.scratch / "bin"
        self.bin.mkdir()
        self.log = self.scratch / "calls"
        self.repo = self.scratch / "repo"
        for relative in (BUILD_SCRIPT, INSTALL_SCRIPT, VERSIONS):
            (self.repo / relative).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / relative, self.repo / relative)
        self.write("uname", FAKE_UNAME)
        # cargo runs an external subcommand as `cargo-<name> <name> <args>`.
        self.write("cargo", f'#!/bin/sh\necho "cargo $*" >> "{self.log}"\n'
                            'if [ "$1" = zigbuild ]; then exec cargo-zigbuild "$@"; fi\nexit 0\n')
        self.write("rustup", f'#!/bin/sh\necho "rustup $*" >> "{self.log}"\nexit 0\n')
        self.write("zig", f'#!/bin/sh\n[ "$1" = version ] && echo {pinned("ZIG_VERSION")}\nexit 0\n')
        self.zigbuild(pinned("CARGO_ZIGBUILD_VERSION"))

    def tearDown(self) -> None:
        shutil.rmtree(self.scratch)

    def write(self, tool: str, body: str) -> None:
        path = self.bin / tool
        path.write_text(body)
        path.chmod(0o755)

    def zigbuild(self, version: str) -> None:
        # The build itself stops right away: only the probe before it matters here.
        self.write("cargo-zigbuild", f"""#!/bin/sh
echo "cargo-zigbuild $*" >> "{self.log}"
case "$1" in
  --version | -V) echo "cargo-zigbuild {version}" ;;
  zigbuild)
    case "$2" in
      --version | -V) echo "error: unexpected argument '$2' found" >&2; exit 2 ;;
    esac
    exit 42 ;;
esac
""")

    def run_script(self, relative: str, *args: str) -> subprocess.CompletedProcess:
        env = {"PATH": f"{self.bin}:/usr/bin:/bin", "HOME": str(self.scratch),
               "METRILARK_ZIG_HOME": str(self.scratch / "zig")}
        return subprocess.run(["bash", str(self.repo / relative), *args], capture_output=True,
                              text=True, check=False, env=env)

    def calls(self) -> list[str]:
        return self.log.read_text().splitlines() if self.log.exists() else []


class BuildScriptFindsTheTools(RealCliStubs):
    def test_pinned_cargo_zigbuild_passes_the_probe_and_the_build_starts(self) -> None:
        result = self.run_script(BUILD_SCRIPT, "rust", SHA)
        self.assertNotIn("required, found", result.stderr)
        self.assertEqual(result.returncode, 42, result.stderr)
        self.assertTrue(any(call.startswith("cargo-zigbuild zigbuild --locked --release") for call in self.calls()),
                        self.calls())

    def test_another_cargo_zigbuild_version_is_refused_before_the_build(self) -> None:
        self.zigbuild("0.0.1")
        result = self.run_script(BUILD_SCRIPT, "rust", SHA)
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"cargo-zigbuild {pinned('CARGO_ZIGBUILD_VERSION')} required, found 'cargo-zigbuild 0.0.1'",
                      result.stderr)
        self.assertFalse(any("--release" in call for call in self.calls()), self.calls())

    def test_missing_zig_is_refused_before_the_build(self) -> None:
        (self.bin / "zig").unlink()
        result = self.run_script(BUILD_SCRIPT, "rust", SHA)
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"zig {pinned('ZIG_VERSION')} required", result.stderr)
        self.assertFalse(any("--release" in call for call in self.calls()), self.calls())


class InstallerRecognisesAnInstalledCargoZigbuild(RealCliStubs):
    def test_pinned_cargo_zigbuild_is_not_installed_again(self) -> None:
        zig_home = self.scratch / "zig"
        zig_home.mkdir()
        shutil.copy2(self.bin / "zig", zig_home / "zig")
        result = self.run_script(INSTALL_SCRIPT)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"cargo-zigbuild {pinned('CARGO_ZIGBUILD_VERSION')} already installed", result.stdout)
        self.assertFalse(any(call.startswith("cargo install") for call in self.calls()), self.calls())

    def test_other_cargo_zigbuild_version_is_installed_at_the_pin(self) -> None:
        self.zigbuild("0.0.1")
        zig_home = self.scratch / "zig"
        zig_home.mkdir()
        shutil.copy2(self.bin / "zig", zig_home / "zig")
        result = self.run_script(INSTALL_SCRIPT)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"cargo install --locked cargo-zigbuild --version {pinned('CARGO_ZIGBUILD_VERSION')}",
                      self.calls())


if __name__ == "__main__":
    unittest.main()
