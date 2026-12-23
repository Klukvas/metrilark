"""A small fixed-rate event sender for the drills (stdlib only, no k6).

One request per event, as the browser SDK sends it (tests/load/README.md
«Запросы как у SDK»), every event with a fresh UUIDv7 and never retried: a
repeated id would hide a loss. Open model: each request runs in its own pool
thread, so a hanging request does not delay the next ones. Paths:
`direct` to the ingest port (like the load harness), `caddy` through the
stand's HTTPS listener with the ingest host's SNI (how a browser arrives),
and `backend` / `backend_cold` to the ingest port with a backend key, as a
server SDK sends (trusted_server).
Every request becomes one row; nothing is summed away.
"""
from __future__ import annotations

import concurrent.futures
import http.client
import json
import os
import socket
import ssl
import threading
import time
import uuid
from collections.abc import Callable
from dataclasses import dataclass, field, replace
from typing import Any

SDK = "browser/0.1.0"
SERVER_AGENT = "metrilark-chaos-drill/1"
USER_AGENT = ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 "
              "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
# RFC 2544 benchmark range, a /24 the load profiles do not use (tests/load/k6/lib.js clientAddress).
CLIENT_PREFIX = "198.19.250."
MAX_POOL = 400


def uuid7(now: float | None = None) -> str:
    """RFC 9562 version 7: 48-bit Unix milliseconds, then random bits."""
    millis = int((time.time() if now is None else now) * 1000) & ((1 << 48) - 1)
    value = (millis << 80) | int.from_bytes(os.urandom(10), "big") & ((1 << 80) - 1)
    value = (value & ~(0xF << 76)) | (0x7 << 76)
    value = (value & ~(0x3 << 62)) | (0x2 << 62)
    return str(uuid.UUID(int=value))


def body(event_id: str, domain: str, now: float) -> bytes:
    occurred = time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(now)) + f".{int(now % 1 * 1000):03d}Z"
    event = {"schema_version": 1, "event_id": event_id, "name": "pageview", "occurred_at": occurred,
             "url": f"https://{domain}/chaos"}
    return json.dumps({"events": [event]}, separators=(",", ":")).encode()


def headers(domain: str, sequence: int, via_caddy: bool) -> dict[str, str]:
    """Through Caddy, Host comes from the connection (the ingest host and port) and Caddy sets X-Forwarded-For."""
    values = {"Content-Type": "text/plain;charset=UTF-8", "User-Agent": USER_AGENT, "Origin": f"https://{domain}"}
    if not via_caddy:
        # The ingest port trusts X-Forwarded-For from 127.0.0.1 only (stand_services.TRUSTED_PROXIES).
        values["X-Forwarded-For"] = f"{CLIENT_PREFIX}{1 + sequence % 254}"
    return values


def key_headers(secret: str, sequence: int) -> dict[str, str]:
    """A server SDK: bearer backend key, JSON, no Origin (an Origin marks browser use of a key)."""
    return {"Content-Type": "application/json", "User-Agent": SERVER_AGENT, "Authorization": f"Bearer {secret}",
            "X-Forwarded-For": f"{CLIENT_PREFIX}{1 + sequence % 254}"}


def request_for(target: "Target", path: str, sequence: int) -> tuple[str, dict[str, str]]:
    """URL and headers of one request on a path; the secret never leaves this pair."""
    if path in ("direct", "caddy"):
        return f"/v1/events?pid={target.public_id}&sdk={SDK}", headers(target.domain, sequence, path == "caddy")
    secret = target.backend_key if path == "backend" else target.cold_key
    if not secret:
        raise ValueError(f"no backend key for the {path} path: run setup again")
    return "/v1/events", key_headers(secret, sequence)


def judge(status: int, payload: bytes, event_id: str) -> bool:
    """Accepted means 202 and this event's own result says accepted (api.openapi.yaml results[].status)."""
    if status != 202:
        return False
    try:
        results = json.loads(payload).get("results") or []
    except (ValueError, AttributeError):
        return False
    return len(results) == 1 and results[0].get("status") == "accepted" and results[0].get("event_id") == event_id


@dataclass(frozen=True)
class Target:
    public_id: str
    domain: str
    ingest_port: int
    https_port: int
    ingest_host: str
    backend_key: str = field(default="", repr=False)
    cold_key: str = field(default="", repr=False)


class LoopbackTLS(http.client.HTTPSConnection):
    """HTTPS to 127.0.0.1 with the SNI of the ingest host (scripts/dev/stack_processes.py LoopbackTLS)."""

    def connect(self) -> None:
        raw = socket.create_connection(("127.0.0.1", self.port), self.timeout)
        self.sock = self._context.wrap_socket(raw, server_hostname=self.host)  # type: ignore[attr-defined]


