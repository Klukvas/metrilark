"""Tests of 4-09 S15b: rule pg-archive of infra-policy (control-pg's WAL
archive and pgBackRest options) and the pgBackRest secrets file of
scripts/release_secrets.py, a negative case each.
"""
from __future__ import annotations

import importlib.util
import re
import sys
import tomllib
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RULES = load("infra_backup_rules_under_test", "scripts/ci/infra_backup_rules.py")
SECRETS = load("release_secrets_for_backup", "scripts/release_secrets.py")
SECRET_OPTIONS = tuple(option for option, _ in SECRETS.PGBACKREST_OPTIONS)
VALUES = {"environment.name": "staging", "pgbackrest.stanza": "metrilark", "pgbackrest.repo1_host": "fsn1.example",
          "pgbackrest.repo1_region": "fsn1", "pgbackrest.repo2_host": "nbg1.example", "pgbackrest.repo2_region": "nbg1",
          "pgbackrest.backup_standby": "n", "buckets.pg": "m-pg", "buckets.repo2": "m-repo2",
          "buckets.exports": "m-exports", "buckets.evidence": "m-evidence",
          "images.control_pg": "metrilark-control-pg:abc", "data.pgbackrest_spool_dir": "/srv/pgbackrest-spool"}
BUCKETS = {name: VALUES[f"buckets.{name}"] for name in ("pg", "repo2", "exports", "evidence")}
STAND = RULES.STAND_TEMPLATE.read_text()


def render(template: str, values: dict[str, str] = VALUES) -> str:
    text = (ROOT / "infra/templates/common" / template).read_text()
    return re.sub(r"\$\{METRILARK_([A-Z0-9_]+)\}",
                  lambda match: next(value for key, value in values.items()
                                     if key.replace(".", "_").upper() == match.group(1)), text)


CONF = render("pgbackrest/pgbackrest.conf.tmpl")
FILES = {RULES.CONTROL_CONF: render("postgresql/control.conf.tmpl", {**VALUES, "environment.name": "staging"}),
         RULES.JOURNAL_CONF: "archive_mode = off\n", RULES.PGBACKREST_CONF: CONF}
SERVICES = {"control-pg": {"image": VALUES["images.control_pg"], "volumes": [
    "/srv/control-pg:/var/lib/postgresql/data", RULES.CONF_MOUNT, RULES.SECRETS_MOUNT,
    "/srv/pgbackrest-spool:/var/spool/pgbackrest"]}}


def conf(text: str = CONF) -> list[str]:
    return RULES.check_pgbackrest_conf("x", text, STAND, BUCKETS, "metrilark", SECRET_OPTIONS)


class ArchiveTests(unittest.TestCase):
    def test_the_templates_pass(self) -> None:
        self.assertEqual(RULES.check_archive("x", FILES, SERVICES, VALUES, SECRET_OPTIONS), [])

    def test_archive_off_or_another_stanza_is_refused(self) -> None:
        for old, new in (("archive_mode = on", "archive_mode = off"), ("--stanza=metrilark", "--stanza=other"),
                         ("archive_timeout = 60s", "archive_timeout = 300s")):
            with self.subTest(new=new):
                files = {**FILES, RULES.CONTROL_CONF: FILES[RULES.CONTROL_CONF].replace(old, new)}
                self.assertEqual(len(RULES.check_archive_settings("x", files, "metrilark")), 1)

    def test_the_journal_may_leave_archive_mode_at_its_default(self) -> None:
        files = {**FILES, RULES.JOURNAL_CONF: "listen_addresses = '*'\n"}
        self.assertEqual(RULES.check_archive_settings("x", files, "metrilark"), [])

    def test_an_archiving_journal_is_refused(self) -> None:
        files = {**FILES, RULES.JOURNAL_CONF: "archive_mode = on\narchive_command = 'true'\n"}
        self.assertIn("never archives", RULES.check_archive_settings("x", files, "metrilark")[0])

    def test_plain_postgres_or_a_missing_mount_is_refused(self) -> None:
        service = SERVICES["control-pg"]
        plain = {"control-pg": {**service, "image": "postgres:18.6"}}
        self.assertIn("runs postgres:18.6", RULES.check_service("x", plain, VALUES["images.control_pg"],
                                                                 "/srv/pgbackrest-spool")[0])
        unmounted = {"control-pg": {**service, "volumes": service["volumes"][:2]}}
        self.assertEqual(len(RULES.check_service("x", unmounted, VALUES["images.control_pg"],
                                                 "/srv/pgbackrest-spool")), 2)

    def test_a_file_bind_of_the_config_is_refused(self) -> None:
        # 5-03: a file bind keeps a running container on a release's deleted
        # file; the directory outside the release directory is required.
        service = SERVICES["control-pg"]
        old = "./pgbackrest/pgbackrest.conf:/etc/pgbackrest/pgbackrest.conf:ro"
        for volumes in ([old if volume == RULES.CONF_MOUNT else volume for volume in service["volumes"]],
                        [*service["volumes"], old]):
            with self.subTest(volumes=volumes):
                problems = RULES.check_service("x", {"control-pg": {**service, "volumes": volumes}},
                                               VALUES["images.control_pg"], "/srv/pgbackrest-spool")
                self.assertTrue(any("binds onto /etc/pgbackrest" in problem for problem in problems), problems)

    def test_the_config_source_must_be_exactly_the_host_directory(self) -> None:
        # A release-relative source that only ends like the host directory
        # would pin a release again: an exact match, not a suffix.
        service = SERVICES["control-pg"]
        lookalike = f"./release{RULES.CONF_MOUNT}"
        volumes = [lookalike if volume == RULES.CONF_MOUNT else volume for volume in service["volumes"]]
        problems = RULES.check_service("x", {"control-pg": {**service, "volumes": volumes}},
                                       VALUES["images.control_pg"], "/srv/pgbackrest-spool")
        self.assertTrue(any(f"lacks the mount {RULES.CONF_MOUNT}" in problem for problem in problems), problems)
        self.assertTrue(any("binds onto /etc/pgbackrest" in problem for problem in problems), problems)

    def test_a_second_bind_onto_the_config_directory_is_refused(self) -> None:
        service = SERVICES["control-pg"]
        for second in ("./pgbackrest:/etc/pgbackrest:ro", "/srv/other:/etc/pgbackrest/", "/srv/other:/etc/pgbackrest"):
            with self.subTest(second=second):
                problems = RULES.check_service("x", {"control-pg": {**service, "volumes": [*service["volumes"], second]}},
                                               VALUES["images.control_pg"], "/srv/pgbackrest-spool")
                self.assertEqual(len(problems), 1, problems)
                self.assertIn("binds onto /etc/pgbackrest", problems[0])

    def test_apply_installs_the_render_where_control_pg_mounts_it(self) -> None:
        apply_text = RULES.APPLY.read_text()
        self.assertEqual(RULES.check_install("x", apply_text), [])
        for line in RULES.APPLY_INSTALL:
            with self.subTest(line=line):
                self.assertEqual(len(RULES.check_install("x", apply_text.replace(line, ""))), 1)


