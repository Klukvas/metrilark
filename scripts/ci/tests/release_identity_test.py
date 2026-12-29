"""What makes Compose recreate control-pg and Caddy on a release (5, release data step): their content tags
(infra/render.py content_tag, released) and the configuration hash label of the files they mount
(with_config_labels, identity), and deploy/images/build.sh building exactly what the tag hashes.

Synthetic trees write their Compose files as JSON and load them with json.loads: no PyYAML needed."""
from __future__ import annotations

import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
SHA_A = "0123456789abcdef0123456789abcdef01234567"
# The owner's names a release of the single profile overlays (stage 6, render.py OVERRIDABLE).
SINGLE_OWNER = {"domains.app": "app.example.org", "domains.ingest": "ingest.example.org",
                "app.mail_from": "robot@example.org", "app.smtp_host": "smtp.example.org",
                "buckets.pg": "owner-pg", "buckets.ch": "owner-ch", "buckets.exports": "owner-exports",
                "buckets.evidence": "owner-evidence", "single.registry_namespace": "ownerspace"}
SHA_B = "89abcdef0123456789abcdef0123456789abcdef"


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True  # infra-secrets refuses binary files under infra/
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RENDER = load("infra_render_identity_under_test", "infra/render.py")
VALUES = {key: f"metrilark-{key.removeprefix('images.').replace('_', '-')}:unreleased"
          for key in RENDER.RELEASED_IMAGES}


