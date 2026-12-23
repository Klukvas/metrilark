"""Shared HTTP, upstream, metrics and log helpers for the Caddy contract."""
from __future__ import annotations

import http.client
import importlib.util
import ipaddress
import json
import os
import re
import socket
import ssl
import subprocess
import sys
import threading
import time
import uuid
from contextlib import ExitStack
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import ModuleType
from typing import Any, Callable

INGEST = "ingest.metrilark.localhost"
APP = "app.metrilark.localhost"
INGEST_HEADERS = {
    "x-content-type-options": "nosniff",
    "cache-control": "no-store",
    "content-security-policy": "default-src 'none'; frame-ancestors 'none'; sandbox",
    "referrer-policy": "no-referrer",
    "access-control-allow-origin": "*",
    "access-control-expose-headers": "Retry-After, X-Request-Id",
}
NEVER = ("set-cookie", "access-control-allow-credentials", "timing-allow-origin", "server")
ROOT = Path(__file__).resolve().parents[2]
HEALTH_WAIT = 20.0
LOCAL_HSTS = "max-age=0"  # METRILARK_ENV=local (ADR-0010 §6); staging and production differ


def env_int(name: str) -> int:
    value = os.environ.get(name, "")
    if not value.isdigit() or not 1 <= int(value) <= 65535:
        raise SystemExit(f"caddy_contract: {name} must be a port number, got {value!r}")
    return int(value)


@dataclass(frozen=True)
class Ports:
    https: int = field(default_factory=lambda: env_int("CI_HTTPS_PORT"))
    http: int = field(default_factory=lambda: env_int("CI_HTTP_PORT"))
    ingest: int = field(default_factory=lambda: env_int("CI_INGEST_PORT"))
    ingest_ops: int = field(default_factory=lambda: env_int("CI_INGEST_OPS_PORT"))
    ingest_b: int = field(default_factory=lambda: env_int("CI_INGEST_PORT_B"))
    ingest_ops_b: int = field(default_factory=lambda: env_int("CI_INGEST_OPS_PORT_B"))
    api: int = field(default_factory=lambda: env_int("CI_API_PORT"))
    api_ops: int = field(default_factory=lambda: env_int("CI_API_OPS_PORT"))


@dataclass(frozen=True)
class Response:
    status: int
    headers: dict[str, str]
    body: bytes

    def json(self) -> dict:
        document = json.loads(self.body or b"{}")
        if not isinstance(document, dict):
            raise ValueError("expected a JSON object")
        return document


def request(
    port: int, host: str, method: str, path: str, *,
    headers: dict[str, str] | None = None, body: bytes = b"", tls: bool = True, timeout: float = 55.0,
) -> Response:
    """One HTTP/1.1 request to 127.0.0.1:port with the given Host and SNI."""
    raw = socket.create_connection(("127.0.0.1", port), timeout=timeout)
    try:
        if tls:
            context = ssl.create_default_context()
            context.check_hostname = False
            context.verify_mode = ssl.CERT_NONE  # Caddy's local CA; the host name is what we test
            raw = context.wrap_socket(raw, server_hostname=host)
        lines = [f"{method} {path} HTTP/1.1", f"Host: {host}", "Connection: close"]
        lines += [f"{name}: {value}" for name, value in (headers or {}).items()]
        if body or method in ("POST", "PUT"):
            lines.append(f"Content-Length: {len(body)}")
        raw.sendall(("\r\n".join(lines) + "\r\n\r\n").encode() + body)
        response = http.client.HTTPResponse(raw, method=method)
        response.begin()
        return Response(response.status, {k.lower(): v for k, v in response.getheaders()}, response.read())
    finally:
        raw.close()


class Results:
    def __init__(self) -> None:
        self.failures: list[str] = []

    def check(self, ok: bool, message: str) -> bool:
        print(f"  {'ok  ' if ok else 'FAIL'} {message}")
        if not ok:
            self.failures.append(message)
        return ok

    def ingest_response(
        self, name: str, response: Response, status: int, *, code: str | None = None, https: bool = True,
    ) -> None:
        """ADR-0010 §2/§4 headers on an ingest. response; with `code`, its JSON
        `Error` body is checked too (code and request_id), whoever made it."""
        self.check(response.status == status, f"{name}: status {response.status}, want {status}")
        for header, value in INGEST_HEADERS.items():
            self.check(response.headers.get(header) == value, f"{name}: {header} = {response.headers.get(header)!r}")
        if https:
            hsts = response.headers.get("strict-transport-security")
            self.check(hsts == LOCAL_HSTS, f"{name}: HSTS {hsts!r}, want {LOCAL_HSTS!r} (local)")
        request_id = response.headers.get("x-request-id", "")
        self.check(_is_uuid(request_id), f"{name}: X-Request-Id is a fresh uuid")
        present = [h for h in NEVER if h in response.headers]
        self.check(not present, f"{name}: no {', '.join(NEVER)} (found {present or 'none'})")
        if response.body:
            self.check(is_json_media(response.headers.get("content-type", "")), f"{name}: JSON body")
        if code is not None:
            try:
                body = response.json()
            except (ValueError, UnicodeError):
                self.check(False, f"{name}: invalid JSON error object")
                return
            self.check(body.get("code") == code, f"{name}: expected error code {code}")
            self.check(body.get("request_id") == request_id, f"{name}: body request_id equals the X-Request-Id header")
            self.check(error_shape_ok(body), f"{name}: Error schema, without success results")


