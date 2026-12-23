"""Offline tests of the stand's break-glass lever (4-10 F-2): no Docker, no stand."""
from __future__ import annotations

import contextlib
import io
import json
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
MODULE = runpy.run_path(str(ROOT / "scripts/dev/stand_breakglass.py"))
SECRETS = runpy.run_path(str(ROOT / "scripts/dev/stand_secrets.py"))
PROJECT = "metrilark-stand-0123456789ab"
TARGET = "prj_" + "0" * 25 + "1"


class Recorder:
    """Fake psql and CLI. The CLI reads its password file and echoes it, as a hostile binary could."""

    def __init__(self, cli_code: int = 0, grant_code: int = 0, labels: object = None, ports: object = None) -> None:
        self.sql_calls: list[tuple[list[str], str]] = []
        self.cli_calls: list[tuple[list[str], dict[str, str]]] = []
        self.inspect_calls: list[list[str]] = []
        self.password = ""
        self.password_file: Path | None = None
        self.cli_code, self.grant_code = cli_code, grant_code
        self.labels = {"com.docker.compose.project": PROJECT} if labels is None else labels
        self.ports = {"5432/tcp": [{"HostIp": "127.0.0.1", "HostPort": "54321"}]} if ports is None else ports

    def inspect(self, argv: list[str]) -> str:
        self.inspect_calls.append(argv)
        return json.dumps([self.labels, self.ports])

    def sql(self, argv: list[str], text: str) -> int:
        self.sql_calls.append((argv, text))
        return self.grant_code if "operator already configured" in text else 0

    def cli(self, argv: list[str], env: dict[str, str]) -> subprocess.CompletedProcess[str]:
        self.cli_calls.append((argv, dict(env)))
        self.password_file = Path(env["METRILARK__OPERATOR_DB__PASSWORD_FILE"])
        self.password = self.password_file.read_text()
        self.mode = self.password_file.stat().st_mode & 0o777
        out = f"deletion fenced: registry_seq=7\n{self.password}\n" if self.cli_code == 0 else self.password
        return subprocess.CompletedProcess(argv, self.cli_code, out, f"log {self.password}\ndeletion_run_failed\n")


def stand() -> object:
    return MODULE["LocalStand"](PROJECT, f"{PROJECT}-control-pg-1", "54321", Path("/stand/bin/metrilark"))


def run(recorder: Recorder, target: str = TARGET, ref: str = "gate-4-10", inherited: dict[str, str] | None = None) -> str:
    return MODULE["deletion_run"](stand(), target, ref, inherited or {"PATH": "/usr/bin", "METRILARK__X": "1"},
                                  SECRETS["scram_verifier"], recorder.sql, recorder.cli, recorder.inspect)


class ContainerTests(unittest.TestCase):
    def refused(self, recorder: Recorder) -> None:
        with self.assertRaises(RuntimeError):
            run(recorder)
        self.assertEqual(recorder.sql_calls, [], "no SQL before the container is proven the stand's")
        self.assertEqual(recorder.cli_calls, [])

    def test_the_container_must_carry_the_stand_compose_label(self) -> None:
        self.refused(Recorder(labels={"com.docker.compose.project": "metrilark-dev"}))
        self.refused(Recorder(labels={}))

    def test_5432_must_be_published_on_the_stand_port_of_loopback_only(self) -> None:
        self.refused(Recorder(ports={"5432/tcp": [{"HostIp": "0.0.0.0", "HostPort": "54321"}]}))
        self.refused(Recorder(ports={"5432/tcp": [{"HostIp": "127.0.0.1", "HostPort": "5432"}]}))
        self.refused(Recorder(ports={"5432/tcp": [{"HostIp": "127.0.0.1", "HostPort": "54321"},
                                                  {"HostIp": "::", "HostPort": "54321"}]}))
        self.refused(Recorder(ports={}))

    def test_docker_talks_to_the_local_default_context_only(self) -> None:
        recorder = Recorder()
        run(recorder)
        for argv in [recorder.inspect_calls[0]] + [argv for argv, _ in recorder.sql_calls]:
            self.assertEqual(argv[:3], ["docker", "--context", "default"])
        env = MODULE["docker_env"]({"PATH": "/usr/bin", "DOCKER_HOST": "tcp://db.example:2375",
                                    "DOCKER_CONTEXT": "remote", "DOCKER_CONFIG": "/tmp/x"})
        self.assertEqual(env, {"PATH": "/usr/bin"})


