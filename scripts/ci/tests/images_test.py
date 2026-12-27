"""Offline tests of the application images (4-09 S7): the Dockerfiles, their
pins and deploy/images/build.sh as text, and the checks of
scripts/ci/image_checks.py on synthetic inspect data and binaries.

The checks of real images run in deploy/images/build.sh after each build;
LiveImageTests repeats them when METRILARK_IMAGE_TAG names a built tag.
"""
from __future__ import annotations

import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
DIGEST = re.compile(r"^[^@\s]+:[^@\s]+@sha256:[0-9a-f]{64}$")


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


CHECKS = load("image_checks_under_test", "scripts/ci/image_checks.py")


def versions() -> dict[str, str]:
    text = (ROOT / "scripts/ci/versions.sh").read_text()
    return dict(re.findall(r'^([A-Z0-9_]+)="([^"$]*)"$', text, re.MULTILINE))


def stages(dockerfile: str) -> list[list[str]]:
    """Instructions of each stage, comments and blank lines dropped."""
    lines = [line.strip() for line in (ROOT / "deploy/images" / dockerfile).read_text().splitlines()]
    result: list[list[str]] = []
    for line in lines:
        if not line or line.startswith("#"):
            continue
        if line.startswith("FROM "):
            result.append([])
        if result:
            result[-1].append(line)
    return result


def inspect(user: str = "65532:65532", os_name: str = "linux", arch: str = "amd64") -> dict:
    return {"Os": os_name, "Architecture": arch, "Config": {"User": user}}


class PinTests(unittest.TestCase):
    def test_bases_are_pinned_by_digest(self) -> None:
        pins = versions()
        for name in ("RUST_RUNTIME_IMAGE", "JOURNAL_RUNTIME_IMAGE", "NODE_IMAGE"):
            with self.subTest(name=name):
                self.assertRegex(pins[name], DIGEST)

    def test_journal_base_is_the_dev_compose_journal_image(self) -> None:
        compose = (ROOT / "docker-compose.dev.yml").read_text()
        self.assertIn(f"&journal-image {versions()['JOURNAL_RUNTIME_IMAGE']}", compose)

    def test_rust_target_is_the_glibc_of_debian_12(self) -> None:
        pins = versions()
        self.assertEqual(pins["RUST_IMAGE_TARGET"], "x86_64-unknown-linux-gnu.2.36")
        self.assertIn("debian12", pins["RUST_RUNTIME_IMAGE"])
        self.assertIn("-bookworm@", pins["JOURNAL_RUNTIME_IMAGE"])

    def test_node_major_matches_the_frontend_engines(self) -> None:
        engines = json.loads((ROOT / "frontend/package.json").read_text())["engines"]["node"]
        major = re.match(r"node:(\d+)\.", versions()["NODE_IMAGE"]).group(1)
        self.assertEqual(engines, f">={major} <{int(major) + 1}")

    def test_build_tools_are_pinned(self) -> None:
        pins = versions()
        self.assertRegex(pins["CARGO_ZIGBUILD_VERSION"], r"^\d+\.\d+\.\d+$")
        self.assertRegex(pins["ZIG_VERSION"], r"^\d+\.\d+\.\d+$")