def connection(target: Target, via_caddy: bool, timeout: float) -> http.client.HTTPConnection:
    if not via_caddy:
        return http.client.HTTPConnection("127.0.0.1", target.ingest_port, timeout=timeout)
    context = ssl.create_default_context()
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE  # Caddy's local CA on a loopback-only stand.
    return LoopbackTLS(target.ingest_host, target.https_port, timeout=timeout, context=context)


def send_one(target: Target, path: str, sequence: int, timeout: float,
             clock: Callable[[], float] = time.time) -> dict[str, Any]:
    url, values = request_for(target, path, sequence)
    sent = clock()
    event_id = uuid7(sent)
    row: dict[str, Any] = {"path": path, "sent": sent, "event_id": event_id, "accepted": False, "retry_after": None}
    client = connection(target, path == "caddy", timeout)
    try:
        client.request("POST", url, body=body(event_id, target.domain, sent), headers=values)
        response = client.getresponse()
        payload = response.read()
        row.update(outcome=str(response.status), accepted=judge(response.status, payload, event_id),
                   retry_after=response.getheader("Retry-After"))
    except TimeoutError:
        row["outcome"] = "timeout"
    except (OSError, http.client.HTTPException):
        row["outcome"] = "connection_error"
    finally:
        client.close()
    row["done"] = clock()
    return row


class Sender:
    """Starts one scheduler thread per path; `stop` waits for every request in flight.

    A path in `held` sends nothing until `release(path)`: the cold key must not be
    read by ingest before the fault holds. `halt(path)` ends one path early: the
    cold key sends nothing once the undo starts."""

    def __init__(self, target: Target, rates: dict[str, float], timeout: float,
                 send: Callable[..., dict[str, Any]] = send_one, held: frozenset[str] = frozenset()) -> None:
        self.target, self.rates, self.timeout, self.send = target, rates, timeout, send
        self.rows: list[dict[str, Any]] = []
        self.errors: list[BaseException] = []
        self.lock = threading.Lock()
        self.stopping = threading.Event()
        self.released = {path: threading.Event() for path in held}
        self.halted = {path: threading.Event() for path in rates}
        workers = min(MAX_POOL, max(4, int(sum(rates.values()) * (timeout + 5))))
        self.pool = concurrent.futures.ThreadPoolExecutor(max_workers=workers, thread_name_prefix="chaos-send")
        self.threads = [threading.Thread(target=self._schedule, args=(path, rate), daemon=True)
                        for path, rate in rates.items() if rate > 0]

    def _record(self, future: concurrent.futures.Future[dict[str, Any]]) -> None:
        error = future.exception()
        with self.lock:
            if error is not None:
                self.errors.append(error)
            else:
                self.rows.append(future.result())

    def release(self, path: str, cold_key: str | None = None) -> None:
        """Opens a held path; a cold key issued just now replaces the target's before the first send."""
        if cold_key is not None:
            self.target = replace(self.target, cold_key=cold_key)
        if path in self.released:
            self.released[path].set()

    def halt(self, path: str) -> None:
        if path in self.halted:
            self.halted[path].set()

    def _wait_released(self, path: str) -> bool:
        gate = self.released.get(path)
        while gate is not None and not gate.is_set():
            if self.stopping.wait(0.05) or self.halted[path].is_set():
                return False
        return True

    def _schedule(self, path: str, rate: float) -> None:
        if not self._wait_released(path):
            return
        interval, sequence, next_at = 1.0 / rate, 0, time.monotonic()
        while not self.stopping.is_set() and not self.halted[path].is_set():
            future = self.pool.submit(self.send, self.target, path, sequence, self.timeout)
            future.add_done_callback(self._record)
            sequence += 1
            next_at += interval
            self.stopping.wait(max(0.0, next_at - time.monotonic()))

    def start(self) -> None:
        for thread in self.threads:
            thread.start()

    def snapshot(self) -> list[dict[str, Any]]:
        """The rows finished so far, while sending goes on."""
        with self.lock:
            return list(self.rows)

    def stop(self) -> list[dict[str, Any]]:
        self.stopping.set()
        for thread in self.threads:
            thread.join()
        self.pool.shutdown(wait=True)
        with self.lock:
            if self.errors:
                # A request the harness could not even build is a harness fault, never a refused event.
                raise RuntimeError(f"the sender failed {len(self.errors)} time(s): {self.errors[0]!r}")
            return sorted(self.rows, key=lambda row: row["sent"])
