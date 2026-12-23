"""Offline tests of the 4-07 S1 ClickHouse backup check and scripts (no Docker, no stand)."""
from __future__ import annotations

import json
import os
import re
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
MODULE = runpy.run_path(str(ROOT / "scripts/ci/stand_backup_checks.py"))
COMPOSE = (ROOT / "deploy/local-staging.yml").read_text()
BACKUP = ROOT / "scripts/backup"
FINGERPRINT = "a" * 64
# As `metrilark backup manifest done` writes it (4-07 S8).
MANIFEST = {"backup_id": "copy-1", "store": "ch",
            "details": {"clickhouse_migration_version": 4, "schema_fingerprint": FINGERPRINT},
            "objects": [{"key": "ch/copy-1.tar.age", "version_id": None, "size": 10, "sha256": "b" * 64}]}


def versions() -> dict[str, str]:
    script = 'source scripts/ci/versions.sh; for name in "$@"; do printf "%s=%s\\n" "$name" "${!name}"; done'
    names = ("CLICKHOUSE_BACKUP_IMAGE", "AGE_VERSION", "AGE_SHA256_linux_arm64", "AGE_SHA256_linux_amd64")
    text = subprocess.run(["bash", "-c", script, "v", *names], cwd=ROOT, capture_output=True, text=True,
                          check=True).stdout
    return dict(line.split("=", 1) for line in text.splitlines())


def service(name: str) -> str:
    return re.search(rf"^  {name}:\n(.*?)(?=^  [a-z][a-z-]+:\n|\Z)", COMPOSE.split("\nservices:\n", 1)[1],
                     re.M | re.S)[1]


class PinTests(unittest.TestCase):
    def test_build_args_are_the_pins_of_versions_sh(self) -> None:
        pins = versions()
        self.assertRegex(pins["CLICKHOUSE_BACKUP_IMAGE"], r"^altinity/clickhouse-backup:2\.8\.3@sha256:[0-9a-f]{64}$")
        for machine, arch in (("aarch64", "arm64"), ("x86_64", "amd64")):
            args = MODULE["build_args"](pins, machine)
            values = dict(value.split("=", 1) for value in args[1::2])
            self.assertEqual(values["AGE_SHA256"], pins[f"AGE_SHA256_linux_{arch}"])
            self.assertEqual(values["AGE_ARCH"], arch)
            self.assertEqual(values["CLICKHOUSE_BACKUP_IMAGE"], pins["CLICKHOUSE_BACKUP_IMAGE"])
        with self.assertRaisesRegex(RuntimeError, "architecture"):
            MODULE["build_args"](pins, "riscv64")
        for image in ("altinity/clickhouse-backup:2.8.3", "mirror.example/clickhouse-backup:2.8.3@sha256:" + "0" * 64):
            with self.subTest(image=image), self.assertRaisesRegex(RuntimeError, "official image"):
                MODULE["build_args"]({**pins, "CLICKHOUSE_BACKUP_IMAGE": image}, "aarch64")

    def test_dockerfile_has_no_unpinned_default_and_checks_the_age_sum(self) -> None:
        dockerfile = (ROOT / "deploy/local-staging/clickhouse-backup/Dockerfile").read_text()
        self.assertEqual(re.findall(r"^ARG (\S+)$", dockerfile, re.M),
                         ["CLICKHOUSE_BACKUP_IMAGE", "AGE_VERSION", "AGE_ARCH", "AGE_SHA256"])
        self.assertIn("https://github.com/FiloSottile/age/releases/download/v${AGE_VERSION}/", dockerfile)
        self.assertIn('sha256sum -c -', dockerfile)


