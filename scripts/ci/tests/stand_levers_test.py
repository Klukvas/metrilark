"""Offline tests of the stand's levers (4-13 B1, B2, B3, B4): no Docker, no process."""
from __future__ import annotations

import contextlib
import io
import re
import runpy
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import MagicMock, Mock, patch

ROOT = Path(__file__).resolve().parents[3]
LEVERS = runpy.run_path(str(ROOT / "scripts/dev/stand_levers.py"))
SERVICES = runpy.run_path(str(ROOT / "scripts/dev/stand_services.py"))
SECRETS = runpy.run_path(str(ROOT / "scripts/dev/stand_secrets.py"))
PROJECT = "prj_01jfdc0000e00800000000r0a1"
PROJECT_UUID = "0193dac0-0000-7000-8000-0000000c0141"
STATE = {"METRILARK_LIVE_PG_CONTAINER": "metrilark-stand-x-control-pg-1"}


class FakeProcesses:
    def __init__(self) -> None:
        self.next = 41000

    def free_port(self) -> int:
        self.next += 1
        return self.next


def quiet():
    return contextlib.redirect_stdout(io.StringIO())


class HoldTests(unittest.TestCase):
    def run_lever(self, name: str, stdout: str, key: str = "label") -> Mock:
        result = Mock(returncode=0, stdout=stdout, stderr="")
        with patch.object(subprocess, "run", return_value=result) as run, quiet():
            LEVERS[name](STATE, PROJECT, key)
        return run

    def test_hold_binds_project_and_key_and_inserts_one_open_property_key_hold(self) -> None:
        run = self.run_lever("registry_hold", "held_at|2026-12-16 10:00:00+00\n", key="it's <b>")
        command = run.call_args.args[0]
        self.assertEqual(command[:4], ["docker", "exec", "-i", STATE["METRILARK_LIVE_PG_CONTAINER"]])
        self.assertIn(f"project={PROJECT_UUID}", command)
        self.assertIn("key=it's <b>", command)
        sql = run.call_args.kwargs["input"]
        self.assertTrue(sql.startswith("\\set ON_ERROR_STOP on\nBEGIN;"))
        self.assertIn("'property_key'", sql)
        self.assertIn("NOT EXISTS", sql)
        self.assertNotIn("it's", sql)

    def test_release_removes_only_open_holds_of_that_key(self) -> None:
        run = self.run_lever("registry_release", "released|7\n")
        sql = run.call_args.kwargs["input"]
        self.assertIn("DELETE FROM public.registry_hold", sql)
        self.assertIn("h.confirmed_at IS NULL AND h.voided_at IS NULL", sql)
        self.assertIn("h.key_name=:'key'", sql)

    def test_hold_and_release_fail_when_nothing_changed(self) -> None:
        for name in ("registry_hold", "registry_release"):
            with self.subTest(name=name), self.assertRaises(RuntimeError):
                self.run_lever(name, "")

    def test_wrong_project_key_or_container_never_reach_docker(self) -> None:
        cases = [
            (STATE, "org_01jfdc0000e00800000000r0a1", "label"),
            (STATE, PROJECT + "';--", "label"),
            (STATE, PROJECT, ""),
            (STATE, PROJECT, "a\nb"),
            (STATE, PROJECT, "k" * 129),
            ({"METRILARK_LIVE_PG_CONTAINER": "x; rm"}, PROJECT, "label"),
            ({}, PROJECT, "label"),
        ]
        for state, project, key in cases:
            with self.subTest(project=project, key=key, state=state), \
                    patch.object(subprocess, "run") as run, self.assertRaises(RuntimeError):
                LEVERS["registry_hold"](state, project, key)
            run.assert_not_called()


ORGANIZATION = "org_01jfdc0000e00800000000r0a1"


