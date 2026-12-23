"""Offline tests of the host sizes of the single profile (stage 6,
docs/plans/stage-6/single-host.md п. 16): `infra/render.py single --size`, the
category host-size of infra-parity and infra-policy's memory-budget and
database-memory on a sized host, each rule with a case that goes red.

The rule functions take plain data and need no PyYAML; the cases on the
repository's own render need it and skip without it (step infra-policy runs
this file in the CI venv, where a skipped test does not count toward the floor).
"""
from __future__ import annotations

import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from types import ModuleType
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]
HOST_DEPLOY = ROOT / "scripts/deploy/host-deploy.sh"


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True  # infra-secrets refuses binary files under infra/
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RENDER = load("infra_render_size_test", "infra/render.py")
SIZE = load("infra_size_rules_size_test", "scripts/ci/infra_size_rules.py")
PARITY = load("infra_parity_size_test", "scripts/ci/infra_parity.py")
POLICY = load("infra_compose_policy_size_test", "scripts/ci/infra_compose_policy.py")
HAS_YAML = importlib.util.find_spec("yaml") is not None
SMALL = "small"
CONTROL_MEMORY = "postgresql/control-memory.conf"
SERVER_FRAGMENT = "clickhouse/config.d/deployed.xml"
USERS_FRAGMENT = "clickhouse/users.d/deployed.xml"
FULL_SERVER = "<clickhouse>\n  <max_server_memory_usage>12884901888</max_server_memory_usage>\n" \
              "  <mark_cache_size>134217728</mark_cache_size>\n</clickhouse>\n"
FULL_DEPLOYED = "<clickhouse>\n  <listen_host>0.0.0.0</listen_host>\n</clickhouse>\n"


def tree_with(root: Path, files: dict[str, str]) -> Path:
    """A scratch repository root holding only these files."""
    for relative, text in files.items():
        (root / relative).parent.mkdir(parents=True, exist_ok=True)
        (root / relative).write_text(text)
    return root


def server_files(fragment: str) -> tuple[dict[str, str], dict[str, str]]:
    """The full host's ClickHouse server files and the same with a fragment appended to config.d."""
    full = {"single/clickhouse/server.xml": FULL_SERVER, f"single/{SERVER_FRAGMENT}": FULL_DEPLOYED}
    sized = {**full, f"single/{SERVER_FRAGMENT}": FULL_DEPLOYED.removesuffix(SIZE.CLOSE) + fragment + SIZE.CLOSE}
    return full, sized


class RenderTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.scratch = Path(scratch.name)

    def test_an_unknown_size_fails_before_anything_is_rendered(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "not a size of the single profile"):
            RENDER.profile_values(RENDER.SINGLE, None, {}, size="medium")
        with redirect_stderr(io.StringIO()) as stderr:
            self.assertEqual(RENDER.main(["single", "--size", "medium", "--out", str(self.scratch / "out")]), 1)
        self.assertIn("HOST_SIZE empty", stderr.getvalue())

    def test_a_size_of_another_profile_is_refused(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "single profile only"):
            RENDER.profile_values("production", None, {}, size=SMALL)
        with self.assertRaisesRegex(RENDER.RenderError, "single profile only"):
            RENDER.render(RENDER.load_values("production"), size=SMALL)

    def test_a_size_sets_only_memory_values_and_the_budget(self) -> None:
        root = tree_with(self.scratch, {f"infra/sizes/{SMALL}/size.toml": '[hsts]\nmax_age = 300\n'})
        with self.assertRaisesRegex(RENDER.RenderError, "not \\[memory\\] values"):
            RENDER.SINGLE_PART.size_overlay(SMALL, root)

    def test_a_size_names_only_values_the_profile_has(self) -> None:
        root = tree_with(self.scratch, {f"infra/sizes/{SMALL}/size.toml": '[memory.main]\nnew_service = "1g"\n'})
        with self.assertRaisesRegex(RENDER.RenderError, "no values of the profile"):
            RENDER.with_size(RENDER.load_values(RENDER.SINGLE), SMALL, root)

    def test_a_size_file_for_any_other_path_is_refused(self) -> None:
        root = tree_with(self.scratch, {f"infra/sizes/{SMALL}/postgresql/control.conf.tmpl": "fsync = off\n"})
        with self.assertRaisesRegex(RENDER.RenderError, "a size changes only"):
            RENDER.SINGLE_PART.size_sources(SMALL, root)

    def test_a_fragment_may_not_close_the_document(self) -> None:
        closing = "</clickhouse>\n<clickhouse>\n"
        root = tree_with(self.scratch, {f"infra/sizes/{SMALL}/{SERVER_FRAGMENT}.fragment": closing})
        files = {f"single/{SERVER_FRAGMENT}": FULL_DEPLOYED}
        with self.assertRaisesRegex(RENDER.RenderError, "never closes the document"):
            RENDER.SINGLE_PART.with_size_files(files, SMALL, root, {})

    @unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML")
    def test_without_a_size_the_render_never_reads_the_sizes(self) -> None:
        values = RENDER.profile_values(RENDER.SINGLE, None, {})
        full = RENDER.render(values, profile=RENDER.SINGLE)
        with mock.patch.object(RENDER.SINGLE_PART, "SIZES_DIR", "no/such/directory"):
            self.assertEqual(RENDER.profile_values(RENDER.SINGLE, None, {}), values)
            self.assertEqual(RENDER.render(values, profile=RENDER.SINGLE), full)
        self.assertEqual(values["memory.main.clickhouse"], "14g")
        self.assertEqual(json.loads(full["single/compose.json"])["services"]["clickhouse"]["mem_limit"], "14g")

    @unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML")
    def test_the_small_render_changes_only_limits_and_database_memory_files(self) -> None:
        full = RENDER.render(RENDER.profile_values(RENDER.SINGLE, None, {}), profile=RENDER.SINGLE)
        values = RENDER.profile_values(RENDER.SINGLE, None, {}, size=SMALL)
        small = RENDER.render(values, profile=RENDER.SINGLE, size=SMALL)
        changed = {path.removeprefix("single/") for path in full if full[path] != small[path]}
        self.assertEqual(changed, {"compose.json", *RENDER.SIZE_REPLACED, *RENDER.SIZE_FRAGMENTS})
        limits = {name: service["mem_limit"] for name, service in
                  json.loads(small["single/compose.json"])["services"].items()}
        self.assertEqual((limits["clickhouse"], limits["control-pg"], limits["journal-pg-a"], limits["worker"]),
                         ("6g", "1536m", "1536m", "768m"))
        self.assertIn("5368709120", small[f"single/{SERVER_FRAGMENT}"])

    @unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML")
    def test_the_real_renders_pass_the_hosts_memory_sum_only_against_their_own_budget(self) -> None:
        """What host-deploy's preflight sums (COMPOSE_MEMORY) on the compose.json of the real
        bundle of each size, against the budget the same render announces for that size."""
        rendered = {}
        for size in ("", SMALL):
            values = RENDER.profile_values(RENDER.SINGLE, None, {}, size=size)
            files = RENDER.render(values, profile=RENDER.SINGLE, size=size)
            compose = self.scratch / f"compose-{size or 'full'}.json"
            compose.write_text(files["single/compose.json"])
            rendered[size or "full"] = (compose, int(values["single.memory_budget_mib"]))
        self.assertLess(rendered[SMALL][1], rendered["full"][1])
        cases = (("full", "full", True), (SMALL, SMALL, True), ("full", SMALL, False))
        for compose_of, budget_of, fits in cases:
            with self.subTest(compose=compose_of, budget=budget_of):
                result = self.memory_sum(rendered[compose_of][0], rendered[budget_of][1])
                self.assertEqual(result.returncode == 0, fits, result.stderr)
                if fits:
                    self.assertLessEqual(int(result.stdout), rendered[budget_of][1])
                else:
                    self.assertIn("together, over the budget", result.stderr)
                    self.assertNotIn("Traceback", result.stderr)

    @staticmethod
    def memory_sum(compose: Path, budget: int) -> subprocess.CompletedProcess[str]:
        """The preflight's own snippet, taken from host-deploy.sh, on a compose.json and a budget."""
        return subprocess.run(
            ["bash", "-c", 'source "$1"; python3 -I -c "$COMPOSE_MEMORY" "$2" "$3"', "t", str(HOST_DEPLOY),
             str(compose), str(budget)], capture_output=True, text=True, timeout=60, check=False,
            env={"PATH": os.environ.get("PATH", "")})


