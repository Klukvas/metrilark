"""Offline tests of the single-host profile (stage 6, docs/plans/stage-6/single-host.md):
the generation of its compose.json from deploy/main.yml by infra/single-allowlist.yml,
the owner's overrides, the production/single pair of infra-parity and the single
variants of infra-policy, each with a negative case.

The rule functions take plain data, so most cases need no PyYAML. The cases on
the repository's own render need it and skip without it; step infra-policy runs
this file in the CI venv, where a skipped test does not count toward the floor.
"""
from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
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


RENDER = load("infra_render_single_test", "infra/render.py")
PARITY = load("infra_parity_single_test", "scripts/ci/infra_parity.py")
HOST = load("infra_host_rules_single_test", "scripts/ci/infra_host_rules.py")
DISK = load("infra_disk_rules_single_test", "scripts/ci/infra_disk_rules.py")
GUARD = load("infra_guard_rules_single_test", "scripts/ci/infra_guard_rules.py")
POLICY = load("infra_compose_policy_single_test", "scripts/ci/infra_compose_policy.py")
HAS_YAML = importlib.util.find_spec("yaml") is not None

RELEASE = "a" * 40
OWNER = {
    "domains.app": "app.example.org", "domains.ingest": "ingest.example.org",
    "app.mail_from": "robot@example.org", "app.smtp_host": "smtp.example.org",
    "buckets.pg": "owner-pg", "buckets.ch": "owner-ch", "buckets.exports": "owner-exports",
    "buckets.evidence": "owner-evidence", "single.registry_namespace": "ownerspace",
}
OVERRIDES = {RENDER.override_name(key): value for key, value in OWNER.items()}
# Optional, so not in OVERRIDES.
SENTRY_OVERRIDE = "METRILARK_OVERRIDE__SENTRY_DSN_BACKEND"
FAKE_DSN = "https://public@o0.ingest.de.sentry.io/1"
GOOGLE_OVERRIDE = "METRILARK_OVERRIDE__GOOGLE_CLIENT_ID"
GOOGLE_ID = "123456-abc9.apps.googleusercontent.com"
# The test-environment gate files that nothing rendered for single may name.
GATE_FILES = ("node-environment", "recovery.json", "recovery-compare.json")


def single_values() -> dict[str, str]:
    return RENDER.load_values(RENDER.SINGLE)


class RewireTests(unittest.TestCase):
    SERVICE = {"read_only": True, "user": "2100:2100", "mem_limit": "${METRILARK_MEMORY_MAIN_API:?values}",
               "cap_drop": ["ALL"], "security_opt": ["no-new-privileges:true"], "ulimits": {"nofile": 1024},
               "environment": {"LEVEL": "info"}, "ports": ["0.0.0.0:9101:9101"]}

    def entry(self, path: str, before: object, **change: object) -> dict[str, object]:
        return {"service": "api", "path": path, "from": before, "reason": "test", **change}

    def test_a_hardening_field_is_never_rewired(self) -> None:
        for field in sorted(RENDER.NEVER_REWIRED):
            with self.subTest(field), self.assertRaisesRegex(RENDER.RenderError, "hardening"):
                RENDER.rewire(self.SERVICE, self.entry(field, self.SERVICE.get(field), remove=True))

    def test_mem_limit_only_becomes_another_memory_value(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "mem_limit"):
            RENDER.rewire(self.SERVICE, self.entry("mem_limit", self.SERVICE["mem_limit"], value="4g"))
        with self.assertRaisesRegex(RENDER.RenderError, "mem_limit"):
            RENDER.rewire(self.SERVICE, self.entry("mem_limit", self.SERVICE["mem_limit"], remove=True))
        other = "${METRILARK_MEMORY_SECONDARY_API:?values}"
        self.assertEqual(RENDER.rewire(self.SERVICE, self.entry("mem_limit", self.SERVICE["mem_limit"],
                                                                value=other))["mem_limit"], other)

    def test_main_yml_drifting_under_the_spec_fails_the_render(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "update the spec"):
            RENDER.rewire(self.SERVICE, self.entry("environment.LEVEL", "debug", value="warn"))

    def test_a_missing_field_fails(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "no such field"):
            RENDER.rewire(self.SERVICE, self.entry("environment.OTHER", "x", value="y"))

    def test_rewire_leaves_the_source_untouched(self) -> None:
        before = json.dumps(self.SERVICE, sort_keys=True)
        rewired = RENDER.rewire(self.SERVICE, self.entry("environment.LEVEL", "info", value="warn"))
        self.assertEqual(rewired["environment"]["LEVEL"], "warn")
        self.assertEqual(json.dumps(self.SERVICE, sort_keys=True), before)

    def test_absent_and_added_must_name_real_services(self) -> None:
        document = {"services": {"api": self.SERVICE}}
        spec = {"rewired": [], "absent": [{"service": "alloy", "reason": "x"}], "added": [], "not_rendered": []}
        with self.assertRaisesRegex(RENDER.RenderError, "absent 'alloy'"):
            RENDER.single_compose(document, spec)
        spec = {**spec, "absent": [], "added": [{"service": "api", "definition": {}, "reason": "x"}]}
        with self.assertRaisesRegex(RENDER.RenderError, "added 'api'"):
            RENDER.single_compose(document, spec)