class CaddyImageTests(unittest.TestCase):
    """The Caddy image of S11: the dev compose base, the D-4 module, a non-root user."""

    def test_caddy_pins(self) -> None:
        pins = versions()
        self.assertRegex(pins["CADDY_BUILDER_IMAGE"], DIGEST)
        self.assertIn(f"image: {pins['CADDY_RUNTIME_IMAGE']}", (ROOT / "docker-compose.dev.yml").read_text())
        version = pins["CADDY_VERSION"].removeprefix("v")
        self.assertTrue(pins["CADDY_BUILDER_IMAGE"].startswith(f"caddy:{version}-builder"))
        # v2 of the module speaks the Hetzner Cloud DNS API; v1 the retired DNS Console.
        self.assertRegex(pins["CADDY_DNS_MODULE"], r"^github\.com/caddy-dns/hetzner/v2@v\d+\.\d+\.\d+$")
        # The single host's zone is at Cloudflare; the image carries both modules.
        self.assertRegex(pins["CADDY_DNS_MODULE_CLOUDFLARE"], r"^github\.com/caddy-dns/cloudflare@v\d+\.\d+\.\d+$")
        dockerfile = (ROOT / "deploy/images/caddy.Dockerfile").read_text()
        self.assertIn('--with "$CADDY_DNS_MODULE" --with "$CADDY_DNS_MODULE_CLOUDFLARE"', dockerfile)

    def test_caddy_dockerfile_bases_and_user(self) -> None:
        build, final = stages("caddy.Dockerfile")
        self.assertEqual(build[0], "FROM --platform=$BUILDPLATFORM ${BUILDER_IMAGE} AS build")
        self.assertEqual(final[0], "FROM ${RUNTIME_IMAGE} AS caddy")
        users = [line.split()[1] for line in final if line.startswith("USER ")]
        self.assertEqual(len(users), 1)
        self.assertEqual(CHECKS.image_runs_as_non_root("caddy", inspect(users[0])), [])
        text = (ROOT / "deploy/images/caddy.Dockerfile").read_text()
        self.assertEqual(re.findall(r"^ARG \w+=", text, re.MULTILINE), [])

    def test_caddy_is_built_without_a_file_capability(self) -> None:
        # The builder image sets XCADDY_SETCAP=1; the kernel refuses to start a
        # binary with cap_net_bind_service=ep under the service's cap_drop ALL.
        run = " ".join(" ".join(stages("caddy.Dockerfile")[0]).split())
        self.assertRegex(run, r"&& XCADDY_SETCAP=0 [^&]*xcaddy build ")
        self.assertRegex(run, r'&& capabilities="\$\(getcap /out/caddy\)" && \[ -z "\$capabilities" \]')

    def test_control_pg_is_the_values_postgres_with_pinned_pgbackrest(self) -> None:
        pins = versions()
        for environment in ("staging", "production"):
            values = tomllib.loads((ROOT / f"infra/envs/{environment}/values.toml").read_text())
            with self.subTest(environment=environment):
                self.assertEqual(values["images"]["postgres"], pins["JOURNAL_RUNTIME_IMAGE"])
                self.assertEqual(values["images"]["control_pg"], "metrilark-control-pg:unreleased")
        self.assertTrue(pins["PGBACKREST_PACKAGE"].startswith(pins["PGBACKREST_VERSION"] + "-"))
        self.assertIn('"pgbackrest=${PGBACKREST_PACKAGE}"', (ROOT / "deploy/images/control-pg.Dockerfile").read_text())
        self.assertIn("POSTGRES_IMAGE=$JOURNAL_RUNTIME_IMAGE", (ROOT / "deploy/images/build.sh").read_text())

    def test_ch_backup_is_the_stand_sidecar_under_the_clickhouse_uid(self) -> None:
        stand = (ROOT / "deploy/local-staging/clickhouse-backup/Dockerfile").read_text()
        node = (ROOT / "deploy/images/ch-backup.Dockerfile").read_text()
        steps = stand[stand.index("ARG AGE_VERSION"):].strip()
        self.assertIn(steps, node, "the node's sidecar installs age exactly as the tested stand's")
        for environment in ("staging", "production"):
            values = tomllib.loads((ROOT / f"infra/envs/{environment}/values.toml").read_text())
            with self.subTest(environment=environment):
                self.assertEqual(values["images"]["ch_backup"], "metrilark-ch-backup:unreleased")
        build = (ROOT / "deploy/images/build.sh").read_text()
        self.assertIn("CLICKHOUSE_BACKUP_IMAGE=$CLICKHOUSE_BACKUP_IMAGE", build)
        self.assertIn("AGE_SHA256=$AGE_SHA256_linux_amd64", build)

    def test_pgbackrest_version_check(self) -> None:
        want = f"pgBackRest {versions()['PGBACKREST_VERSION']}\n"
        self.assertEqual(CHECKS.control_pg_has_pinned_pgbackrest("c", want), [])
        self.assertEqual(len(CHECKS.control_pg_has_pinned_pgbackrest("c", "pgBackRest 2.59.0\n")), 1)

    def test_dns_provider_check(self) -> None:
        both = "http.handlers.file_server\ndns.providers.cloudflare\ndns.providers.hetzner\n"
        self.assertEqual(CHECKS.caddy_has_dns_provider("c", both), [])
        self.assertEqual(len(CHECKS.caddy_has_dns_provider("c", "http.handlers.file_server\n")), 2)

    def test_dns_provider_check_needs_both_modules(self) -> None:
        # The single host issues through Cloudflare, the two-node environments through Hetzner.
        for missing in ("dns.providers.cloudflare", "dns.providers.hetzner"):
            with self.subTest(missing=missing):
                modules = "\n".join(module for module in ("http.handlers.file_server", "dns.providers.cloudflare",
                                                          "dns.providers.hetzner") if module != missing)
                problems = CHECKS.caddy_has_dns_provider("c", modules)
                self.assertEqual(len(problems), 1)
                self.assertIn(missing, problems[0])
        # A longer name that merely starts with the module's name does not count.
        self.assertEqual(len(CHECKS.caddy_has_dns_provider("c", "dns.providers.hetzner\ndns.providers.cloudflare2\n")), 1)


