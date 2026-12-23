"""Safety regression tests: no Docker daemon or application processes are used."""
from __future__ import annotations

import argparse
import contextlib
import errno
import io
import json
import os
import runpy
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[3]
MODULE = runpy.run_path(str(ROOT / "scripts/dev/live_stack.py"))
GLOBALS = MODULE["down"].__globals__
PROCESSES = MODULE["PROCESSES"].__dict__
STACK = "a" * 24


@contextlib.contextmanager
def patch_stack(**values: object):
    """Replace a name in both live_stack.py and stack_processes.py, wherever the stack looks it up."""
    with patch.dict(GLOBALS, values), patch.dict(PROCESSES, values):
        yield


class LiveStackTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="metrilark-live-test-")
        self.addCleanup(self.directory.cleanup)
        self.state = Path(self.directory.name) / "stack.env"
        self.globals = patch_stack(STATE=self.state, LOGS=Path(self.directory.name) / "logs", USED_PORTS=set())
        self.globals.__enter__()
        self.addCleanup(self.globals.__exit__, None, None, None)
        self.output = contextlib.redirect_stdout(io.StringIO())
        self.output.__enter__()
        self.addCleanup(self.output.__exit__, None, None, None)

    def test_free_ports_are_distinct_and_skip_reserved(self) -> None:
        candidate = Mock()
        candidate.__enter__ = Mock(return_value=candidate)
        candidate.__exit__ = Mock(return_value=False)
        candidate.getsockname.side_effect = [("127.0.0.1", port) for port in (25432, 5432, 28080, 51000, 51000, 51001)]
        with patch.object(socket, "socket", return_value=candidate):
            self.assertEqual(PROCESSES["free_port"](), 51000)
            self.assertEqual(PROCESSES["free_port"](), 51001)

    def test_real_free_port_does_not_reuse_occupied_socket(self) -> None:
        with socket.socket() as occupied:
            occupied.bind(("127.0.0.1", 0))
            port = PROCESSES["free_port"]()
            self.assertNotEqual(port, occupied.getsockname()[1])
            self.assertNotIn(port, PROCESSES["RESERVED_PORTS"])

    def test_docker_mapping_is_explicit_loopback(self) -> None:
        with patch_stack(free_port=lambda: 51001):
            self.assertEqual(PROCESSES["mapping"](5432), "127.0.0.1::5432")

    def test_empty_missing_and_corrupt_down_never_touch_resources(self) -> None:
        for body in (None, "", "junk", "METRILARK_LIVE_STACK=''\n", "METRILARK_LIVE_STACK=foreign\n", "METRILARK_LIVE_STACK='unterminated\n"):
            with self.subTest(body=body):
                self.state.parent.mkdir(exist_ok=True)
                self.state.unlink(missing_ok=True)
                if body is not None:
                    self.state.write_text(body)
                with patch_stack(docker=Mock(), stop_process=Mock()), contextlib.redirect_stderr(io.StringIO()):
                    if body:
                        with self.assertRaises(RuntimeError):
                            MODULE["down"]()
                    else:
                        MODULE["down"]()
                    GLOBALS["docker"].assert_not_called()
                    # Empty state has no process records either.
                    self.assertTrue(all(call.args == (0, "", "") for call in GLOBALS["stop_process"].call_args_list))
                if body:
                    self.assertEqual(self.state.read_text(), body)

    def test_failed_down_keeps_host_and_owned_container_logs_before_removal(self) -> None:
        PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK})
        (self.state.parent / ".metrilark-live-owned").write_text(STACK)
        logs = GLOBALS["LOGS"]
        logs.mkdir()
        (logs / "api.log").write_text("API failure")
        (logs / "web.log").write_text("Next failure")
        calls = []

        def docker(*args, **kwargs):
            calls.append(args)
            if args[0] == "ps":
                return "own-pg own-caddy"
            if args[0] == "logs":
                return "diagnostics " + args[1]
            if args[0] == "rm":
                self.assertEqual(len(list(logs.glob("container-*.log"))), 2)
            return ""

        with patch_stack(docker=docker):
            MODULE["down"](keep_logs=True)
            MODULE["down"]()
        self.assertEqual((logs / "api.log").read_text(), "API failure")
        self.assertEqual((logs / "web.log").read_text(), "Next failure")
        self.assertEqual([call for call in calls if call[0] == "logs"], [("logs", "own-pg"), ("logs", "own-caddy")])
        self.assertFalse(self.state.exists())

    def test_down_cli_corrupt_or_inaccessible_state_fails_without_resource_calls(self) -> None:
        for inaccessible in (False, True):
            with self.subTest(inaccessible=inaccessible):
                self.state.write_text("broken")
                with contextlib.ExitStack() as patches:
                    if inaccessible:
                        patches.enter_context(patch.object(Path, "read_text", side_effect=PermissionError("denied")))
                    patches.enter_context(patch.object(sys, "argv", ["live_stack.py", "down", "--state-dir", str(self.state.parent)]))
                    patches.enter_context(patch.object(signal, "signal"))
                    patches.enter_context(patch_stack(docker=Mock(), stop_process=Mock()))
                    patches.enter_context(contextlib.redirect_stderr(io.StringIO()))
                    with self.assertRaises(SystemExit) as error:
                        MODULE["main"]()
                    self.assertEqual(error.exception.code, 1)
                    GLOBALS["docker"].assert_not_called()
                    GLOBALS["stop_process"].assert_not_called()
                self.assertEqual(self.state.read_text(), "broken")

    def test_container_recreates_forbidden_actual_allocation(self) -> None:
        docker = Mock(side_effect=["id", "127.0.0.1:5432", "", "id", "127.0.0.1:51002"])
        with patch_stack(docker=docker):
            name = MODULE["run_container"](STACK, "pg", "-p", PROCESSES["mapping"](5432), "image")
        self.assertEqual(name, f"metrilark-live-{STACK}-pg")
        self.assertEqual([call.args[0] for call in docker.call_args_list], ["run", "port", "rm", "run", "port"])
        self.assertEqual(docker.call_args_list[2].args, ("rm", "-f", "-v", name))
        self.assertIn(51002, GLOBALS["USED_PORTS"])

    def test_api_and_web_retry_only_new_bind_failures_up_to_three_launches(self) -> None:
        frontend = self.state.parent / "frontend"
        server = frontend / ".next/standalone/frontend/server.js"
        server.parent.mkdir(parents=True)
        server.touch()
        args = argparse.Namespace(frontend=str(frontend))
        for role in ("API", "WEB"):
            for errors, succeeds, count in ((["Address already in use", "EADDRINUSE"], True, 3), (["Address already in use"] * 3, False, 3), (["configuration invalid"], False, 1)):
                with self.subTest(role=role, errors=errors):
                    logs = GLOBALS["LOGS"]
                    logs.mkdir(exist_ok=True)
                    # A prior bind failure must not turn a later unrelated exit into a retry.
                    (logs / ("api.log" if role == "API" else "web.log")).write_text("old EADDRINUSE\n")
                    launched = []
                    children = []

                    def spawn(command, env, cwd, log):
                        launched.append(env.copy())
                        child = Mock(pid=1200 + len(launched))
                        child.poll.return_value = 1 if len(launched) <= len(errors) else None
                        children.append(child)
                        with log.open("a") as sink:
                            sink.write(errors[len(launched) - 1] if len(launched) <= len(errors) else (json.dumps({"message": "listening", "listener": "public", "local_addr": f"127.0.0.1:{env['public']}"}) if role == "API" else "Ready in 1ms"))
                        return child

                    with patch_stack(spawn=spawn, process_start=lambda _: "started", is_ours=lambda *_: True, free_port=Mock(side_effect=range(51001, 51020)), api_env=lambda state, origin, public, ops: {"public": public, "ops": ops}, http_status=lambda *_: 200), patch.object(subprocess, "run"):
                        launch = lambda: MODULE["start_api"](ROOT / "target/debug/api", ROOT, {"METRILARK_LIVE_BASE_URL": "https://app.test:51000"}) if role == "API" else MODULE["start_web"](args, {"METRILARK_LIVE_HTTPS_PORT": "51000"})
                        if succeeds:
                            state = launch()
                            self.assertEqual(int(state[f"METRILARK_LIVE_{role}_PORT"]), 51005 if role == "API" else 51003)
                            if role == "API":
                                self.assertEqual(state["METRILARK_LIVE_API_OPS_PORT"], "51006")
                        else:
                            with self.assertRaises(RuntimeError):
                                launch()
                    self.assertEqual(len(launched), count)
                    ports = [entry["public"] if role == "API" else entry["PORT"] for entry in launched]
                    self.assertEqual(len(set(ports)), count)
                    for child in children:
                        child.terminate.assert_not_called()

    def test_caddy_reserves_actual_port_before_origin_and_runs_real_configuration(self) -> None:
        calls = []
        def docker(*args, **kwargs):
            calls.append(args)
            return "127.0.0.1:51000" if args[0] == "port" else "id"
        with patch_stack(docker=docker, via_caddy=lambda *_: (401, b"")):
            state = MODULE["prepare_caddy"](ROOT, STACK, {"METRILARK_LIVE_STACK": STACK, "METRILARK_LIVE_APP_HOST": MODULE["APP_HOST"]})
            self.assertEqual(state["METRILARK_LIVE_BASE_URL"], "https://app.metrilark.localhost:51000")
            self.assertEqual(state["METRILARK_LIVE_HTTPS_PORT"], "51000")
            state = {**state, "METRILARK_LIVE_API_PORT": "51001", "METRILARK_LIVE_API_OPS_PORT": "51002", "METRILARK_LIVE_WEB_PORT": "51003",
                     "METRILARK_LIVE_FAKE_PROVIDER_PORT": "51004"}
            MODULE["start_caddy"](ROOT, STACK, state)
        self.assertEqual(sum(call[0] == "run" for call in calls), 1)
        self.assertIn("127.0.0.1::443", calls[0])
        self.assertTrue(any("config/caddy/Caddyfile:/etc/caddy/Caddyfile:ro" in value for value in calls[0]))
        # 4-04 S15 B1: the repository Caddyfile under the stand's wrapper with the fake page.
        self.assertTrue(any("deploy/local-staging/stand.Caddyfile:/etc/caddy/stand.Caddyfile:ro" in value for value in calls[0]))
        self.assertIn("exec caddy run --config /etc/caddy/stand.Caddyfile", calls[0][-1])
        release = next(call for call in calls if call[0] == "exec")
        self.assertIn("export METRILARK_HTTPS_PORT_SUFFIX=:51000", release)
        self.assertIn("export METRILARK_API_UPSTREAM=host.docker.internal:51001", release)
        self.assertIn("export METRILARK_FAKE_PROVIDER_UPSTREAM=host.docker.internal:51004", release)

    def test_up_failure_saves_owned_container_logs_before_cleanup(self) -> None:
        args = argparse.Namespace(repo=str(ROOT), frontend=str(ROOT / "frontend"), no_build=True)
        events = []
        def docker(*args, **kwargs):
            events.append(args[0])
            if args[0] == "ps":
                return "owned-pg"
            if args[0] == "logs":
                return "postgres startup failed"
            if args[0] == "rm":
                self.assertEqual((GLOBALS["LOGS"] / "container-owned-pg.log").read_text(), "postgres startup failed")
            return ""
        with patch_stack(docker=docker, start_postgres=Mock(side_effect=RuntimeError("fixture failed"))), contextlib.redirect_stderr(io.StringIO()) as output:
            with self.assertRaisesRegex(RuntimeError, "fixture failed"):
                MODULE["up"](args)
            MODULE["down"]()
        self.assertEqual(events, ["ps", "logs", "rm"])
        self.assertIn(str(GLOBALS["LOGS"]), output.getvalue())
        self.assertTrue((GLOBALS["LOGS"] / "container-owned-pg.log").exists())

    def test_container_log_capture_saves_both_stdout_and_stderr(self) -> None:
        result = Mock(returncode=0, stdout="container stdout\n", stderr="container stderr\n")
        with patch.object(subprocess, "run", return_value=result):
            GLOBALS["LOGS"].mkdir()
            MODULE["save_container_logs"](["owned"])
        self.assertEqual((GLOBALS["LOGS"] / "container-owned.log").read_text(), "container stdout\ncontainer stderr")

    def test_log_capture_failure_does_not_skip_other_logs_or_remove(self) -> None:
        PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK})
        (self.state.parent / ".metrilark-live-owned").write_text(STACK)
        events = []
        def docker(*args, **kwargs):
            events.append(args)
            if args[0] == "ps":
                return "bad good"
            if args == ("logs", "bad"):
                raise OSError("capture unavailable")
            return "good diagnostics" if args[0] == "logs" else ""
        with patch_stack(docker=docker), contextlib.redirect_stderr(io.StringIO()) as output:
            MODULE["down"](keep_logs=True)
        self.assertEqual(events[-1], ("rm", "-f", "-v", "bad", "good"))
        self.assertEqual((GLOBALS["LOGS"] / "container-good.log").read_text(), "good diagnostics")
        self.assertIn("capture unavailable", output.getvalue())
        self.assertIn(str(GLOBALS["LOGS"]), output.getvalue().splitlines()[-1])

    def test_log_path_printed_even_when_resource_removal_fails(self) -> None:
        PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK})
        (self.state.parent / ".metrilark-live-owned").write_text(STACK)
        with patch_stack(docker=Mock(side_effect=["owned", "diagnostics", RuntimeError("rm failed")])), contextlib.redirect_stderr(io.StringIO()) as output:
            with self.assertRaisesRegex(RuntimeError, "rm failed"):
                MODULE["down"](keep_logs=True)
        self.assertIn(str(GLOBALS["LOGS"]), output.getvalue().splitlines()[-1])
        self.assertTrue(self.state.exists())

    def test_real_down_removes_containers_when_log_collection_and_reporting_fail(self) -> None:
        PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK})
        (self.state.parent / ".metrilark-live-owned").write_text(STACK)
        docker = Mock(side_effect=["owned-pg", ""])
        with patch_stack(docker=docker,
                        save_container_logs=Mock(side_effect=PermissionError("logs unavailable")),
                        print=Mock(side_effect=OSError("stderr unavailable"))):
            MODULE["down"](keep_logs=True)
        self.assertEqual(docker.call_args_list[-1].args, ("rm", "-f", "-v", "owned-pg"))
        self.assertFalse(self.state.exists())

    def test_real_down_attempts_every_log_despite_broken_diagnostic_output(self) -> None:
        PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK})
        (self.state.parent / ".metrilark-live-owned").write_text(STACK)
        docker = Mock(side_effect=["bad good", PermissionError("bad log"), "good diagnostic", ""])
        with patch_stack(docker=docker, print=Mock(side_effect=OSError("stderr unavailable"))):
            MODULE["down"](keep_logs=True)
        self.assertEqual([call.args for call in docker.call_args_list[1:]], [("logs", "bad"), ("logs", "good"), ("rm", "-f", "-v", "bad", "good")])
        self.assertEqual((GLOBALS["LOGS"] / "container-good.log").read_text(), "good diagnostic")
        self.assertFalse(self.state.exists())

    def test_real_down_resource_failure_survives_broken_diagnostic_output(self) -> None:
        PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK})
        (self.state.parent / ".metrilark-live-owned").write_text(STACK)
        docker = Mock(side_effect=["owned-pg", RuntimeError("resource removal failed")])
        with patch_stack(docker=docker,
                        save_container_logs=Mock(side_effect=PermissionError("logs unavailable")),
                        print=Mock(side_effect=OSError("stderr unavailable"))):
            with self.assertRaisesRegex(RuntimeError, "resource removal failed"):
                MODULE["down"](keep_logs=True)
        self.assertEqual(docker.call_args_list[-1].args, ("rm", "-f", "-v", "owned-pg"))
        self.assertTrue(self.state.exists())

    def test_up_failure_real_down_preserves_original_error_with_broken_diagnostics(self) -> None:
        args = argparse.Namespace(repo=str(ROOT), frontend=str(ROOT / "frontend"), no_build=True)
        docker = Mock(side_effect=["owned-pg", ""])
        with patch_stack(start_postgres=Mock(side_effect=RuntimeError("original fixture failure")),
                        docker=docker, save_container_logs=Mock(side_effect=PermissionError("logs unavailable")),
                        print=Mock(side_effect=OSError("stderr unavailable"))):
            with self.assertRaisesRegex(RuntimeError, "original fixture failure"):
                MODULE["up"](args)
        self.assertEqual(docker.call_args_list[-1].args, ("rm", "-f", "-v", "owned-pg"))
        self.assertFalse(self.state.exists())

    def test_process_exit_warning_does_not_skip_remaining_cleanup(self) -> None:
        state = {"METRILARK_LIVE_STACK": STACK}
        for role, pid in (("WEB", "1234"), ("API", "1235")):
            state = {**state, f"METRILARK_LIVE_{role}_PID": pid,
                     f"METRILARK_LIVE_{role}_MARKER": "owned", f"METRILARK_LIVE_{role}_STARTED": "start"}
        PROCESSES["write_state"](state)
        docker = Mock(side_effect=["owned-pg", ""])
        with patch_stack(docker=docker, is_ours=lambda *_: True,
                        print=Mock(side_effect=ValueError("stream closed"))), patch.object(os, "kill", side_effect=ProcessLookupError()) as kill:
            MODULE["down"]()
        self.assertEqual([call.args[0] for call in kill.call_args_list], [1234, 1235])
        self.assertEqual(docker.call_args_list[-1].args, ("rm", "-f", "-v", "owned-pg"))
        self.assertFalse(self.state.exists())

    def test_down_stops_every_recorded_role_dashboard_first_then_newest_first(self) -> None:
        for roles, expected in (((("API", "1235"), ("WEB", "1234")), [1234, 1235]),
                                ((("API", "1235"), ("WORKER", "1236"), ("WEB", "1234")), [1234, 1236, 1235])):
            with self.subTest(roles=roles):
                state = {"METRILARK_LIVE_STACK": STACK}
                for role, pid in roles:
                    state = {**state, f"METRILARK_LIVE_{role}_PID": pid,
                             f"METRILARK_LIVE_{role}_MARKER": "owned", f"METRILARK_LIVE_{role}_STARTED": "start"}
                PROCESSES["write_state"](state)
                with patch_stack(docker=Mock(return_value=""), stop_process=Mock()):
                    MODULE["down"]()
                    self.assertEqual([call.args[0] for call in GLOBALS["stop_process"].call_args_list], expected)
                self.assertFalse(self.state.exists())

    def test_main_points_process_state_at_the_same_directory(self) -> None:
        directory = self.state.parent / "configured"
        with patch.object(sys, "argv", ["live_stack.py", "up", "--repo", str(ROOT), "--frontend", str(ROOT / "frontend"), "--state-dir", str(directory)]), patch.object(signal, "signal"), patch_stack(up=Mock()):
            MODULE["main"]()
            self.assertEqual(PROCESSES["STATE"], GLOBALS["STATE"])
            self.assertEqual(PROCESSES["LOGS"], GLOBALS["LOGS"])

    def test_every_load_of_live_stack_shares_one_process_module(self) -> None:
        again = runpy.run_path(str(ROOT / "scripts/dev/live_stack.py"))
        self.assertIs(again["PROCESSES"], MODULE["PROCESSES"])
        self.assertIs(again["USED_PORTS"], PROCESSES["USED_PORTS"])

    def test_actual_rust_service_failed_retries_only_confirmed_socket_collision(self) -> None:
        for occupied, public_bound, count in ((True, False, 3), (False, False, 1), (True, True, 1)):
            with self.subTest(occupied=occupied, public_bound=public_bound):
                logs = GLOBALS["LOGS"]
                logs.mkdir(exist_ok=True)
                launched = []
                def spawn(command, env, cwd, log):
                    launched.append(env)
                    child = Mock(pid=1234)
                    child.poll.return_value = 1
                    with log.open("a") as sink:
                        if public_bound:
                            sink.write(json.dumps({"message": "listening", "listener": "public", "local_addr": f"127.0.0.1:{env['public']}"}) + "\n")
                        sink.write('{"code":"service_failed","message":"service stopped with an error"}\n')
                    return child
                with patch_stack(spawn=spawn, process_start=lambda _: "start", port_in_use=Mock(return_value=occupied), free_port=Mock(side_effect=range(51000, 51020)), api_env=lambda state, origin, public, ops: {"public": public, "ops": ops}), contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(RuntimeError):
                        MODULE["start_api"](ROOT / "api", ROOT, {"METRILARK_LIVE_BASE_URL": "https://app.test:51000"})
                self.assertEqual(len(launched), count)

    def test_port_collision_requires_address_in_use_errno(self) -> None:
        sock = Mock()
        sock.__enter__ = Mock(return_value=sock)
        sock.__exit__ = Mock(return_value=False)
        for error, expected in ((OSError(errno.EADDRINUSE, "taken"), True), (None, False)):
            sock.bind.side_effect = error
            with patch.object(socket, "socket", return_value=sock):
                self.assertEqual(PROCESSES["port_in_use"](51000), expected)
        sock.bind.side_effect = PermissionError(errno.EACCES, "denied")
        with patch.object(socket, "socket", return_value=sock), self.assertRaises(PermissionError):
            PROCESSES["port_in_use"](51000)

    def test_http_success_without_this_attempt_listening_is_not_ready(self) -> None:
        log = self.state.parent / "attempt.log"
        log.write_text('{"message":"listening","listener":"public","local_addr":"127.0.0.1:51000"}\nReady in 1ms\n')
        child = Mock(pid=1234)
        child.poll.return_value = None
        def wait_for(what, probe, timeout):
            self.assertFalse(probe())
            raise RuntimeError("not ready")
        for role in ("API", "WEB"):
            with self.subTest(role=role), patch_stack(start_process=Mock(return_value=({f"METRILARK_LIVE_{role}_STARTED": "start"}, child)), is_ours=lambda *_: True, wait_for=wait_for):
                probe = Mock(return_value=True)
                with self.assertRaisesRegex(RuntimeError, "not ready"):
                    PROCESSES["start_ready_process"](["owned"], {}, ROOT, log, {}, role, "owned", probe, 1, METRILARK_LIVE_API_PORT="51000")
                probe.assert_not_called()

    def test_fake_provider_listens_under_its_own_name_on_its_own_port(self) -> None:
        # 4-14 S4: the fake-provider's one listener is named after it, not "public".
        listening = PROCESSES["startup_listening"]
        values = {"METRILARK_LIVE_FAKE_PROVIDER_PORT": "51000"}
        own = '{"message":"listening","listener":"fake-provider","local_addr":"127.0.0.1:51000"}'
        self.assertTrue(listening("FAKE_PROVIDER", own, values))
        for line in ('{"message":"listening","listener":"public","local_addr":"127.0.0.1:51000"}',
                     '{"message":"listening","listener":"fake-provider","local_addr":"127.0.0.1:51001"}'):
            with self.subTest(line=line):
                self.assertFalse(listening("FAKE_PROVIDER", line, values))
        self.assertFalse(listening("API", own, {"METRILARK_LIVE_API_PORT": "51000"}))

    def test_container_allocation_retry_limit_and_loopback_validation(self) -> None:
        docker = Mock(side_effect=["id", "127.0.0.1:8443", "", "id", "127.0.0.1:8443", "", "id", "127.0.0.1:8443"])
        with patch_stack(docker=docker), self.assertRaisesRegex(RuntimeError, "three attempts"):
            MODULE["run_container"](STACK, "caddy", "-p", "127.0.0.1::443", "image")
        self.assertEqual(sum(call.args[0] == "run" for call in docker.call_args_list), 3)
        self.assertEqual(sum(call.args[0] == "rm" for call in docker.call_args_list), 2)
        for binding in ("0.0.0.0:51000", "127.0.0.1:51000\n[::]:51000", "127.0.0.1:99999"):
            with self.subTest(binding=binding), patch_stack(docker=Mock(return_value=binding)), self.assertRaises(RuntimeError):
                PROCESSES["published"]("owned", 443)

    def test_real_down_cli_returns_nonzero_for_corrupt_state(self) -> None:
        self.state.write_text("broken")
        result = subprocess.run([sys.executable, "-I", str(ROOT / "scripts/dev/live_stack.py"), "down", "--state-dir", str(self.state.parent)], capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 1)
        self.assertIn("refusing resource cleanup", result.stderr)
        self.assertEqual(self.state.read_text(), "broken")

    def test_container_logs_preserve_foreign_file_with_same_name(self) -> None:
        logs = GLOBALS["LOGS"]
        logs.mkdir()
        (logs / "container-owned.log").write_text("foreign")
        with patch_stack(docker=Mock(return_value="new diagnostics")):
            MODULE["save_container_logs"](["owned"])
        self.assertEqual((logs / "container-owned.log").read_text(), "foreign")
        self.assertEqual((logs / "container-owned-1.log").read_text(), "new diagnostics")

    def test_cli_keep_logs_reaches_cleanup(self) -> None:
        with patch.object(sys, "argv", ["live_stack.py", "down", "--state-dir", str(self.state.parent), "--keep-logs"]), patch.object(signal, "signal"), patch_stack(down=Mock()):
            MODULE["main"]()
            GLOBALS["down"].assert_called_once_with(keep_logs=True)

    def test_state_round_trips_shell_metacharacters_without_execution(self) -> None:
        state = {"METRILARK_LIVE_STACK": STACK, "METRILARK_LIVE_WEB_MARKER": "/path with space/$(echo unsafe);'server.js"}
        PROCESSES["write_state"](state)
        self.assertEqual(PROCESSES["read_state"](), state)
        self.assertEqual(self.state.stat().st_mode & 0o777, 0o600)
        for line in self.state.read_text().splitlines():
            self.assertEqual(len(shlex.split(line.split("=", 1)[1])), 1)

    def test_down_filters_exact_label_and_removes_only_returned_containers(self) -> None:
        PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK})
        docker = Mock(side_effect=["owned-id", ""])
        with patch_stack(docker=docker):
            MODULE["down"]()
            MODULE["down"]()
        self.assertEqual(docker.call_args_list[0].args, ("ps", "-aq", "--filter", f"label=metrilark.live.stack={STACK}"))
        self.assertEqual(docker.call_args_list[1].args, ("rm", "-f", "-v", "owned-id"))
        self.assertEqual(docker.call_count, 2)

    def test_cleanup_failure_keeps_state_for_retry(self) -> None:
        PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK})
        with patch_stack(docker=Mock(side_effect=RuntimeError("daemon unavailable"))):
            with self.assertRaisesRegex(RuntimeError, "state retained"):
                MODULE["down"]()
        self.assertTrue(self.state.exists())

    def test_next_process_title_accepts_node_and_renamed_next(self) -> None:
        marker = "/owned/frontend/server.js"
        for command in (f"node {marker}", "next-server (v16.2.0)", "next-server"):
            with self.subTest(command=command), patch_stack(process_start=lambda _: "start"), patch.object(subprocess, "run", return_value=Mock(returncode=0, stdout=command)):
                self.assertTrue(PROCESSES["is_ours"](1234, marker, "start"))

    def test_pid_reuse_and_similar_commands_are_not_owned(self) -> None:
        for command, started in (("next-server (v16.2.0)", "different"), ("next-server-foreign", "start"), ("node /foreign/server.js", "start"), ("sh -c /owned/api", "start")):
            with self.subTest(command=command, started=started), patch_stack(process_start=lambda _: "start"), patch.object(subprocess, "run", return_value=Mock(returncode=0, stdout=command)):
                self.assertFalse(PROCESSES["is_ours"](1234, "/owned/server.js", started))
        self.assertFalse(PROCESSES["is_ours"](1, "", ""))

    def test_stop_never_signals_unverified_pid(self) -> None:
        with patch_stack(is_ours=lambda *_: False), patch.object(os, "kill") as kill:
            PROCESSES["stop_process"](1234, "/owned/api", "start")
            kill.assert_not_called()

    def test_up_failure_always_calls_down(self) -> None:
        args = argparse.Namespace(repo=str(ROOT), frontend=str(ROOT / "frontend"), no_build=True)
        with patch_stack(start_postgres=Mock(side_effect=RuntimeError("fixture failed")), down=Mock()), contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaisesRegex(RuntimeError, "fixture failed"):
                MODULE["up"](args)
            GLOBALS["down"].assert_called_once_with(keep_logs=True)

    def test_up_failure_cleans_up_when_host_log_cannot_be_read(self) -> None:
        args = argparse.Namespace(repo=str(ROOT), frontend=str(ROOT / "frontend"), no_build=True)

        def fail_fixture(*_):
            GLOBALS["LOGS"].mkdir()
            (GLOBALS["LOGS"] / "api.log").write_text("diagnostic")
            raise RuntimeError("original fixture failure")

        with patch_stack(start_postgres=fail_fixture,
                        tail=Mock(side_effect=PermissionError("log unreadable")), down=Mock()), contextlib.redirect_stderr(io.StringIO()) as output:
            with self.assertRaisesRegex(RuntimeError, "original fixture failure"):
                MODULE["up"](args)
            GLOBALS["down"].assert_called_once_with(keep_logs=True)
        self.assertIn("log unreadable", output.getvalue())

    def test_up_failure_cleans_up_even_when_diagnostic_printing_fails(self) -> None:
        args = argparse.Namespace(repo=str(ROOT), frontend=str(ROOT / "frontend"), no_build=True)
        with patch_stack(start_postgres=Mock(side_effect=RuntimeError("original fixture failure")),
                        print=Mock(side_effect=OSError("stderr unavailable")), down=Mock()):
            with self.assertRaisesRegex(RuntimeError, "original fixture failure"):
                MODULE["up"](args)
            GLOBALS["down"].assert_called_once_with(keep_logs=True)

    def test_up_failure_surfaces_cleanup_failure_despite_diagnostic_failure(self) -> None:
        args = argparse.Namespace(repo=str(ROOT), frontend=str(ROOT / "frontend"), no_build=True)
        with patch_stack(start_postgres=Mock(side_effect=RuntimeError("original fixture failure")),
                        print=Mock(side_effect=OSError("stderr unavailable")),
                        down=Mock(side_effect=RuntimeError("resource cleanup failed"))):
            with self.assertRaisesRegex(RuntimeError, "resource cleanup failed"):
                MODULE["up"](args)
            GLOBALS["down"].assert_called_once_with(keep_logs=True)

    def test_interrupt_during_up_cleans_partial_stack(self) -> None:
        args = argparse.Namespace(repo=str(ROOT), frontend=str(ROOT / "frontend"), no_build=True)
        with patch_stack(start_postgres=Mock(side_effect=lambda *_: MODULE["interrupted"](signal.SIGTERM, None)), down=Mock()), contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit) as error:
                MODULE["up"](args)
            self.assertEqual(error.exception.code, 143)
            GLOBALS["down"].assert_called_once_with(keep_logs=True)

    def test_up_refuses_preexisting_state_even_if_empty(self) -> None:
        self.state.write_text("")
        with patch_stack(down=Mock()):
            with self.assertRaisesRegex(RuntimeError, "exists"):
                MODULE["up"](argparse.Namespace())
            GLOBALS["down"].assert_not_called()

    def test_down_preserves_unowned_empty_directory(self) -> None:
        MODULE["down"]()
        self.assertTrue(self.state.parent.is_dir())

    def test_down_cleans_owned_files_and_preserves_foreign_files(self) -> None:
        for foreign in (False, True):
            with self.subTest(foreign=foreign):
                self.state.parent.mkdir(exist_ok=True)
                PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK})
                marker = self.state.parent / ".metrilark-live-owned"
                marker.write_text(STACK)
                logs = GLOBALS["LOGS"]
                logs.mkdir()
                (logs / "api.log").write_text("owned")
                (logs / "web.log").write_text("owned")
                if foreign:
                    (self.state.parent / "foreign.txt").write_text("keep")
                with patch_stack(docker=Mock(return_value="")), contextlib.redirect_stderr(io.StringIO()):
                    MODULE["down"]()
                self.assertFalse(logs.exists())
                if foreign:
                    self.assertEqual((self.state.parent / "foreign.txt").read_text(), "keep")
                else:
                    self.assertFalse(self.state.parent.exists())

    def test_spawned_child_is_stopped_when_state_write_fails(self) -> None:
        child = Mock(pid=1234)
        child.poll.return_value = None
        with patch_stack(spawn=Mock(return_value=child), process_start=lambda _: "start", remember=Mock(side_effect=OSError("disk full"))):
            with self.assertRaisesRegex(OSError, "disk full"):
                PROCESSES["start_process"](["node", "/owned/server.js"], {}, ROOT, self.state, {}, "WEB", "/owned/server.js")
        child.terminate.assert_called_once()
        child.wait.assert_called_once_with(timeout=12)

    def test_spawned_child_is_stopped_when_start_identity_is_unavailable(self) -> None:
        child = Mock(pid=1234)
        child.poll.return_value = None
        with patch_stack(spawn=Mock(return_value=child), process_start=lambda _: ""):
            with self.assertRaisesRegex(RuntimeError, "Cannot verify start identity"):
                PROCESSES["start_process"](["node", "/owned/server.js"], {}, ROOT, self.state, {}, "WEB", "/owned/server.js")
        child.terminate.assert_called_once()

    def test_up_refuses_foreign_marker(self) -> None:
        marker = self.state.parent / ".metrilark-live-owned"
        marker.write_text("foreign")
        with self.assertRaisesRegex(RuntimeError, "marker already exists"):
            MODULE["up"](argparse.Namespace(repo=str(ROOT)))
        self.assertEqual(marker.read_text(), "foreign")

    def test_invalid_pid_records_fail_closed(self) -> None:
        for pid in ("-1", "0", "x", "9" * 5000):
            with self.subTest(pid=pid[:10]):
                self.assertEqual(PROCESSES["recorded_process"]({"METRILARK_LIVE_WEB_PID": pid}, "WEB")[0], 0)

    def test_main_default_directory_is_unique_and_explicit_env_is_used(self) -> None:
        for configured in (False, True):
            with self.subTest(configured=configured):
                directory = self.state.parent / ("explicit" if configured else "auto")
                environment = {key: value for key, value in os.environ.items() if key != "METRILARK_LIVE_STATE_DIR"}
                if configured:
                    environment["METRILARK_LIVE_STATE_DIR"] = str(directory)
                with patch.dict(os.environ, environment, clear=True), patch.object(sys, "argv", ["live_stack.py", "up", "--repo", str(ROOT), "--frontend", str(ROOT / "frontend"), "--no-build"]), patch.object(tempfile, "mkdtemp", return_value=str(directory)) as create, patch.object(signal, "signal"), patch_stack(up=Mock()):
                    MODULE["main"]()
                    self.assertEqual(GLOBALS["STATE"].resolve(), (directory / "stack.env").resolve())
                    self.assertTrue(directory.is_dir())
                    self.assertEqual(create.call_count, 0 if configured else 1)
                    if not configured:
                        create.assert_called_once_with(prefix="metrilark-live-")

    def test_main_down_does_not_recreate_removed_directory(self) -> None:
        directory = self.state.parent / "already-removed"
        with patch.object(sys, "argv", ["live_stack.py", "down", "--state-dir", str(directory)]), patch.object(signal, "signal"):
            MODULE["main"]()
        self.assertFalse(directory.exists())