class OverrideTests(unittest.TestCase):
    def test_a_release_of_single_takes_every_override(self) -> None:
        values = RENDER.with_overrides(single_values(), OVERRIDES, RENDER.SINGLE, True)
        self.assertEqual({key: values[key] for key in OWNER}, OWNER)

    def test_the_variable_names_are_the_release_workflows(self) -> None:
        self.assertEqual(sorted(OVERRIDES), sorted(f"METRILARK_OVERRIDE__{name}" for name in (
            "DOMAINS_APP", "DOMAINS_INGEST", "APP_MAIL_FROM", "APP_SMTP_HOST", "BUCKETS_PG", "BUCKETS_CH",
            "BUCKETS_EXPORTS", "BUCKETS_EVIDENCE", "SINGLE_REGISTRY_NAMESPACE")))
        self.assertEqual(sorted(RENDER.override_name(key) for key in RENDER.OVERRIDABLE),
                         sorted([*OVERRIDES, SENTRY_OVERRIDE, GOOGLE_OVERRIDE]))

    def test_a_release_without_an_override_fails_loudly(self) -> None:
        missing = {name: value for name, value in OVERRIDES.items() if not name.endswith("BUCKETS_PG")}
        with self.assertRaisesRegex(RENDER.RenderError, "BUCKETS_PG"):
            RENDER.with_overrides(single_values(), missing, RENDER.SINGLE, True)

    def test_an_override_outside_the_list_is_refused(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "not overridable"):
            RENDER.with_overrides(single_values(), {**OVERRIDES, "METRILARK_OVERRIDE__APP_LEVEL": "debug"},
                                  RENDER.SINGLE, True)

    def test_overrides_apply_only_to_a_release_of_single(self) -> None:
        for profile, is_release in ((RENDER.SINGLE, False), ("production", True), ("staging", False)):
            with self.subTest(profile=profile, release=is_release), self.assertRaises(RENDER.RenderError):
                RENDER.with_overrides(RENDER.load_values(profile), OVERRIDES, profile, is_release)

    def test_a_placeholder_or_malformed_value_is_refused(self) -> None:
        for key, value in (("buckets.pg", "owner.invalid"), ("buckets.pg", "Bad_Name"),
                           ("single.registry_namespace", "registry-namespace-placeholder")):
            with self.subTest(value), self.assertRaises(RENDER.RenderError):
                RENDER.with_overrides(single_values(), {**OVERRIDES, RENDER.override_name(key): value},
                                      RENDER.SINGLE, True)

    def test_without_overrides_the_placeholders_stay(self) -> None:
        values = RENDER.with_overrides(single_values(), {}, RENDER.SINGLE, False)
        self.assertTrue(values["buckets.pg"].endswith(".invalid"))

    def test_the_images_carry_the_registry_namespace(self) -> None:
        values = RENDER.with_registry_namespace(RENDER.with_overrides(single_values(), OVERRIDES, RENDER.SINGLE, True))
        for key in RENDER.RELEASED_IMAGES:
            self.assertTrue(values[key].startswith("ownerspace/"), key)


class SentryOverrideTests(unittest.TestCase):
    """An optional override (ADR-0012): unset or empty is `off`."""

    def values(self, dsn: str | None) -> dict[str, str]:
        given = OVERRIDES if dsn is None else {**OVERRIDES, SENTRY_OVERRIDE: dsn}
        return RENDER.profile_values(RENDER.SINGLE, RELEASE, given)

    def test_unset_and_empty_render_off(self) -> None:
        for dsn in (None, "", "off"):
            with self.subTest(dsn=dsn):
                self.assertEqual(self.values(dsn)["sentry.dsn_backend"], "off")

    def test_a_dsn_the_services_accept_is_rendered(self) -> None:
        for dsn in (FAKE_DSN, "https://public@errors.example.test:8443/team/7",
                    "https://public@notsentry.io/1", "https://public@sentry.io.example.test/1",
                    "https://public@de-errors.example.test:65535/1"):
            with self.subTest(dsn=dsn):
                self.assertEqual(self.values(dsn)["sentry.dsn_backend"], dsn)

    def test_any_other_value_is_refused_without_quoting_it(self) -> None:
        for dsn in ("OFF", "http://public@errors.example.test/1", "https://errors.example.test/1",
                    "https://public@errors.example.test", "https://public@errors.example.invalid/1",
                    "https://public@o0.ingest.us.sentry.io/1", "https://public@o0.ingest.sentry.io/1",
                    "https://public@sentry.io/1", "https://public@sentry.io:443/1",
                    "https://public@us.sentry.io/1", "https://public@o123.ingest.sentry.io/1",
                    "https://public@de.sentry.io/1", "https://public@errors.example.test:65536/1",
                    "https://public@errors.example.test:99999/1",
                    FAKE_DSN + "\n", FAKE_DSN + "$x"):
            with self.subTest(dsn=dsn), self.assertRaises(RENDER.RenderError) as refused:
                self.values(dsn)
            self.assertIn("sentry.dsn_backend", str(refused.exception))
            self.assertNotIn("public", str(refused.exception))

    def test_the_release_is_named_by_its_sha(self) -> None:
        self.assertEqual(self.values(None)["sentry.release"], f"metrilark@{RELEASE}")
        self.assertEqual(RENDER.profile_values(RENDER.SINGLE, None, {})["sentry.release"], "unreleased")

    @unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML: the infra-policy step runs this in the CI venv")
    def test_exactly_the_rust_services_get_both_settings(self) -> None:
        files = RENDER.render(self.values(FAKE_DSN), profile=RENDER.SINGLE)
        services = json.loads(files["single/compose.json"])["services"]
        given = {name: (env["METRILARK__SENTRY__DSN"], env["METRILARK__SENTRY__RELEASE"])
                 for name, service in services.items()
                 if "METRILARK__SENTRY__DSN" in (env := service.get("environment") or {})}
        self.assertEqual(given, {name: (FAKE_DSN, f"metrilark@{RELEASE}")
                                 for name in ("api", "ingest", "worker", "salt-rotator")})
        self.assertEqual([path for path, text in files.items() if FAKE_DSN in text], ["single/compose.json"])