class PinTree:
    """versions.sh and the two Dockerfiles, copied from the repository so they can be changed."""

    def __init__(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.root = Path(self.dir.name)
        for dockerfile, _ in RENDER.CONTENT_TAGGED.values():
            self.copy(dockerfile)
        self.copy(RENDER.VERSIONS_FILE)

    def copy(self, relative: str) -> None:
        (self.root / relative).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(ROOT / relative, self.root / relative)

    def set_pin(self, name: str, value: str) -> None:
        path = self.root / RENDER.VERSIONS_FILE
        text, count = re.subn(rf'^{name}="[^"]*"$', f'{name}="{value}"', path.read_text(), flags=re.M)
        assert count == 1, name
        path.write_text(text)

    def tag(self, key: str) -> str:
        return RENDER.content_tag(key, self.root)


class ContentTagTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tree = PinTree()

    def tearDown(self) -> None:
        self.tree.dir.cleanup()

    def test_the_tag_is_the_same_on_every_release(self) -> None:
        first, second = RENDER.released(VALUES, SHA_A), RENDER.released(VALUES, SHA_B)
        for key in RENDER.CONTENT_TAGGED:
            with self.subTest(key=key):
                self.assertEqual(first[key], second[key])
                self.assertRegex(first[key], rf"^metrilark-[a-z-]+:{RENDER.CONTENT_TAG_PREFIX}[0-9a-f]{{24}}$")
        self.assertEqual((first["images.app"], second["images.app"]), (f"metrilark-app:{SHA_A}", f"metrilark-app:{SHA_B}"))

    def test_a_tag_is_the_repository_files_hashed(self) -> None:
        for key in RENDER.CONTENT_TAGGED:
            with self.subTest(key=key):
                self.assertEqual(self.tree.tag(key), RENDER.content_tag(key))

    def test_a_changed_dockerfile_changes_only_its_own_tag(self) -> None:
        before = {key: self.tree.tag(key) for key in RENDER.CONTENT_TAGGED}
        dockerfile = self.tree.root / RENDER.CONTENT_TAGGED["images.caddy"][0]
        dockerfile.write_text(dockerfile.read_text() + "# a comment\n")
        self.assertNotEqual(self.tree.tag("images.caddy"), before["images.caddy"])
        self.assertEqual(self.tree.tag("images.control_pg"), before["images.control_pg"])

    def test_each_own_pin_changes_the_tag(self) -> None:
        for key, (_, names) in RENDER.CONTENT_TAGGED.items():
            for name in names:
                with self.subTest(key=key, pin=name):
                    before = self.tree.tag(key)
                    original = RENDER.pins(self.tree.root)[name]
                    self.tree.set_pin(name, original + "x")
                    self.assertNotEqual(self.tree.tag(key), before)
                    self.tree.set_pin(name, original)

    def test_an_unrelated_pin_leaves_the_tags(self) -> None:
        before = {key: self.tree.tag(key) for key in RENDER.CONTENT_TAGGED}
        for name in ("RUST_RUNTIME_IMAGE", "NODE_IMAGE", "CLICKHOUSE_BACKUP_IMAGE", "GRAFANA_IMAGE"):
            self.tree.set_pin(name, "changed")
        self.assertEqual({key: self.tree.tag(key) for key in RENDER.CONTENT_TAGGED}, before)

    def test_the_rebuild_epoch_moves_both_tags(self) -> None:
        for _, names in RENDER.CONTENT_TAGGED.values():
            self.assertIn("IMAGE_REBUILD_EPOCH", names)
        self.assertRegex(RENDER.pins()["IMAGE_REBUILD_EPOCH"], r"^\d{4}-\d{2}-\d{2}$")
        before = {key: self.tree.tag(key) for key in RENDER.CONTENT_TAGGED}
        self.tree.set_pin("IMAGE_REBUILD_EPOCH", "2099-01-01")
        for key in RENDER.CONTENT_TAGGED:
            self.assertNotEqual(self.tree.tag(key), before[key])

    def test_each_dockerfile_uses_the_epoch_before_its_first_build_command(self) -> None:
        for key, (dockerfile, _) in RENDER.CONTENT_TAGGED.items():
            with self.subTest(key=key):
                text = (ROOT / dockerfile).read_text()
                self.assertIn('RUN : "rebuild epoch ${REBUILD_EPOCH}"', text)
                self.assertLess(text.index("ARG REBUILD_EPOCH"), text.index("RUN "))

    def test_the_caddy_pin_does_not_move_control_pg(self) -> None:
        before = self.tree.tag("images.control_pg")
        self.tree.set_pin("CADDY_VERSION", "v9.9.9")
        self.assertEqual(self.tree.tag("images.control_pg"), before)

    def test_a_missing_pin_is_refused(self) -> None:
        path = self.tree.root / RENDER.VERSIONS_FILE
        path.write_text(re.sub(r'^PGBACKREST_PACKAGE=.*$', "", path.read_text(), flags=re.M))
        with self.assertRaisesRegex(RENDER.RenderError, "PGBACKREST_PACKAGE"):
            self.tree.tag("images.control_pg")

    def test_an_image_tagged_by_release_has_no_content_tag(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "not an image tagged by its content"):
            RENDER.content_tag("images.app")

    def test_the_postgres_major_comes_from_the_pin(self) -> None:
        self.assertEqual(RENDER.postgres_major(), re.match(r"postgres:(\d+)\.", RENDER.pins()[
            RENDER.CONTROL_PG_POSTGRES_PIN]).group(1))
        self.tree.set_pin(RENDER.CONTROL_PG_POSTGRES_PIN, "postgres:latest")
        with self.assertRaises(RENDER.RenderError):
            RENDER.postgres_major(self.tree.root)


class ErrorReportReleaseTests(unittest.TestCase):
    def test_a_release_names_its_error_reports_by_the_sha(self) -> None:
        for sha in (SHA_A, SHA_B):
            name = RENDER.profile_values("staging", sha, {})["sentry.release"]
            self.assertEqual(name, f"metrilark@{sha}")
            # config/sentry.rs refuses a longer release name.
            self.assertLessEqual(len(name), 64)


class BuildScriptTests(unittest.TestCase):
    TEXT = (ROOT / "deploy/images/build.sh").read_text()

    def build_args(self, function: str) -> set[str]:
        body = re.search(rf"^{function}\(\) \{{\n(.*?)^\}}\n", self.TEXT, re.M | re.S).group(1)
        return set(re.findall(r'--build-arg "[A-Z_]+=\$([A-Z0-9_]+)"', body))

    def test_the_build_passes_exactly_the_pins_the_tag_hashes(self) -> None:
        for function, key in (("build_caddy", "images.caddy"), ("build_control_pg", "images.control_pg")):
            with self.subTest(function=function):
                self.assertEqual(self.build_args(function), set(RENDER.CONTENT_TAGGED[key][1]))
                self.assertIn(RENDER.CONTENT_TAGGED[key][0].removeprefix("deploy/images/").removesuffix(".Dockerfile"),
                              re.search(rf"^{function}\(\) \{{\n(.*?)^\}}\n", self.TEXT, re.M | re.S).group(1))

    def test_the_sets_name_their_keys(self) -> None:
        self.assertEqual(set(RENDER.CONTENT_TAGGED_SETS.values()), set(RENDER.CONTENT_TAGGED))

    def test_a_content_set_refuses_any_other_tag(self) -> None:
        for name in RENDER.CONTENT_TAGGED_SETS:
            with self.subTest(set=name):
                result = subprocess.run(["bash", str(ROOT / "deploy/images/build.sh"), name, SHA_A],
                                        capture_output=True, text=True, timeout=30, check=False)
                self.assertEqual(result.returncode, 1)
                self.assertIn(f"{name} is tagged by its content: "
                              f"{RENDER.content_tag(RENDER.CONTENT_TAGGED_SETS[name])}", result.stderr)

    def test_the_content_tag_command(self) -> None:
        result = subprocess.run([sys.executable, "-I", str(ROOT / "infra/render.py"), "content-tag", "caddy"],
                                capture_output=True, text=True, timeout=30, check=False)
        self.assertEqual((result.returncode, result.stdout), (0, RENDER.content_tag("images.caddy") + "\n"))
        refused = subprocess.run([sys.executable, "-I", str(ROOT / "infra/render.py"), "content-tag", "app"],
                                 capture_output=True, text=True, timeout=30, check=False)
        self.assertEqual(refused.returncode, 1)

    def test_the_image_command_prints_the_released_reference(self) -> None:
        for name in ("caddy", "control_pg", "app"):
            with self.subTest(name=name):
                result = subprocess.run([sys.executable, "-I", str(ROOT / "infra/render.py"), "staging",
                                         "--release", SHA_A, "--image", name],
                                        capture_output=True, text=True, timeout=30, check=False)
                values = RENDER.released(RENDER.load_values("staging"), SHA_A)
                self.assertEqual((result.returncode, result.stdout), (0, values[f"images.{name}"] + "\n"))

    def single_release(self, *arguments: str, environ: dict[str, str] | None = None) -> subprocess.CompletedProcess:
        names = {RENDER.override_name(key): value for key, value in SINGLE_OWNER.items()}
        environment = {**{key: value for key, value in os.environ.items()
                          if not key.startswith(RENDER.OVERRIDE_PREFIX)}, **(names if environ is None else environ)}
        return subprocess.run([sys.executable, "-I", str(ROOT / "infra/render.py"), "single", "--release", SHA_A,
                               *arguments], capture_output=True, text=True, timeout=30, check=False, env=environment)

    def test_the_single_image_is_under_the_owners_namespace(self) -> None:
        result = self.single_release("--image", "app")
        values = RENDER.released(RENDER.load_values("single"), SHA_A)
        self.assertEqual((result.returncode, result.stdout), (0, f"ownerspace/{values['images.app']}\n"))

    def test_a_single_release_without_its_overrides_is_refused(self) -> None:
        result = self.single_release("--image", "app", environ={})
        self.assertEqual(result.returncode, 1)
        self.assertIn(RENDER.override_name("domains.app"), result.stderr)

    def test_an_override_without_a_single_release_is_refused(self) -> None:
        names = {RENDER.override_name("buckets.pg"): "owner-pg"}
        result = subprocess.run([sys.executable, "-I", str(ROOT / "infra/render.py"), "production", "--release", SHA_A,
                                 "--image", "app"], capture_output=True, text=True, timeout=30, check=False,
                                env={**os.environ, **names})
        self.assertEqual(result.returncode, 1)
        self.assertIn("only to `single --release`", result.stderr)


COMPOSE = {"name": "metrilark", "services": {
    "control-pg": {"image": "${METRILARK_IMAGES_CONTROL_PG:?v}", "volumes": [
        "/srv/control-pg:/var/lib/postgresql/data", "./postgresql/control.conf:/etc/postgresql/postgresql.conf:ro",
        "./postgresql/logging.conf:/etc/postgresql/logging.conf:ro", "/etc/metrilark/pgbackrest:/etc/pgbackrest:ro"]},
    "caddy": {"image": "${METRILARK_IMAGES_CADDY:?v}", "labels": {"keep": "me"},
              "volumes": ["./caddy/Caddyfile:/etc/caddy/Caddyfile:ro", "/srv/caddy:/data"]},
    "api": {"image": "${METRILARK_IMAGES_APP:?v}", "volumes": ["./postgresql/control.conf:/x:ro"]}}}
DISKS = ('[nodes.main]\ndisks = "/dev/sda"\n[nodes.secondary]\ndisks = "/dev/sda"\n[journal]\nroot = "/srv/journal"\n'
         '[host]\njournal_lv_size = "40G"\ninstallimage_image = "/root/images/debian.tar.gz"\n')


class RenderTree:
    def __init__(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.root = Path(self.dir.name)
        images = "".join(f'{key.removeprefix("images.")} = "{value}"\n' for key, value in VALUES.items())
        self.write("infra/envs/production/values.toml",
                   f'[environment]\nname = "production"\n[domains]\nacme_dns_provider = "hetzner"\n[sizes]\nwork_mem = "4MB"\n[images]\n{images}' + DISKS)
        for node in RENDER.NODES:
            self.write(f"deploy/{node}.yml", json.dumps(COMPOSE))
        self.write("infra/templates/common/postgresql/control.conf.tmpl", "work_mem = ${METRILARK_SIZES_WORK_MEM}\n")
        self.write("infra/templates/common/postgresql/logging.conf.tmpl", "log_statement = 'none'\n")
        self.write("infra/templates/common/caddy/Caddyfile.tmpl", "import /etc/caddy/Caddyfile.common\n")
        for source in RENDER.COPIED.values():
            self.write(source, f"<!-- {source} -->\n")

    def write(self, relative: str, text: str) -> None:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def render(self) -> dict[str, str]:
        return RENDER.render(RENDER.load_values("production", self.root), self.root, json.loads)

    def labels(self, service: str, node: str = "main") -> dict[str, str]:
        return json.loads(self.render()[f"{node}/compose.json"])["services"][service].get("labels", {})


class ConfigLabelTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tree = RenderTree()

    def tearDown(self) -> None:
        self.tree.dir.cleanup()

    def hash(self, service: str) -> str:
        return self.tree.labels(service)[RENDER.CONFIG_HASH_LABEL]

    def test_only_the_labelled_services_carry_the_hash_and_other_labels_stay(self) -> None:
        self.assertRegex(self.hash("control-pg"), r"^[0-9a-f]{24}$")
        self.assertEqual(self.tree.labels("caddy")["keep"], "me")
        self.assertEqual(self.tree.labels("api"), {})

    def test_the_hash_is_stable_across_renders(self) -> None:
        self.assertEqual(self.hash("control-pg"), self.hash("control-pg"))

    def test_a_change_of_a_mounted_file_changes_only_its_service(self) -> None:
        control, caddy = self.hash("control-pg"), self.hash("caddy")
        self.tree.write("infra/templates/common/postgresql/control.conf.tmpl", "work_mem = 8MB\n")
        self.assertNotEqual(self.hash("control-pg"), control)
        self.assertEqual(self.hash("caddy"), caddy)

    def test_a_value_that_reaches_a_mounted_file_changes_the_hash(self) -> None:
        control = self.hash("control-pg")
        path = self.tree.root / "infra/envs/production/values.toml"
        path.write_text(path.read_text().replace('work_mem = "4MB"', 'work_mem = "8MB"'))
        self.assertNotEqual(self.hash("control-pg"), control)

    def test_a_file_no_labelled_service_mounts_leaves_the_hashes(self) -> None:
        before = (self.hash("control-pg"), self.hash("caddy"))
        self.tree.write("infra/templates/common/postgresql/journal.conf.tmpl", "fsync = on\n")
        self.assertEqual((self.hash("control-pg"), self.hash("caddy")), before)

    def test_a_mount_the_render_does_not_write_is_refused(self) -> None:
        compose = json.loads(json.dumps(COMPOSE))
        compose["services"]["caddy"]["volumes"].append("./caddy/missing:/x:ro")
        self.tree.write("deploy/main.yml", json.dumps(compose))
        with self.assertRaisesRegex(RENDER.RenderError, "mounts ./caddy/missing"):
            self.tree.render()

    def test_a_labelled_service_without_a_node_file_is_refused(self) -> None:
        compose = json.loads(json.dumps(COMPOSE))
        compose["services"]["caddy"]["volumes"] = ["/srv/caddy:/data"]
        self.tree.write("deploy/main.yml", json.dumps(compose))
        with self.assertRaisesRegex(RENDER.RenderError, "mounts no file of the node directory"):
            self.tree.render()

    def test_identity_names_the_image_the_hash_and_the_major(self) -> None:
        files = RENDER.render(RENDER.released(RENDER.load_values("production", self.tree.root), SHA_A,),
                              self.tree.root, json.loads)
        image, label, major = RENDER.identity(files, "main", "control-pg").split()
        self.assertEqual((image, label, major),
                         (f"metrilark-control-pg:{RENDER.content_tag('images.control_pg')}", self.hash("control-pg"),
                          RENDER.postgres_major()))
        self.assertTrue(RENDER.identity(files, "secondary", "caddy").endswith(" -"))
        with self.assertRaisesRegex(RENDER.RenderError, "no org.metrilark.config-hash"):
            RENDER.identity(files, "main", "api")


def shell_function(path: str, name: str) -> str:
    match = re.search(rf"^{name}\(\) \{{\n.*?^\}}\n", (ROOT / path).read_text(), re.M | re.S)
    assert match, name
    return match.group(0)


def run_stubbed(body: str, env: dict[str, str]) -> tuple[subprocess.CompletedProcess[str], list[str]]:
    """Runs body with docker, python3 and the build script stubbed: each logs its arguments; docker
    `image inspect` answers HAS_IMAGE, the image check answers CHECK (0 passes)."""
    with tempfile.TemporaryDirectory() as scratch:
        log = Path(scratch) / "log"
        script = f"""set -euo pipefail
ROOT={scratch}
LOG={log}
die() {{ echo "die: $*" >&2; exit 1; }}
note() {{ echo "note: $*" >&2; }}
docker() {{
  echo "docker $*" >>"$LOG"
  if [[ "$1 $2" == "image inspect" ]]; then return "$HAS_IMAGE"; fi
  return 0
}}
python3() {{
  echo "python3 $*" >>"$LOG"
  case "$2" in
    */image_checks.py) return "$CHECK" ;;
    */render.py) echo content-{"a" * 24} ;;
  esac
}}
{body}
"""
        (Path(scratch) / "deploy/images").mkdir(parents=True)
        builder = Path(scratch) / "deploy/images/build.sh"
        builder.write_text(f'#!/bin/sh\necho "build.sh $*" >>{log}\n')
        builder.chmod(0o755)
        result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, timeout=30,
                                env={"PATH": "/usr/bin:/bin", **env}, check=False)
        return result, log.read_text().splitlines() if log.exists() else []


UNCHECKED = "metrilark-caddy:unchecked-content-" + "a" * 24
TAGGED = "metrilark-caddy:content-" + "a" * 24


class PackageTests(unittest.TestCase):
    """deploy/images/build.sh package(): a tag only for an image that passed its checks."""

    def package(self, check: int) -> tuple[subprocess.CompletedProcess[str], list[str]]:
        return run_stubbed(shell_function("deploy/images/build.sh", "package")
                           + f"package caddy caddy {TAGGED} /context --build-arg X=1\n",
                           {"CHECK": str(check), "HAS_IMAGE": "1"})

    def test_a_passing_image_is_tagged_after_its_checks(self) -> None:
        result, log = self.package(0)
        self.assertEqual(result.returncode, 0, result.stderr)
        root = log[0].split("--file ")[1].split("/deploy/")[0]
        self.assertEqual(log, [
            f"docker buildx build --platform linux/amd64 --provenance=false --load --file {root}/deploy/images/"
            f"caddy.Dockerfile --target caddy --tag {UNCHECKED} --build-arg X=1 /context",
            f"python3 -I {root}/scripts/ci/image_checks.py image caddy {UNCHECKED}",
            f"docker tag {UNCHECKED} {TAGGED}",
            f"docker image rm {UNCHECKED}"])

    def test_a_failing_image_is_never_tagged(self) -> None:
        result, log = self.package(1)
        self.assertEqual(result.returncode, 1)
        self.assertIn(f"{TAGGED} fails its checks; not tagged", result.stderr)
        self.assertEqual(log[-1], f"docker image rm {UNCHECKED}")
        self.assertFalse([line for line in log if line.startswith("docker tag")])


class BuildStepTests(unittest.TestCase):
    """scripts/release.sh build(): a content tag built already is checked again before it is kept."""

    def build(self, has_image: int, check: int) -> tuple[subprocess.CompletedProcess[str], list[str]]:
        body = (shell_function("scripts/release.sh", "build")
                + 'SHA=0123456789abcdef0123456789abcdef01234567\nmkdir -p "$ROOT/sdk/browser"\n'
                + 'pnpm() { echo "pnpm $*" >>"$LOG"; }\nbuild\n')
        return run_stubbed(body, {"CHECK": str(check), "HAS_IMAGE": str(has_image)})

    def builds(self, log: list[str]) -> list[str]:
        return [line.split(" ", 1)[1] for line in log if line.startswith("build.sh ")]

    def test_a_kept_image_passes_its_checks_again(self) -> None:
        result, log = self.build(0, 0)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([build.split()[0] for build in self.builds(log)], ["rust", "web", "ch-backup"])
        for name in ("caddy", "control-pg"):
            self.assertTrue(any(line.endswith(f"image_checks.py image {name} metrilark-{name}:content-{'a' * 24}")
                                for line in log), name)
            self.assertIn(f"note: metrilark-{name}:content-{'a' * 24} is built already, kept", result.stderr)

    def test_a_kept_image_that_fails_its_checks_is_removed_and_built_again(self) -> None:
        result, log = self.build(0, 1)
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in ("caddy", "control-pg"):
            removal = log.index(f"docker image rm metrilark-{name}:content-{'a' * 24}")
            self.assertLess(removal, log.index(f"build.sh {name} content-{'a' * 24}"))

    def test_a_missing_image_is_built(self) -> None:
        result, log = self.build(1, 0)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.builds(log)[-2:], [f"caddy content-{'a' * 24}", f"control-pg content-{'a' * 24}"])
        self.assertFalse([line for line in log if "image_checks.py" in line])


if __name__ == "__main__":
    unittest.main()