class EntityHoldTests(unittest.TestCase):
    def run_lever(self, name: str, kind: str, entity: str, stdout: str) -> Mock:
        result = Mock(returncode=0, stdout=stdout, stderr="")
        with patch.object(subprocess, "run", return_value=result) as run, quiet():
            LEVERS[name](STATE, kind, entity)
        return run

    def test_hold_binds_the_entity_and_inserts_one_open_hold_of_its_kind(self) -> None:
        for kind, entity in (("project", PROJECT), ("organization", ORGANIZATION)):
            with self.subTest(kind=kind):
                run = self.run_lever("entity_hold", kind, entity, "held_at|2026-12-16 10:00:00+00\n")
                command = run.call_args.args[0]
                self.assertEqual(command[:4], ["docker", "exec", "-i", STATE["METRILARK_LIVE_PG_CONTAINER"]])
                self.assertIn(f"entity={PROJECT_UUID}", command)
                sql = run.call_args.kwargs["input"]
                self.assertTrue(sql.startswith("\\set ON_ERROR_STOP on\nBEGIN;"))
                self.assertIn(f"'{kind}'", sql)
                self.assertIn("NOT EXISTS", sql)
                self.assertNotIn("key_name", sql)

    def test_release_removes_only_open_holds_of_that_entity_and_kind(self) -> None:
        for kind, entity, column in (("project", PROJECT, "h.project_id"), ("organization", ORGANIZATION, "h.organization_id")):
            with self.subTest(kind=kind):
                sql = self.run_lever("entity_release", kind, entity, "released|7\n").call_args.kwargs["input"]
                self.assertIn("DELETE FROM public.registry_hold", sql)
                self.assertIn(f"h.kind='{kind}' AND {column}=:'entity'", sql)
                self.assertIn("h.confirmed_at IS NULL AND h.voided_at IS NULL", sql)

    def test_hold_and_release_fail_when_nothing_changed(self) -> None:
        for name in ("entity_hold", "entity_release"):
            with self.subTest(name=name), self.assertRaises(RuntimeError):
                self.run_lever(name, "project", PROJECT, "")

    def test_wrong_kind_id_or_container_never_reach_docker(self) -> None:
        cases = [
            (STATE, "project", ORGANIZATION),
            (STATE, "organization", PROJECT),
            (STATE, "property_key", PROJECT),
            (STATE, "user", PROJECT),
            (STATE, "project", PROJECT + "';--"),
            ({"METRILARK_LIVE_PG_CONTAINER": "x; rm"}, "project", PROJECT),
            ({}, "organization", ORGANIZATION),
        ]
        for name in ("entity_hold", "entity_release"):
            for state, kind, entity in cases:
                with self.subTest(name=name, kind=kind, entity=entity, state=state), \
                        patch.object(subprocess, "run") as run, self.assertRaises(RuntimeError):
                    LEVERS[name](state, kind, entity)
                run.assert_not_called()


EXPORT = "exp_01jfdc0000e00800000000r0a1"


class ExportExpireTests(unittest.TestCase):
    def run_lever(self, stdout: str, state: dict[str, str] = STATE, export: str = EXPORT) -> Mock:
        result = Mock(returncode=0, stdout=stdout, stderr="")
        with patch.object(subprocess, "run", return_value=result) as run, quiet():
            LEVERS["export_expire"](state, export)
        return run

    def test_moves_only_a_ready_export_inside_its_week_one_second_into_the_past(self) -> None:
        run = self.run_lever("expires_at|2026-12-16 09:59:59+00\n")
        command = run.call_args.args[0]
        self.assertEqual(command[:4], ["docker", "exec", "-i", STATE["METRILARK_LIVE_PG_CONTAINER"]])
        self.assertIn(f"export={PROJECT_UUID}", command)
        sql = run.call_args.kwargs["input"]
        self.assertTrue(sql.startswith("\\set ON_ERROR_STOP on\nBEGIN;"))
        self.assertIn("SET expires_at=now()-interval '1 second'", sql)
        self.assertIn("e.state='ready' AND e.expires_at>now()", sql)
        self.assertNotIn("state='expired'", sql)

    def test_fails_when_no_ready_export_changed(self) -> None:
        with self.assertRaises(RuntimeError):
            self.run_lever("")

    def test_wrong_id_or_container_never_reach_docker(self) -> None:
        cases = [
            (STATE, PROJECT),
            (STATE, EXPORT + "';--"),
            ({"METRILARK_LIVE_PG_CONTAINER": "x; rm"}, EXPORT),
            ({}, EXPORT),
        ]
        for state, export in cases:
            with self.subTest(export=export, state=state), \
                    patch.object(subprocess, "run") as run, self.assertRaises(RuntimeError):
                LEVERS["export_expire"](state, export)
            run.assert_not_called()


