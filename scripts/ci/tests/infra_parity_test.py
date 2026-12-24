"""Offline tests of infra/render.py and the infra-parity step (4-09 S6).

The synthetic trees write their Compose files and allowlist as JSON, which is
YAML too, and load them with json.loads, so these tests need no PyYAML; only
the check of the repository itself does, and it is skipped without it (the
step runs it in the CI venv).
"""
from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True  # infra-secrets refuses binary files under infra/
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RENDER = load("infra_render_under_test", "infra/render.py")
PARITY = load("infra_parity_under_test", "scripts/ci/infra_parity.py")
HAS_YAML = importlib.util.find_spec("yaml") is not None

# What every node's installimage.conf needs (S13b), equal in both environments.
DISKS = ('[nodes.main]\ndisks = "/dev/sda"\n[nodes.secondary]\ndisks = "/dev/sda"\n[journal]\nroot = "/srv/journal"\n'
         '[host]\njournal_lv_size = "40G"\ninstallimage_image = "/root/images/debian.tar.gz"\n')
VALUES = {
    "staging": '[environment]\nname = "staging"\n[domains]\napp = "app.s.invalid"\nacme_dns_provider = "hetzner"\n[sizes]\nworker_mem = "512m"\n'
               '[ports]\napi = "8080"\n' + DISKS,
    "production": '[environment]\nname = "production"\n[domains]\napp = "app.p.invalid"\nacme_dns_provider = "hetzner"\n[sizes]\nworker_mem = "1g"\n'
                  '[ports]\napi = "8080"\n' + DISKS,
}
ALLOW = {"allow": [
    {"key": "environment.name", "category": "environment", "reason": "the environment"},
    {"key": "domains.*", "category": "domains", "reason": "zones"},
    {"key": "sizes.*", "category": "sizes", "reason": "node sizes"},
]}
COMPOSE = {"name": "metrilark", "services": {"api": {
    "environment": {"METRILARK__ENV": "${METRILARK_ENVIRONMENT_NAME:?named}",
                    "LISTEN": "0.0.0.0:${METRILARK_PORTS_API}"},
    "mem_limit": "${METRILARK_SIZES_WORKER_MEM}"}}}


class Tree:
    def __init__(self) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.root = Path(self.dir.name)
        for environment, text in VALUES.items():
            self.write(f"infra/envs/{environment}/values.toml", text)
        self.write("infra/parity-allowlist.yml", json.dumps(ALLOW))
        for node in RENDER.NODES:
            self.write(f"deploy/{node}.yml", json.dumps(COMPOSE))
        self.write("infra/templates/common/Caddyfile.tmpl", "app ${METRILARK_DOMAINS_APP} {}\n")
        for source in RENDER.COPIED.values():
            self.write(source, f"<!-- {source} -->\n")

    def write(self, relative: str, text: str) -> None:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def parity(self) -> list[str]:
        return PARITY.run(self.root, json.loads)

    def close(self) -> None:
        self.dir.cleanup()


class TreeCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tree = Tree()

    def tearDown(self) -> None:
        self.tree.close()


