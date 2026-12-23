"""Tests of the observability rules of infra-policy (4-09 S12): each rule on
synthetic services, a negative case each. Offline; the override and the pins
are read from the repository where the rule reads them."""
from __future__ import annotations

import copy
import importlib.util
import sys
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
WG = "10.78.0.2"
MAIN_WG = "10.78.0.1"


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RULES = load("infra_observability_rules_under_test", "scripts/ci/infra_observability_rules.py")
PINS = RULES.pins((ROOT / "scripts/ci/versions.sh").read_text())
OVERRIDE = {
    "prometheus": {"mem_limit": "1g", "command": ["--a", "--b"],
                   "ports": ["${METRILARK_WG_ADDRESS:?the node's WireGuard address}:9090:9090"]},
    "grafana": {"mem_limit": "256m", "environment": {"GF_AUTH_ANONYMOUS_ENABLED": "false"}},
}


def secondary() -> dict:
    services = {name: {"image": PINS[RULES.PIN_OF[name]]} for name in (*RULES.SECONDARY_ONLY, *RULES.BOTH_NODES)}
    services["prometheus"].update(mem_limit="1g", command=["--a", "--b"], ports=[f"{WG}:9090:9090"])
    services["grafana"].update(mem_limit="256m", environment={
        "GF_AUTH_ANONYMOUS_ENABLED": "false", "GF_USERS_ALLOW_SIGN_UP": "false",
        "GF_SECURITY_ADMIN_PASSWORD__FILE": "/run/secrets/grafana-admin"})
    services["alloy"]["volumes"] = ["/var/run/docker.sock:/var/run/docker.sock:ro"]
    return services


class ProdTests(unittest.TestCase):
    def test_matching_services_pass(self) -> None:
        self.assertEqual(RULES.check_prod("x", WG, OVERRIDE, secondary()), [])

    def test_other_memory_is_refused(self) -> None:
        services = secondary()
        services["prometheus"]["mem_limit"] = "2g"
        self.assertEqual(RULES.check_prod("x", WG, OVERRIDE, services),
                         ["x prometheus: mem_limit 2g, the override says 1g"])

    def test_other_retention_is_refused(self) -> None:
        services = secondary()
        services["prometheus"]["command"] = ["--a"]
        self.assertEqual(RULES.check_prod("x", WG, OVERRIDE, services), ["x prometheus: command differs from the override"])

    def test_anonymous_grafana_against_the_override_is_refused(self) -> None:
        services = secondary()
        services["grafana"]["environment"]["GF_AUTH_ANONYMOUS_ENABLED"] = "true"
        self.assertEqual(len(RULES.check_prod("x", WG, OVERRIDE, services)), 1)

    def test_missing_wireguard_port_is_refused(self) -> None:
        services = secondary()
        services["prometheus"]["ports"] = ["127.0.0.1:9090:9090"]
        self.assertEqual(RULES.check_prod("x", WG, OVERRIDE, services),
                         [f"x prometheus: lacks the override's port {WG}:9090:9090"])

    def test_services_the_node_lacks_are_not_checked(self) -> None:
        self.assertEqual(RULES.check_prod("x", MAIN_WG, OVERRIDE, {}), [])


class PlaceTests(unittest.TestCase):
    def test_secondary_holds_the_monitoring(self) -> None:
        self.assertEqual(RULES.check_place("x", "secondary", secondary()), [])

    def test_monitoring_on_main_is_refused(self) -> None:
        self.assertEqual(RULES.check_place("x", "main", secondary()),
                         [f"x: {name} runs on the secondary only" for name in RULES.SECONDARY_ONLY])

    def test_missing_agent_is_refused(self) -> None:
        services = secondary()
        del services["alloy"]
        self.assertEqual(RULES.check_place("x", "secondary", services), ["x: alloy missing; every node runs it"])


class ImageTests(unittest.TestCase):
    def test_pinned_images_pass(self) -> None:
        self.assertEqual(RULES.check_images("x", secondary(), PINS), [])

    def test_unpinned_image_is_refused(self) -> None:
        services = secondary()
        services["loki"]["image"] = "grafana/loki:latest"
        self.assertEqual(len(RULES.check_images("x", services, PINS)), 1)


class GrafanaTests(unittest.TestCase):
    def test_secure_grafana_passes(self) -> None:
        self.assertEqual(RULES.check_grafana("x", secondary()), [])

    def test_anonymous_or_sign_up_is_refused(self) -> None:
        for key in ("GF_AUTH_ANONYMOUS_ENABLED", "GF_USERS_ALLOW_SIGN_UP"):
            with self.subTest(key=key):
                services = secondary()
                services["grafana"]["environment"][key] = "true"
                self.assertEqual(len(RULES.check_grafana("x", services)), 1)

    def test_password_value_is_refused(self) -> None:
        services = secondary()
        services["grafana"]["environment"]["GF_SECURITY_ADMIN_PASSWORD"] = "admin"
        self.assertEqual(RULES.check_grafana("x", services),
                         ["x grafana: the admin password comes only as GF_SECURITY_ADMIN_PASSWORD__FILE"])


class DockerSocketTests(unittest.TestCase):
    def test_other_service_with_the_socket_is_refused(self) -> None:
        services = secondary()
        services["grafana"]["volumes"] = ["/var/run/docker.sock:/var/run/docker.sock:ro"]
        self.assertIn("only ['alloy', 'cadvisor'] may", RULES.check_docker_socket("x", services)[0])

    def test_writable_socket_is_refused(self) -> None:
        services = secondary()
        services["alloy"]["volumes"] = ["/var/run/docker.sock:/var/run/docker.sock"]
        self.assertEqual(RULES.check_docker_socket("x", services),
                         ["x alloy: the Docker socket must be mounted read-only"])

    def test_long_volume_syntax_is_read(self) -> None:
        services = secondary()
        services["alloy"]["volumes"] = [{"type": "bind", "source": "/var/run/docker.sock",
                                         "target": "/var/run/docker.sock"}]
        self.assertEqual(len(RULES.check_docker_socket("x", services)), 1)