class ExportPauseTests(unittest.TestCase):
    """B3: one detached superuser session holds both export runner slots."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="stand-levers-test-")
        self.addCleanup(holder.cleanup)
        self.log = Path(holder.name) / "logs" / "export-pause.log"

    @staticmethod
    def answers(*stdouts: str) -> list[Mock]:
        return [Mock(returncode=0, stdout=stdout, stderr="") for stdout in stdouts]

    def pause(self, *stdouts: str, finished: int | None = None, wait: float = 5.0) -> tuple[Mock, Mock, str]:
        session = Mock(stdin=MagicMock(), **{"poll.return_value": finished})
        output = io.StringIO()
        with patch.object(subprocess, "run", side_effect=self.answers(*stdouts)) as run, \
                patch.object(subprocess, "Popen", return_value=session) as popen, contextlib.redirect_stdout(output):
            LEVERS["export_pause"](STATE, self.log, wait)
        return run, popen, output.getvalue()

    def test_slot_keys_are_the_runners(self) -> None:
        source = (ROOT / "crates/storage/src/export/job.rs").read_text(encoding="utf-8")
        found = re.search(r"pub const SLOT_LOCKS: \[i64; 2\] = \[(-0x[0-9a-f_]+), (-0x[0-9a-f_]+)\];", source)
        assert found is not None
        self.assertEqual(tuple(int(key.replace("_", ""), 16) for key in found.groups()),
                         LEVERS["EXPORT_SLOT_LOCKS"])

    def test_pause_starts_one_detached_session_and_returns_once_both_slots_are_held(self) -> None:
        run, popen, output = self.pause("", "pause|4242|1\n", "pause|4242|2\n")
        command = popen.call_args.args[0]
        self.assertEqual(command[:4], ["docker", "exec", "-i", STATE["METRILARK_LIVE_PG_CONTAINER"]])
        for name, key in (("first_slot", LEVERS["EXPORT_SLOT_LOCKS"][0]), ("second_slot", LEVERS["EXPORT_SLOT_LOCKS"][1])):
            self.assertIn(f"{name}={key}", command)
        self.assertIn("application=metrilark-export-pause", command)
        self.assertTrue(popen.call_args.kwargs["start_new_session"])
        script = popen.return_value.stdin.__enter__.return_value.write.call_args.args[0]
        self.assertIn("pg_advisory_lock(:'first_slot'::bigint), pg_advisory_lock(:'second_slot'::bigint)", script)
        self.assertIn("SET application_name = :'application'", script)
        self.assertNotIn(str(LEVERS["EXPORT_SLOT_LOCKS"][0]), script)
        self.assertEqual(run.call_count, 3)
        self.assertIn("backend 4242 holds both slots", output)
        self.assertTrue(self.log.parent.is_dir())

    def test_a_second_pause_starts_nothing(self) -> None:
        _, popen, output = self.pause("pause|4242|2\n")
        popen.assert_not_called()
        self.assertIn("already paused by backend 4242", output)

    def test_a_pause_that_misses_a_slot_ends_its_session_and_fails(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "did not take both slots"):
            self.pause("", "pause|4242|1\n", "resumed|1\n", wait=0)
        with self.assertRaisesRegex(RuntimeError, "did not take both slots"):
            self.pause("", "", "resumed|0\n", finished=1)

    def test_resume_terminates_only_the_pause_sessions(self) -> None:
        for stdout, message in (("resumed|1\n", "export runner resumed"), ("resumed|0\n", "was not paused")):
            output = io.StringIO()
            with self.subTest(stdout=stdout), \
                    patch.object(subprocess, "run", side_effect=self.answers(stdout)) as run, \
                    contextlib.redirect_stdout(output):
                LEVERS["export_resume"](STATE)
            self.assertIn("application=metrilark-export-pause", run.call_args.args[0])
            sql = run.call_args.kwargs["input"]
            self.assertIn("pg_terminate_backend(a.pid)", sql)
            self.assertIn("a.application_name=:'application' AND a.datname=current_database()", sql)
            self.assertIn(message, output.getvalue())


class RegistryRunTests(unittest.TestCase):
    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="stand-levers-test-")
        self.addCleanup(holder.cleanup)
        state = Path(holder.name)
        SECRETS["generate"](state / "secrets", SECRETS["load_manifest"]())
        services = SERVICES["allocate"](state, ROOT, "0123456789ab", FakeProcesses())
        ports = {f"STAND_{key}": str(50000 + index) for index, key in enumerate(SERVICES["CONTAINER_PORTS"])}
        bin_dir = state / "bin"
        bin_dir.mkdir()
        cli = bin_dir / "metrilark"
        cli.write_text("#!/bin/sh\n")
        cli.chmod(0o700)
        self.cli = cli
        self.services = {**services, **ports, "STAND_JOURNAL_EPOCH": "1", "STAND_BIN_DIR": str(bin_dir)}
        self.stand = SimpleNamespace(read_services=lambda _path: self.services,
                                     process_env=SERVICES["process_env"],
                                     registry_run_settings=SERVICES["registry_run_settings"])
        self.state = {"METRILARK_LIVE_SERVICES_FILE": str(state / "services.env")}
        self.log = state / "logs" / "registry-run.log"

    def test_settings_are_the_workers_collector_and_clickhouse_logins_only(self) -> None:
        settings = SERVICES["registry_run_settings"](self.services)
        worker = SERVICES["worker_settings"](self.services)
        self.assertEqual({key.split("__")[0] for key in settings}, {"COLLECTOR_DB", "CLICKHOUSE_WORKER"})
        for name in ("HOST", "PORT", "USER", "DATABASE", "PASSWORD_FILE"):
            self.assertEqual(settings[f"COLLECTOR_DB__{name}"], worker[f"COLLECTOR_DB__{name}"])
        for name in ("URL", "USER", "DATABASE", "PASSWORD_FILE"):
            self.assertEqual(settings[f"CLICKHOUSE_WORKER__{name}"], worker[f"CLICKHOUSE__{name}"])

    def test_runs_the_stand_cli_with_only_those_settings_and_prints_its_summary(self) -> None:
        summary = "registry run completed: property_keys_upserted=1 event_names_upserted=1 event_names_zeroed=0 auto_denied=0"
        result = Mock(returncode=0, stdout=f'{{"level":"INFO"}}\n{summary}\n', stderr="")
        inherited = {"METRILARK__CONTROL_DB__PASSWORD": "inherited", "METRILARK_OPERATOR_PG_URL": "x", "HOME": "/h"}
        output = io.StringIO()
        with patch.object(subprocess, "run", return_value=result) as run, contextlib.redirect_stdout(output):
            LEVERS["registry_run"](self.state, self.stand, inherited, self.log)
        self.assertEqual(run.call_args.args[0], [str(self.cli), "registry", "run"])
        env = run.call_args.kwargs["env"]
        self.assertEqual(env["METRILARK__COLLECTOR_DB__USER"], "cp_collector")
        self.assertEqual(env["METRILARK__CLICKHOUSE_WORKER__USER"], "worker")
        self.assertNotIn("METRILARK__CONTROL_DB__PASSWORD", env)
        self.assertNotIn("METRILARK_OPERATOR_PG_URL", env)
        self.assertEqual(output.getvalue().strip(), summary)
        self.assertIn(summary, self.log.read_text())

    def test_fails_on_the_light_stack_a_missing_build_or_a_failed_pass(self) -> None:
        with patch.object(subprocess, "run") as run, self.assertRaises(RuntimeError):
            LEVERS["registry_run"]({}, self.stand, {}, self.log)
        run.assert_not_called()
        self.cli.chmod(0o600)
        with patch.object(subprocess, "run") as run, self.assertRaises(RuntimeError):
            LEVERS["registry_run"](self.state, self.stand, {}, self.log)
        run.assert_not_called()
        self.cli.chmod(0o700)
        failed = Mock(returncode=1, stdout="", stderr="registry_run_paused\n")
        with patch.object(subprocess, "run", return_value=failed), self.assertRaisesRegex(RuntimeError, "registry_run_paused"):
            LEVERS["registry_run"](self.state, self.stand, {}, self.log)


if __name__ == "__main__":
    unittest.main()