class ParityTests(unittest.TestCase):
    FULL = {"memory.main.clickhouse": "14g", "single.memory_budget_mib": "28672", "hsts.max_age": "63072000"}

    def test_smaller_memory_values_and_budget_pass(self) -> None:
        sized = {**self.FULL, "memory.main.clickhouse": "6g", "single.memory_budget_mib": "13312"}
        self.assertEqual(SIZE.value_problems(self.FULL, sized, SMALL), [])

    def test_a_value_under_a_quarter_of_the_full_hosts_is_refused(self) -> None:
        for key, value in (("memory.main.clickhouse", "3g"), ("single.memory_budget_mib", "7000")):
            with self.subTest(key):
                problems = SIZE.value_problems(self.FULL, {**self.FULL, key: value}, SMALL)
                self.assertIn("at least 1/4", " ".join(problems))
        self.assertEqual(SIZE.value_problems(self.FULL, {**self.FULL, "memory.main.clickhouse": "3584m"}, SMALL), [])

    def test_limits_over_the_sized_budget_are_refused(self) -> None:
        compose = json.dumps({"services": {"clickhouse": {"mem_limit": "6g"}, "worker": {"mem_limit": "768m"}}})
        self.assertEqual(SIZE.budget_problems("t", compose, "6912"), [])
        self.assertIn("more than the budget", SIZE.budget_problems("t", compose, "6911")[0])

    def test_infra_sizes_holds_exactly_the_sizes(self) -> None:
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        root = Path(scratch.name)
        (root / f"{SIZE.SIZES_DIR}/{SMALL}").mkdir(parents=True)
        self.assertEqual(SIZE.size_folder_problems(root, (SMALL,)), [])
        (root / f"{SIZE.SIZES_DIR}/medium").mkdir()
        self.assertIn("one folder each", SIZE.size_folder_problems(root, (SMALL,))[0])
        self.assertTrue(SIZE.size_folder_problems(root, (SMALL, "medium", "large")))
        self.assertEqual(SIZE.size_folder_problems(ROOT, RENDER.SINGLE_SIZES), [])

    def test_a_value_larger_than_the_full_hosts_is_refused(self) -> None:
        for key, value in (("memory.main.clickhouse", "16g"), ("single.memory_budget_mib", "30000")):
            with self.subTest(key):
                self.assertIn("at most the full host's",
                              " ".join(SIZE.value_problems(self.FULL, {**self.FULL, key: value}, SMALL)))

    def test_a_key_outside_host_size_is_refused(self) -> None:
        sized = {**self.FULL, "hsts.max_age": "300"}
        self.assertIn("outside category host-size", " ".join(SIZE.value_problems(self.FULL, sized, SMALL)))

    def test_a_size_without_a_server_ram_is_refused(self) -> None:
        self.assertIn("SIZE_RAM_MIB", " ".join(SIZE.value_problems(self.FULL, self.FULL, "huge")))

    def test_every_size_is_listed_once_with_its_category(self) -> None:
        good = {"host_sizes": [{"size": SMALL, "category": "host-size", "reason": "a 16 GB server"}]}
        self.assertEqual(SIZE.allowlist_problems(good, (SMALL,)), [])
        for broken in ({"host_sizes": []}, {}, {"host_sizes": [{**good["host_sizes"][0], "category": "sizes"}]},
                       {"host_sizes": good["host_sizes"] * 2}):
            with self.subTest(broken):
                self.assertTrue(SIZE.allowlist_problems(broken, (SMALL,)))

    def test_a_postgresql_setting_above_the_full_host_or_a_new_one_is_refused(self) -> None:
        full = "shared_buffers = 1GB\nwork_mem = 8MB\n"
        self.assertEqual(SIZE.pg_file_problems("t", full, "# small\nshared_buffers = 384MB\nwork_mem = 4MB\n"), [])
        self.assertIn("at most", " ".join(SIZE.pg_file_problems("t", full, "shared_buffers = 2GB\nwork_mem = 4MB\n")))
        self.assertIn("sets", " ".join(SIZE.pg_file_problems(
            "t", full, "shared_buffers = 384MB\nwork_mem = 4MB\nfsync = 0kB\n")))
        self.assertIn("only", " ".join(SIZE.pg_file_problems("t", full, "shared_buffers = 384MB\nfsync = off\n")))

    def test_a_fragment_with_smaller_listed_settings_passes(self) -> None:
        full, sized = server_files('  <max_server_memory_usage replace="replace">5368709120</max_server_memory_usage>\n'
                                   '  <index_mark_cache_size replace="replace">67108864</index_mark_cache_size>\n')
        self.assertEqual(SIZE.xml_fragment_problems("t", SERVER_FRAGMENT, full, sized), [])

    def test_a_fragment_with_another_setting_is_refused(self) -> None:
        full, sized = server_files("  <background_pool_size>16</background_pool_size>\n")
        self.assertIn("not a setting of category host-size",
                      " ".join(SIZE.xml_fragment_problems("t", SERVER_FRAGMENT, full, sized)))

    def test_a_fragment_value_above_the_full_host_or_its_default_is_refused(self) -> None:
        for setting, value in (("max_server_memory_usage", 21474836480), ("primary_index_cache_size", 6 << 30)):
            with self.subTest(setting):
                full, sized = server_files(f'  <{setting} replace="replace">{value}</{setting}>\n')
                self.assertIn("at most the full host's",
                              " ".join(SIZE.xml_fragment_problems("t", SERVER_FRAGMENT, full, sized)))

    def test_a_server_setting_without_replace_is_refused(self) -> None:
        full, sized = server_files("  <mark_cache_size>67108864</mark_cache_size>\n")
        self.assertIn("lacks replace", " ".join(SIZE.xml_fragment_problems("t", SERVER_FRAGMENT, full, sized)))

    def test_a_fragment_attribute_other_than_replace_is_refused(self) -> None:
        full, sized = server_files('  <mark_cache_size remove="remove"/>\n')
        self.assertIn("only replace", " ".join(SIZE.xml_fragment_problems("t", SERVER_FRAGMENT, full, sized)))

    def test_a_change_elsewhere_in_the_file_is_refused(self) -> None:
        full, sized = server_files("  <mark_cache_size>1</mark_cache_size>\n")
        sized[f"single/{SERVER_FRAGMENT}"] = sized[f"single/{SERVER_FRAGMENT}"].replace("0.0.0.0", "::")
        self.assertIn("other than by a fragment",
                      " ".join(SIZE.xml_fragment_problems("t", SERVER_FRAGMENT, full, sized)))

    def test_a_query_ro_cap_above_the_full_host_is_refused(self) -> None:
        users = ("<clickhouse><profiles><query_ro><max_memory_usage_for_user>6442450944</max_memory_usage_for_user>"
                 "</query_ro></profiles></clickhouse>\n")
        full = {"single/clickhouse/users.xml": users, f"single/{USERS_FRAGMENT}": FULL_DEPLOYED}
        fragment = ('<profiles><query_ro><max_memory_usage_for_user replace="replace">8589934592'
                    "</max_memory_usage_for_user></query_ro></profiles>\n")
        sized = {**full, f"single/{USERS_FRAGMENT}": FULL_DEPLOYED.removesuffix(SIZE.CLOSE) + fragment + SIZE.CLOSE}
        self.assertIn("at most the full host's", " ".join(SIZE.xml_fragment_problems("t", USERS_FRAGMENT, full,
                                                                                         sized)))

    def users_problems(self, fragment: str) -> str:
        users = USERS_XML.replace("</clickhouse>", "\n</clickhouse>")
        full = {"single/clickhouse/users.xml": users, f"single/{USERS_FRAGMENT}": FULL_DEPLOYED}
        sized = {**full, f"single/{USERS_FRAGMENT}": FULL_DEPLOYED.removesuffix(SIZE.CLOSE) + fragment + SIZE.CLOSE}
        return " ".join(SIZE.xml_fragment_problems("t", USERS_FRAGMENT, full, sized))

    def test_the_repository_users_fragment_passes(self) -> None:
        fragment = (ROOT / f"infra/sizes/{SMALL}/{USERS_FRAGMENT}.fragment").read_text()
        self.assertEqual(self.users_problems(fragment), "")

    def test_replace_on_an_element_above_the_settings_is_refused(self) -> None:
        for wrapper in ("profiles", "query_ro", "constraints"):
            with self.subTest(wrapper):
                fragment = WRAPPED_USERS.replace(f"<{wrapper}>", f'<{wrapper} replace="replace">', 1)
                self.assertIn("would drop the settings around it", self.users_problems(fragment))

    def test_a_replaced_constraint_must_carry_min_and_max(self) -> None:
        fragment = WRAPPED_USERS.replace('<max replace="replace">2147483648</max>', "")
        self.assertIn("carrying all of", self.users_problems(fragment))

    def test_a_setting_without_replace_is_refused(self) -> None:
        fragment = WRAPPED_USERS.replace('<min replace="replace">', "<min>")
        self.assertIn("lacks replace", self.users_problems(fragment))

    def test_a_path_to_no_listed_setting_or_stray_text_is_refused(self) -> None:
        other = '<profiles><default><readonly replace="replace">0</readonly></default></profiles>\n'
        self.assertIn("not a setting of category host-size", self.users_problems(other))
        self.assertIn("text outside a setting", self.users_problems(WRAPPED_USERS.replace("<query_ro>", "<query_ro>x")))

    def test_a_repeated_query_ro_block_is_refused(self) -> None:
        split = ('<profiles><query_ro><max_memory_usage_for_user replace="replace">2147483648'
                 '</max_memory_usage_for_user></query_ro><query_ro><constraints>'
                 '<max_memory_usage_for_user replace="replace"><min replace="replace">2147483648</min>'
                 '<max replace="replace">2147483648</max></max_memory_usage_for_user></constraints>'
                 "</query_ro></profiles>\n")
        self.assertIn("appears more than once", self.users_problems(split))

    def test_a_repeated_profiles_block_is_refused(self) -> None:
        cap, constraint = WRAPPED_USERS.split("<constraints>")
        split = (cap + "</query_ro></profiles><profiles><query_ro><constraints>" + constraint)
        self.assertIn("appears more than once", self.users_problems(split))

    def test_a_repeated_server_setting_is_refused(self) -> None:
        full, sized = server_files('  <mark_cache_size replace="replace">1</mark_cache_size>\n'
                                   '  <mark_cache_size replace="replace">2</mark_cache_size>\n')
        self.assertIn("appears more than once",
                      " ".join(SIZE.xml_fragment_problems("t", SERVER_FRAGMENT, full, sized)))

    def test_only_ascii_digits_are_numbers(self) -> None:
        for digits in ("\uff16\uff17\uff18", "1\u00b2"):
            with self.subTest(digits=digits):
                full, sized = server_files(f'  <mark_cache_size replace="replace">{digits}</mark_cache_size>\n')
                self.assertIn("not an ASCII number",
                              " ".join(SIZE.xml_fragment_problems("t", SERVER_FRAGMENT, full, sized)))
                self.assertIsNone(SIZE.mebibytes(digits))
                self.assertIsNone(SIZE.xml_value([f"<clickhouse><a>{digits}</a></clickhouse>"], "a"))

    def test_the_server_sees_a_replaced_profile_without_its_other_settings(self) -> None:
        users = [USERS_XML, WRAPPED_USERS.replace("<query_ro>", '<query_ro replace="replace">', 1)
                 .join(("<clickhouse>", "</clickhouse>"))]
        self.assertIsNone(SIZE.xml_value(users, SIZE.QUERY_CAP))
        self.assertEqual(SIZE.xml_value(users, SIZE.USER_CAP), 2147483648)
        self.assertEqual(SIZE.xml_value([USERS_XML, WRAPPED_USERS.join(("<clickhouse>", "</clickhouse>"))],
                                        SIZE.QUERY_CAP), 1073741824)

    def test_any_other_file_or_compose_change_is_refused(self) -> None:
        compose = json.dumps({"services": {"api": {"ports": ["127.0.0.1:9101:9101"]}}})
        full = {"single/compose.json": compose, "single/postgresql/journal.conf": "fsync = on\n"}
        for path, text in (("single/postgresql/journal.conf", "fsync = off\n"),
                           ("single/compose.json", compose.replace("127.0.0.1", "0.0.0.0"))):
            with self.subTest(path):
                self.assertTrue(PARITY.compare_sized_renders(full, {**full, path: text}, SMALL))
        self.assertIn("only in", " ".join(PARITY.compare_sized_renders(full, {**full, "single/extra": ""}, SMALL)))

    def test_the_config_hash_labels_may_follow_the_files(self) -> None:
        def compose(label: str) -> str:
            return json.dumps({"services": {"control-pg": {"labels": {"org.metrilark.config-hash": label}}}})
        self.assertEqual(PARITY.compare_sized_renders({"single/compose.json": compose("a")},
                                                      {"single/compose.json": compose("b")}, SMALL), [])

    @unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML")
    def test_a_red_full_pair_does_not_hide_the_sizes(self) -> None:
        import yaml
        with mock.patch.object(PARITY, "compare_single_renders", return_value=["full pair"]), \
                mock.patch.object(PARITY, "run_host_sizes", return_value=["a size"]):
            self.assertEqual(PARITY.run_single(ROOT, yaml.safe_load), ["full pair", "a size"])

    @unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML")
    def test_the_repository_sizes_pass_parity(self) -> None:
        import yaml
        allowlist = yaml.safe_load((ROOT / PARITY.SINGLE_ALLOWLIST).read_text())
        single = RENDER.load_values(RENDER.SINGLE)
        problems, patterns = PARITY.check_single_allowlist(allowlist, single)
        self.assertEqual(problems, [])
        self.assertEqual(PARITY.run_host_sizes(RENDER, ROOT, yaml.safe_load, allowlist, single, patterns), [])
        self.assertTrue(PARITY.run_host_sizes(RENDER, ROOT, yaml.safe_load, {**allowlist, "host_sizes": []},
                                              single, patterns))


