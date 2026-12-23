"""Owned host processes and state of a disposable Metrilark stack.

Shared by `live_stack.py` and the profiles that reuse its mechanics. One
instance per interpreter (`live_stack.load_processes`): every caller must see
the same state file and the same port reservations.

`configure` sets the state file and the logs directory before any other call;
importing this module creates no resources. State is `stack.env` of
`METRILARK_LIVE_*` entries; a host process of role R is recorded as
`METRILARK_LIVE_<R>_PID`, `_MARKER` and `_STARTED` (start time from `ps`), and
`stop_process` signals only a PID whose start time and command still match.
"""
from __future__ import annotations

import errno
import http.client
import json
import os
import re
import shlex
import signal
import socket
import ssl
import subprocess
import sys
import time
from collections.abc import Callable
from pathlib import Path

STATE = Path()  # Set by configure.
LOGS = Path()
USED_PORTS: set[int] = set()
# docker-compose.dev.yml and scripts/ci/lib.sh, including host upstreams.
RESERVED_PORTS = frozenset({1025, 3000, 3900, 5432, 5433, 8025, 8080, 8081,
    8088, 8123, 8443, 9180, 9181, 21025, 23000, 23900, 25432, 25433,
    28025, 28080, 28081, 28088, 28123, 28443, 29180, 29181})
PROCESS_PID = re.compile(r"METRILARK_LIVE_([A-Z_]+)_PID")


def configure(state: Path, logs: Path) -> None:
    global STATE, LOGS
    STATE, LOGS = state, logs


# --- state -----------------------------------------------------------------

def read_state() -> dict[str, str]:
    try:
        body = STATE.read_text()
    except FileNotFoundError:
        return {}
    except UnicodeError as error:
        raise RuntimeError(f"Invalid state {STATE}; refusing resource cleanup: {error}") from error
    try:
        state = {}
        for line in body.splitlines():
            key, value = line.split("=", 1)
            tokens = shlex.split(value)
            if not re.fullmatch(r"METRILARK_LIVE_[A-Z_]+", key) or len(tokens) != 1 or key in state:
                raise ValueError("invalid or duplicate state entry")
            state[key] = tokens[0]
        if state and not re.fullmatch(r"[0-9a-f]{24}", state.get("METRILARK_LIVE_STACK", "")):
            raise ValueError("invalid stack identity")
        return state
    except (ValueError, UnicodeError) as error:
        raise RuntimeError(f"Invalid state {STATE}; refusing resource cleanup: {error}") from error


def write_state(state: dict[str, str]) -> None:
    body = "".join(f"{key}={shlex.quote(value)}\n" for key, value in state.items())
    temporary = STATE.with_suffix(".tmp")
    with open(temporary, "x", opener=lambda path, flags: os.open(path, flags, 0o600)) as sink:
        sink.write(body)
    temporary.replace(STATE)


def remember(state: dict[str, str], **values: str) -> dict[str, str]:
    updated = {**state, **values}
    write_state(updated)
    return updated

# --- helpers ---------------------------------------------------------------

def report(message: str, *, stderr: bool = False) -> None:
    """Diagnostic stream failures must never change resource cleanup results."""
    try:
        print(message, file=sys.stderr if stderr else sys.stdout)
    except (OSError, ValueError):
        # A broken pipe or closed stream cannot carry a fallback warning.
        pass


def free_port() -> int:
    for _ in range(200):
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = int(sock.getsockname()[1])
        if port not in RESERVED_PORTS and port not in USED_PORTS:
            USED_PORTS.add(port)
            return port
    raise RuntimeError("Could not allocate a free non-development port")


def mapping(container_port: int) -> str:
    return f"127.0.0.1::{container_port}"


def docker(*args: str, check: bool = True, combined: bool = False) -> str:
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=120)
    if check and result.returncode:
        raise RuntimeError(f"docker {' '.join(args[:2])} failed: {result.stderr.strip()}")
    return (result.stdout + result.stderr if combined else result.stdout).strip()