class RenderTests(TreeCase):
    def render(self, environment: str = "production") -> dict[str, str]:
        return RENDER.render(RENDER.load_values(environment, self.tree.root), self.tree.root, json.loads)

    def test_values_reach_compose_and_templates(self) -> None:
        files = self.render()
        compose = json.loads(files["main/compose.json"])
        self.assertEqual(compose["services"]["api"]["environment"]["METRILARK__ENV"], "production")
        self.assertEqual(compose["services"]["api"]["mem_limit"], "1g")
        self.assertEqual(files["secondary/Caddyfile"], "app app.p.invalid {}\n")

    def test_missing_value_fails(self) -> None:
        self.tree.write("deploy/main.yml", json.dumps({"x": "${METRILARK_NOWHERE}"}))
        with self.assertRaisesRegex(RENDER.RenderError, "no value for METRILARK_NOWHERE"):
            self.render()

    def test_defaults_and_bare_names_are_refused(self) -> None:
        for text in ("${METRILARK_PORTS_API:-80}", "$METRILARK_PORTS_API", "${lower}"):
            with self.subTest(text=text):
                self.tree.write("deploy/main.yml", json.dumps({"x": text}))
                with self.assertRaisesRegex(RENDER.RenderError, "only"):
                    self.render()

    def test_double_dollar_is_a_literal(self) -> None:
        self.tree.write("deploy/main.yml", json.dumps({"x": "$$HOME"}))
        self.assertEqual(json.loads(self.render()["main/compose.json"])["x"], "$HOME")

    def test_template_missing_value_fails(self) -> None:
        self.tree.write("infra/templates/main/x.conf.tmpl", "$METRILARK_NOWHERE\n")
        with self.assertRaisesRegex(RENDER.RenderError, "no value for METRILARK_NOWHERE"):
            self.render()

    def test_repository_files_are_copied_unchanged(self) -> None:
        files = self.render()
        for target, source in RENDER.COPIED.items():
            with self.subTest(target=target):
                self.assertEqual(files[target], f"<!-- {source} -->\n")

    def plant_junk(self) -> list[str]:
        """Invalid UTF-8 caches and a Finder file in every kind of rendered directory."""
        invalid = b"\xff\xfe\x00bytecode"
        planted = []
        for source in RENDER.COPIED_TREES.values():
            planted += [f"{source}/__pycache__/junk.cpython-314.pyc", f"{source}/nested/__pycache__/x.pyo",
                        f"{source}/stale.pyc", f"{source}/.DS_Store"]
        planted += ["infra/templates/common/__pycache__/junk.cpython-314.pyc", "infra/templates/main/.DS_Store"]
        for relative in planted:
            path = self.tree.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(invalid)
        return planted

    def test_bytecode_caches_and_finder_files_are_not_rendered(self) -> None:
        for source in RENDER.COPIED_TREES.values():
            self.tree.write(f"{source}/real.sh", "echo real\n")
        clean = self.render()
        self.plant_junk()
        planted = self.render()
        self.assertEqual(planted, clean)
        for node_file in planted:
            self.assertNotRegex(node_file, r"__pycache__|\.py[co]$|\.DS_Store")
        self.assertIn("main/backup/real.sh", planted)

    def test_junk_does_not_move_the_config_hash(self) -> None:
        compose = {"services": {name: {"volumes": ["./backup/real.sh:/x:ro"]} for name in RENDER.CONFIG_LABELLED}}
        self.tree.write("deploy/main.yml", json.dumps(compose))
        self.tree.write("scripts/backup/real.sh", "echo real\n")
        before = self.render()["main/compose.json"]
        self.plant_junk()
        self.assertEqual(self.render()["main/compose.json"], before)
        self.assertIn(RENDER.CONFIG_HASH_LABEL, before)

    def test_unreadable_file_with_an_ordinary_name_fails_with_its_path(self) -> None:
        self.tree.write("scripts/backup/real.sh", "echo real\n")
        (self.tree.root / "scripts/backup/broken.sh").write_bytes(b"\xff\xfe\x00")
        with self.assertRaisesRegex(RENDER.RenderError, r"scripts/backup/broken\.sh: not UTF-8"):
            self.render()
        (self.tree.root / "scripts/backup/broken.sh").unlink()
        self.tree.write("infra/templates/main/broken.conf.tmpl", "")
        (self.tree.root / "infra/templates/main/broken.conf.tmpl").write_bytes(b"\xff\xfe\x00")
        with self.assertRaisesRegex(RENDER.RenderError, r"broken\.conf\.tmpl: not UTF-8"):
            self.render()

    def test_template_shadowing_a_copy_fails(self) -> None:
        self.tree.write("infra/templates/main/clickhouse/server.xml.tmpl", "x\n")
        with self.assertRaisesRegex(RENDER.RenderError, "both a template and a copy"):
            self.render()

    def test_template_defined_twice_fails(self) -> None:
        self.tree.write("infra/templates/main/Caddyfile.tmpl", "x\n")
        with self.assertRaisesRegex(RENDER.RenderError, "both common/ and main/"):
            self.render()

    def test_values_must_name_their_environment(self) -> None:
        self.tree.write("infra/envs/staging/values.toml", VALUES["production"])
        with self.assertRaisesRegex(RENDER.RenderError, "environment.name must be 'staging'"):
            RENDER.load_values("staging", self.tree.root)

    def test_booleans_and_lists_are_not_values(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "only strings and integers"):
            RENDER.flatten({"a": {"b": True}})