class ComposeTests(unittest.TestCase):
    def test_sidecar_is_one_shot_locked_down_and_only_on_the_backup_network(self) -> None:
        block = service("clickhouse-backup")
        for line in ("profiles: [backup]", 'user: "101:101"', "read_only: true", "cap_drop: [ALL]",
                     'security_opt: ["no-new-privileges:true"]', "networks: [backup]",
                     "- clickhouse-data:/var/lib/clickhouse\n", "- ../scripts/backup:/opt/metrilark-backup:ro"):
            self.assertIn(line, block)
        self.assertNotIn("STAND_CH_ADMIN_PASSWORD", block)
        self.assertNotIn("environment:", block)
        flags = MODULE["SIDECAR_FLAGS"]
        for flag in ("101:101", "--read-only", "ALL", "no-new-privileges:true"):
            self.assertIn(flag, flags)

    def test_only_clickhouse_and_garage_share_the_backup_network(self) -> None:
        services = re.findall(r"^  ([a-z][a-z-]+):\n", COMPOSE.split("\nservices:\n", 1)[1], re.M)
        on_backup = [name for name in services if "backup]" in (service(name).split("networks:", 1) + [""])[1]
                     .split("\n", 1)[0]]
        self.assertEqual(on_backup, ["clickhouse", "garage", "clickhouse-backup"])


class ScriptTests(unittest.TestCase):
    def test_no_rbac_configs_and_restore_attaches_data_only(self) -> None:
        backup = (BACKUP / "ch_backup.sh").read_text()
        attach = (BACKUP / "ch_restore_attach.sh").read_text()
        code = "\n".join(line for line in (backup + attach).splitlines() if not line.lstrip().startswith("#"))
        self.assertNotRegex(code, r"--rbac|--configs|--schema")
        self.assertIn('clickhouse-backup create --tables "$DATABASE.*"', backup)
        self.assertIn('clickhouse-backup restore --data --tables "metrilark.*"', attach)
        self.assertIn("metrilark._metrilark_ch_migrations,build_tmp.*", attach)
        self.assertIn("MIN_FREE_KB", backup)
        self.assertIn('timeout "$DELETE_TIMEOUT" clickhouse-backup delete local', backup)

    def loader(self, manifest: dict[str, object], fingerprint: str, version_code: str = "") -> tuple[int, str, str]:
        """ch_restore_load.sh with stub docker, curl and metrilark; returns status, stderr, call log."""
        with tempfile.TemporaryDirectory(prefix="ch-restore-test-") as holder:
            work = Path(holder)
            secrets = work / "secrets"
            secrets.mkdir()
            (secrets / "clickhouse-password").write_text("p")
            log = work / "calls"
            stubs = {
                "docker": f'case "$*" in *ch_restore_attach*) echo "docker attach" >> {log} ;; '
                          f'*) echo "docker manifest" >> {log}; printf "%s" "$FAKE_MANIFEST" ;; esac',
                "curl": f'echo "curl" >> {log}\nprintf "%s" "$FAKE_FINGERPRINT"',
                "metrilark": f'echo "metrilark $*" >> {log}\n'
                             'if [ -n "$FAKE_VERSION_CODE" ]; then echo "$FAKE_VERSION_CODE" >&2; exit 1; fi',
            }
            for name, body in stubs.items():
                path = work / name
                path.write_text(f"#!/bin/sh\n{body}\n")
                path.chmod(0o755)
            env = {"PATH": f"{work}:/usr/bin:/bin", "FAKE_MANIFEST": json.dumps(manifest),
                   "FAKE_FINGERPRINT": fingerprint, "FAKE_VERSION_CODE": version_code}
            result = subprocess.run(
                ["bash", str(BACKUP / "ch_restore_load.sh"), "--backup-id", "copy-1", "--target", "t",
                 "--target-port", "18123", "--network", "n", "--image", "i", "--bin", str(work / "metrilark"),
                 "--secrets", str(secrets)], capture_output=True, text=True, env=env, timeout=60)
            return result.returncode, result.stderr, log.read_text() if log.exists() else ""

    def test_matching_fingerprint_attaches_then_migrates_forward(self) -> None:
        status, stderr, calls = self.loader(MANIFEST, FINGERPRINT)
        self.assertEqual(status, 0, stderr)
        lines = calls.splitlines()
        self.assertEqual(lines[1], "metrilark migrate-clickhouse --to 4")
        self.assertEqual(lines[0], "docker manifest")
        attach = lines.index("docker attach")
        self.assertLess(lines.index("curl"), attach)
        self.assertEqual(lines[-1], "metrilark migrate-clickhouse")

    def test_tampered_or_newer_manifests_stop_before_attach(self) -> None:
        cases = (
            ("fingerprint", MANIFEST, "c" * 64, "", 3),
            ("ahead", {**MANIFEST, "details": {**MANIFEST["details"], "clickhouse_migration_version": 99}}, FINGERPRINT,
             "clickhouse_migration_target_ahead", 1),
            ("other copy", {**MANIFEST, "backup_id": "copy-2"}, FINGERPRINT, "", 1),
            ("bad sha", {**MANIFEST, "objects": [{**MANIFEST["objects"][0], "sha256": "x"}]}, FINGERPRINT, "", 1),
        )
        for label, manifest, fingerprint, code, expected in cases:
            with self.subTest(label):
                status, stderr, calls = self.loader(manifest, fingerprint, code)
                self.assertEqual(status, expected, stderr)
                self.assertNotIn("docker attach", calls)
                if code:
                    self.assertIn(code, stderr)


