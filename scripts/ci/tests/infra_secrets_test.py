"""Offline tests of the infra-secrets step (4-09 S2): a negative case per rule, no network."""
from __future__ import annotations

import copy
import importlib.util
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]

SOPS_DOTENV = "name=ENC[AES256_GCM,data:abc,iv:def,tag:ghi,type:str]\nsops_version=3.13.3\n" \
              "sops_mac=ENC[AES256_GCM,data:xyz,type:str]\n"


def load_module() -> ModuleType:
    name = "infra_secrets_under_test"
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts/ci/infra_secrets.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


SECRETS = load_module()


def load_cases(file: str) -> ModuleType:
    name = file.removesuffix(".py") + "_under_test"
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(file))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


# 4-08 P4: the catalog pins of the logins whose secrets this step checks
# (cp_replicator, cp_monitor) run with it.
_INFRA_ROLES = load_cases("cp_catalog_infra_cases.py")
InfraRoleShapeTest = _INFRA_ROLES.InfraRoleShapeTest
InfraRoleCatalogTest = _INFRA_ROLES.InfraRoleCatalogTest
InfraMigrationTextTest = _INFRA_ROLES.InfraMigrationTextTest


class TreeCase(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def write(self, relative: str, text: str) -> None:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)


class SecretFileTests(TreeCase):
    def test_sops_files_pass(self) -> None:
        self.write("deploy/secrets/staging.enc.env", SOPS_DOTENV)
        self.write("infra/x.enc.yaml", "a: ENC[AES256_GCM,data:x]\nsops:\n    mac: ENC[x]\n")
        self.assertEqual(SECRETS.check_secret_files(self.root), [])

    def test_plain_dotenv_is_refused(self) -> None:
        self.write("deploy/secrets/production.enc.env", "control-pg-cp-api=hunter2\n")
        self.assertEqual(len(SECRETS.check_secret_files(self.root)), 1)

    def test_plain_yaml_with_an_enc_name_is_refused(self) -> None:
        self.write("infra/values.enc.yaml", "token: abc\n")
        self.assertIn("without SOPS metadata", SECRETS.check_secret_files(self.root)[0])

    def test_keys_certificates_and_tfvars_are_refused(self) -> None:
        for name in ("infra/wg.key", "infra/tls.pem", "infra/envs/staging/terraform.tfvars", "deploy/secrets/x.age"):
            with self.subTest(name=name):
                self.write(name, SOPS_DOTENV)
                self.assertTrue(any(name in problem for problem in SECRETS.check_secret_files(self.root)))

    def test_ordinary_files_are_not_secret_files(self) -> None:
        self.write("infra/envs/staging/main.tf", "locals {}\n")
        self.write("deploy/secrets/manifest.toml", "secret = []\n")
        self.assertEqual(SECRETS.check_secret_files(self.root), [])


class KeyStringTests(TreeCase):
    def assert_flagged(self, line: str, label: str) -> None:
        self.write("infra/file.tf", f"{line}\n")
        problems = SECRETS.check_key_strings(self.root)
        self.assertEqual(len(problems), 1, line)
        self.assertIn(label, problems[0])

    def test_age_secret_key(self) -> None:
        self.assert_flagged("# AGE-SECRET-KEY-1QQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQQ", "age secret key")

    def test_pem_private_key(self) -> None:
        self.assert_flagged("-----BEGIN OPENSSH PRIVATE KEY-----", "PEM private key")

    def test_aws_style_key_id(self) -> None:
        self.assert_flagged('access = "AKIAABCDEFGHIJKLMNOP"', "AWS-style key id")

    def test_mixed_case_64_character_token(self) -> None:
        self.assert_flagged("token_value = aB3" + "x" * 60 + "Z", "64-character token")

    def test_secret_assigned_a_literal(self) -> None:
        self.assert_flagged('hcloud_token = "hunter2hunter2"', "secret assigned a literal")
        self.write("infra/file.tf", "export DB_PASSWORD='correct-horse'\n")
        self.assertEqual(len(SECRETS.check_key_strings(self.root)), 1)

    def test_digests_placeholders_and_ciphertext_pass(self) -> None:
        lines = [
            'OPENTOFU_SHA256_linux_amd64="' + "a1" * 32 + '"',
            "zero_token = " + "0" * 64,
            'PLACEHOLDER_HCLOUD_TOKEN="$(printf \'0%.0s\' {1..64})"',
            'TF_VAR_s3_secret_key="placeholder-not-a-key"',
            '    "h1:3vnQJnc9bdykPUQSp9bS2IlGVsFVwL0+d8Kl9Htcmdg=",',
            "control-pg-cp-api=ENC[AES256_GCM,data:" + "Ab" * 40 + ",type:str]",
            "sops_age__list_0__map_enc=-----BEGIN AGE ENCRYPTED FILE-----\\n" + "Ab" * 32 + "\\n",
            "token = var.hcloud_token",
        ]
        self.write("infra/file.tf", "\n".join(lines) + "\n")
        self.assertEqual(SECRETS.check_key_strings(self.root), [])

    def test_provider_dirs_are_skipped(self) -> None:
        self.write("infra/envs/staging/.terraform/providers/x", 'password = "hunter2hunter2"\n')
        self.assertEqual(SECRETS.check_key_strings(self.root), [])


