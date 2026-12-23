"""Tests of the application rules of infra-policy (4-09 S10).

Offline: the rules on synthetic services, a negative case each, and the
stand's key sets read from scripts/dev/stand_services.py.

Live, `rendered_settings_load`: each Rust service started with its rendered
environment and test secret files must pass configuration loading and stop
on a connection instead (exit code not 78, "configuration loaded" logged).
Set METRILARK_RENDERED_SETTINGS_BIN_DIR to a directory with release
binaries of this platform (api, ingest, worker, salt-rotator); it also needs
PyYAML for the render.
"""
from __future__ import annotations

import copy
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
EXIT_CONFIG = 78
RUN_SECONDS = 8
# Raw key bytes, as `metrilark` generates them; every other test secret is text.
BINARY_SECRETS = {"ingest-fingerprint": 32}
# Node state that host/compose.sh hands Compose at run time (4-08 S19a): the
# rendered compose.json keeps ${NAME:?...} for it. Each node gets one of the
# two values compose.sh can derive.
RUNTIME_VARIABLES = {
    "main": {"METRILARK_LOCAL_SLOTS": "slot_a"},
    "secondary": {"METRILARK_LOCAL_SLOTS": "slot_b"},
}
RUNTIME_TOKEN = re.compile(r"\$\{(?P<name>[A-Z][A-Z0-9_]*)(?::\?[^}]*)?\}")


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RULES = load("infra_app_rules_under_test", "scripts/ci/infra_app_rules.py")
MANIFEST = RULES.manifest_secrets()


def api() -> dict:
    return {"image": "metrilark-app:abc1234", "secrets": ["control-pg-cp-api"],
            "environment": {"METRILARK__ENV": "production",
                            "METRILARK__CONTROL_DB__PASSWORD_FILE": "/run/secrets/control-pg-cp-api",
                            "METRILARK__AUTH__MASTER_KID": "1"}}


def ingest(instance: str, connections: str = "4") -> dict:
    return {"image": "metrilark-app:abc1234", "secrets": [],
            "environment": {"METRILARK__ENV": "production",
                            "METRILARK__JOURNAL_SAMPLER__INSTANCE_ID": instance,
                            "METRILARK__CONTROL_DB__MAX_CONNECTIONS": connections}}


class EnvTests(unittest.TestCase):
    def test_matching_environment_passes(self) -> None:
        web = {"image": "metrilark-web:abc1234", "environment": {"METRILARK__ENV": "staging", "METRILARK_ENV": "staging"}}
        self.assertEqual(RULES.check_env("x", "staging", {"web": web}), [])

    def test_other_environment_is_refused(self) -> None:
        self.assertEqual(RULES.check_env("x", "staging", {"api": api()}),
                         ["x api: METRILARK__ENV is 'production', not 'staging'"])

    def test_missing_environment_is_refused(self) -> None:
        service = api()
        del service["environment"]["METRILARK__ENV"]
        self.assertEqual(len(RULES.check_env("x", "production", {"api": service})), 1)

    def test_web_needs_its_own_variable(self) -> None:
        web = {"image": "metrilark-web:abc1234", "environment": {"METRILARK__ENV": "staging"}}
        self.assertEqual(RULES.check_env("x", "staging", {"web": web}),
                         ["x web: METRILARK_ENV is None, not 'staging'"])

    def test_data_services_are_not_metrilark_processes(self) -> None:
        self.assertEqual(RULES.check_env("x", "staging", {"clickhouse": {"image": "clickhouse/clickhouse-server:26.8"}}), [])