def sized_node(services: dict[str, dict], files: dict[str, str], size: str = SMALL, **values: str) -> object:
    compose = {"services": services}
    base = RENDER.load_values(RENDER.SINGLE)
    return POLICY.Node("production", POLICY.SINGLE, {**base, **values},
                       {"compose.json": json.dumps(compose), **files}, profile=POLICY.SINGLE, size=size)


class BudgetTests(unittest.TestCase):
    """memory-budget at a size: the limits within the budget, the budget within the size's RAM less 3 GiB."""

    LIMITS = {"api": "512m", "caddy": "256m", "clickhouse": "6g", "clickhouse-backup": "256m", "control-pg": "1536m",
              "ingest": "256m", "journal-guard-a": "128m", "journal-guard-b": "128m", "journal-pg-a": "1536m",
              "journal-pg-b": "1g", "salt-rotator": "128m", "web": "512m", "worker": "768m"}

    def check(self, size: str = SMALL, budget: str = "13312", **limits: str) -> list[str]:
        services = {name: {"mem_limit": limit} for name, limit in {**self.LIMITS, **limits}.items()}
        node = sized_node(services, {}, size, **{POLICY.SINGLE_RULES.MEMORY_BUDGET: budget})
        return POLICY.SINGLE_RULES.check_memory_budget(node)

    def test_the_small_limits_fit_the_small_budget(self) -> None:
        self.assertEqual(self.check(), [])

    def test_a_budget_over_16_gib_less_3_gib_is_refused(self) -> None:
        self.assertIn("SIZE_RAM_MIB", self.check(budget="14000")[0])
        self.assertEqual(SIZE.memory_ceiling_mib(SMALL), 13312)

    def test_limits_over_the_small_budget_are_refused(self) -> None:
        self.assertIn("over the host's", self.check(clickhouse="7g")[0])

    def test_a_limit_with_spaces_is_refused(self) -> None:
        self.assertIn("is not <number>", self.check(worker=" 768m ")[0])
        problems = SIZE.value_problems({"memory.main.worker": "1g"}, {"memory.main.worker": " 768m "}, SMALL)
        self.assertIn("at most the full host's", " ".join(problems))

    def test_a_budget_of_non_ascii_digits_is_a_finding(self) -> None:
        for budget in ("\uff11\uff13\uff13\uff11\uff12", "1\u00b2"):
            with self.subTest(budget=budget):
                self.assertIn("must be a number of MiB", self.check(budget=budget)[0])

    def test_a_size_without_a_server_has_no_budget(self) -> None:
        self.assertIn("SIZE_RAM_MIB", self.check(size="huge")[0])

    def test_a_sized_node_is_a_host_of_its_own(self) -> None:
        node = sized_node({}, {})
        self.assertEqual((node.group, node.label), ("single+small", "single+small/single"))