def is_json_media(content_type: str) -> bool:
    """`application/json`, parameters allowed; `application/jsonp` is not JSON."""
    return content_type.split(";", 1)[0].strip().lower() == "application/json"


def error_shape_ok(body: object) -> bool:
    """OpenAPI `Error` as ingestion sends it: required code and message, no
    success fields such as `results`."""
    return (isinstance(body, dict)
            and set(body) <= {"code", "message", "request_id", "details", "scope"}
            and isinstance(body.get("code"), str) and bool(body["code"])
            and isinstance(body.get("message"), str) and bool(body["message"])
            and ("details" not in body or isinstance(body["details"], dict)))


def _is_uuid(value: str) -> bool:
    try:
        uuid.UUID(value)
    except ValueError:
        return False
    return True


class RealProcess:
    """A built binary on the CI ports; stdout kept for the request id check."""

    def __init__(self, name: str, extra_env: dict[str, str], binary: Path | None = None) -> None:
        binary = binary or Path(os.environ["CI_BIN_DIR"]) / name
        child_env = {**os.environ, **extra_env, "RUST_LOG": "info", "METRILARK__LOG__FORMAT": "json"}
        self.lines: list[str] = []
        self.child = subprocess.Popen([str(binary)], env=child_env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        self.reader = threading.Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self) -> None:
        assert self.child.stdout is not None
        for line in self.child.stdout:
            self.lines.append(line)

    def logged(self, needle: str) -> bool:
        return any(needle in line for line in self.lines)

    def stop(self) -> None:
        """SIGTERM, then SIGKILL: never leave a process holding a CI port."""
        if self.child.poll() is None:
            self.child.terminate()
        try:
            self.child.wait(timeout=15)
        except subprocess.TimeoutExpired:
            self.child.kill()
            self.child.wait(timeout=5)
        self.reader.join(timeout=5)
        if self.child.stdout is not None:
            self.child.stdout.close()


class Stub:
    """Plain HTTP server on one port; `behaviour` decides what it does."""

    def __init__(self, bind: str, port: int, behaviour: Callable[[BaseHTTPRequestHandler], None]) -> None:
        handler = type("Handler", (BaseHTTPRequestHandler,), {
            "do_GET": behaviour, "do_POST": behaviour, "do_HEAD": behaviour,
            "log_message": lambda *_: None,
        })
        server_type = type("Server", (ThreadingHTTPServer,), {"request_queue_size": 1024})
        self.server = server_type((bind, port), handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)


def read_body(handler: BaseHTTPRequestHandler) -> int:
    """Reads the whole request body, chunked or not, like a real upstream
    would; answering before reading would hide what Caddy does with the rest."""
    if handler.headers.get("Transfer-Encoding", "").lower() != "chunked":
        return len(handler.rfile.read(int(handler.headers.get("Content-Length") or 0)))
    total = 0
    try:
        while size := int(handler.rfile.readline().strip() or b"0", 16):
            total += len(handler.rfile.read(size))
            handler.rfile.readline()
        handler.rfile.readline()
    except (ValueError, ConnectionError):
        pass  # Caddy cut the stream (request_body max_size)
    return total


def reply(status: int, body: bytes = b"{}", headers: dict[str, str] | None = None) -> Callable[[BaseHTTPRequestHandler], None]:
    def behaviour(handler: BaseHTTPRequestHandler) -> None:
        read_body(handler)
        try:
            respond(handler, status, body, headers)
        except (BrokenPipeError, ConnectionError):
            pass  # Caddy already answered the client and closed (cut body)
    return behaviour


def respond(handler: BaseHTTPRequestHandler, status: int, body: bytes, headers: dict[str, str] | None) -> None:
    handler.send_response(status)
    for name, value in (headers or {}).items():
        handler.send_header(name, value)
    handler.send_header("Content-Type", "application/json")
    handler.send_header("Content-Length", str(len(body)))
    handler.end_headers()
    if handler.command != "HEAD":
        handler.wfile.write(body)


def close_connection(handler: BaseHTTPRequestHandler) -> None:
    handler.close_connection = True
    handler.connection.shutdown(socket.SHUT_RDWR)


def hang(handler: BaseHTTPRequestHandler) -> None:
    time.sleep(50)


def wait_for(predicate: Callable[[], bool], seconds: float = HEALTH_WAIT) -> bool:
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.5)
    return predicate()


