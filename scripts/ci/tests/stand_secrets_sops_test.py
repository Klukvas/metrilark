"""Offline tests of the stand's SOPS/age secrets (4-14 S5): no key, no sops, no Docker.

The committed deploy/secrets/staging-local.enc.env is checked by form only:
its names are the manifest's, every value is sops ciphertext, its only
recipient is the stand's rule in .sops.yaml, and no other rule or file of
the repository uses that recipient. init/load run against a fake sops.
"""
from __future__ import annotations

import importlib.util
import os
import re
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]


def load_module() -> ModuleType:
    name = "stand_sops_under_test"
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts/dev/stand_sops.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


SOPS = load_module()
STAND = SOPS.load_stand_secrets()
ENTRIES = STAND.load_manifest()
NAMES = [entry.name for entry in ENTRIES]
CIPHER = "ENC[AES256_GCM,data:QUJD,iv:aXY=,tag:dGFn,type:str]"
RECIPIENT_A = "age1" + "q" * 58
RECIPIENT_B = "age1pq1" + "z" * 1900


def encrypted_text(names: list[str], recipients: list[str], **extra: str) -> str:
    lines = [f"{name}={CIPHER}" for name in names]
    for index, recipient in enumerate(recipients):
        lines += [f"sops_age__list_{index}__map_enc=-----BEGIN AGE ENCRYPTED FILE-----\\nx\\n",
                  f"sops_age__list_{index}__map_recipient={recipient}"]
    lines += ["sops_lastmodified=2026-12-12T00:00:00Z", f"sops_mac={CIPHER}", "sops_version=3.13.3"]
    lines += [f"{name}={value}" for name, value in extra.items()]
    return "\n".join(lines) + "\n"


class FakeSops:
    """`sops encrypt` keeps the plaintext in memory and answers in the file's shape."""

    def __init__(self, fail: bool = False) -> None:
        self.calls: list[tuple[list[str], dict[str, str]]] = []
        self.plaintext = b""
        self.fail = fail

    def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
        env = kwargs["env"]
        assert isinstance(env, dict)
        self.calls.append((list(argv), env))
        if self.fail:
            return subprocess.CompletedProcess(argv, 128, b"", b"Error: no identity matched any of the recipients")
        if "encrypt" in argv:
            stdin = kwargs["input"]
            assert isinstance(stdin, bytes)
            self.plaintext = stdin
            config = Path(argv[argv.index("--config") + 1])
            rule = SOPS.stand_rule(SOPS.parse_config(config.read_text()))
            names = [line.split("=", 1)[0] for line in stdin.decode().splitlines()]
            return subprocess.CompletedProcess(argv, 0, encrypted_text(names, list(rule.recipients)).encode(), b"")
        return subprocess.CompletedProcess(argv, 0, self.plaintext, b"")


class CommittedFileTests(unittest.TestCase):
    def test_committed_file_passes_the_offline_check(self) -> None:
        self.assertEqual(SOPS.check(), len(ENTRIES))

    def test_stand_rule_covers_only_the_stand_file(self) -> None:
        rule = SOPS.stand_rule(SOPS.parse_config(SOPS.CONFIG.read_text()))
        pattern = re.compile(rule.path_regex)
        self.assertTrue(pattern.search("deploy/secrets/staging-local.enc.env"))
        self.assertTrue(pattern.search(str(ROOT / "deploy/secrets/staging-local.enc.env")))
        for other in ("deploy/secrets/staging.enc.env", "deploy/secrets/production.enc.env",
                      "deploy/secrets/staging-local.enc.env.bak", "deploy/local-staging/secrets.keys"):
            self.assertIsNone(pattern.search(other), other)
        self.assertRegex(rule.recipients[0], r"^age1")

    def test_stand_recipient_appears_in_no_other_tracked_file(self) -> None:
        recipient = SOPS.stand_rule(SOPS.parse_config(SOPS.CONFIG.read_text())).recipients[0]
        result = subprocess.run(["git", "-C", str(ROOT), "grep", "-l", "-F", recipient, "--", "."],
                                capture_output=True, text=True, timeout=60, check=False)
        files = set(result.stdout.split())
        self.assertLessEqual(files, {".sops.yaml", "deploy/secrets/staging-local.enc.env"}, sorted(files))

    def test_no_value_is_left_in_plaintext_by_an_unencrypted_suffix(self) -> None:
        values, metadata = SOPS.file_fields(SOPS.STAND_FILE.read_text())
        self.assertFalse([name for name in values if name.endswith(metadata.get("sops_unencrypted_suffix", "\0"))])


