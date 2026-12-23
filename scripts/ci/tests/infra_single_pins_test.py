"""Offline tests of the single host's pinned values (stage 6, docs/plans/stage-6/single-host.md):
every field infra/single-allowlist.yml rewires holds exactly the value
infra_single_rules.PINNED names, a file swap names only the single host's own
files, profiles are only dropped, and only slot A answers to journal-pg.

The rule cases take plain data and need no PyYAML. The mutation of every
rewired field of the repository's spec needs it and skips without it; step
infra-policy runs this file in the CI venv, where a skipped test does not count.
"""
from __future__ import annotations

import copy
import importlib.util
import json
import sys
import unittest
from pathlib import Path
from types import ModuleType
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True  # infra-secrets refuses binary files under infra/
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RENDER = load("infra_render_pins_test", "infra/render.py")
POLICY = load("infra_compose_policy_pins_test", "scripts/ci/infra_compose_policy.py")
RULES = POLICY.SINGLE_RULES
HAS_YAML = importlib.util.find_spec("yaml") is not None


def single_values() -> dict[str, str]:
    return RENDER.load_values(RENDER.SINGLE)


def pinned_services(values: dict[str, str]) -> dict[str, dict]:
    """The rewired fields of the single host, each set to its pinned value."""
    names = {RENDER.variable_name(key): value for key, value in values.items()}
    services: dict[str, dict] = {}
    for (name, path), pinned in RULES.PINNED.items():
        if pinned == RULES.REMOVED:
            continue
        value = (POLICY.GUARD.standby_entrypoint(values["journal.root"]) if pinned == RULES.STANDBY_ENTRYPOINT
                 else RULES.with_values(pinned, names))
        container = services.setdefault(name, {})
        *parents, last = path.split(".")
        for part in parents:
            container = container.setdefault(part, {})
        container[last] = value
    return services


def mutated(value: object) -> object:
    """Another value of the same shape: an extra item, an extra key, or text appended."""
    if isinstance(value, list):
        return [*value, "/:/host"]
    if isinstance(value, dict):
        return {**value, "extra": {}}
    return f"{value} extra"


def node_with(services: dict[str, dict]) -> object:
    return POLICY.Node("production", POLICY.SINGLE, single_values(),
                       {"compose.json": json.dumps({"services": services})}, profile=POLICY.SINGLE)


class RewiredValueTests(unittest.TestCase):
    """rewired-values: each of the PINNED fields with a wrong value is refused."""

    def check(self, services: dict[str, dict]) -> list[str]:
        return RULES.check_rewired_values(node_with(services))

    def test_the_pinned_values_pass(self) -> None:
        self.assertEqual(self.check(pinned_services(single_values())), [])

    def test_every_pinned_field_refuses_another_value(self) -> None:
        for (name, path), pinned in sorted(RULES.PINNED.items()):
            services = copy.deepcopy(pinned_services(single_values()))
            container = services.setdefault(name, {})
            *parents, last = path.split(".")
            for part in parents:
                container = container.setdefault(part, {})
            container[last] = ["standby"] if pinned == RULES.REMOVED else mutated(container[last])
            with self.subTest(f"{name} {path}"):
                self.assertIn(f"{name} {path}", " ".join(self.check(services)))

    def test_the_reviews_values_are_refused(self) -> None:
        caddy_address = single_values()["app.caddy_address"]
        for name, path, value in (
                ("ingest", "environment.METRILARK__INGEST__TRUSTED_PROXIES", '["0.0.0.0/0"]'),
                ("ingest", "environment.METRILARK__INGEST__TRUSTED_PROXIES", f'["{caddy_address}", "10.0.0.0/8"]'),
                ("caddy", "environment.METRILARK_INGEST_UPSTREAMS", "ingest:8081 evil.example:8081"),
                ("worker", "environment.METRILARK__LEDGER_ARCHIVE__ENABLED", "true"),
                ("journal-pg-b", "networks", {"data": {"aliases": ["journal-standby", "journal-pg"],
                                                       "ipv4_address": "172.30.0.11"}})):
            services = copy.deepcopy(pinned_services(single_values()))
            field, _, key = path.partition(".")
            if key:
                services[name][field][key] = value
            else:
                services[name][field] = value
            with self.subTest(f"{name} {path} {value}"):
                self.assertTrue(self.check(services))

    def test_a_profile_left_on_a_slot_is_refused(self) -> None:
        services = copy.deepcopy(pinned_services(single_values()))
        services.setdefault("journal-guard-a", {})["profiles"] = ["never"]
        self.assertIn("journal-guard-a profiles", " ".join(self.check(services)))


class PrimaryAliasTests(unittest.TestCase):
    def test_only_slot_a_answers_to_journal_pg(self) -> None:
        primary = {"networks": {"data": {"aliases": ["journal-pg"]}}}
        self.assertEqual(RULES.check_primary_alias(node_with({"journal-pg-a": primary, "api": {"networks": ["data"]}})),
                         [])
        standby = {"networks": {"data": {"aliases": ["journal-standby", "journal-pg"]}}}
        self.assertIn("journal-pg-b", RULES.check_primary_alias(node_with({"journal-pg-a": primary,
                                                                           "journal-pg-b": standby}))[0])