class OptionTests(unittest.TestCase):
    def test_secret_options_are_the_stands_keys_and_cipher_passwords(self) -> None:
        stand = RULES.flat(RULES.options(STAND))
        self.assertEqual(sorted(SECRET_OPTIONS),
                         sorted(name for name in stand if name.endswith(("-s3-key", "-s3-key-secret", "-cipher-pass"))))

    def test_a_retuned_option_is_refused(self) -> None:
        self.assertIn("differ from the stand's values", conf(CONF.replace("io-timeout=20", "io-timeout=60"))[0])

    def test_a_dropped_option_is_refused(self) -> None:
        self.assertIn("options differ", conf(CONF.replace("archive-copy=y\n", ""))[0])

    def test_a_secret_in_the_rendered_file_is_refused(self) -> None:
        problems = conf(CONF.replace("[global]\n", "[global]\nrepo1-cipher-pass=open\n"))
        self.assertIn("which only conf.d/secrets.conf may", problems[0])

    def test_exports_as_a_repository_or_no_tls_is_refused(self) -> None:
        self.assertTrue(any("m-exports" in problem for problem in conf(CONF.replace("=m-repo2", "=m-exports"))))
        self.assertIn("must verify TLS", conf(CONF.replace("repo2-storage-verify-tls=y", "repo2-storage-verify-tls=n"))[0])

    def test_a_journal_stanza_is_refused(self) -> None:
        text = CONF.replace("[metrilark]", "[journal]")
        self.assertIn("never copied", RULES.check_pgbackrest_conf("x", text, STAND, BUCKETS, "journal", SECRET_OPTIONS)[-1])


class SecretsFileTests(unittest.TestCase):
    VALUES = {name: f"value-{index}" for index, (_, name) in enumerate(SECRETS.PGBACKREST_OPTIONS)}

    def test_the_file_maps_options_to_manifest_secrets_of_both_nodes(self) -> None:
        text = SECRETS.pgbackrest_conf(self.VALUES).decode()
        self.assertEqual(text.splitlines()[0], "[global]")
        self.assertIn("repo2-cipher-pass=value-5", text)
        manifest = {entry["name"]: entry for entry in
                    tomllib.loads((ROOT / "deploy/secrets/manifest.toml").read_text())["secret"]}
        for _, name in SECRETS.PGBACKREST_OPTIONS:
            with self.subTest(name=name):
                self.assertEqual(manifest[name]["nodes"], ["main", "secondary"])
                self.assertFalse(manifest[name].get("operator_only", False))

    def test_a_value_pgbackrest_cannot_hold_is_refused(self) -> None:
        for broken in ({**self.VALUES, "pgbackrest-repo1-cipher": "a b"},
                       {key: value for key, value in self.VALUES.items() if key != "s3-repo2-secret-key"}):
            with self.subTest(broken=sorted(broken)), self.assertRaises(SECRETS.SecretsError):
                SECRETS.pgbackrest_conf(broken)

    def test_node_files_add_it_only_where_mounted(self) -> None:
        self.assertIn(SECRETS.PGBACKREST_FILE, SECRETS.node_files([], self.VALUES, "main", [], pgbackrest=True))
        self.assertNotIn(SECRETS.PGBACKREST_FILE, SECRETS.node_files([], self.VALUES, "main", []))


if __name__ == "__main__":
    unittest.main()