class CheckTextTests(unittest.TestCase):
    rule = SOPS.Rule(SOPS.STAND_PATH_REGEX, (RECIPIENT_B,))

    def refuse(self, text: str, others: tuple[str, ...] = ()) -> str:
        with self.assertRaises(ValueError) as caught:
            SOPS.check_text(text, self.rule, NAMES, others)
        return str(caught.exception)

    def test_a_well_formed_file_passes(self) -> None:
        SOPS.check_text(encrypted_text(NAMES, [RECIPIENT_B]), self.rule, NAMES, (RECIPIENT_A,))

    def test_names_must_equal_the_manifest(self) -> None:
        self.assertIn("missing", self.refuse(encrypted_text(NAMES[1:], [RECIPIENT_B])))
        self.assertIn("extra", self.refuse(encrypted_text(NAMES + ["new-secret"], [RECIPIENT_B])))
        self.assertIn("duplicate", self.refuse(encrypted_text(NAMES + NAMES[:1], [RECIPIENT_B])))

    def test_every_value_and_the_mac_are_ciphertext(self) -> None:
        text = encrypted_text(NAMES, [RECIPIENT_B]).replace(f"{NAMES[0]}={CIPHER}", f"{NAMES[0]}=00ff")
        self.assertIn(NAMES[0], self.refuse(text))
        self.assertIn("sops_mac", self.refuse(encrypted_text(NAMES, [RECIPIENT_B]).replace(f"sops_mac={CIPHER}", "")))

    def test_recipients_are_exactly_the_stand_rule_and_age_only(self) -> None:
        self.assertIn("recipients", self.refuse(encrypted_text(NAMES, [RECIPIENT_A])))
        self.assertIn("recipients", self.refuse(encrypted_text(NAMES, [RECIPIENT_B, RECIPIENT_A])))
        pgp = encrypted_text(NAMES, [RECIPIENT_B], sops_pgp__list_0__map_fp="0123456789ABCDEF")
        self.assertIn("other than age", self.refuse(pgp))

    def test_the_recipient_of_another_rule_or_file_is_refused(self) -> None:
        self.assertIn("another", self.refuse(encrypted_text(NAMES, [RECIPIENT_B]), (RECIPIENT_B,)))
        rules = (self.rule, SOPS.Rule(r"deploy/secrets/staging\.enc\.env$", (RECIPIENT_B,)))
        with tempfile.TemporaryDirectory() as holder:
            self.assertIn(RECIPIENT_B, SOPS.other_recipients(rules, Path(holder), Path(holder) / "own"))