class ParityTests(TreeCase):
    def test_synthetic_tree_passes(self) -> None:
        self.assertEqual(self.tree.parity(), [])

    def test_unlisted_difference_is_refused(self) -> None:
        self.tree.write("infra/envs/production/values.toml", VALUES["production"].replace('"8080"', '"9090"'))
        self.assertEqual(self.tree.parity(), ["values.toml: ports.api differs ('8080' / '9090') and is not allowlisted"])

    def test_key_in_one_environment_is_refused(self) -> None:
        self.tree.write("infra/envs/staging/values.toml", VALUES["staging"] + '[extra]\nflag = "on"\n')
        self.assertEqual(self.tree.parity(), ["values.toml: extra.flag only in staging"])

    def test_category_outside_the_card_is_refused(self) -> None:
        allow = json.loads(json.dumps(ALLOW))
        allow["allow"].append({"key": "ports.api", "category": "ports", "reason": "why not"})
        self.tree.write("infra/parity-allowlist.yml", json.dumps(allow))
        self.assertIn("category 'ports' is not one of", self.tree.parity()[0])

    def test_stale_pattern_is_refused(self) -> None:
        allow = json.loads(json.dumps(ALLOW))
        allow["allow"].append({"key": "gone.*", "category": "domains", "reason": "old"})
        self.tree.write("infra/parity-allowlist.yml", json.dumps(allow))
        self.assertIn("stale entry", self.tree.parity()[0])

    def test_entry_without_reason_is_refused(self) -> None:
        allow = json.loads(json.dumps(ALLOW))
        allow["allow"][0]["reason"] = " "
        self.tree.write("infra/parity-allowlist.yml", json.dumps(allow))
        self.assertIn("no reason", self.tree.parity()[0])

    def test_star_matches_one_level_only(self) -> None:
        self.assertTrue(PARITY.matches("domains.app", "domains.*"))
        self.assertFalse(PARITY.matches("domains.app.extra", "domains.*"))

    def test_environment_template_directory_is_refused(self) -> None:
        self.tree.write("infra/templates/production/Caddyfile.tmpl", "x\n")
        self.assertEqual(self.tree.parity(), ["infra/templates/production: templates live only in "
                                              "['common', 'main', 'secondary', 'single']"])

    def test_environment_compose_override_is_refused(self) -> None:
        self.tree.write("infra/envs/staging/override.yml", "{}")
        self.assertIn("infra/envs/staging/override.yml: node configuration of one environment",
                      self.tree.parity()[0])

    def test_render_difference_is_shown_as_a_diff(self) -> None:
        problems = PARITY.compare_renders({"main/a": "same\nstaging\n", "main/b": ""},
                                          {"main/a": "same\nproduction\n"})
        self.assertEqual(problems[0], "render: main/b only in staging")
        self.assertIn("-staging", problems[1])
        self.assertIn("+production", problems[1])


class RenderComparisonTests(unittest.TestCase):
    """The card's negatives, on rendered Compose files: whatever path made them differ."""

    def compose(self, **changes: object) -> dict[str, str]:
        services = {"api": {"cap_drop": ["ALL"], "depends_on": ["postgres", "clickhouse"]},
                    "postgres": {"cap_drop": ["ALL"]}, "clickhouse": {"cap_drop": ["ALL"]}}
        for path, value in changes.items():
            service, _, field = path.partition("__")
            services[service] = value if not field else {**services[service], field: value}
        return {"main/compose.json": json.dumps({"services": services}, indent=2, sort_keys=True)}

    def assert_differs(self, production: dict[str, str], fragment: str) -> None:
        problems = PARITY.compare_renders(self.compose(), production)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("main/compose.json differs outside the allowlist", problems[0])
        self.assertIn(fragment, problems[0])

    def test_equal_renders_pass(self) -> None:
        self.assertEqual(PARITY.compare_renders(self.compose(), self.compose()), [])

    def test_extra_service_in_one_environment_is_refused(self) -> None:
        self.assert_differs(self.compose(debug={"cap_drop": []}), '+    "debug"')

    def test_other_cap_drop_is_refused(self) -> None:
        self.assert_differs(self.compose(api__cap_drop=["NET_RAW"]), '+        "NET_RAW"')

    def test_other_depends_on_order_is_refused(self) -> None:
        self.assert_differs(self.compose(api__depends_on=["clickhouse", "postgres"]), '-        "postgres",')


@unittest.skipUnless(HAS_YAML, "the repository's YAML needs PyYAML: the infra-parity step runs this in the CI venv")
class RepositoryTests(unittest.TestCase):
    def test_repository_passes(self) -> None:
        self.assertEqual(PARITY.run(), [])

    def test_both_environments_render(self) -> None:
        for environment in PARITY.ENVIRONMENTS:
            with self.subTest(environment=environment):
                files = RENDER.render(RENDER.load_values(environment))
                self.assertEqual({"main/compose.json", "secondary/compose.json"} - set(files), set())


if __name__ == "__main__":
    unittest.main()