class SecretTests(unittest.TestCase):
    def test_the_password_stays_out_of_argv_output_and_the_state(self) -> None:
        recorder = Recorder()
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            line = run(recorder)
        self.assertEqual(line, "deletion fenced: registry_seq=7")
        self.assertRegex(recorder.password, r"^[0-9a-f]{64}$")
        everything = [line, stdout.getvalue(), stderr.getvalue()]
        everything += [" ".join(argv) for argv, _ in recorder.sql_calls + recorder.cli_calls]
        everything += [text for _, text in recorder.sql_calls]  # psql gets the verifier only
        for text in everything:
            self.assertNotIn(recorder.password, text)
        self.assertEqual(recorder.mode, 0o600)
        self.assertFalse(recorder.password_file.exists())
        self.assertFalse(recorder.password_file.parent.exists())
        self.assertIn("PASSWORD NULL", recorder.sql_calls[-1][1])

    def test_the_cli_gets_only_the_operator_settings(self) -> None:
        recorder = Recorder()
        run(recorder)
        argv, env = recorder.cli_calls[0]
        self.assertEqual(argv[1:6], ["deletion", "run", "--now", "--skip-grace", "--project"])
        self.assertEqual(argv[6], "00000000-0000-0000-0000-000000000001")
        self.assertEqual(env["METRILARK__OPERATOR_DB__HOST"], "127.0.0.1")
        self.assertNotIn("METRILARK__X", env)

    def test_a_failed_cli_still_revokes_and_hides_the_password(self) -> None:
        recorder = Recorder(cli_code=1)
        with self.assertRaises(RuntimeError) as raised:
            run(recorder)
        self.assertNotIn(recorder.password, str(raised.exception))
        self.assertIn("deletion_run_failed", str(raised.exception))
        self.assertIn("PASSWORD NULL", recorder.sql_calls[-1][1])
        self.assertFalse(recorder.password_file.exists())

    def test_a_role_that_already_has_a_password_is_left_alone(self) -> None:
        recorder = Recorder(grant_code=3)
        with self.assertRaisesRegex(RuntimeError, "already set"):
            run(recorder)
        self.assertEqual(recorder.cli_calls, [])
        self.assertEqual(len(recorder.sql_calls), 1)


class RefusalTests(unittest.TestCase):
    def test_bad_targets_and_references(self) -> None:
        for target in ("usr_" + "0" * 26, "prj_8" + "0" * 25, "prj_short", "../etc"):
            with self.subTest(target=target), self.assertRaises(RuntimeError):
                run(Recorder(), target=target)
        for ref in ("", "a b", "x" * 65, "$(id)"):
            with self.subTest(ref=ref), self.assertRaises(RuntimeError):
                run(Recorder(), ref=ref)

    def test_only_this_stand_is_accepted(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            live = root / "live"
            live.mkdir()
            cli = root / "bin" / "metrilark"
            cli.parent.mkdir()
            cli.write_text("#!/bin/sh\n")
            cli.chmod(0o700)
            state = {"METRILARK_LIVE_SERVICES_FILE": str(root / "services.env"),
                     "METRILARK_LIVE_PG_CONTAINER": f"{PROJECT}-control-pg-1"}
            services = {"STAND_PROJECT": PROJECT, "STAND_CONTROL_PG_PORT": "54321", "STAND_BIN_DIR": str(cli.parent)}
            local = MODULE["local_stand"]
            self.assertEqual(local(state, services, live).port, "54321")
            refusals = [
                ({**state, "METRILARK_LIVE_SERVICES_FILE": ""}, services),
                ({**state, "METRILARK_LIVE_SERVICES_FILE": "/elsewhere/services.env"}, services),
                ({**state, "METRILARK_LIVE_PG_CONTAINER": "metrilark-dev_control-pg-1"}, services),
                (state, {**services, "STAND_PROJECT": "metrilark-dev"}),
                (state, {**services, "STAND_CONTROL_PG_PORT": "db.example:5432"}),
                (state, {**services, "STAND_BIN_DIR": str(root / "missing")}),
            ]
            # Project and container agree, but the project is not a stand's.
            for project in ("metrilark-dev", f"{PROJECT}-x", "metrilark-stand-0123456789ab0"):
                refusals.append(({**state, "METRILARK_LIVE_PG_CONTAINER": f"{project}-control-pg-1"},
                                 {**services, "STAND_PROJECT": project}))
            for bad_state, bad_services in refusals:
                with self.subTest(state=bad_state, services=bad_services), self.assertRaises(RuntimeError):
                    local(bad_state, bad_services, live)


if __name__ == "__main__":
    unittest.main()