SERVER_XML = ("<clickhouse><max_server_memory_usage>12884901888</max_server_memory_usage>"
              "<mark_cache_size>134217728</mark_cache_size></clickhouse>\n")
USERS_XML = ("<clickhouse><profiles><query_ro><max_memory_usage>1073741824</max_memory_usage>"
             "<max_memory_usage_for_user>6442450944</max_memory_usage_for_user><constraints>"
             "<max_memory_usage_for_user><min>6442450944</min><max>6442450944</max></max_memory_usage_for_user>"
             "</constraints></query_ro></profiles></clickhouse>\n")
SMALL_SERVER = ("<clickhouse><max_server_memory_usage>5368709120</max_server_memory_usage>"
                "<mark_cache_size>67108864</mark_cache_size><index_mark_cache_size>67108864</index_mark_cache_size>"
                "<primary_index_cache_size>134217728</primary_index_cache_size>"
                "<query_condition_cache_size>33554432</query_condition_cache_size></clickhouse>\n")
SMALL_USERS = ("<clickhouse><profiles><query_ro><max_memory_usage_for_user>2147483648</max_memory_usage_for_user>"
               "<constraints><max_memory_usage_for_user><min>2147483648</min><max>2147483648</max>"
               "</max_memory_usage_for_user></constraints></query_ro></profiles></clickhouse>\n")