class DockerfileTests(unittest.TestCase):
    def test_every_base_comes_from_a_build_argument(self) -> None:
        for dockerfile in ("rust.Dockerfile", "web.Dockerfile", "control-pg.Dockerfile", "ch-backup.Dockerfile"):
            for stage in stages(dockerfile):
                with self.subTest(dockerfile=dockerfile, stage=stage[0]):
                    self.assertRegex(stage[0], r"^FROM \$\{[A-Z_]+\} AS [a-z][a-z-]*$")

    def test_build_arguments_have_no_default(self) -> None:
        for dockerfile in ("rust.Dockerfile", "web.Dockerfile", "control-pg.Dockerfile", "ch-backup.Dockerfile"):
            text = (ROOT / "deploy/images" / dockerfile).read_text()
            with self.subTest(dockerfile=dockerfile):
                self.assertEqual(re.findall(r"^ARG \w+=", text, re.MULTILINE), [])

    def test_every_final_stage_sets_a_non_root_numeric_user(self) -> None:
        for dockerfile, finals in (("rust.Dockerfile", ("app", "journal")), ("web.Dockerfile", ("web",)),
                                   ("control-pg.Dockerfile", ("control-pg",)),
                                   ("ch-backup.Dockerfile", ("ch-backup",))):
            for stage in stages(dockerfile):
                name = stage[0].rsplit(" ", 1)[-1]
                if name not in finals:
                    continue
                users = [line.split()[1] for line in stage if line.startswith("USER ")]
                with self.subTest(dockerfile=dockerfile, stage=name):
                    self.assertEqual(len(users), 1, stage)
                    self.assertEqual(CHECKS.image_runs_as_non_root(name, inspect(users[0])), [])

    def test_rust_dockerfile_only_packages(self) -> None:
        instructions = {line.split()[0] for stage in stages("rust.Dockerfile") for line in stage}
        self.assertEqual(instructions, {"FROM", "COPY", "USER"})

    def test_app_image_holds_the_card_binaries(self) -> None:
        app = next(stage for stage in stages("rust.Dockerfile") if stage[0].endswith(" app"))
        copied = [word.removeprefix("bin/") for line in app if line.startswith("COPY ")
                  for word in line.split()[2:-1]]
        self.assertEqual(tuple(copied), CHECKS.BINARIES["app"])

    def test_web_context_ignores_local_builds_and_dependencies(self) -> None:
        # The context is the repository: everything is ignored first, then only
        # frontend/ and what its type check imports come back, minus local builds.
        lines = [line for line in (ROOT / "deploy/images/web.Dockerfile.dockerignore").read_text().splitlines()
                 if line and not line.startswith("#")]
        self.assertEqual(lines[0], "*")
        restored_paths = {"!frontend", "!docs/contracts/fixtures", "!sdk/browser/src", "!sdk/server-ts/src"}
        self.assertEqual({line for line in lines if line.startswith("!")}, restored_paths)
        self.assertTrue({"**/node_modules", "frontend/.next", "**/.env*"} <= set(lines))
        restored = max(index for index, line in enumerate(lines) if line.startswith("!"))
        self.assertLess(restored, lines.index("**/node_modules"))


class BuildScriptTests(unittest.TestCase):
    TEXT = (ROOT / "deploy/images/build.sh").read_text()
    CODE = "\n".join(line for line in TEXT.splitlines() if not line.lstrip().startswith("#"))

    def test_no_feature_reaches_a_release_build(self) -> None:
        self.assertNotRegex(self.CODE, r"--(all-)?features|fake-providers|test-hooks|-F\b")
        self.assertIn("--locked --release", self.TEXT)

    def test_binaries_match_the_checker(self) -> None:
        listed = re.search(r"^RUST_BINARIES=\((.*)\)$", self.TEXT, re.MULTILINE).group(1).split()
        self.assertEqual((*listed, "salt-rotator"), CHECKS.BINARIES["app"])
        self.assertIn('ln "$RUST_CONTEXT/bin/worker" "$RUST_CONTEXT/bin/salt-rotator"', self.TEXT)

    def test_host_binaries_match_the_checker_and_stay_out_of_images(self) -> None:
        listed = re.search(r"^HOST_BINARIES=\((.*)\)$", self.TEXT, re.MULTILINE).group(1).split()
        self.assertEqual(tuple(listed), CHECKS.HOST_BINARIES)
        self.assertRegex(self.TEXT, r'image_checks\.py" host-binaries "\$HOST_BIN_DIR"')
        dockerfile = (ROOT / "deploy/images/rust.Dockerfile").read_text()
        for name in listed:
            with self.subTest(name=name):
                self.assertNotIn(name, dockerfile)

    def test_every_image_is_checked_after_packaging(self) -> None:
        self.assertIn("--platform linux/amd64", self.TEXT)
        # Checked under its temporary reference, tagged only after (5, release data step).
        check = self.TEXT.index('image_checks.py" image "$kind" "$unchecked"')
        self.assertLess(check, self.TEXT.index('docker tag "$unchecked" "$image"'))
        self.assertRegex(self.TEXT, r'image_checks\.py" binaries')

    def test_tag_must_be_a_git_sha(self) -> None:
        result = subprocess.run(["bash", str(ROOT / "deploy/images/build.sh"), "rust", "latest"],
                                capture_output=True, text=True, timeout=30, check=False)
        self.assertEqual(result.returncode, 1)
        self.assertIn("the tag is a git sha", result.stderr)