class SecretTests(unittest.TestCase):
    def check(self, service: dict, name: str = "api", node: str = "main") -> list[str]:
        return RULES.check_secrets("x", node, {name: service}, MANIFEST)

    def test_mounted_manifest_secret_passes(self) -> None:
        self.assertEqual(self.check(api()), [])

    def test_secret_value_in_the_environment_is_refused(self) -> None:
        for key in ("METRILARK__CONTROL_DB__PASSWORD", "METRILARK__AUTH__PEPPER", "METRILARK__S3__SECRET_ACCESS_KEY"):
            with self.subTest(key=key):
                service = api()
                service["environment"][key] = "hunter2"
                self.assertEqual(self.check(service), [f"x api: {key} holds a value; secrets come only as *_FILE"])

    def test_key_ids_are_not_secrets(self) -> None:
        service = api()
        service["environment"]["METRILARK__AUTH__PEPPER_KID"] = "2"
        self.assertEqual(self.check(service), [])

    def test_file_outside_run_secrets_is_refused(self) -> None:
        service = api()
        service["environment"]["METRILARK__CONTROL_DB__PASSWORD_FILE"] = "/etc/metrilark/secrets/control-pg-cp-api"
        self.assertEqual(len(self.check(service)), 1)

    def test_file_not_mounted_is_refused(self) -> None:
        service = api()
        service["secrets"] = []
        self.assertIn("must name a mounted secret", self.check(service)[0])

    def test_secret_of_another_service_is_refused(self) -> None:
        service = api()
        service["secrets"].append("journal-ingest-writer")
        self.assertEqual(self.check(service),
                         ["x api: secret journal-ingest-writer is not a manifest secret of api on main"])

    def test_secret_on_the_wrong_node_is_refused(self) -> None:
        self.assertEqual(self.check(api(), node="secondary"),
                         ["x api: secret control-pg-cp-api is not a manifest secret of api on secondary"])

    def test_unknown_secret_is_refused(self) -> None:
        service = api()
        service["secrets"].append("no-such-secret")
        self.assertEqual(len(self.check(service)), 1)

    def test_guard_placeholder_file_is_not_a_secret(self) -> None:
        guard = {"environment": {"METRILARK__JOURNAL_GUARD_DB__PASSWORD_FILE": "/tmp/journal-guard.password"}}
        self.assertEqual(self.check(guard, name="journal-guard-a"), [])


class SettingsTests(unittest.TestCase):
    STAND = RULES.stand_keys()

    def test_stand_roles_are_read(self) -> None:
        self.assertEqual(set(self.STAND), {"api", "ingest", "worker", "salt-rotator"})
        self.assertIn("JOURNAL_MAINT_STANDBY_DB__HOST", self.STAND["worker"])
        self.assertIn("DELETION_RUNNER_DB__USER", self.STAND["worker"])

    def test_missing_stand_key_is_refused(self) -> None:
        keys = {f"METRILARK__{key}": "x" for key in self.STAND["salt-rotator"] - RULES.STAND_ONLY}
        services = {"salt-rotator": {"environment": keys}}
        self.assertEqual(RULES.check_settings("x", services, self.STAND), [])
        del keys["METRILARK__CONTROL_DB__PASSWORD_FILE"]
        self.assertEqual(RULES.check_settings("x", services, self.STAND),
                         ["x salt-rotator: lacks the stand's settings ['CONTROL_DB__PASSWORD_FILE']"])

    def test_fake_provider_settings_stay_on_the_stand(self) -> None:
        self.assertLessEqual(RULES.STAND_ONLY, self.STAND["api"])

    def test_stand_only_class_is_exactly_the_fake_provider_keys(self) -> None:
        # A non-fake key put into the class would hide a missing real setting.
        self.assertEqual(RULES.STAND_ONLY, {"BILLING__FAKE__SIGNING_KEY__FILE", "BILLING__FAKE__URL",
                                            "BILLING__FAKE__PAGE_URL", "AUTH__BOUNCE_FIXTURE"})

    def test_bounce_reader_settings_other_than_the_fixture_are_required(self) -> None:
        keys = {f"METRILARK__{key}": "x" for key in self.STAND["api"] - RULES.STAND_ONLY}
        services = {"api": {"environment": keys}}
        self.assertEqual(RULES.check_settings("x", services, self.STAND), [])
        for key in ("AUTH__BOUNCE_PROVIDER", "AUTH__BOUNCE_READ_KEY__FILE"):
            self.assertIn(key, self.STAND["api"] - RULES.STAND_ONLY)
            partial = {name: value for name, value in keys.items() if name != f"METRILARK__{key}"}
            self.assertEqual(RULES.check_settings("x", {"api": {"environment": partial}}, self.STAND),
                             [f"x api: lacks the stand's settings ['{key}']"])

    def test_stand_only_keys_are_not_declared_in_the_deployed_template(self) -> None:
        template = (RULES.ROOT / "deploy/main.yml").read_text()
        for key in RULES.STAND_ONLY:
            self.assertNotIn(f"METRILARK__{key}", template)