class GoogleOverrideTests(unittest.TestCase):
    """The optional client id (ADR-0014): unset or empty is `off`; the secret is never a value."""

    def values(self, client_id: str | None) -> dict[str, str]:
        given = OVERRIDES if client_id is None else {**OVERRIDES, GOOGLE_OVERRIDE: client_id}
        return RENDER.profile_values(RENDER.SINGLE, RELEASE, given)

    def test_unset_and_empty_render_off_and_a_client_id_is_taken(self) -> None:
        for client_id, rendered in ((None, "off"), ("", "off"), ("off", "off"), (GOOGLE_ID, GOOGLE_ID)):
            with self.subTest(client_id=client_id):
                self.assertEqual(self.values(client_id)["google.client_id"], rendered)

    def test_any_other_value_is_refused_without_quoting_it(self) -> None:
        for client_id in ("OFF", "abc9", "x-abc9.apps.googleusercontent.com", GOOGLE_ID + "\n", GOOGLE_ID + "$x",
                          "123456-Abc9.apps.googleusercontent.com", GOOGLE_ID + ".example.test"):
            with self.subTest(client_id=client_id), self.assertRaises(RENDER.RenderError) as refused:
                self.values(client_id)
            self.assertIn("google.client_id", str(refused.exception))
            self.assertNotIn("bc9", str(refused.exception))

    @unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML: the infra-policy step runs this in the CI venv")
    def test_only_the_api_gets_the_id_and_the_secret_as_a_file(self) -> None:
        files = RENDER.render(self.values(GOOGLE_ID), profile=RENDER.SINGLE)
        document = json.loads(files["single/compose.json"])
        name = "google-oauth-client-secret"
        given = {service: {key: value for key, value in (body.get("environment") or {}).items() if "GOOGLE" in key}
                 for service, body in document["services"].items()}
        self.assertEqual({service: found for service, found in given.items() if found},
                         {"api": {"METRILARK__AUTH__GOOGLE__CLIENT_ID": GOOGLE_ID,
                                  "METRILARK__AUTH__GOOGLE__CLIENT_SECRET__FILE": f"/run/secrets/{name}"}})
        self.assertEqual([service for service, body in document["services"].items() if name in str(body.get("secrets"))],
                         ["api"])
        self.assertEqual(document["secrets"][name], {"file": f"/etc/metrilark/secrets/{name}"})
        self.assertIn(f"{name} 65532 65532", files["single/host/secret-owners"])
        self.assertEqual([path for path, text in files.items() if GOOGLE_ID in text], ["single/compose.json"])


class ParityValueTests(unittest.TestCase):
    PRODUCTION = {"buckets.pg": "p", "ports.api": "8080", "domains.app": "a"}

    def test_a_drift_outside_the_allowlist_is_refused(self) -> None:
        single = {**self.PRODUCTION, "ports.api": "8081"}
        self.assertIn("ports.api differs", PARITY.check_single_values(self.PRODUCTION, single, ["buckets.*"])[0])
        self.assertEqual(PARITY.check_single_values(self.PRODUCTION, {**self.PRODUCTION, "buckets.pg": "s"},
                                                    ["buckets.pg"]), [])

    def test_a_key_only_in_production_is_refused(self) -> None:
        single = {key: value for key, value in self.PRODUCTION.items() if key != "ports.api"}
        self.assertIn("ports.api of production is missing",
                      PARITY.check_single_values(self.PRODUCTION, single, [])[0])

    def test_a_key_only_in_single_must_be_a_listed_single_key(self) -> None:
        for key, patterns in (("ports.extra", ["ports.extra"]), ("single.extra", [])):
            with self.subTest(key):
                problems = PARITY.check_single_values(self.PRODUCTION, {**self.PRODUCTION, key: "x"}, patterns)
                self.assertIn("only in single", problems[0])

    def test_the_allowlist_categories_are_closed(self) -> None:
        single = {**self.PRODUCTION, "single.extra": "x"}
        for entry, wanted in (({"key": "ports.api", "category": "sizes", "reason": "r"}, "category"),
                              ({"key": "ports.api", "category": "single-only", "reason": "r"}, "single-only"),
                              ({"key": "buckets.pg", "category": "bucket-names", "reason": ""}, "reason"),
                              ({"key": "buckets.gone", "category": "bucket-names", "reason": "r"}, "stale")):
            with self.subTest(entry):
                problems, _ = PARITY.check_single_allowlist({"allow": [entry]}, single)
                self.assertIn(wanted, problems[0])

    def test_hardware_is_only_the_disks_of_a_node(self) -> None:
        single = {"memory.main.clickhouse": "15g", "hsts.max_age": "300", "nodes.main.disks": "/dev/sda"}
        for key in ("memory.main.clickhouse", "hsts.max_age"):
            with self.subTest(key):
                problems, patterns = PARITY.check_single_allowlist(
                    {"allow": [{"key": key, "category": "hardware", "reason": "r"}]}, single)
                self.assertIn("hardware is only nodes.<node>.disks", problems[0])
                self.assertEqual(patterns, [])
        problems, patterns = PARITY.check_single_allowlist(
            {"allow": [{"key": "nodes.main.disks", "category": "hardware", "reason": "r"}]}, single)
        self.assertEqual((problems, patterns), ([], ["nodes.main.disks"]))


class ParityComposeTests(unittest.TestCase):
    MAIN = {"services": {"api": {"image": "a", "read_only": True, "ports": ["10.0.0.1:9101:9101"]},
                         "alloy": {"image": "o"}}}
    SPEC = {"absent": [{"service": "alloy"}], "added": [],
            "rewired": [{"service": "api", "path": "ports", "from": [], "value": [], "reason": "r"}]}

    def compare(self, single: dict, spec: dict | None = None) -> list[str]:
        return PARITY.compare_single_compose(json.dumps(self.MAIN), json.dumps(single), spec or self.SPEC)

    def single(self, **api: object) -> dict:
        return {"services": {"api": {"image": "a", "read_only": True, "ports": ["127.0.0.1:9101:9101"], **api}}}

    def test_the_spec_explains_every_difference(self) -> None:
        self.assertEqual(self.compare(self.single()), [])

    def test_a_service_of_main_missing_without_an_absent_entry_is_refused(self) -> None:
        problems = self.compare(self.single(), {**self.SPEC, "absent": []})
        self.assertIn("alloy of main is missing", problems[0])

    def test_a_field_changed_outside_the_spec_is_refused(self) -> None:
        self.assertIn("api differs from main", self.compare(self.single(read_only=False))[0])

    def test_a_service_main_has_not_is_refused_unless_added(self) -> None:
        single = {"services": {**self.single()["services"], "extra": {"image": "x"}}}
        self.assertIn("extra is not main's", self.compare(single)[0])