class SpecListTests(unittest.TestCase):
    SPEC = {"absent": [], "added": [], "not_rendered": [], "extra_mounts": [], "networks": []}

    def test_the_spec_rewires_exactly_the_pinned_fields(self) -> None:
        entries = [{"service": name, "path": path} for name, path in RULES.PINNED]
        self.assertEqual(RULES.rewired_spec_problems({"rewired": entries}), [])
        self.assertIn("pins", RULES.rewired_spec_problems({"rewired": entries[1:]})[0])
        extra = [*entries, {"service": "caddy", "path": "sysctls"}]
        self.assertIn("without a pinned value", RULES.rewired_spec_problems({"rewired": extra})[0])

    def test_a_profile_may_only_be_removed(self) -> None:
        entry = {"service": "journal-guard-a", "path": "profiles", "from": ["standby"], "value": ["never"],
                 "reason": "r"}
        with self.assertRaisesRegex(RENDER.RenderError, "may only be removed"):
            RENDER.load_single_spec(ROOT, lambda _text: {**self.SPEC, "rewired": [entry]})


class SectionPinTests(unittest.TestCase):
    """The spec's absent, added and networks sections hold exactly the pinned sets."""

    def document(self, **change: object) -> dict:
        return {"absent": [{"service": name, "reason": "r"} for name in RULES.ABSENT], "added": [],
                "networks": [{"network": "data", "path": "ipam.config.0.ip_range", "value": "172.30.0.128/25"},
                             {"network": "observability", "remove": True}], **change}

    def problems(self, **change: object) -> list[str]:
        document = self.document(**change)
        return (RULES.absent_added_problems(document) + RULES.networks_spec_problems(document))

    def test_the_pinned_sections_pass(self) -> None:
        self.assertEqual(self.problems(), [])
        self.assertEqual(set(RULES.ABSENT.values()), {"monitoring"})
        self.assertEqual(RULES.ADDED, frozenset())

    def test_one_more_production_service_dropped_is_refused(self) -> None:
        absent = [{"service": name, "reason": "r"} for name in (*RULES.ABSENT, "caddy")]
        self.assertIn("absent lists", self.problems(absent=absent)[0])

    def test_one_pinned_service_kept_is_refused(self) -> None:
        self.assertIn("absent lists", self.problems(absent=self.document()["absent"][1:])[0])

    def test_an_extra_added_service_is_refused(self) -> None:
        added = [{"service": "sidecar", "definition": {"image": "x"}, "reason": "r"}]
        self.assertIn("added lists", self.problems(added=added)[0])

    def test_another_pool_value_is_refused(self) -> None:
        networks = self.document()["networks"]
        other = [{**networks[0], "value": "172.30.0.0/24"}, networks[1]]
        self.assertIn("networks changes", self.problems(networks=other)[0])

    def test_a_new_network_field_is_refused_by_the_render_and_the_rule(self) -> None:
        document = {"services": {"api": {"networks": {"data": {}}}},
                    "networks": {"data": {"ipam": {"config": [{"subnet": "172.30.0.0/24"}]}}, "observability": {}}}
        for path, value in (("driver_opts", {"com.docker.network.bridge.name": "x"}), ("enable_ipv6", True),
                            ("attachable", True)):
            entry = {"network": "data", "path": path, "value": value}
            with self.subTest(path):
                with self.assertRaisesRegex(RENDER.RenderError, "NETWORK_FIELDS"):
                    RENDER.SINGLE_PART.with_networks(document, {"networks": [entry]})
                extra = [*self.document()["networks"], entry]
                self.assertIn("networks changes", self.problems(networks=extra)[0])

    def test_another_network_cannot_be_dropped(self) -> None:
        document = {"services": {}, "networks": {"data": {}, "observability": {}, "edge": {}}}
        with self.assertRaisesRegex(RENDER.RenderError, "NETWORK_REMOVABLE"):
            RENDER.SINGLE_PART.with_networks(document, {"networks": [{"network": "edge", "remove": True}]})

    def test_the_spec_check_runs_in_single_spec_problems(self) -> None:
        lists = {"rules_not_applicable": [{"rule": rule, "reason": "r"} for rule in POLICY.SINGLE_NOT_APPLICABLE],
                 "rule_variants": [{"rule": rule, "reason": "r"} for rule in POLICY.SINGLE_RULE_VARIANTS],
                 "rewired": [{"service": name, "path": path} for name, path in RULES.PINNED]}
        self.assertEqual(POLICY.single_spec_problems(lambda _text: {**lists, **self.document()}), [])
        wider = {**lists, **self.document(added=[{"service": "sidecar"}])}
        self.assertTrue(POLICY.single_spec_problems(lambda _text: wider))