class DotenvTests(unittest.TestCase):
    def test_fresh_values_survive_the_dotenv_round_trip(self) -> None:
        values = {entry.name: STAND.fresh_value(entry) for entry in ENTRIES}
        text = SOPS.encode_dotenv(ENTRIES, values)
        self.assertEqual(SOPS.decode_dotenv(text, ENTRIES, STAND), values)
        # Raw bytes travel as base64; every line stays one NAME=value.
        self.assertEqual(len(text.decode("ascii").splitlines()), len(ENTRIES))

    def test_decoding_refuses_what_the_manifest_does_not_allow(self) -> None:
        good = SOPS.encode_dotenv(ENTRIES, {entry.name: STAND.fresh_value(entry) for entry in ENTRIES}).decode()
        first = good.splitlines()[0]
        raw = next(line for line in good.splitlines() if line.startswith("ingest-fingerprint="))
        broken = {
            "short value": good.replace(first, first[:-2]),
            "not hex": good.replace(first, first[:-1] + "Z"),
            "not base64": good.replace(raw, "ingest-fingerprint=***"),
            "unknown name": good + "other=00\n",
            "duplicate": good + first + "\n",
            "missing": "\n".join(good.splitlines()[1:]) + "\n",
        }
        for case, text in broken.items():
            with self.subTest(case), self.assertRaises(ValueError):
                SOPS.decode_dotenv(text.encode(), ENTRIES, STAND)


class ConfigTests(unittest.TestCase):
    def test_rendered_config_parses_back_to_one_stand_rule(self) -> None:
        rules = SOPS.parse_config(SOPS.render_config(RECIPIENT_B))
        self.assertEqual(rules, (SOPS.Rule(SOPS.STAND_PATH_REGEX, (RECIPIENT_B,)),))
        self.assertEqual(SOPS.stand_rule(rules).recipients, (RECIPIENT_B,))

    def test_unsupported_configs_and_rules_are_refused(self) -> None:
        stand = f"  - path_regex: '{SOPS.STAND_PATH_REGEX}'\n"
        for text in ("creation_rules:\n", "keys:\n  - x\n", f"creation_rules:\n{stand}",
                     f"creation_rules:\n{stand}    pgp: 'ABC'\n", f"creation_rules:\n{stand}    age: 'x'\n    age: 'y'\n"):
            with self.subTest(text=text), self.assertRaises(ValueError):
                SOPS.parse_config(text)
        for rules in ((), (SOPS.Rule(SOPS.STAND_PATH_REGEX, (RECIPIENT_A, RECIPIENT_B)),),
                      (SOPS.Rule(SOPS.STAND_PATH_REGEX, ("AGE-SECRET-KEY-1X",)),)):
            with self.subTest(rules=rules), self.assertRaises(ValueError):
                SOPS.stand_rule(rules)