class DataPortTests(unittest.TestCase):
    EDGE = {"caddy": {"ports": ["80:80", "443:443", "443:443/udp"]}, "api": {"ports": ["127.0.0.1:9101:9101"]}}

    def test_only_caddy_is_public_and_ops_ports_stay_on_the_loopback(self) -> None:
        self.assertEqual(HOST.check_single_ports("s", self.EDGE), [])

    def test_a_data_port_on_a_public_interface_is_refused(self) -> None:
        for name, port in (("journal-pg-a", "5432:5432"), ("control-pg", "0.0.0.0:5433:5432"),
                           ("clickhouse", "8123:8123"), ("api", "9101:9101")):
            with self.subTest(name):
                self.assertTrue(HOST.check_single_ports("s", {**self.EDGE, name: {"ports": [port]}}))

    def test_a_database_on_the_loopback_is_refused_too(self) -> None:
        services = {**self.EDGE, "journal-pg-a": {"ports": ["127.0.0.1:5432:5432"]}}
        self.assertTrue(HOST.check_single_ports("s", services))

    def test_an_extra_published_port_of_caddy_is_refused(self) -> None:
        caddy = {"ports": [*self.EDGE["caddy"]["ports"], "2019:2019"]}
        self.assertTrue(HOST.check_single_ports("s", {**self.EDGE, "caddy": caddy}))


TEMPLATE_FIREWALL = (ROOT / "infra/templates/single/host/etc/nftables-single.conf.tmpl").read_text()


class FirewallTests(unittest.TestCase):
    def test_the_template_has_the_shapes_of_apply_sh(self) -> None:
        self.assertEqual(HOST.check_single_firewall("s", TEMPLATE_FIREWALL), [])
        # host_check.sh inserts its bad line after exactly this one.
        self.assertIn("\t\ttcp dport 22 accept\n", TEMPLATE_FIREWALL)

    def test_an_extra_input_port_is_refused(self) -> None:
        text = TEMPLATE_FIREWALL.replace("tcp dport 22 accept", "tcp dport 22 accept\n\t\ttcp dport 5432 accept")
        self.assertIn("5432", HOST.check_single_firewall("s", text)[0])

    def test_forward_must_drop_by_default_and_pass_only_80_and_443(self) -> None:
        text = TEMPLATE_FIREWALL.replace("priority filter - 10; policy drop;", "priority filter - 10; policy accept;")
        self.assertIn("policy drop", HOST.check_single_firewall("s", text)[0])
        text = TEMPLATE_FIREWALL.replace("proto-dst { 80, 443 }", "proto-dst { 80, 443, 8123 }")
        self.assertIn("8123", HOST.check_single_firewall("s", text)[0])

    def test_sets_jumps_and_source_addresses_are_refused(self) -> None:
        for line in ("set open { type inet_service; }", "jump other", "ip saddr 10.0.0.0/8 accept", "counter accept"):
            with self.subTest(line):
                text = TEMPLATE_FIREWALL.replace("tcp dport 22 accept", f"tcp dport 22 accept\n\t\t{line}")
                self.assertTrue(HOST.check_single_firewall("s", text))


class DiskTests(unittest.TestCase):
    GOOD = ("DRIVE1 /dev/sda\nSWRAID 0\nPART /boot ext4 1G\nPART lvm vg0 all\n"
            "LV vg0 journal /srv/journal xfs 40G\nLV vg0 root / ext4 all\nIMAGE x\n")

    def check(self, text: str) -> list[str]:
        return DISK.check_single_disks("s", text, "/srv/journal", "40G")

    def test_the_layout_of_the_single_host_passes(self) -> None:
        self.assertEqual(self.check(self.GOOD), [])

    def test_render_writes_that_layout(self) -> None:
        values = {**single_values(), "journal.root": "/srv/journal", "host.journal_lv_size": "40G"}
        self.assertEqual(self.check(RENDER.single_installimage_config(values)), [])

    def test_each_departure_is_refused(self) -> None:
        for old, new in (("SWRAID 0\n", "SWRAID 0\nCRYPTPASSWORD x\n"), ("xfs 40G", "xfs 20G"),
                         ("root / ext4 all", "root / ext4 100G"),
                         ("DRIVE1 /dev/sda\n", "DRIVE1 /dev/sda\nDRIVE2 /dev/sdb\n"),
                         ("PART lvm vg0 all", "PART lvm vg0 all\nPART /data ext4 all")):
            with self.subTest(new):
                self.assertTrue(self.check(self.GOOD.replace(old, new)))

    def test_a_second_disk_in_values_fails_the_render(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "one disk"):
            RENDER.single_installimage_config({**single_values(), "nodes.main.disks": "/dev/sda, /dev/sdb"})


JOURNAL_ROOT = "/srv/journal"
STANDBY_EXEC_END = "primary_slot_name=journal_standby\n"