class LiveFakeProviderTests(unittest.TestCase):
    """4-04 S15: the light stack's fake provider, its key and the B3 lever."""

    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="metrilark-live-fake-test-")
        self.addCleanup(self.directory.cleanup)
        root = Path(self.directory.name)
        self.state = root / "stack.env"
        self.globals = patch_stack(STATE=self.state, LOGS=root / "logs", USED_PORTS=set())
        self.globals.__enter__()
        self.addCleanup(self.globals.__exit__, None, None, None)

    def test_signing_key_is_a_fresh_owner_only_file_and_reaches_processes_as_a_path(self) -> None:
        state = MODULE["write_signing_key"]({})
        key = Path(state["METRILARK_LIVE_FAKE_SIGNING_KEY_FILE"])
        self.assertEqual(key.parent, self.state.parent)
        self.assertEqual(key.stat().st_mode & 0o777, 0o600)
        value = key.read_text()
        self.assertGreaterEqual(len(value.encode()), 32)
        with self.assertRaises(FileExistsError):
            MODULE["write_signing_key"]({})  # never reuses a key left behind
        state = {**state, "METRILARK_LIVE_FAKE_PROVIDER_PORT": "51004", "METRILARK_LIVE_HTTPS_PORT": "51000"}
        billing = MODULE["billing_settings"](state)
        self.assertEqual(billing, {
            "BILLING__PROVIDERS": '["fake"]',
            "BILLING__FAKE__URL": "http://127.0.0.1:51004",
            "BILLING__FAKE__PAGE_URL": "https://fake-provider.metrilark.localhost:51000",
            "BILLING__FAKE__SIGNING_KEY__FILE": str(key),
        })
        self.assertNotIn(value, "\n".join(billing.values()))

    def test_fake_provider_gets_its_own_settings_and_webhooks_go_to_this_api(self) -> None:
        launched = []

        def start(command, env, cwd, log, state, role, marker, probe, timeout, bind_ports=(), **values):
            launched.append((command, env, role, bind_ports, values))
            return {**state, **values}

        state = {"METRILARK_LIVE_FAKE_PROVIDER_PORT": "51004", "METRILARK_LIVE_API_PORT": "51001",
                 "METRILARK_LIVE_HTTPS_PORT": "51000", "METRILARK_LIVE_FAKE_SIGNING_KEY_FILE": "/s/key"}
        with patch_stack(start_ready_process=start), patch.dict(os.environ, {"METRILARK__API__LISTEN_ADDR": "x"}):
            state = MODULE["start_fake_provider"](ROOT / "target/live-fake/debug/fake-provider", ROOT, state)
        (command, env, role, bind_ports, values), = launched
        self.assertEqual(role, "FAKE_PROVIDER")
        self.assertEqual(bind_ports, (51004,))
        self.assertEqual({key for key in env if key.startswith("METRILARK__")},
                         {"METRILARK__FAKE_PROVIDER__LISTEN", "METRILARK__FAKE_PROVIDER__WEBHOOK_URL",
                          "METRILARK__BILLING__FAKE__SIGNING_KEY__FILE"})
        self.assertEqual(env["METRILARK__FAKE_PROVIDER__WEBHOOK_URL"],
                         "http://127.0.0.1:51001/api/v1/billing/webhooks/fake")
        self.assertEqual(state["METRILARK_LIVE_FAKE_PROVIDER_PAGE_URL"], "https://fake-provider.metrilark.localhost:51000")

    def test_build_keeps_the_hooked_api_out_of_the_normal_target(self) -> None:
        with patch.object(subprocess, "run") as run:
            binary = MODULE["build_api"](ROOT)
        cli, live = (call.args[0] for call in run.call_args_list)
        self.assertEqual(cli[-4:], ["-p", "metrilark-cli", "--bin", "metrilark"])
        self.assertNotIn("CARGO_TARGET_DIR", run.call_args_list[0].kwargs["env"])
        self.assertEqual(run.call_args_list[1].kwargs["env"]["CARGO_TARGET_DIR"], str(ROOT / "target/live-fake"))
        self.assertIn("metrilark-api/test-hooks,metrilark-api/fake-providers,metrilark-testkit/fake-provider", live)
        self.assertEqual(binary, ROOT / "target/live-fake/debug/api")

    def test_unpaid_lever_decodes_organization_ids_and_refuses_anything_else(self) -> None:
        decode = MODULE["organization_uuid"]
        self.assertEqual(decode("org_01jfdc0000e00800000000r0a1"), "0193dac0-0000-7000-8000-0000000c0141")
        for wrong in ("prj_01jfdc0000e00800000000r0a1", "org_01jfdc0000e00800000000r0a", "org_81jfdc0000e00800000000r0a1",
                      "org_01jfdc0000e00800000000r0aI", "org_01jfdc0000e00800000000r0a1';--"):
            with self.subTest(wrong=wrong), self.assertRaises(RuntimeError):
                decode(wrong)
        for days in (-1, 90):
            with self.subTest(days=days), self.assertRaises(RuntimeError):
                MODULE["unpaid"]("org_01jfdc0000e00800000000r0a1", days)

    def test_unpaid_lever_writes_one_trial_in_one_transaction_as_the_superuser(self) -> None:
        PROCESSES["write_state"]({"METRILARK_LIVE_STACK": STACK, "METRILARK_LIVE_PG_CONTAINER": "metrilark-live-x-pg"})
        result = Mock(returncode=0, stdout="unpaid_since|2026-11-15 10:00:00+00\n", stderr="")
        with patch.object(subprocess, "run", return_value=result) as run, contextlib.redirect_stdout(io.StringIO()):
            MODULE["unpaid"]("org_01jfdc0000e00800000000r0a1", 2)
        command = run.call_args.args[0]
        self.assertEqual(command[:4], ["docker", "exec", "-i", "metrilark-live-x-pg"])
        self.assertIn("org=0193dac0-0000-7000-8000-0000000c0141", command)
        self.assertIn("shift=32 days", command)
        sql = run.call_args.kwargs["input"]
        self.assertTrue(sql.startswith("\\set ON_ERROR_STOP on\nBEGIN;"))
        self.assertIn("NOT EXISTS (SELECT 1 FROM public.subscription", sql)
        run.return_value = Mock(returncode=0, stdout="", stderr="")
        with patch.object(subprocess, "run", return_value=run.return_value), self.assertRaises(RuntimeError):
            MODULE["unpaid"]("org_01jfdc0000e00800000000r0a1", 2)