class CheckTests(unittest.TestCase):
    def test_linux_amd64_passes(self) -> None:
        self.assertEqual(CHECKS.image_platform_is_linux_amd64("x", inspect()), [])

    def test_arm64_is_refused(self) -> None:
        self.assertEqual(CHECKS.image_platform_is_linux_amd64("x", inspect(arch="arm64")),
                         ["x: platform linux/arm64, the nodes run linux/amd64"])

    def test_root_users_are_refused(self) -> None:
        for user in ("", "0", "0:0", "root", "postgres"):
            with self.subTest(user=user):
                self.assertNotEqual(CHECKS.image_runs_as_non_root("x", inspect(user)), [])

    def test_numeric_users_pass(self) -> None:
        for user in ("65532:65532", "999", "1000:1000"):
            with self.subTest(user=user):
                self.assertEqual(CHECKS.image_runs_as_non_root("x", inspect(user)), [])

    def test_fake_providers_marker_is_refused(self) -> None:
        found = CHECKS.image_has_no_fake_providers_feature("x", {"api": b"..MLK_FAKE_PROVIDERS_BUILD..",
                                                                  "ingest": b"clean"})
        self.assertEqual(found, ["x api contains the `fake-providers` marker"])

    def test_test_hooks_marker_is_refused(self) -> None:
        found = CHECKS.image_has_no_fake_providers_feature("x", {"worker": b"MLK_TEST_HOOKS_BUILD"})
        self.assertEqual(found, ["x worker contains the `test-hooks` marker"])

    def test_missing_binary_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            for name in CHECKS.BINARIES["app"][1:]:
                Path(scratch, name).write_bytes(b"clean")
            self.assertEqual(CHECKS.check_binaries(Path(scratch), CHECKS.BINARIES["app"]),
                             [f"{scratch}/api: missing"])

    def test_image_check_copies_the_binaries_and_removes_its_container(self) -> None:
        calls: list[tuple[str, ...]] = []

        def fake_docker(*args: str) -> str:
            calls.append(args)
            if args[:2] == ("image", "inspect"):
                return json.dumps([inspect()])
            if args[0] == "create":
                return "c0ffee\n"
            if args[0] == "cp":
                Path(args[2]).write_bytes(b"MLK_FAKE_PROVIDERS_BUILD" if args[2].endswith("/metrilark") else b"ok")
            return ""

        problems = CHECKS.check_image("journal", "metrilark-journal:abc1234", fake_docker)
        self.assertEqual(len(problems), 1)
        self.assertIn("metrilark contains the `fake-providers` marker", problems[0])
        self.assertEqual(calls[-1], ("rm", "c0ffee"))
        self.assertIn(("cp", "c0ffee:/usr/local/bin/metrilark"), [call[:2] for call in calls])


@unittest.skipUnless(os.environ.get("METRILARK_IMAGE_TAG"), "set METRILARK_IMAGE_TAG to a built tag")
class LiveImageTests(unittest.TestCase):
    def test_built_images_pass(self) -> None:
        tag = os.environ["METRILARK_IMAGE_TAG"]
        for kind, image in (("app", "metrilark-app"), ("journal", "metrilark-journal"), ("web", "metrilark-web"),
                            ("control-pg", "metrilark-control-pg")):
            with self.subTest(kind=kind):
                self.assertEqual(CHECKS.check_image(kind, f"{image}:{tag}"), [])


if __name__ == "__main__":
    unittest.main()