def sibling(name: str) -> ModuleType:
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def start_stubs(stack: ExitStack, bind: str, ports: tuple[int, ...],
                behaviour: Callable[[BaseHTTPRequestHandler], None]) -> None:
    for port in ports:
        server = Stub(bind, port, behaviour)
        stack.callback(server.stop)


def request_chunked(ports: Ports, body: bytes) -> Response:
    """POST /v1/events with Transfer-Encoding: chunked, no Content-Length."""
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    with context.wrap_socket(socket.create_connection(("127.0.0.1", ports.https), timeout=30), server_hostname=INGEST) as tls:
        tls.sendall(b"POST /v1/events HTTP/1.1\r\nHost: " + INGEST.encode()
                    + b"\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
        try:
            for offset in range(0, len(body), 16384):
                chunk = body[offset:offset + 16384]
                tls.sendall(f"{len(chunk):x}\r\n".encode() + chunk + b"\r\n")
            tls.sendall(b"0\r\n\r\n")
        except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
            pass  # Caddy may answer and close before the rest arrives
        response = http.client.HTTPResponse(tls, method="POST")
        response.begin()
        return Response(response.status, {k.lower(): v for k, v in response.getheaders()}, response.read())


def caddy_logs() -> str:
    return caddy_command("logs", "--no-color", "caddy")


def caddy_command(*args: str) -> str:
    result = subprocess.run(
        ["docker", "compose", "-f", str(ROOT / "docker-compose.dev.yml"), *args],
        capture_output=True, text=True, timeout=20,
    )
    if result.returncode:
        # The command's captured output can include request data. Keep it private.
        raise RuntimeError(f"caddy-contract: compose {args[0]} failed (exit {result.returncode})")
    return result.stdout + result.stderr


def parse_caddy_counts(scrape: str) -> dict[str, float]:
    counts: dict[str, float] = {}
    for line in scrape.splitlines():
        match = re.fullmatch(r'caddy_http_request_duration_seconds_count\{([^{}]*)\}\s+(\S+)', line)
        if match is None:
            continue
        labels = dict(re.findall(r'(\w+)="([^"\\]*)"', match[1]))
        if labels.get("host") != INGEST:
            continue
        code = labels.get("code", "")
        if not re.fullmatch(r"[1-5][0-9]{2}", code):
            raise RuntimeError("caddy-contract: invalid Caddy metric status label")
        count = float(match[2])
        if not count.is_integer() or count < 0:
            raise RuntimeError("caddy-contract: invalid Caddy request count")
        counts[code] = counts.get(code, 0) + count
    if not counts:
        raise RuntimeError("caddy-contract: missing per-host caddy_http_request_duration_seconds_count for ingest")
    return counts


def caddy_status_counts() -> dict[str, float]:
    scrape = caddy_command("exec", "-T", "caddy", "wget", "-qO-", "http://127.0.0.1:2020/metrics")
    return parse_caddy_counts(scrape)


def log_records(logs: str) -> list[dict[str, Any]]:
    records = []
    for line in logs.splitlines():
        start = line.find("{")
        if start < 0:
            continue
        try:
            record = json.loads(line[start:])
        except ValueError:
            continue  # Compose startup notices are not JSON records.
        if isinstance(record, dict):
            records.append(record)
    return records


def has_address(value: str) -> bool:
    # Caddy logs header values as JSON arrays: `["10.2.3.4"]` would otherwise
    # be read as one bracketed token, quotes included, and pass as no address.
    return _has_address_token(value) or _has_address_token(value.translate({ord("["): " ", ord("]"): " "}))


def _has_address_token(value: str) -> bool:
    # Capture whole tokens before removing prose punctuation, so a trailing
    # period cannot hide an IP and an invalid larger token cannot yield a suffix.
    candidates = re.findall(
        r"\[([^\]\s]+)\]|(?<![\w.%])([0-9A-Fa-f:.]+(?:%[\w.~\-]+)?)(?![\w.%])", value,
    )
    for bracketed, bare in candidates:
        token = (bracketed or bare).rstrip(".")
        # Normalize a prose colon before counting host:port separators. IPv6's
        # terminal :: is part of the address and must remain intact.
        if token.endswith(":") and not token.endswith("::"):
            token = token[:-1]
        if "." in token and token.count(":") == 1:
            token = token.split(":", 1)[0]
        try:
            ipaddress.ip_address(token)
        except ValueError:
            continue
        return True
    return False


def check_error_log_addresses(results: Results, previous_logs: str) -> None:
    """Reject address leaks in any new ERROR records, without requiring a log.

    Caddy 2.11.9-alpine may emit none with log_skip and handle_errors. The
    separate privacy-canary check exercises address masking in debug logs.
    """
    previous_count = len(log_records(previous_logs))
    records = [record for record in log_records(caddy_logs())[previous_count:]
               if str(record.get("level", "")).upper() == "ERROR"]
    results.check(not any(has_address(str(record.get(field, ""))) for record in records for field in ("msg", "error")),
                  "new Caddy ERROR msg/error fields contain no unmasked IPv4 or IPv6 addresses")