class StandbyTests(unittest.TestCase):
    """single-journal: slot A's command line and slot B's whole entrypoint are
    compared word for word, so nothing can lower the commit path."""

    SCRIPT = GUARD.standby_entrypoint(JOURNAL_ROOT)[-1]

    def services(self, script: str = SCRIPT, primary: list[str] | None = None,
                 **standby: object) -> dict[str, dict]:
        volumes = [GUARD.SERVER_CONFIG]
        return {"journal-pg-a": {"entrypoint": primary or GUARD.server_argv(JOURNAL_ROOT, "a"), "volumes": volumes},
                "journal-pg-b": {"entrypoint": [*GUARD.SHELL_WRAPPER, script], "tmpfs": ["/tmp"],
                                 "volumes": [*volumes, GUARD.STANDBY_SECRET], **standby}}

    def check(self, services: dict[str, dict]) -> list[str]:
        return GUARD.check_single_journal("s", services, POLICY.postgres_argv, JOURNAL_ROOT)

    def test_the_standby_logs_in_with_a_passfile(self) -> None:
        self.assertEqual(self.check(self.services()), [])

    def test_a_password_in_primary_conninfo_is_refused(self) -> None:
        self.assertTrue(self.check(self.services(self.SCRIPT.replace("passfile=/tmp/pgpass", "password=secret"))))

    def test_the_passfile_must_be_on_tmpfs(self) -> None:
        self.assertTrue(self.check(self.services(tmpfs=[])))

    def test_no_command_line_setting_may_lower_the_journal_conf(self) -> None:
        script = self.SCRIPT.replace(STANDBY_EXEC_END, "primary_slot_name=journal_standby -c synchronous_commit=off\n")
        self.assertTrue(self.check(self.services(script)))

    def test_an_async_flag_on_the_standby_exec_line_is_refused(self) -> None:
        script = self.SCRIPT.replace(STANDBY_EXEC_END, "primary_slot_name=journal_standby -F --synchronous_commit=off\n")
        self.assertNotEqual(script, self.SCRIPT)
        self.assertTrue(any("journal-pg-b" in problem for problem in self.check(self.services(script))))

    def test_a_setting_written_before_the_server_starts_is_refused(self) -> None:
        line = f"echo 'fsync = off' >> {JOURNAL_ROOT}/slot_b/pgdata/postgresql.auto.conf\n"
        script = self.SCRIPT.replace("exec postgres", f"{line}exec postgres")
        self.assertNotEqual(script, self.SCRIPT)
        self.assertIn("entrypoint", " ".join(self.check(self.services(script))))

    def test_both_proof_changes_together_are_refused(self) -> None:
        line = f"echo 'fsync = off' >> {JOURNAL_ROOT}/slot_b/pgdata/postgresql.auto.conf\n"
        script = self.SCRIPT.replace("exec postgres", f"{line}exec postgres").replace(
            STANDBY_EXEC_END, "primary_slot_name=journal_standby -F --synchronous_commit=off\n")
        self.assertTrue(self.check(self.services(script)))

    def test_a_flag_on_the_primary_is_refused(self) -> None:
        primary = [*GUARD.server_argv(JOURNAL_ROOT, "a"), "-F"]
        self.assertIn("journal-pg-a", self.check(self.services(primary=primary))[0])


class VolumesRewireTests(unittest.TestCase):
    """A volumes rewire keeps main.yml's mounts and adds only extra_mounts."""

    BEFORE = ["./postgresql/journal.conf:/etc/postgresql/postgresql.conf:ro",
              "./postgresql/journal-hba.conf:/etc/postgresql/pg_hba.conf:ro", "/srv/journal:/srv/journal"]
    SWAPPED = [BEFORE[0], "./postgresql/journal-hba-single.conf:/etc/postgresql/pg_hba.conf:ro", BEFORE[2]]
    PROOF = ["/var/run/docker.sock:/var/run/docker.sock", "/:/host"]

    def rewire(self, value: list[str]) -> dict[str, object]:
        entry = {"service": "journal-pg-b", "path": "volumes", "from": self.BEFORE, "value": value, "reason": "r"}
        return RENDER.rewire({"volumes": self.BEFORE}, entry, {GUARD.STANDBY_SECRET})

    def test_a_file_swap_and_a_listed_mount_pass(self) -> None:
        self.assertEqual(self.rewire([*self.SWAPPED, GUARD.STANDBY_SECRET])["volumes"],
                         [*self.SWAPPED, GUARD.STANDBY_SECRET])

    def test_the_docker_socket_and_the_host_root_are_refused(self) -> None:
        for value in ([*self.SWAPPED, GUARD.STANDBY_SECRET, *self.PROOF], [*self.SWAPPED, *self.PROOF[:1]],
                      [*self.SWAPPED, *self.PROOF[1:]]):
            with self.subTest(value[len(self.SWAPPED):]), self.assertRaisesRegex(RENDER.RenderError, "extra_mounts"):
                self.rewire(value)

    def test_a_mount_of_main_turned_into_a_host_path_is_refused(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "another ./ file"):
            self.rewire([self.BEFORE[0], self.PROOF[1], self.BEFORE[2]])

    def test_dropping_a_mount_of_main_is_refused(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "fewer"):
            self.rewire(self.SWAPPED[:2])

    def test_an_extra_mount_must_be_a_read_only_secret(self) -> None:
        spec = {"extra_mounts": [{"service": "journal-pg-b", "mount": "/var/run/docker.sock:/run/secrets/x:ro"}]}
        with self.assertRaisesRegex(RENDER.RenderError, "extra_mounts"):
            RENDER.SINGLE_PART.extra_mounts_of(spec, "journal-pg-b")

    def test_a_swap_climbing_out_of_the_node_directory_is_refused(self) -> None:
        sneak = "./../../../../../../var/run/docker.sock:/etc/postgresql/pg_hba.conf:ro"
        for swap in (sneak, "./postgresql/a b.conf:/etc/postgresql/pg_hba.conf:ro"):
            with self.subTest(swap), self.assertRaisesRegex(RENDER.RenderError, "another ./ file"):
                self.rewire([self.BEFORE[0], swap, self.BEFORE[2]])