def published(name: str, port: int) -> int:
    bindings = docker("port", name, str(port)).splitlines()
    if len(bindings) != 1 or not re.fullmatch(r"127\.0\.0\.1:[0-9]+", bindings[0]):
        raise RuntimeError(f"Unexpected non-loopback Docker binding for {name}:{port}: {bindings}")
    allocated = int(bindings[0].rsplit(":", 1)[1])
    if not 1 <= allocated <= 65535:
        raise RuntimeError(f"Invalid Docker port for {name}:{port}: {allocated}")
    return allocated


def wait_for(what: str, probe: Callable[[], bool], timeout: float = 60) -> None:
    deadline = time.monotonic() + timeout
    last_error = "probe returned false"
    while True:
        try:
            if probe():
                return
        except (OSError, http.client.HTTPException, subprocess.SubprocessError) as error:
            last_error = str(error)
        if time.monotonic() > deadline:
            raise RuntimeError(f"{what} did not become ready in {timeout:.0f}s: {last_error}")
        time.sleep(0.3)


def http_status(port: int, path: str) -> int:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
    try:
        connection.request("GET", path)
        return connection.getresponse().status
    finally:
        connection.close()


class LoopbackTLS(http.client.HTTPSConnection):
    """HTTPS to 127.0.0.1 with SNI and Host of the app host; Python does not
    resolve `*.localhost` on macOS, browsers and curl do."""

    def connect(self) -> None:
        raw = socket.create_connection(("127.0.0.1", self.port), self.timeout)
        self.sock = self._context.wrap_socket(raw, server_hostname=self.host)  # type: ignore[attr-defined]


def via_caddy(host: str, port: int, path: str) -> tuple[int, bytes]:
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE  # Caddy's local CA; the stack is loopback-only.
    connection = LoopbackTLS(host, port, timeout=5, context=context)
    try:
        connection.request("GET", path)
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


def spawn(command: list[str], env: dict[str, str], cwd: Path, log: Path) -> subprocess.Popen[bytes]:
    LOGS.mkdir(exist_ok=True)
    with log.open("ab") as sink:
        child = subprocess.Popen(
            command, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
            stdout=sink, stderr=subprocess.STDOUT, start_new_session=True,
        )
    return child


class ProcessExited(RuntimeError):
    """The child exited before readiness, as verified by Popen.poll()."""


class BindCollision(RuntimeError):
    """A fresh startup attempt exited with an address-in-use diagnostic."""


def start_process(command: list[str], env: dict[str, str], cwd: Path, log: Path,
                  state: dict[str, str], role: str, marker: str,
                  **values: str) -> tuple[dict[str, str], subprocess.Popen[bytes]]:
    child = None
    try:
        child = spawn(command, env, cwd, log)
        started = process_start(child.pid)
        if not started:
            if child.poll() is not None:
                raise ProcessExited(f"{role} exited during start-up")
            raise RuntimeError(f"Cannot verify start identity of {role} process {child.pid}")
        prefix = f"METRILARK_LIVE_{role}_"
        updated = remember(state, **{prefix + "PID": str(child.pid), prefix + "MARKER": marker,
                                    prefix + "STARTED": started, **values})
        return updated, child
    except BaseException:
        # Even a failed state write must not leak a freshly spawned child.
        if child is not None and child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=12)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=5)
        raise


def start_ready_process(command: list[str], env: dict[str, str], cwd: Path, log: Path,
                        state: dict[str, str], role: str, marker: str,
                        probe: Callable[[], bool], timeout: float,
                        bind_ports: tuple[int, ...] = (), **values: str) -> dict[str, str]:
    offset = log.stat().st_size if log.exists() else 0
    try:
        updated, child = start_process(command, env, cwd, log, state, role, marker, **values)

        def ready() -> bool:
            if child.poll() is not None:
                raise ProcessExited(f"{role} exited during start-up")
            if not is_ours(child.pid, marker, updated[f"METRILARK_LIVE_{role}_STARTED"]):
                raise RuntimeError(f"Cannot verify identity of running {role} process")
            # A competing server can answer on a stolen port before our child
            # reports its bind error. Require this attempt's own bind evidence.
            if not startup_listening(role, log_since(log, offset), values):
                return False
            result = probe()
            if child.poll() is not None:
                raise ProcessExited(f"{role} exited during start-up")
            return result

        wait_for(role, ready, timeout=timeout)
        return updated
    except ProcessExited as error:
        fresh = log_since(log, offset)
        message = f"{error}:\n{fresh}"
        bind_error = bool(re.search(r"EADDRINUSE|address already in use", fresh, re.IGNORECASE))
        # Rust's supervisor redacts the OS error to service_failed. Confirm the
        # collision against the selected sockets, only after the child exited.
        if role == "API" and '"service_failed"' in fresh and not startup_listening(role, fresh, values):
            bind_error = any(port_in_use(port) for port in bind_ports)
        if bind_error:
            raise BindCollision(message) from error
        raise RuntimeError(message) from error