class IngestTests(unittest.TestCase):
    def test_small_pool_is_refused(self) -> None:
        self.assertEqual(RULES.check_ingest_pool("x", {"ingest": ingest("a", "2")}),
                         ["x ingest: CONTROL_DB__MAX_CONNECTIONS is 2, at least 3"])

    def test_pool_of_three_passes(self) -> None:
        self.assertEqual(RULES.check_ingest_pool("x", {"ingest": ingest("a", "3")}), [])

    def test_shared_instance_id_is_refused(self) -> None:
        self.assertEqual(RULES.check_ingest_instances("production", [("main", ingest("a")), ("secondary", ingest("a"))]),
                         ["production: ingest on main and secondary share the instance id a"])

    def test_distinct_instance_ids_pass(self) -> None:
        self.assertEqual(RULES.check_ingest_instances("production", [("main", ingest("a")), ("secondary", ingest("b"))]), [])


class StandbyWorkerTests(unittest.TestCase):
    WG = {"main": "10.78.0.1", "secondary": "10.78.0.2"}

    def worker(self, primary: str, standby: str) -> dict:
        return {"environment": {"METRILARK__JOURNAL_MAINT_DB__HOST": primary,
                                "METRILARK__JOURNAL_MAINT_STANDBY_DB__HOST": standby}}

    def workers(self) -> dict:
        return {"main": self.worker("journal-pg", "10.78.0.2"), "secondary": self.worker("10.78.0.1", "journal-pg")}

    def test_both_workers_pass(self) -> None:
        self.assertEqual(RULES.check_standby_worker("production", self.workers(), self.WG), [])

    def test_missing_secondary_worker_is_refused(self) -> None:
        workers = self.workers()
        del workers["secondary"]
        self.assertEqual(RULES.check_standby_worker("production", workers, self.WG),
                         ["production/secondary: no worker; both nodes run one (4-07 S19, option B)"])

    def test_secondary_worker_on_a_remote_standby_is_refused(self) -> None:
        workers = self.workers()
        workers["secondary"] = self.worker("10.78.0.1", "10.78.0.2")
        self.assertEqual(len(RULES.check_standby_worker("production", workers, self.WG)), 1)

    def single(self, **changes: str) -> dict:
        settings = {f"METRILARK__{key}": value for key, value in RULES.SINGLE_STANDBY_WORKER.items()}
        return {"single": {"environment": {**settings, **changes}}}

    def test_the_single_worker_has_both_slots_and_the_local_standby(self) -> None:
        self.assertEqual(RULES.check_standby_worker("single", self.single(), {"single": "127.0.0.1"}), [])

    def test_a_single_worker_off_the_local_standby_is_refused(self) -> None:
        for key, value in (("METRILARK__JOURNAL_MAINT_STANDBY_DB__HOST", "10.78.0.2"),
                           ("METRILARK__JOURNAL_MAINT__LOCAL_SLOTS", "slot_a")):
            with self.subTest(key):
                self.assertEqual(len(RULES.check_standby_worker("single", self.single(**{key: value}),
                                                                {"single": "127.0.0.1"})), 1)

    def test_a_namespaced_image_is_still_a_metrilark_image(self) -> None:
        self.assertTrue(RULES.METRILARK_IMAGE.match("ownerspace/metrilark-app:abc"))
        self.assertFalse(RULES.METRILARK_IMAGE.match("ownerspace/other/metrilark-app:abc"))

    def test_secondary_worker_writing_locally_is_refused(self) -> None:
        workers = self.workers()
        workers["secondary"] = self.worker("journal-pg", "journal-pg")
        self.assertIn("JOURNAL_MAINT_DB__HOST", RULES.check_standby_worker("production", workers, self.WG)[0])


HAS_YAML = importlib.util.find_spec("yaml") is not None


@unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML: the infra-policy step runs this in the CI venv")
class RuntimeVariableTests(unittest.TestCase):
    """What the render leaves for Compose is exactly what host/compose.sh
    exports, and the worker's local slots come only from there (4-08 S19a)."""

    def test_only_compose_sh_variables_are_left_for_compose(self) -> None:
        render = load("infra_render_for_runtime", "infra/render.py")
        compose_sh = (ROOT / "infra/hosts/compose.sh").read_text()
        for name in RUNTIME_VARIABLES["main"]:
            self.assertRegex(compose_sh, rf"(?m)^export {name}$")
        for environment in ("staging", "production"):
            files = render.render(render.load_values(environment))
            for node in ("main", "secondary"):
                text = files[f"{node}/compose.json"]
                self.assertEqual({match.group("name") for match in RUNTIME_TOKEN.finditer(text)},
                                 set(RUNTIME_VARIABLES[node]), f"{environment}/{node}")
                worker = json.loads(text)["services"]["worker"]["environment"]
                self.assertRegex(worker["METRILARK__JOURNAL_MAINT__LOCAL_SLOTS"],
                                 r"^\$\{METRILARK_LOCAL_SLOTS:\?[^}]+\}$")


BIN_DIR = os.environ.get("METRILARK_RENDERED_SETTINGS_BIN_DIR")


@unittest.skipUnless(BIN_DIR, "set METRILARK_RENDERED_SETTINGS_BIN_DIR to release binaries of this platform")
class RenderedSettingsLoadTests(unittest.TestCase):
    """rendered_settings_load: configuration passes, the connection fails."""

    def environment_of(self, service: dict, secrets_dir: Path, runtime: dict[str, str]) -> dict[str, str]:
        env = {"PATH": os.environ.get("PATH", ""), "RUST_LOG": "info"}
        for key, value in (service.get("environment") or {}).items():
            text = RUNTIME_TOKEN.sub(lambda match: runtime[match.group("name")], str(value))
            if text.startswith(RULES.SECRETS_DIR):
                name = text.removeprefix(RULES.SECRETS_DIR)
                path = secrets_dir / name
                if name in BINARY_SECRETS:
                    path.write_bytes(os.urandom(BINARY_SECRETS[name]))
                else:
                    path.write_text("rendered-settings-test-" + "0" * 40)
                text = str(path)
            env[key] = text
        return env

    def test_rendered_settings_load(self) -> None:
        render = load("infra_render_for_settings", "infra/render.py")
        for environment in ("staging", "production"):
            files = render.render(render.load_values(environment))
            for node in ("main", "secondary"):
                services = json.loads(files[f"{node}/compose.json"])["services"]
                for name in ("api", "ingest", "worker", "salt-rotator"):
                    if name not in services:
                        continue
                    with self.subTest(environment=environment, node=node, service=name), \
                            tempfile.TemporaryDirectory() as scratch:
                        env = self.environment_of(copy.deepcopy(services[name]), Path(scratch),
                                                  RUNTIME_VARIABLES[node])
                        returncode, output = self.run_briefly(Path(BIN_DIR) / name, env, Path(scratch))
                        self.assertIn("configuration loaded", output)
                        # Still running (retrying its connections) or stopped on one: not 78.
                        self.assertNotEqual(returncode, EXIT_CONFIG, output)
                        self.assertNotIn("\nconfiguration: ", "\n" + output)

    @staticmethod
    def run_briefly(binary: Path, env: dict[str, str], scratch: Path) -> tuple[int | None, str]:
        """A service that passed its configuration retries its connections and
        never exits on its own: give it RUN_SECONDS, then stop it."""
        log = scratch / "output.log"
        with log.open("wb") as sink:
            process = subprocess.Popen([str(binary)], env=env, stdout=sink, stderr=subprocess.STDOUT)
            try:
                returncode: int | None = process.wait(timeout=RUN_SECONDS)
            except subprocess.TimeoutExpired:
                process.terminate()
                process.wait(timeout=RUN_SECONDS)
                returncode = None
        return returncode, log.read_text(errors="replace")


if __name__ == "__main__":
    unittest.main()