def exporters() -> dict:
    flags = [f"--no-collector.{name}" for name in sorted(RULES.COLLECTORS_DEFAULT_ON - RULES.COLLECTORS_KEPT)]
    common = {"user": "65534:65534", "mem_limit": "32m", "volumes": [f"./queries.yml:{RULES.EXPORTER_QUERIES}:ro"]}
    return {
        "postgres-exporter-control": {
            **common, "command": ["--web.listen-address=:9187", "--disable-default-metrics",
                                  f"--extend.query-path={RULES.EXPORTER_QUERIES}", *flags],
            "environment": {"DATA_SOURCE_URI": "control-pg:5432/metrilark?sslmode=disable",
                            "DATA_SOURCE_USER": "cp_monitor",
                            "DATA_SOURCE_PASS_FILE": "/run/secrets/control-pg-monitor"},
            "secrets": ["control-pg-monitor"]},
        "postgres-exporter-journal": {
            **common, "command": ["--web.listen-address=:9188", "--disable-default-metrics",
                                  f"--extend.query-path={RULES.EXPORTER_QUERIES}", *flags],
            "environment": {"DATA_SOURCE_URI": "journal-pg:5432/jdb?sslmode=disable",
                            "DATA_SOURCE_USER": "monitor",
                            "DATA_SOURCE_PASS_FILE": "/run/secrets/journal-monitor"},
            "secrets": ["journal-monitor"]},
    }


class PostgresExporterTests(unittest.TestCase):
    def problems(self, services: dict) -> list[str]:
        return RULES.check_postgres_exporters("x", services, "jdb")

    def test_the_two_exporters_pass(self) -> None:
        self.assertEqual(self.problems(exporters()), [])

    def test_a_node_without_exporters_is_not_judged_here(self) -> None:
        self.assertEqual(self.problems({}), [])

    def test_each_deviation_is_refused(self) -> None:
        cases = {
            "root user": lambda s: s.update(user="0:0"),
            "wrong port": lambda s: s["command"].__setitem__(0, "--web.listen-address=:9999"),
            "default metrics": lambda s: s["command"].remove("--disable-default-metrics"),
            "no query file flag": lambda s: s["command"].pop(2),
            "a collector enabled": lambda s: s["command"].append("--collector.stat_statements"),
            "a default collector left on": lambda s: s["command"].remove("--no-collector.settings"),
            "a kept collector disabled": lambda s: s["command"].append("--no-collector.wal"),
            "another login": lambda s: s["environment"].update(DATA_SOURCE_USER="postgres"),
            "password in the environment": lambda s: s["environment"].update(DATA_SOURCE_PASS="x"),
            "a password flag": lambda s: s["command"].append("--pw=hunter2"),
            "a removed flag": lambda s: s["command"].remove("--no-collector.locks"),
            "reordered flags": lambda s: s["command"].insert(3, s["command"].pop(4)),
            "password under an unrelated name": lambda s: s["environment"].update(PG_EXPORTER_DSN_PW="hunter2"),
            "an extra harmless variable": lambda s: s["environment"].update(TZ="UTC"),
            "whole DSN in the environment": lambda s: s["environment"].update(DATA_SOURCE_NAME="postgres://u:p@h/db"),
            "credentials in the URI": lambda s: s["environment"].update(DATA_SOURCE_URI="u:p@journal-pg:5432/jdb"),
            "another database": lambda s: s["environment"].update(DATA_SOURCE_URI="journal-pg:5432/other?sslmode=disable"),
            "another secret": lambda s: s.update(secrets=["control-pg-monitor"]),
            "a second secret": lambda s: s["secrets"].append("journal-maint"),
            "query file writable": lambda s: s.update(volumes=[f"./queries.yml:{RULES.EXPORTER_QUERIES}"]),
        }
        for label, mutate in cases.items():
            with self.subTest(case=label):
                services = exporters()
                mutate(services["postgres-exporter-journal"])
                found = self.problems(services)
                self.assertTrue(found and all(item.startswith("x postgres-exporter-journal: ") for item in found), found)

    def test_both_exporters_run_on_every_node(self) -> None:
        services = secondary()
        del services["postgres-exporter-control"]
        self.assertEqual(RULES.check_place("x", "secondary", services),
                         ["x: postgres-exporter-control missing; every node runs it"])


class TargetTests(unittest.TestCase):
    PROMETHEUS = f'targets: ["{MAIN_WG}:9101", "{MAIN_WG}:2020", "ingest:9102"]'

    def test_published_targets_pass(self) -> None:
        main = {"api": {"ports": [f"{MAIN_WG}:9101:9101"]}, "caddy": {"ports": ["443:443", f"{MAIN_WG}:2020:2020"]}}
        self.assertEqual(RULES.check_targets("production", self.PROMETHEUS, MAIN_WG, main), [])

    def test_unpublished_target_is_refused(self) -> None:
        main = {"api": {"ports": [f"{MAIN_WG}:9101:9101"]}, "caddy": {"ports": ["443:443"]}}
        self.assertEqual(RULES.check_targets("production", self.PROMETHEUS, MAIN_WG, copy.deepcopy(main)),
                         [f"production: Prometheus scrapes {MAIN_WG}:2020, which the main node does not publish "
                          "on WireGuard"])


if __name__ == "__main__":
    unittest.main()