class InitLoadTests(unittest.TestCase):
    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="stand-sops-test-")
        self.addCleanup(holder.cleanup)
        self.work = Path(holder.name)
        self.config = self.work / ".sops.yaml"
        self.output = self.work / "deploy/secrets/staging-local.enc.env"
        self.output.parent.mkdir(parents=True)

    def test_init_feeds_plaintext_only_through_stdin_and_writes_only_ciphertext(self) -> None:
        sops = FakeSops()
        with patch.object(SOPS.subprocess, "run", sops):
            self.assertEqual(SOPS.init(RECIPIENT_B, self.config, self.output, {"PATH": "/bin"}), len(ENTRIES))
        argv, env = sops.calls[0]
        values = SOPS.decode_dotenv(sops.plaintext, ENTRIES, STAND)
        for value in values.values():
            self.assertNotIn(value.decode(errors="replace"), " ".join(argv))
        self.assertEqual(env["SOPS_DISABLE_VERSION_CHECK"], "1")
        self.assertEqual(SOPS.stand_rule(SOPS.parse_config(self.config.read_text())).recipients, (RECIPIENT_B,))
        self.assertEqual(sorted(path.name for path in self.output.parent.iterdir()), [self.output.name])
        written = self.output.read_text()
        self.assertFalse([value for value in values.values() if value.decode(errors="replace") in written])
        SOPS.check(self.config, self.output)

    def test_init_refuses_and_writes_nothing_for_a_bad_recipient_an_existing_file_or_another_rule(self) -> None:
        sops = FakeSops()
        with patch.object(SOPS.subprocess, "run", sops):
            with self.assertRaises(ValueError):
                SOPS.init("AGE-SECRET-KEY-1QQQ", self.config, self.output, {})
            self.assertFalse(self.config.exists())
            self.config.write_text(SOPS.render_config(RECIPIENT_A))
            with self.assertRaisesRegex(RuntimeError, "another recipient"):
                SOPS.init(RECIPIENT_B, self.config, self.output, {})
            self.output.write_text("kept")
            with self.assertRaisesRegex(RuntimeError, "exists"):
                SOPS.init(RECIPIENT_A, self.config, self.output, {})
        self.assertEqual(sops.calls, [])
        self.assertEqual(self.output.read_text(), "kept")

    def test_load_writes_the_generated_modes_files_from_the_decrypted_values(self) -> None:
        sops = FakeSops()
        with patch.object(SOPS.subprocess, "run", sops):
            SOPS.init(RECIPIENT_B, self.config, self.output, {})
            target = self.work / "secrets"
            self.assertEqual(SOPS.load(target, self.output, {"SOPS_AGE_KEY_FILE": "k"}), len(ENTRIES))
        self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o700)
        values = SOPS.decode_dotenv(sops.plaintext, ENTRIES, STAND)
        for entry in ENTRIES:
            path = target / entry.name
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
            self.assertEqual(path.read_bytes(), values[entry.name])
        self.assertEqual(sops.calls[-1][0][1:2], ["decrypt"])

    def test_a_failed_decryption_creates_no_secrets_directory(self) -> None:
        self.output.write_text(encrypted_text(NAMES, [RECIPIENT_B]))
        with patch.object(SOPS.subprocess, "run", FakeSops(fail=True)), \
                self.assertRaisesRegex(RuntimeError, "sops decrypt failed"):
            SOPS.load(self.work / "secrets", self.output, {})
        self.assertFalse((self.work / "secrets").exists())

    def test_owner_key_comes_only_from_the_key_file_or_dot_config(self) -> None:
        home = self.work / "home"
        base = {"HOME": str(home), "SOPS_AGE_KEY": "AGE-SECRET-KEY-1X", "SOPS_AGE_KEY_CMD": "cat",
                "SOPS_AGE_SSH_PRIVATE_KEY_FILE": "id", "PATH": "/bin"}
        with self.assertRaisesRegex(RuntimeError, "SOPS_AGE_KEY_FILE"):
            SOPS.owner_env(base)
        (home / ".config/sops/age").mkdir(parents=True)
        (home / ".config/sops/age/keys.txt").write_text("")
        env = SOPS.owner_env(base)
        self.assertEqual(env["XDG_CONFIG_HOME"], str(home / ".config"))
        for name in SOPS.OTHER_IDENTITY_VARIABLES:
            self.assertNotIn(name, env)
        self.assertEqual(SOPS.owner_env({**base, "SOPS_AGE_KEY_FILE": "/k"})["SOPS_AGE_KEY_FILE"], "/k")


class PinnedToolsTests(unittest.TestCase):
    def test_sops_and_age_are_pinned_with_a_sha256_per_platform(self) -> None:
        versions = (ROOT / "scripts/ci/versions.sh").read_text()
        self.assertEqual(SOPS.pinned_version("SOPS_VERSION"), "3.13.3")
        self.assertEqual(SOPS.pinned_version("AGE_VERSION"), "1.3.2")
        for tool in ("SOPS", "AGE"):
            for platform in ("darwin_arm64", "darwin_amd64", "linux_amd64", "linux_arm64"):
                self.assertRegex(versions, rf'(?m)^{tool}_SHA256_{platform}="[0-9a-f]{{64}}"$')
        install = (ROOT / "scripts/ci/install-tools.sh").read_text()
        self.assertIn("https://github.com/getsops/sops/releases/download/", install)
        self.assertIn("https://github.com/FiloSottile/age/releases/download/", install)
        self.assertIn("sha256 mismatch", install)


if __name__ == "__main__":
    unittest.main()