class GitignoreTests(TreeCase):
    def init_repo(self, gitignore: str) -> None:
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        self.write(".gitignore", gitignore)

    def test_repository_gitignore_passes(self) -> None:
        self.assertEqual(SECRETS.check_gitignore(ROOT), [])

    def test_missing_state_pattern_is_refused(self) -> None:
        self.init_repo("*.tfplan\n.terraform/\nbuild/infra/\n")
        problems = SECRETS.check_gitignore(self.root)
        self.assertEqual(len(problems), 2, problems)
        self.assertTrue(all("tfstate" in problem for problem in problems))

    def test_ignored_lock_file_is_refused(self) -> None:
        self.init_repo("*.tfstate\n*.tfstate.*\n*.tfplan\n.terraform/\nbuild/infra/\n*.hcl\n")
        self.assertEqual(SECRETS.check_gitignore(self.root),
                         [".gitignore hides infra/envs/staging/.terraform.lock.hcl, which must be committed"])


class ManifestTests(unittest.TestCase):
    def setUp(self) -> None:
        self.manifest = tomllib.loads((ROOT / SECRETS.MANIFEST).read_text())

    def entry(self, name: str) -> dict:
        return next(entry for entry in self.manifest["secret"] if entry["name"] == name)

    def problems(self) -> list[str]:
        return SECRETS.check_manifest(ROOT, self.manifest)

    def test_repository_manifest_passes(self) -> None:
        self.assertEqual(SECRETS.check_manifest(ROOT), [])

    def test_whole_step_passes_on_the_repository(self) -> None:
        self.assertEqual(SECRETS.run(ROOT), [])

    def test_dropped_login_secret_is_refused_twice(self) -> None:
        self.manifest["secret"].remove(self.entry("control-pg-cp-deletion-runner"))
        problems = self.problems()
        self.assertIn("control:cp_deletion_runner: a LOGIN role without a secret in deploy/secrets/manifest.toml",
                      problems)
        self.assertTrue(any("control-pg-cp-deletion-runner: the worker must read it" in p for p in problems))

    def test_dropped_clickhouse_user_secret_is_refused(self) -> None:
        self.manifest["secret"].remove(self.entry("clickhouse-reprocess"))
        self.assertEqual(self.problems(), ["clickhouse:reprocess: a LOGIN role without a secret in "
                                           "deploy/secrets/manifest.toml"])

    def test_worker_must_read_its_file_secrets(self) -> None:
        self.entry("clickhouse-maint")["services"] = ["api"]
        self.assertTrue(any(p.startswith("clickhouse-maint: the worker must read it") for p in self.problems()))

    def test_operator_only_secret_never_reaches_a_node(self) -> None:
        entry = self.entry("clickhouse-metrilark")
        entry["nodes"], entry["services"] = ["main"], ["api"]
        self.assertEqual(self.problems(),
                         ["clickhouse-metrilark: operator-only secret written to a node or read by a service"])

    def test_role_that_is_not_login_needs_a_pending_action(self) -> None:
        # 4-08 R1 made the last pending roles (journal replicator/monitor) LOGIN;
        # the rule is now exercised on a secret for the NOLOGIN journal_owner.
        probe = {**copy.deepcopy(self.entry("journal-guard")), "name": "journal-owner-probe", "role": "journal:journal_owner"}
        self.manifest["secret"].append(probe)
        self.assertEqual(self.problems(), ["journal-owner-probe: role journal:journal_owner is not a LOGIN role and "
                                           "no pending action is named"])
        probe["pending"] = "R-14"
        self.assertEqual(self.problems(), [])

    def test_login_role_must_not_stay_pending(self) -> None:
        self.entry("control-pg-replicator")["pending"] = "R-14"
        self.assertEqual(self.problems(), ["control-pg-replicator: role control:cp_replicator is a LOGIN role "
                                           "and must not stay pending"])

    def test_infra_logins_have_their_secrets(self) -> None:
        for name, role in (("control-pg-replicator", "control:cp_replicator"),
                           ("control-pg-monitor", "control:cp_monitor"),
                           ("journal-replicator", "journal:replicator"),
                           ("journal-monitor", "journal:monitor")):
            with self.subTest(name=name):
                manifest = copy.deepcopy(self.manifest)
                manifest["secret"] = [entry for entry in manifest["secret"] if entry["name"] != name]
                self.assertEqual(SECRETS.check_manifest(ROOT, manifest),
                                 [f"{role}: a LOGIN role without a secret in deploy/secrets/manifest.toml"])

    def test_malformed_entries_are_refused(self) -> None:
        cases = {
            "unknown field": ("auth-master", "value", "x"),
            "kind": ("auth-master", "kind", "secret"),
            "source": ("auth-master", "source", "made"),
            "nodes must be": ("auth-master", "nodes", ["third"]),
            "services must be": ("auth-master", "services", ["mystery"]),
            "hash_for": ("auth-master", "hash_for", ["api"]),
            "cluster:login": ("journal-maint", "role", "journal_maint"),
            "no ref": ("auth-master", "ref", ""),
        }
        for message, (name, field, value) in cases.items():
            with self.subTest(message=message):
                manifest = copy.deepcopy(self.manifest)
                next(entry for entry in manifest["secret"] if entry["name"] == name)[field] = value
                problems = SECRETS.check_manifest(ROOT, manifest)
                self.assertTrue(any(message in problem for problem in problems), problems)

    def test_duplicate_names_are_refused(self) -> None:
        self.manifest["secret"].append(copy.deepcopy(self.entry("auth-pepper")))
        self.assertIn("auth-pepper: listed twice", self.problems())


if __name__ == "__main__":
    unittest.main()