class RewirableTests(unittest.TestCase):
    """The spec may rewire only the closed list of (service, path) pairs."""

    SPEC = {"absent": [], "added": [], "not_rendered": [], "extra_mounts": [], "networks": []}
    # The review's five proofs: each field passed every checker before the list was closed.
    PROOFS = (("control-pg", "entrypoint", ["postgres", "-F", "-c", "synchronous_commit=off"]),
              ("clickhouse", "entrypoint", ["/entrypoint.sh", "--extra"]),
              ("journal-guard-a", "command", ["sleep", "infinity"]),
              ("journal-pg-b", "tmpfs", ["/tmp", "/srv/journal/slot_b/pgdata/pg_wal"]),
              ("caddy", "sysctls", {"net.ipv4.ip_forward": 1}))

    def load(self, *rewired: dict) -> dict:
        return RENDER.load_single_spec(ROOT, lambda _text: {**self.SPEC, "rewired": list(rewired)})

    def test_each_proof_field_is_refused(self) -> None:
        for service, path, value in self.PROOFS:
            entry = {"service": service, "path": path, "from": None, "value": value, "reason": "r"}
            with self.subTest(f"{service} {path}"), self.assertRaisesRegex(RENDER.RenderError, "REWIRABLE"):
                self.load(entry)

    def test_a_listed_pair_loads(self) -> None:
        entry = {"service": "api", "path": "ports", "from": [], "value": [], "reason": "r"}
        self.assertEqual(self.load(entry)["rewired"], [entry])


class NetworkSpecTests(unittest.TestCase):
    DOCUMENT = {"services": {"api": {"networks": {"data": {}}}},
                "networks": {"data": {"ipam": {"config": [{"subnet": "172.30.0.0/24"}]}}, "observability": {}}}

    def networks(self, *entries: dict) -> dict[str, object]:
        return RENDER.SINGLE_PART.with_networks(self.DOCUMENT, {"networks": list(entries)})["networks"]

    def test_a_new_field_and_an_unused_network_are_applied(self) -> None:
        networks = self.networks({"network": "data", "path": "ipam.config.0.ip_range", "value": "172.30.0.128/25"},
                                 {"network": "observability", "remove": True})
        self.assertEqual(networks, {"data": {"ipam": {"config": [{"subnet": "172.30.0.0/24",
                                                                  "ip_range": "172.30.0.128/25"}]}}})
        self.assertIn("observability", self.DOCUMENT["networks"])

    def test_a_field_main_has_or_a_used_network_is_refused(self) -> None:
        for entry in ({"network": "data", "path": "ipam.config.0.subnet", "value": "10.0.0.0/8"},
                      {"network": "data", "remove": True}, {"network": "other", "remove": True}):
            with self.subTest(entry), self.assertRaises(RENDER.RenderError):
                self.networks(entry)

    def test_an_unlisted_top_level_change_fails_parity(self) -> None:
        main = {"services": {}, "networks": self.DOCUMENT["networks"]}
        single = {"services": {}, "networks": {**self.DOCUMENT["networks"], "data": {}}}
        self.assertIn("top level", PARITY.compare_single_compose(json.dumps(main), json.dumps(single),
                                                                 {"absent": [], "added": [], "rewired": []})[0])


def single_host(services: dict[str, dict], ip_range: str | None = "172.30.0.128/25",
                **values: str) -> object:
    config = {"subnet": "172.30.0.0/24", **({"ip_range": ip_range} if ip_range else {})}
    compose = {"services": services, "networks": {"data": {"ipam": {"config": [config]}}}}
    return POLICY.Node("production", POLICY.SINGLE, {**single_values(), **values},
                       {"compose.json": json.dumps(compose)}, profile=POLICY.SINGLE)


class MemoryBudgetTests(unittest.TestCase):
    """memory-budget: the single host's limits as rendered today (25,728 MiB)."""

    LIMITS = {"api": "512m", "caddy": "256m", "clickhouse": "14g", "clickhouse-backup": "256m", "control-pg": "4g",
              "ingest": "256m", "journal-guard-a": "128m", "journal-guard-b": "128m", "journal-pg-a": "3g",
              "journal-pg-b": "1g", "salt-rotator": "128m", "web": "512m", "worker": "1g"}

    def check(self, **limits: str) -> list[str]:
        services = {name: {"mem_limit": limit} for name, limit in {**self.LIMITS, **limits}.items()}
        return POLICY.SINGLE_RULES.check_memory_budget(single_host(services))

    def test_todays_limits_fit_the_budget(self) -> None:
        self.assertEqual(self.check(), [])

    def test_28g_for_clickhouse_is_over_the_budget(self) -> None:
        self.assertIn("over the host's", self.check(clickhouse="28g")[0])

    def test_a_service_without_a_readable_limit_is_refused(self) -> None:
        self.assertIn("mem_limit", self.check(api="lots")[0])

    def test_the_budget_must_be_a_number(self) -> None:
        node = single_host({}, **{POLICY.SINGLE_RULES.MEMORY_BUDGET: "32g"})
        self.assertIn("number of MiB", POLICY.SINGLE_RULES.check_memory_budget(node)[0])

    def test_the_budget_cannot_be_raised_past_the_server(self) -> None:
        services = {name: {"mem_limit": limit} for name, limit in {**self.LIMITS, "journal-pg-b": "14g"}.items()}
        node = single_host(services, **{POLICY.SINGLE_RULES.MEMORY_BUDGET: "99999"})
        self.assertIn("MEMORY_CEILING_MIB", POLICY.SINGLE_RULES.check_memory_budget(node)[0])
        self.assertEqual(POLICY.SINGLE_RULES.MEMORY_CEILING_MIB, 28672)


class FixedAddressTests(unittest.TestCase):
    SERVICES = {"caddy": {"networks": {"data": {"ipv4_address": "172.30.0.10"}}},
                "journal-pg-b": {"networks": {"data": {"ipv4_address": "172.30.0.11"}}}, "api": {"networks": ["data"]}}

    def check(self, ip_range: str | None) -> list[str]:
        return POLICY.SINGLE_RULES.check_fixed_addresses(single_host(self.SERVICES, ip_range))

    def test_the_pool_apart_from_the_fixed_addresses_passes(self) -> None:
        self.assertEqual(self.check("172.30.0.128/25"), [])

    def test_no_pool_or_a_pool_over_a_fixed_address_is_refused(self) -> None:
        for ip_range in (None, "172.30.0.0/25"):
            with self.subTest(ip_range):
                self.assertTrue(self.check(ip_range))