def log_since(log: Path, offset: int) -> str:
    with log.open("rb") as source:
        source.seek(offset)
        return source.read().decode(errors="replace")


# Roles whose one listener has its own name in the `listening` line.
NAMED_LISTENERS = {"FAKE_PROVIDER": "fake-provider"}


def startup_listening(role: str, fresh: str, values: dict[str, str]) -> bool:
    """This attempt's own bind evidence: the public listener of a role that
    records `_PORT` (under its own name for the fake provider), otherwise the
    ops listener (worker, salt-rotator)."""
    if role == "WEB":
        return bool(re.search(r"\bReady in\b", fresh))
    public = values.get(f"METRILARK_LIVE_{role}_PORT")
    listener, port = ("public", public) if public else ("ops", values.get(f"METRILARK_LIVE_{role}_OPS_PORT"))
    listener = NAMED_LISTENERS.get(role, listener)
    if not port:
        return False
    for line in fresh.splitlines():
        try:
            event = json.loads(line)
            fields = event.get("fields", event)
        except (ValueError, AttributeError):
            continue
        if (isinstance(fields, dict) and fields.get("message") == "listening"
                and fields.get("listener") == listener
                and fields.get("local_addr") == f"127.0.0.1:{port}"):
            return True
    return False


def port_in_use(port: int) -> bool:
    try:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", port))
    except OSError as error:
        if error.errno == errno.EADDRINUSE:
            return True
        raise
    return False


def process_start(pid: int) -> str:
    result = subprocess.run(["ps", "-p", str(pid), "-o", "lstart="], capture_output=True, text=True, check=False)
    return result.stdout.strip() if result.returncode == 0 else ""


def is_ours(pid: int, marker: str, started: str) -> bool:
    """PID reuse and Next's renamed title both need an independent start identity."""
    if pid <= 1 or not marker or not started or process_start(pid) != started:
        return False
    result = subprocess.run(["ps", "-p", str(pid), "-o", "command="], capture_output=True, text=True, check=False)
    command = result.stdout.strip()
    matches = command == marker or command == f"node {marker}"
    if marker.endswith("/server.js"):
        matches = matches or bool(re.fullmatch(r"next-server(?: \(v[0-9.]+\))?", command))
    return result.returncode == 0 and matches


def tail(log: Path, lines: int = 25) -> str:
    return "\n".join(log.read_text(errors="replace").splitlines()[-lines:]) if log.exists() else ""


# --- stop ------------------------------------------------------------------

def stop_process(pid: int, marker: str, started: str) -> None:
    if not is_ours(pid, marker, started):
        return
    try:
        # Signal only this verified PID; no unrelated process in a reused group.
        os.kill(pid, signal.SIGTERM)
        deadline = time.monotonic() + 12
        while is_ours(pid, marker, started) and time.monotonic() < deadline:
            time.sleep(0.2)
        if is_ours(pid, marker, started):
            os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        report(f"process {pid} already exited", stderr=True)


def recorded_process(state: dict[str, str], role: str) -> tuple[int, str, str]:
    prefix = f"METRILARK_LIVE_{role}_"
    pid = state.get(prefix + "PID", "")
    return (int(pid) if re.fullmatch(r"[1-9][0-9]{0,8}", pid) else 0,
            state.get(prefix + "MARKER", ""), state.get(prefix + "STARTED", ""))


def recorded_roles(state: dict[str, str]) -> list[str]:
    """Roles with a recorded PID, the most recently started first."""
    roles = [match.group(1) for key in state if (match := PROCESS_PID.fullmatch(key))]
    return roles[::-1]
