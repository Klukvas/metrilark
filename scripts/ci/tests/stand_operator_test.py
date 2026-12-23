"""Offline tests of the stand's operator-env and the stop/start phase (4-14 S7).

No Docker and no process: stand_operator.py's file, the pure checks of
scripts/ci/stand_restart.py, and the refusals of staging-up.sh stop/start.
"""
from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, relative: str):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, ROOT / relative)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


STAND = load("metrilark_stand_services", "scripts/dev/stand_services.py")
OPERATOR = load("metrilark_stand_operator", "scripts/dev/stand_operator.py")
SECRETS = load("metrilark_stand_secrets_test_copy", "scripts/dev/stand_secrets.py")
SMOKE = load("metrilark_staging_smoke", "scripts/ci/staging_smoke.py")
RESTART = load("metrilark_stand_restart", "scripts/ci/stand_restart.py")


class FakeProcesses:
    def __init__(self) -> None:
        self.next = 42000

    def free_port(self) -> int:
        self.next += 1
        return self.next


class OperatorEnvTests(unittest.TestCase):
    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="stand-operator-test-")
        self.addCleanup(holder.cleanup)
        self.state = Path(holder.name)
        SECRETS.generate(self.state / "secrets", SECRETS.load_manifest())
        services = STAND.allocate(self.state, ROOT, "0123456789ab", FakeProcesses())
        ports = {f"STAND_{key}": str(51000 + index) for index, key in enumerate(STAND.CONTAINER_PORTS)}
        self.services = {**services, **ports}

    def test_file_is_0600_beside_secrets_and_holds_the_operator_secrets(self) -> None:
        path = OPERATOR.write(self.services, STAND)
        self.assertEqual(path, self.state / "operator.env")
        values = OPERATOR.parse(path.read_text())
        self.assertEqual(RESTART.operator_file_problems(path, self.state / "secrets", values), [])
        for secret, key in OPERATOR.SECRETS.items():
            self.assertEqual(values[f"METRILARK_OPERATOR_{key}"], (self.state / "secrets" / secret).read_text())
        self.assertEqual(values["METRILARK_OPERATOR_CLICKHOUSE_USER"], "metrilark")
        self.assertEqual(values["METRILARK_OPERATOR_CONTROL_PG_PORT"], self.services["STAND_CONTROL_PG_PORT"])
        self.assertTrue(all(key.startswith(STAND.OPERATOR_PREFIX) for key in values))
        # Written again after start, with the new ports.
        moved = {**self.services, "STAND_CLICKHOUSE_PORT": "59999"}
        values = OPERATOR.parse(OPERATOR.write(moved, STAND).read_text())
        self.assertEqual(values["METRILARK_OPERATOR_CLICKHOUSE_URL"], "http://127.0.0.1:59999")

    def test_journal_reader_keeps_the_superuser_separate_and_tracks_both_ports(self) -> None:
        for mode in ("light", "full"):
            services = {**self.services, **STAND.allocate(self.state, ROOT, "0123456789ab", FakeProcesses(),
                                                         journal=mode), "STAND_JOURNAL_STANDBY_PORT": "59123"}
            values = OPERATOR.operator_values(services, STAND)
            self.assertEqual(values["METRILARK_OPERATOR_JOURNAL_PG_USER"], "postgres")
            reader = "METRILARK_OPERATOR_JOURNAL_READER_"
            self.assertEqual(values[reader + "USER"], "journal_operator")
            self.assertEqual(values[reader + "HOST"], "127.0.0.1")
            self.assertEqual(values[reader + "DATABASE"], "metrilark_journal")
            self.assertEqual(values[reader + "PORT"], services["STAND_JOURNAL_PORT"])
            self.assertEqual(values[reader + "STANDBY_PORT"], "59123")
            self.assertNotEqual(values[reader + "PASSWORD"], values["METRILARK_OPERATOR_JOURNAL_PG_PASSWORD"])
            self.assertNotIn(values[reader + "PASSWORD"], STAND.compose_env(services, self.state / "secrets"))

    def test_pre_s16_stand_omits_reader_but_missing_new_secret_fails(self) -> None:
        (self.state / "secrets" / "journal-operator").unlink()
        legacy = {key: value for key, value in self.services.items() if key != "STAND_JOURNAL_OPERATOR_IPV4"}
        values = OPERATOR.operator_values(legacy, STAND)
        self.assertFalse(any("JOURNAL_READER_" in key for key in values))
        with self.assertRaises(FileNotFoundError):
            OPERATOR.operator_values(self.services, STAND)

    def test_compose_access_names_the_stand_journal_file_and_profile(self) -> None:
        # `exec journal-pg` needs the journal file, and the `journal` profile for the full one (S6).
        values = OPERATOR.parse(OPERATOR.write(self.services, STAND).read_text())
        self.assertEqual(values["METRILARK_OPERATOR_COMPOSE_FILE"], str(ROOT / "deploy/local-staging.yml"))
        self.assertEqual(values["METRILARK_OPERATOR_COMPOSE_JOURNAL_FILE"],
                         str(ROOT / "deploy/local-staging.journal-light.yml"))
        self.assertEqual(values["METRILARK_OPERATOR_COMPOSE_PROFILES"], "")
        full = {**self.services, "STAND_JOURNAL": "full", "STAND_OBSERVABILITY": "1"}
        values = OPERATOR.parse(OPERATOR.write(full, STAND).read_text())
        self.assertEqual(values["METRILARK_OPERATOR_COMPOSE_JOURNAL_FILE"],
                         str(ROOT / "deploy/local-staging.journal-full.yml"))
        self.assertEqual(values["METRILARK_OPERATOR_COMPOSE_PROFILES"], "observability,journal")

    def test_only_the_stand_operator_secrets_and_no_service_secret(self) -> None:
        self.assertEqual(set(OPERATOR.SECRETS), set(STAND.OPERATOR_SECRETS))
        values = OPERATOR.parse(OPERATOR.write(self.services, STAND).read_text())
        for name in {entry.name for entry in SECRETS.load_manifest()} - set(STAND.OPERATOR_SECRETS):
            value = (self.state / "secrets" / name).read_bytes()
            if len(value) >= 16 and all(32 < byte < 127 for byte in value):
                self.assertNotIn(value.decode(), values.values(), name)

    def test_loose_mode_secrets_dir_and_missing_secret_fail(self) -> None:
        path = OPERATOR.write(self.services, STAND)
        values = OPERATOR.parse(path.read_text())
        path.chmod(0o644)
        problems = RESTART.operator_file_problems(path, self.state, {})
        self.assertEqual(len(problems), 3, problems)
        self.assertTrue(all(value not in " ".join(problems) for value in values.values() if len(value) >= 32))

    def test_parse_refuses_foreign_names(self) -> None:
        for body in ("PGPASSWORD=x\n", "METRILARK_OPERATOR_A=a b\n", "METRILARK_OPERATOR_A\n"):
            with self.subTest(body=body), self.assertRaises(RuntimeError):
                OPERATOR.parse(body)