class FixedAddressDistinctTests(unittest.TestCase):
    def node(self, standby: str) -> object:
        values = {**single_values(), "single.journal_standby_address": standby}
        services = {"caddy": {"networks": {"data": {"ipv4_address": values["app.caddy_address"]}}},
                    "journal-pg-b": {"networks": {"data": {"ipv4_address": standby}}}}
        compose = {"services": services, "networks": {"data": {"ipam": {"config": [{
            "subnet": values["data.compose_cidr"], "ip_range": "172.30.0.128/25"}]}}}}
        return POLICY.Node("production", POLICY.SINGLE, values, {"compose.json": json.dumps(compose)},
                           profile=POLICY.SINGLE)

    def test_distinct_addresses_pass(self) -> None:
        self.assertEqual(RULES.check_fixed_addresses(self.node("172.30.0.11")), [])

    def test_the_standby_at_caddy_s_address_is_refused(self) -> None:
        problems = RULES.check_fixed_addresses(self.node(single_values()["app.caddy_address"]))
        self.assertTrue(any("distinct" in problem for problem in problems))


class LoggingMountTests(unittest.TestCase):
    """pg-logging: the logging file is mounted from production's own source."""

    def test_another_file_at_the_logging_target_is_refused(self) -> None:
        self.assertEqual(POLICY.LOGGING_MOUNT, "./postgresql/logging.conf:/etc/postgresql/logging.conf:ro")
        files = {"postgresql/logging.conf": "", "compose.json": json.dumps({"services": {"journal-pg-b": {
            "entrypoint": ["postgres"],
            "volumes": ["./postgresql/journal-memory.conf:/etc/postgresql/logging.conf:ro"]}}})}
        node = POLICY.Node("production", POLICY.SINGLE, single_values(), files, profile=POLICY.SINGLE)
        self.assertIn("does not mount the logging file", " ".join(POLICY.check_pg_logging(node)))


@unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML: the infra-policy step runs this in the CI venv")
class SpecMutationTests(unittest.TestCase):
    """Every field the repository's spec rewires, given another value in the
    spec: the render or a policy rule refuses it, so no field is left unpinned."""

    @classmethod
    def setUpClass(cls) -> None:
        import yaml
        cls.document = yaml.safe_load((ROOT / RENDER.SINGLE_SPEC).read_text())

    def verdict(self, document: dict) -> list[str]:
        """The render's refusal, or the policy's problems with the changed spec."""
        values = RENDER.profile_values(RENDER.SINGLE, None, {})
        try:
            spec = RENDER.load_single_spec(ROOT, lambda _text: document)
            with mock.patch.object(RENDER.SINGLE_PART, "load_single_spec", lambda _root, _load: spec):
                files = RENDER.render(values, profile=RENDER.SINGLE)
        except RENDER.RenderError as error:
            return [f"render: {error}"]
        node = POLICY.Node("production", POLICY.SINGLE, values,
                           {path.removeprefix("single/"): text for path, text in files.items()}, profile=POLICY.SINGLE)
        return (POLICY.policy_problems([node], POLICY.promote_actor_constants())
                + POLICY.single_spec_problems(lambda _text: document))

    def changed(self, index: int, edit) -> dict:
        document = copy.deepcopy(self.document)
        entry = document["rewired"][index]
        entry.pop("remove", None)
        entry["value"] = edit(entry)
        return document

    def test_the_spec_as_it_is_passes(self) -> None:
        self.assertEqual(self.verdict(copy.deepcopy(self.document)), [])

    def test_every_rewired_field_refuses_another_value(self) -> None:
        for index, entry in enumerate(self.document["rewired"]):
            edit = (lambda current: current["from"]) if entry.get("remove") else (lambda current: mutated(
                current["value"]))
            with self.subTest(f"{entry['service']} {entry['path']}"):
                self.assertTrue(self.verdict(self.changed(index, edit)))

    def test_the_reviews_proofs_are_refused(self) -> None:
        position = {(entry["service"], entry["path"]): index for index, entry in enumerate(self.document["rewired"])}
        logging_swap = (lambda current: ["./postgresql/journal-memory.conf:/etc/postgresql/logging.conf:ro"
                                         if volume.endswith(":/etc/postgresql/logging.conf:ro") else volume
                                         for volume in current["value"]])
        for pair, edit in (
                (("journal-pg-b", "volumes"), logging_swap),
                (("ingest", "environment.METRILARK__INGEST__TRUSTED_PROXIES"), lambda _current: '["0.0.0.0/0"]'),
                (("caddy", "environment.METRILARK_INGEST_UPSTREAMS"),
                 lambda _current: "ingest:8081 evil.example:8081"),
                (("journal-pg-b", "networks"), lambda current: {"data": {
                    **current["value"]["data"], "aliases": ["journal-standby", "journal-pg"]}}),
                (("journal-guard-a", "profiles"), lambda _current: ["never"])):
            with self.subTest(pair):
                self.assertTrue(self.verdict(self.changed(position[pair], edit)))


if __name__ == "__main__":
    unittest.main()