class LiveStepTests(unittest.TestCase):
    def test_linux_skip_is_explicit_without_tool_calls(self) -> None:
        script = f"""
source {shlex.quote(str(ROOT / 'scripts/ci/steps.sh'))}
is_linux() {{ return 0; }}
skip_because() {{ echo "$1"; return 3; }}
docker() {{ echo unexpected-docker; return 99; }}
pnpm() {{ echo unexpected-pnpm; return 99; }}
step_live_e2e
"""
        result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 3)
        self.assertIn("5-04", result.stdout)
        self.assertNotIn("unexpected-", result.stdout)

    def test_exit_trap_cleans_success_and_each_failure(self) -> None:
        # The light stack's trap (stage1 suites; live-e2e moved to the stand, 4-14 D-10).
        version = json.loads((ROOT / "frontend/package.json").read_text())["packageManager"].split("@")[1]
        for failure in ("none", "build", "up", "e2e", "cleanup"):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory(prefix="metrilark-step-test-") as directory:
                script = f"""
set -Eeuo pipefail
ROOT={shlex.quote(str(ROOT))}
CI_WORK={shlex.quote(directory)}
cd "$ROOT"
source scripts/ci/steps.sh
is_linux() {{ return 1; }}
docker() {{ return 0; }}
node() {{ return 0; }}
cargo() {{ return 0; }}
pnpm() {{
  if [[ "$1" == --version ]]; then echo {shlex.quote(version)}; return 0; fi
  if [[ "$1" == build && {failure} == build ]]; then return 17; fi
  if [[ "$1" == e2e:live && {failure} == e2e ]]; then return 23; fi
  return 0
}}
python3() {{
  if [[ "$2" == tests/stage1_gate/enumeration.py ]]; then
    if [[ {failure} == e2e ]]; then return 23; fi
    return 0
  fi
  if [[ "$2" != */live_stack.py ]]; then command python3 "$@"; return; fi
  if [[ "$3" == down ]]; then
    echo "$*" >> "$CI_WORK/events"
    [[ ! -f "$live_state/stack.env" ]] || unlink "$live_state/stack.env"
    echo keep > "$live_state/foreign.txt"
    if [[ {failure} == cleanup ]]; then return 31; fi
    return 0
  fi
  if [[ {failure} == up ]]; then return 19; fi
  echo METRILARK_LIVE_BASE_URL=https://app.test > "$live_state/stack.env"
}}
run_live_checks stage1-enumeration
"""
                result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, check=False)
                self.assertEqual(result.returncode, {"none": 0, "build": 17, "up": 19, "e2e": 23, "cleanup": 1}[failure], result.stderr)
                events = (Path(directory) / "events").read_text()
                self.assertIn(" down --state-dir ", events)
                self.assertEqual("--keep-logs" in events, failure in ("build", "up", "e2e"))
                self.assertIn("state directory retained:", result.stderr)

    def test_live_e2e_runs_on_the_stand_and_always_removes_it(self) -> None:
        for failure in ("none", "up", "e2e", "cleanup"):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory(prefix="metrilark-step-test-") as directory:
                fake = Path(directory)
                stand = fake / "scripts/dev/staging-up.sh"
                stand.parent.mkdir(parents=True)
                # `up` leaves the stack.env the step exports; `down` reports the call.
                stand.write_text(f"""#!/bin/bash
words=(); for word in "$@"; do [[ "$word" == /* ]] || words+=("$word"); done
echo "stand ${{words[*]}}" >> "$EVENTS"
if [[ "$1" == up ]]; then
  [[ {failure} != up ]] || exit 19
  mkdir -p "$5/live"; echo METRILARK_LIVE_BASE_URL=https://app.test > "$5/live/stack.env"
fi
if [[ "$1" == down && {failure} == cleanup ]]; then exit 31; fi
exit 0
""")
                stand.chmod(0o755)
                for spec in ("auth-management", "gate-context", "staging-smoke"):
                    (fake / "frontend/e2e-live").mkdir(parents=True, exist_ok=True)
                    (fake / f"frontend/e2e-live/{spec}.live.spec.ts").write_text("")
                (fake / "work").mkdir()
                script = f"""
source {shlex.quote(str(ROOT / 'scripts/ci/steps.sh'))}
ROOT={shlex.quote(str(fake))}; CI_WORK={shlex.quote(str(fake / 'work'))}; cd "$ROOT"
is_linux() {{ return 1; }}
docker() {{ return 0; }}
require_live_playwright() {{ return 0; }}
release_ci_services() {{ echo release >> "$EVENTS"; }}
pnpm() {{
  echo "pnpm $* $METRILARK_LIVE_BASE_URL" >> "$EVENTS"
  if [[ {failure} == e2e ]]; then return 23; fi
}}
python3() {{
  if [[ "$2" == scripts/ci/stand_billing.py ]]; then echo "billing $3" >> "$EVENTS"; return 0; fi
  command python3 "$@"
}}
step_live_e2e
"""
                events = fake / "events"
                result = subprocess.run(["bash", "-c", script], capture_output=True, text=True, check=False,
                                        env={**os.environ, "EVENTS": str(events)})
                self.assertEqual(result.returncode, {"none": 0, "up": 1, "e2e": 23, "cleanup": 1}[failure], result.stderr)
                calls = events.read_text().splitlines()
                self.assertEqual(calls[:2], ["release", "stand up --journal light --state-dir"])
                # Failures keep the stand's logs; a failed `down` fails the step.
                keep = " --keep-logs" if failure in ("up", "e2e") else ""
                self.assertEqual(calls[-1], f"stand down --state-dir{keep}")
                if failure != "up":
                    # Every journey spec, never a gate spec, with stack.env exported.
                    self.assertEqual(calls[2], "pnpm e2e:live auth-management.live.spec.ts staging-smoke.live.spec.ts "
                                               "--max-failures=0 https://app.test")
                    # 4-04 S15: the upgrade check runs on the same stand, after the journeys only.
                    self.assertEqual("billing --state-dir" in calls, failure in ("none", "cleanup"), calls)


if __name__ == "__main__":
    unittest.main()
