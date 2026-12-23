"""Offline tests of the local staging stand's secrets (4-14 S1): no Docker."""
from __future__ import annotations

import contextlib
import io
import os
import runpy
import stat
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
SECRETS = runpy.run_path(str(ROOT / "scripts/dev/stand_secrets.py"))
SERVICES = runpy.run_path(str(ROOT / "scripts/dev/stand_services.py"))


class ManifestTests(unittest.TestCase):
    def test_manifest_parses_and_names_every_secret_the_stand_uses(self) -> None:
        names = {entry.name for entry in SECRETS["load_manifest"]()}
        used = (set(SECRETS["CONTROL_ROLES"].values()) | set(SERVICES["COMPOSE_SECRETS"].values())
                | SERVICES["OPERATOR_SECRETS"])
        self.assertLessEqual(used, names, sorted(used - names))
        for required in ("journal-operator", "clickhouse-admin", "ingest-fingerprint", "fake-provider-signing-key",
                         "s3-access-key-id", "demo-owner-password"):
            self.assertIn(required, names)

    def test_signing_and_auth_keys_have_at_least_32_bytes(self) -> None:
        entries = {entry.name: entry for entry in SECRETS["load_manifest"]()}
        for name in ("fake-provider-signing-key", "auth-master", "auth-pepper", "auth-suppression"):
            self.assertGreaterEqual(SECRETS["expected_length"](entries[name]), 32, name)
        self.assertEqual(entries["ingest-fingerprint"].kind, "raw")
        self.assertEqual(SECRETS["expected_length"](entries["ingest-fingerprint"]), 32)

    def test_invalid_manifests_are_refused(self) -> None:
        for text in ("a-name hex 32\na-name hex 32\n", "a-name base64 32\n", "a-name hex\n",
                     "Bad_Name hex 32\n", "a-name hex 8\n", "a-name gk 16\n", "# nothing\n"):
            with self.subTest(text=text), self.assertRaises(ValueError):
                SECRETS["parse_manifest"](text)


class GenerateTests(unittest.TestCase):
    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="stand-secrets-test-")
        self.addCleanup(holder.cleanup)
        self.directory = Path(holder.name) / "secrets"
        self.entries = SECRETS["load_manifest"]()

    def generate(self) -> str:
        output = io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            self.assertEqual(SECRETS["main"](["generate", "--dir", str(self.directory)]), 0)
        return output.getvalue()

    def test_files_are_owner_only_with_manifest_lengths_and_never_printed(self) -> None:
        output = self.generate()
        self.assertEqual(stat.S_IMODE(self.directory.stat().st_mode), 0o700)
        SECRETS["verify"](self.directory, self.entries)
        for entry in self.entries:
            value = (self.directory / entry.name).read_bytes()
            self.assertEqual(stat.S_IMODE((self.directory / entry.name).stat().st_mode), 0o600)
            if entry.kind != "raw":
                self.assertNotIn(value.decode(), output, entry.name)
        self.assertRegex((self.directory / "s3-access-key-id").read_text(), r"^GK[0-9a-f]{24}$")

    def test_every_up_gets_fresh_values(self) -> None:
        self.generate()
        first = (self.directory / "clickhouse-admin").read_text()
        other = Path(self.directory.parent / "again")
        SECRETS["generate"](other, self.entries)
        self.assertNotEqual(first, (other / "clickhouse-admin").read_text())

    def test_existing_secrets_are_never_overwritten(self) -> None:
        self.generate()
        before = (self.directory / "auth-master").read_bytes()
        with contextlib.redirect_stderr(io.StringIO()) as errors:
            self.assertEqual(SECRETS["main"](["generate", "--dir", str(self.directory)]), 1)
        self.assertIn("not empty", errors.getvalue())
        self.assertEqual((self.directory / "auth-master").read_bytes(), before)

    def test_verify_refuses_extra_files_wide_modes_and_wrong_lengths(self) -> None:
        self.generate()
        extra = self.directory / "compose.env"
        extra.write_text("x")
        with self.assertRaisesRegex(RuntimeError, "extra=.*compose.env"):
            SECRETS["verify"](self.directory, self.entries)
        extra.unlink()
        os.chmod(self.directory / "auth-pepper", 0o644)
        with self.assertRaisesRegex(RuntimeError, "0600"):
            SECRETS["verify"](self.directory, self.entries)
        os.chmod(self.directory / "auth-pepper", 0o600)
        (self.directory / "auth-pepper").write_text("short")
        with self.assertRaisesRegex(RuntimeError, "length"):
            SECRETS["verify"](self.directory, self.entries)

    def test_role_passwords_reach_psql_only_through_stdin(self) -> None:
        self.generate()
        calls = []

        def run(argv, **kwargs):
            calls.append((argv, kwargs.get("input", "")))
            return type("Result", (), {"returncode": 0, "stderr": ""})()

        with patch("subprocess.run", run):
            SECRETS["apply_role_passwords"](self.directory, "abc123")
        (argv, sql), = calls
        for role, name in SECRETS["CONTROL_ROLES"].items():
            value = (self.directory / name).read_text()
            self.assertIn(f"ALTER ROLE {role} PASSWORD '{value}';", sql)
            self.assertFalse(any(value in argument for argument in argv))
        self.assertNotIn((self.directory / "clickhouse-admin").read_text(), sql)

    def test_journal_reader_sends_only_a_salted_verifier_to_the_journal_socket(self) -> None:
        self.generate()
        password = (self.directory / "journal-operator").read_text()
        with patch("subprocess.run") as run:
            run.return_value.returncode = 0
            for _ in range(2):
                SECRETS["apply_journal_password"](self.directory, "abc123")
            self.assertNotIn(password, repr(run.call_args_list))
            first, second = run.call_args_list
            self.assertNotEqual(first.kwargs["input"], second.kwargs["input"])
            self.assertIn("/var/run/postgresql", first.args[0])
            self.assertIn("metrilark_journal", first.args[0])
            self.assertNotIn("SCRAM-SHA-256", repr(first.args))
            self.assertIn("ALTER ROLE journal_operator PASSWORD 'SCRAM-SHA-256$", first.kwargs["input"])
            run.return_value.returncode = 1
            run.return_value.stderr = password
            with self.assertRaises(RuntimeError) as error:
                SECRETS["apply_journal_password"](self.directory, "abc123")
            self.assertNotIn(password, str(error.exception))
            self.assertNotIn("SCRAM-SHA-256", str(error.exception))
        self.assertNotIn(password, SECRETS["role_password_sql"](self.directory))
        (self.directory / "journal-operator").write_text("a" * 63)
        with self.assertRaisesRegex(RuntimeError, "hex"):
            SECRETS["apply_journal_password"](self.directory, "abc123")

    def test_role_passwords_refuse_non_hex_values_and_odd_containers(self) -> None:
        self.generate()
        (self.directory / "control-pg-cp-api").write_text("x'; DROP ROLE cp_api; --")
        with self.assertRaisesRegex(RuntimeError, "hex"):
            SECRETS["role_password_sql"](self.directory)
        with self.assertRaisesRegex(RuntimeError, "container"):
            SECRETS["apply_role_passwords"](self.directory, "a; rm -rf /")


if __name__ == "__main__":
    unittest.main()