class OperatorSearchTests(unittest.TestCase):
    values = {"METRILARK_OPERATOR_JOURNAL_READER_PASSWORD": "r" * 64,
              "METRILARK_OPERATOR_CLICKHOUSE_PASSWORD": "c" * 64, "METRILARK_OPERATOR_STAND_ID": "0123456789ab",
              "METRILARK_OPERATOR_JOURNAL_PG_DATABASE": "metrilark_journal"}
    path = Path("/state/operator.env")

    def problems(self, role: str, listing: str) -> list[str]:
        return RESTART.operator_problems(role, listing, self.values, self.path, SMOKE)

    def test_clean_process_passes(self) -> None:
        self.assertEqual(self.problems("API", "api METRILARK__ENV=staging-local PATH=/bin"), [])
        self.assertEqual(self.problems("INGEST_B", "ingest METRILARK__ENV=staging-local"), [])
        # The services share non-secret facts with operator.env (found live).
        shared = "worker METRILARK__ENV=staging-local METRILARK__JOURNAL_WORKER_DB__DATABASE=metrilark_journal"
        self.assertEqual(self.problems("WORKER", shared), [])

    def test_name_value_or_file_fail_without_printing_the_value(self) -> None:
        for listing in ("api METRILARK__ENV=staging-local METRILARK_OPERATOR_STAND_ID=0123456789ab",
                        f"api METRILARK__ENV=staging-local X={'c' * 64}",
                        f"api METRILARK__ENV=staging-local X={'r' * 64}",
                        "api METRILARK__ENV=staging-local METRILARK__CLICKHOUSE__PASSWORD_FILE=/state/operator.env"):
            with self.subTest(listing=listing[:40]):
                problems = self.problems("API", listing)
                self.assertTrue(problems)
                self.assertNotIn("c" * 64, " ".join(problems))
                self.assertNotIn("r" * 64, " ".join(problems))

    def test_invisible_environment_is_vacuous(self) -> None:
        self.assertIn("vacuous", self.problems("WORKER", "worker")[0])


class PersistenceTests(unittest.TestCase):
    def test_no_pageview_before_is_vacuous_and_fewer_after_is_data_loss(self) -> None:
        self.assertEqual(RESTART.persistence_problems(1, 1), [])
        self.assertEqual(RESTART.persistence_problems(2, 3), [])
        self.assertIn("vacuous", RESTART.persistence_problems(0, 0)[0])
        self.assertIn("lost data", RESTART.persistence_problems(2, 0)[0])


class StopStartRefusalTests(unittest.TestCase):
    def run_command(self, *args: str, state: Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run([str(ROOT / "scripts/dev/staging-up.sh"), *args, "--state-dir", str(state)],
                              capture_output=True, text=True, check=False, timeout=60,
                              env={**os.environ, "METRILARK_STAND_LOCK": str(state.parent / "lock")})

    def test_stop_start_and_operator_env_refuse_a_directory_without_a_stand(self) -> None:
        with tempfile.TemporaryDirectory(prefix="staging-up-test-") as holder:
            (Path(holder) / "keep").write_text("x")
            for command in ("stop", "start", "operator-env"):
                with self.subTest(command=command):
                    result = self.run_command(command, state=Path(holder))
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("holds no stand", result.stderr)
            self.assertEqual(sorted(path.name for path in Path(holder).iterdir()), ["keep"])

    def test_unknown_replica_count_is_refused_before_anything_starts(self) -> None:
        with tempfile.TemporaryDirectory(prefix="staging-up-test-") as holder:
            state = Path(holder) / "state"
            result = self.run_command("up", "--ingest-replicas", "3", state=state)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("1 or 2", result.stderr)
            self.assertFalse(state.exists())


if __name__ == "__main__":
    unittest.main()