class CheckTests(unittest.TestCase):
    def test_tampered_copy_changes_only_the_named_fields(self) -> None:
        changed = json.loads(MODULE["tampered"](json.dumps(MANIFEST), "copy-x", clickhouse_migration_version=3))
        self.assertEqual(changed, {**MANIFEST, "backup_id": "copy-x",
                                   "details": {**MANIFEST["details"], "clickhouse_migration_version": 3}})

    def test_migration_version_is_read_from_details_and_malformed_manifests_are_refused(self) -> None:
        version = MODULE["copy_migration_version"]
        self.assertEqual(version(json.dumps(MANIFEST)), 4)
        for broken in ('{"clickhouse_migration_version": 4}', "not json", '{"details": []}',
                       '{"details": {"clickhouse_migration_version": "4"}}'):
            with self.subTest(broken=broken), self.assertRaises(RuntimeError):
                version(broken)

    def test_textfile_directory_is_writable_by_the_sidecar_uid(self) -> None:
        # ch_backup.sh drops the metric silently when /run/textfile is not writable for uid 101.
        with tempfile.TemporaryDirectory() as directory:
            state = Path(directory)
            (state / "secrets").mkdir()
            (state / "secrets/clickhouse-admin").write_text("x")
            (state / "services.env").write_text(f"STAND_SECRETS_DIR={state}/secrets\nSTAND_BIN_DIR={state}/bin\n"
                                                f"STAND_PROJECT=p\n")
            stand = MODULE["Stand"](state)
            self.assertEqual(stand.directory("writer").stat().st_mode & 0o777, 0o700)
            self.assertEqual(stand.textfile().stat().st_mode & 0o777, 0o777)

    def test_masked_engine_literals_are_reported(self) -> None:
        problems = MODULE["masked_engine_problems"]({"a": "MergeTree ORDER BY x", "b": "TTL toDate(x, '[masked]')"})
        self.assertEqual(len(problems), 1)
        self.assertIn("b:", problems[0])

    def test_tables_must_match_and_not_be_empty(self) -> None:
        check = MODULE["table_problems"]
        self.assertEqual(check("x", {"t": "3\t9"}, {"t": "3\t9"}), [])
        self.assertIn("missing", " ".join(check("x", {"t": "3\t9", "u": "1\t1"}, {"t": "3\t9"})))
        self.assertIn("after restore", " ".join(check("x", {"t": "3\t9"}, {"t": "3\t8"})))
        self.assertIn("vacuous", " ".join(check("x", {"t": "0\t0"}, {"t": "0\t0"})))

    def test_ledger_holds_only_the_runner_rows(self) -> None:
        expected = {1: "a", 2: "b"}
        check = MODULE["ledger_problems"]
        self.assertEqual(check("x", [(2, "b"), (1, "a")], expected), [])
        self.assertTrue(check("x", [(1, "a"), (2, "b"), (2, "b")], expected))
        self.assertTrue(check("x", [(1, "a")], expected))

    def test_refusal_needs_the_exit_code_and_no_rows(self) -> None:
        check = MODULE["refusal_problems"]
        self.assertEqual(check("x", 3, 3, 0), [])
        self.assertEqual(check("x", 1, None, 0), [])
        self.assertTrue(check("x", 0, 3, 0))
        self.assertTrue(check("x", 1, 3, 0))
        self.assertTrue(check("x", 3, 3, 5))


if __name__ == "__main__":
    unittest.main()