WRAPPED_USERS = ('<profiles><query_ro><max_memory_usage_for_user replace="replace">2147483648'
                 '</max_memory_usage_for_user><constraints><max_memory_usage_for_user replace="replace">'
                 '<min replace="replace">2147483648</min><max replace="replace">2147483648</max>'
                 "</max_memory_usage_for_user></constraints></query_ro></profiles>\n")
FULL_PG_MEMORY = "shared_buffers = 1GB\nmaintenance_work_mem = 256MB\n"


class DatabaseMemoryTests(unittest.TestCase):
    """database-memory: each database's own settings in production's proportions to its container."""

    def node(self, size: str = SMALL, limits: dict[str, str] | None = None,
             files: dict[str, str] | None = None) -> object:
        limits = {"control-pg": "1536m", "journal-pg-a": "1536m", "journal-pg-b": "1g", "clickhouse": "6g",
                  **(limits or {})}
        mounts = {"control-pg": "control-memory.conf", "journal-pg-a": "journal-memory.conf",
                  "journal-pg-b": "standby-memory.conf"}
        services = {name: {"mem_limit": limit,
                           "volumes": [f"./postgresql/{mounts[name]}:/etc/postgresql/memory.conf:ro"]
                           if name in mounts else []} for name, limit in limits.items()}
        texts = {"postgresql/control-memory.conf": "shared_buffers = 384MB\nmaintenance_work_mem = 128MB\n",
                 "postgresql/journal-memory.conf": "shared_buffers = 256MB\nmaintenance_work_mem = 64MB\n",
                 "postgresql/standby-memory.conf": "shared_buffers = 256MB\nmaintenance_work_mem = 64MB\n",
                 "clickhouse/server.xml": SERVER_XML, "clickhouse/config.d/deployed.xml": SMALL_SERVER,
                 "clickhouse/users.xml": USERS_XML, "clickhouse/users.d/deployed.xml": SMALL_USERS}
        return sized_node(services, {**texts, **(files or {})}, size)

    def problems(self, **kwargs: object) -> str:
        return " ".join(POLICY.SINGLE_RULES.check_database_memory(self.node(**kwargs)))

    def test_the_small_settings_pass(self) -> None:
        self.assertEqual(self.problems(), "")

    def test_shared_buffers_over_production_share_is_refused(self) -> None:
        text = "shared_buffers = 512MB\nmaintenance_work_mem = 64MB\n"
        self.assertIn("1/4", self.problems(files={"postgresql/control-memory.conf": text}))

    def test_buffers_and_maintenance_over_half_the_limit_are_refused(self) -> None:
        text = "shared_buffers = 256MB\nmaintenance_work_mem = 600MB\n"
        self.assertIn("over half", self.problems(files={"postgresql/journal-memory.conf": text}))

    def test_a_clickhouse_cap_over_12_of_14_of_its_container_is_refused(self) -> None:
        self.assertIn("12/14", self.problems(limits={"clickhouse": "5g"}))

    def test_a_query_ro_cap_not_below_the_server_cap_or_not_pinned_is_refused(self) -> None:
        loose = SMALL_USERS.replace("<min>2147483648</min>", "<min>1</min>")
        self.assertIn("pinned", self.problems(files={"clickhouse/users.d/deployed.xml": loose}))
        high = SMALL_USERS.replace("2147483648", "6442450944")
        self.assertIn("below the server's", self.problems(files={"clickhouse/users.d/deployed.xml": high}))

    def test_a_replaced_profile_loses_its_per_query_cap(self) -> None:
        wrapped = WRAPPED_USERS.replace("<profiles>", '<profiles replace="replace">', 1).join(("<clickhouse>",
                                                                                                "</clickhouse>"))
        self.assertIn("max_memory_usage", self.problems(files={"clickhouse/users.d/deployed.xml": wrapped}))

    def test_a_sized_host_sets_every_cache_within_a_quarter_of_the_cap(self) -> None:
        unset = SMALL_SERVER.replace("<query_condition_cache_size>33554432</query_condition_cache_size>", "")
        self.assertIn("query_condition_cache_size",
                      self.problems(files={"clickhouse/config.d/deployed.xml": unset}))
        large = SMALL_SERVER.replace("134217728", str(2 << 30))
        self.assertIn("1/4", self.problems(files={"clickhouse/config.d/deployed.xml": large}))

    def test_the_full_host_keeps_the_server_defaults_of_its_caches(self) -> None:
        full = self.node(size="", limits={"control-pg": "4g", "journal-pg-a": "3g", "clickhouse": "14g"},
                         files={"clickhouse/config.d/deployed.xml": FULL_DEPLOYED,
                                "clickhouse/users.d/deployed.xml": FULL_DEPLOYED,
                                "postgresql/control-memory.conf": FULL_PG_MEMORY,
                                "postgresql/journal-memory.conf": FULL_PG_MEMORY})
        self.assertEqual(POLICY.SINGLE_RULES.check_database_memory(full), [])

    @unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML")
    def test_the_policy_holds_on_the_small_host(self) -> None:
        node = POLICY.single_node(POLICY.load_render(), SMALL)
        self.assertEqual(node.values["memory.main.clickhouse"], "6g")
        self.assertEqual(POLICY.policy_problems([node], POLICY.promote_actor_constants()), [])


if __name__ == "__main__":
    unittest.main()