class HostNameOverrideTests(unittest.TestCase):
    def release(self, **owner: str) -> dict[str, str]:
        overrides = {**OVERRIDES, **{RENDER.override_name(key.replace("__", ".")): value
                                     for key, value in owner.items()}}
        return RENDER.with_overrides(single_values(), overrides, RENDER.SINGLE, True)

    def test_a_punycode_top_level_domain_is_accepted(self) -> None:
        values = self.release(domains__app="app.xn--80ak6aa92e.xn--p1ai", domains__ingest="in.xn--p1ai")
        self.assertEqual(values["domains.ingest"], "in.xn--p1ai")

    def test_app_and_ingest_on_one_host_are_refused(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "different hosts"):
            self.release(domains__ingest=OWNER["domains.app"])

    def test_a_numeric_top_level_label_is_refused(self) -> None:
        with self.assertRaises(RENDER.RenderError):
            self.release(domains__app="app.10")


class EscrowCopyTests(unittest.TestCase):
    """The escrow script arrives with the host bootstrap (WP4): absent both, the
    render skips it; the bootstrap without it fails; with it, it is copied."""

    def tree(self, *present: str) -> Path:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        for relative in (*RENDER.COPIED.values(), *present):
            (root / relative).parent.mkdir(parents=True, exist_ok=True)
            (root / relative).write_text("x\n")
        return root

    def test_neither_file_skips_the_copy(self) -> None:
        self.assertNotIn("single/host/single-escrow.sh", RENDER.single_copies(self.tree()))

    def test_the_bootstrap_without_the_escrow_fails(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "single-escrow.sh"):
            RENDER.single_copies(self.tree(RENDER.ESCROW_ARRIVES_WITH))

    def test_the_escrow_is_copied_to_the_bundle(self) -> None:
        copies = RENDER.single_copies(self.tree(RENDER.ESCROW_ARRIVES_WITH, "infra/hosts/single-escrow.sh"))
        self.assertEqual(copies["single/host/single-escrow.sh"], "infra/hosts/single-escrow.sh")


class PolicyListTests(unittest.TestCase):
    def test_a_skipped_rule_must_be_listed_with_a_reason(self) -> None:
        lists = {"rules_not_applicable": [{"rule": rule, "reason": "r"} for rule in POLICY.SINGLE_NOT_APPLICABLE],
                 "rule_variants": [{"rule": rule, "reason": "r"} for rule in POLICY.SINGLE_RULE_VARIANTS],
                 "rewired": [{"service": name, "path": path} for name, path in POLICY.SINGLE_RULES.PINNED],
                 "absent": [{"service": name} for name in POLICY.SINGLE_RULES.ABSENT], "added": [],
                 "networks": [{"network": "data", "path": "ipam.config.0.ip_range", "value": "172.30.0.128/25"},
                              {"network": "observability", "remove": True}]}
        self.assertEqual(POLICY.single_spec_problems(lambda _text: lists), [])
        fewer = {**lists, "rules_not_applicable": lists["rules_not_applicable"][1:]}
        self.assertTrue(POLICY.single_spec_problems(lambda _text: fewer))
        unreasoned = {**lists, "rule_variants": [{**entry, "reason": ""} for entry in lists["rule_variants"]]}
        self.assertTrue(POLICY.single_spec_problems(lambda _text: unreasoned))

    def test_only_rules_without_an_object_on_one_host_are_skipped(self) -> None:
        self.assertEqual(POLICY.SINGLE_NOT_APPLICABLE,
                         {"observability-place", "prometheus-targets", "tang", "node-step-key"})
        self.assertIn("memory-budget", dict(POLICY.SINGLE_NODE_RULES))


@unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML: the infra-policy step runs this in the CI venv")
class RepositoryRenderTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.files = RENDER.render(RENDER.profile_values(RENDER.SINGLE, None, {}), profile=RENDER.SINGLE)
        cls.released = RENDER.render(RENDER.profile_values(RENDER.SINGLE, RELEASE, OVERRIDES), profile=RENDER.SINGLE)

    def test_everything_lands_under_single(self) -> None:
        self.assertTrue(all(path.startswith("single/") for path in self.files))
        for path in ("single/compose.json", "single/host/installimage.conf", "single/host/etc/nftables-single.conf"):
            self.assertIn(path, self.files)

    def test_the_host_scripts_are_the_ones_host_deploy_runs(self) -> None:
        # The escrow arrives with the host bootstrap; in the merged tree it is there.
        names = ["apply", "backup", "compose"] + (["single-escrow"] if (ROOT / "infra/hosts/single-escrow.sh").is_file()
                                                  else [])
        self.assertEqual(sorted(path for path in self.files if path.startswith("single/host/") and path.endswith(".sh")),
                         sorted(f"single/host/{name}.sh" for name in names))

    def test_the_installimage_has_the_journal_lv(self) -> None:
        values = single_values()
        self.assertIn(f"LV vg0 journal {values['journal.root']} xfs {values['host.journal_lv_size']}\n",
                      self.files["single/host/installimage.conf"])

    def generated(self, files: dict[str, str]) -> dict[str, str]:
        """The files rendered from templates and values: the copied scripts are
        production's own, byte for byte (apply.sh names the gate files only to
        refuse them, and the word PENDING in its refusals)."""
        copies = set(RENDER.single_copies(ROOT))
        return {path: text for path, text in files.items() if path not in copies}

    def test_no_test_gate_file_is_rendered_or_named(self) -> None:
        for path in self.files:
            for name in GATE_FILES:
                self.assertNotIn(name, path)
        for path, text in self.generated(self.files).items():
            for name in GATE_FILES:
                with self.subTest(path=path, name=name):
                    self.assertNotIn(f"/etc/metrilark/{name}", text)

    def test_only_the_owner_supplied_image_is_pending(self) -> None:
        pending = [(path, line) for path, text in self.generated(self.released).items()
                   for line in text.splitlines() if "PENDING" in line]
        self.assertEqual(pending, [("single/host/installimage.conf",
                                    f"IMAGE {single_values()['host.installimage_image']}")])

    def test_a_release_holds_no_placeholder(self) -> None:
        # The copied scripts are code (placeholder-scan.sh skips them too): host/single-escrow.sh
        # names `.invalid` in its own guard.
        for path, text in self.generated(self.released).items():
            for mark in RENDER.PLACEHOLDER_MARKS:
                with self.subTest(path=path, mark=mark):
                    self.assertNotIn(mark, text)

    def test_the_standby_replicates_with_a_passfile(self) -> None:
        standby = json.loads(self.files["single/compose.json"])["services"]["journal-pg-b"]
        script = standby["entrypoint"][-1]
        self.assertIn("passfile=/tmp/pgpass", script)
        self.assertNotIn("password=", script)
        self.assertEqual(standby["networks"]["data"]["aliases"], ["journal-standby"])

    def test_no_monitoring_service_runs(self) -> None:
        services = json.loads(self.files["single/compose.json"])["services"]
        for name in ("alloy", "node-exporter", "cadvisor", "postgres-exporter-control", "postgres-exporter-journal"):
            self.assertNotIn(name, services)

    def test_the_parity_pair_holds(self) -> None:
        self.assertEqual(PARITY.run(), [])

    def test_the_data_network_keeps_its_fixed_addresses_out_of_the_pool(self) -> None:
        networks = json.loads(self.files["single/compose.json"])["networks"]
        self.assertEqual(networks, {"data": {"ipam": {"config": [{"subnet": "172.30.0.0/24",
                                                                  "ip_range": "172.30.0.128/25"}]}}})
        values = single_values()
        hba = self.files["single/postgresql/journal-hba-single.conf"]
        self.assertIn(f" {values['single.journal_standby_address']}/32 ", hba)
        self.assertEqual(values["app.caddy_address"], "172.30.0.10")


@unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML: the infra-policy step runs this in the CI venv")
class ReviewProofTests(unittest.TestCase):
    """The three ways round the single host's checks that the review proved, each refused now."""

    @classmethod
    def setUpClass(cls) -> None:
        import yaml
        cls.yaml = yaml
        allowlist = yaml.safe_load((ROOT / PARITY.SINGLE_ALLOWLIST).read_text())
        cls.production = RENDER.load_values("production")
        cls.single = single_values()
        problems, cls.patterns = PARITY.check_single_allowlist(allowlist, cls.single)
        assert not problems, problems

    def policy(self, files: dict[str, str]) -> list[str]:
        node = POLICY.Node("production", POLICY.SINGLE, self.values,
                           {path.removeprefix("single/"): text for path, text in files.items()}, profile=POLICY.SINGLE)
        return POLICY.policy_problems([node], POLICY.promote_actor_constants())

    def test_28g_clickhouse_fails_parity_and_the_memory_budget(self) -> None:
        single = {**self.single, "memory.main.clickhouse": "28g"}
        self.assertIn("memory.main.clickhouse differs",
                      " ".join(PARITY.check_single_values(self.production, single, self.patterns)))
        self.values = RENDER.profile_values(RENDER.SINGLE, None, {})
        self.values = {**self.values, "memory.main.clickhouse": "28g"}
        files = RENDER.render(self.values, profile=RENDER.SINGLE)
        self.assertIn("memory-budget", " ".join(self.policy(files)))

    def test_a_staging_style_hsts_change_fails_parity(self) -> None:
        single = {**self.single, "hsts.max_age": "300"}
        self.assertIn("hsts.max_age differs", " ".join(PARITY.check_single_values(self.production, single,
                                                                                    self.patterns)))

    def test_the_rewirable_list_is_what_the_spec_uses(self) -> None:
        spec = RENDER.load_single_spec(ROOT, self.yaml.safe_load)
        self.assertEqual({(entry["service"], entry["path"]) for entry in spec["rewired"]},
                         set(RENDER.SINGLE_PART.REWIRABLE))

    def test_a_swap_to_a_file_the_render_has_not_is_refused(self) -> None:
        spec = RENDER.load_single_spec(ROOT, self.yaml.safe_load)
        rewired = [{**entry, "value": [volume.replace("journal-hba-single.conf", "journal-hba-other.conf")
                                       for volume in entry["value"]]}
                   if (entry["service"], entry["path"]) == ("journal-pg-b", "volumes") else entry
                   for entry in spec["rewired"]]
        with mock.patch.object(RENDER.SINGLE_PART, "load_single_spec", lambda _root, _load: {**spec,
                                                                                              "rewired": rewired}):
            with self.assertRaisesRegex(RENDER.RenderError, "journal-hba-other.conf"):
                RENDER.render(RENDER.profile_values(RENDER.SINGLE, None, {}), profile=RENDER.SINGLE)

    def test_the_docker_socket_on_the_standby_fails_the_render_and_the_policy(self) -> None:
        spec = RENDER.load_single_spec(ROOT, self.yaml.safe_load)
        main = self.yaml.safe_load((ROOT / RENDER.SINGLE_SOURCE_COMPOSE).read_text())
        proof = ["/var/run/docker.sock:/var/run/docker.sock", "/:/host"]
        rewired = [{**entry, "value": [*entry["value"], *proof]}
                   if (entry["service"], entry["path"]) == ("journal-pg-b", "volumes") else entry
                   for entry in spec["rewired"]]
        with self.assertRaisesRegex(RENDER.RenderError, "extra_mounts"):
            RENDER.single_compose(main, {**spec, "rewired": rewired})
        self.values = RENDER.profile_values(RENDER.SINGLE, None, {})
        files = dict(RENDER.render(self.values, profile=RENDER.SINGLE))
        compose = json.loads(files["single/compose.json"])
        compose["services"]["journal-pg-b"]["volumes"] += proof
        files["single/compose.json"] = json.dumps(compose)
        self.assertIn("docker-socket", " ".join(self.policy(files)))

    def test_the_policy_holds_on_the_single_host(self) -> None:
        node = POLICY.single_node(POLICY.load_render())
        self.assertEqual(POLICY.policy_problems([node], POLICY.promote_actor_constants()), [])


if __name__ == "__main__":
    unittest.main()
