#!/usr/bin/env python3
"""Contract test of the edge proxy (ADR-0010 п. 7) on docker-compose.dev.

Runs against the Caddy container of the compose project that scripts/ci.sh
started. Upstreams are the real `ingest` and `api` binaries where the answer
comes from Rust, and small stubs on the same ports where a status must be
forced (502 closed connection, 503 unhealthy, 504 hung) or where we must see
what reached the upstream (Cookie, Referer, X-Request-Id, stripped headers).

Rust owns all ordinary ingest statuses on two disposable database fixtures.
Stubs cover only edge failures and header forwarding. Stalled bodies, one and
then 200 at once over two real instances, exercise Rust's 8 s body deadline.

Environment (set by scripts/ci.sh):
  CI_HTTPS_PORT, CI_HTTP_PORT      published Caddy ports
  CI_BIND                          address the upstreams listen on
  CI_INGEST_PORT, CI_INGEST_OPS_PORT, CI_API_PORT, CI_API_OPS_PORT
  CI_BIN_DIR                       directory with the built binaries
  plus the METRILARK__* database settings the binaries need for /readyz.
"""
from __future__ import annotations

import importlib.util
import json
import os
import re
import sys
import time
import uuid
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler
from pathlib import Path

# Resolve sibling modules explicitly: CI invokes this script with Python -I.
_support_spec = importlib.util.spec_from_file_location("caddy_support", Path(__file__).with_name("caddy_support.py"))
assert _support_spec is not None and _support_spec.loader is not None
_support = sys.modules.get("caddy_support")
if _support is None:
    _support = importlib.util.module_from_spec(_support_spec)
    sys.modules["caddy_support"] = _support
    _support_spec.loader.exec_module(_support)

APP = _support.APP
INGEST = _support.INGEST
ROOT = _support.ROOT
Ports = _support.Ports
Response = _support.Response
Results = _support.Results
caddy_logs = _support.caddy_logs
close_connection = _support.close_connection
hang = _support.hang
reply = _support.reply
request = _support.request
request_chunked = _support.request_chunked
sibling = _support.sibling
start_stubs = _support.start_stubs
wait_for = _support.wait_for


def check_timeout_order(results: Results) -> None:
    """File-only gate: must run before any port lookup, Docker or fixtures."""
    # Ignore comments: a stale example must never satisfy this source gate.
    caddy = re.sub(r"(?m)#.*$", "", (ROOT / "config/caddy/Caddyfile").read_text())
    body = re.sub(r"(?m)//.*$", "", (ROOT / "crates/ingestion/src/http/body.rs").read_text())
    config = re.sub(r"(?m)//.*$", "", (ROOT / "crates/core/src/config.rs").read_text())
    patterns = (
        ("Rust BODY_TIMEOUT", body, r"pub\s+const\s+BODY_TIMEOUT\s*:\s*Duration\s*=\s*Duration::from_secs\(\s*(\d+)\s*\)"),
        ("Caddy read_body", caddy, r"(?m)^\s*read_body\s+(\d+)s\s*$"),
        ("Rust request timeout upper bound", config,
         r"!\s*\(\s*\d+\s*\.\.=\s*(\d+)\s*\)\s*\.contains\(\s*&self\.ingest\.request_timeout_secs\s*\)"),
        ("Caddy ingest response_header_timeout", caddy,
         r"\(ingest_proxy_timeouts\)\s*\{\s*transport\s+http\s*\{[^{}]*\bresponse_header_timeout\s+(\d+)s\b"),
        ("Caddy write", caddy, r"(?m)^\s*write\s+(\d+)s\s*$"),
    )
    values = []
    for name, source, pattern in patterns:
        matches = re.findall(pattern, source)
        if not results.check(len(matches) == 1, f"parse {name}: exactly one numeric declaration"):
            continue
        values.append(int(matches[0]))
    if len(values) != len(patterns):
        return
    rust_body, read_body, rust_upper, response_header, write = values
    results.check(rust_body < read_body, f"Rust body {rust_body}s < Caddy read_body {read_body}s")
    results.check(rust_upper < response_header, f"Rust request upper bound {rust_upper}s < Caddy response headers {response_header}s")
    results.check(read_body + response_header + 5 <= write,
                  f"Caddy read_body {read_body}s + response headers {response_header}s + 5s <= write {write}s")


def check_static(ports: Ports, results: Results) -> None:
    print("Caddy alone: preflight, 404, 413, port 80, tracker script")
    origin = f"https://{uuid.uuid4().hex}.example"
    pre = request(ports.https, INGEST, "OPTIONS", "/v1/events", headers={
        "Origin": origin, "Access-Control-Request-Method": "POST",
        "Access-Control-Request-Headers": "content-type, authorization",
    })
    results.check(pre.status == 204 and not pre.body, f"preflight: 204 without body (got {pre.status})")
    expected = {
        "access-control-allow-origin": "*",
        "access-control-allow-methods": "POST",
        "access-control-allow-headers": "Content-Type, X-Metrilark-Project",
        "access-control-max-age": "7200",
        "cache-control": "no-store",
    }
    for header, value in expected.items():
        results.check(pre.headers.get(header) == value, f"preflight: {header} = {pre.headers.get(header)!r}")
    results.check("authorization" not in pre.headers.get("access-control-allow-headers", "").lower(),
                  "preflight: Authorization is not allowed")
    results.check(origin not in json.dumps(pre.headers), "preflight: Origin is not echoed")
    results.check("vary" not in pre.headers, "preflight: no Vary")

    results.ingest_response("OPTIONS on another path", request(ports.https, INGEST, "OPTIONS", "/v1/other"), 404, code="not_found")
    results.ingest_response("GET /v1/events", request(ports.https, INGEST, "GET", "/v1/events"), 404, code="not_found")
    results.ingest_response("unknown path", request(ports.https, INGEST, "GET", "/admin"), 404, code="not_found")

    big = request(ports.https, INGEST, "POST", "/v1/events", body=b"x" * (512 * 1024 + 1),
                  headers={"Content-Type": "application/json"})
    results.ingest_response("Caddy 413 (body over 512 KiB)", big, 413, code="payload_too_large")

    plain = request(ports.http, INGEST, "POST", "/v1/events", tls=False, body=b"{}")
    results.check(plain.status == 400 and "location" not in plain.headers, f"port 80 on ingest.: 400 without Location (got {plain.status})")
    results.check(plain.json().get("code") == "https_required", "port 80 on ingest.: code https_required")
    results.check("strict-transport-security" not in plain.headers, "port 80 on ingest.: no HSTS over plain HTTP")
    results.ingest_response("port 80 on ingest.", plain, 400, code="https_required", https=False)

    check_app_log_filter(ports, results)

    app_plain = request(ports.http, APP, "GET", "/login?x=1", tls=False)
    results.check(app_plain.status == 308 and app_plain.headers.get("location") == f"https://{APP}:{ports.https}/login?x=1",
                  f"port 80 on the dashboard: 308 to HTTPS (got {app_plain.status} {app_plain.headers.get('location')})")

    script = request(ports.https, INGEST, "GET", "/js/script.js")
    if script.status == 200:
        results.check(script.headers.get("cross-origin-resource-policy") == "cross-origin", "tracker script: CORP cross-origin")
        results.check(script.headers.get("access-control-allow-origin") == "*", "tracker script: ACAO *")
        results.check(script.headers.get("content-type", "").startswith("text/javascript"), "tracker script: text/javascript")
    else:
        results.ingest_response("tracker script before 2-04", script, 404, code="not_found")
        print("  skip tracker script headers: the artefact arrives with 2-04")


def check_stubs(ports: Ports, results: Results, bind: str) -> None:
    print("Stub upstreams on both ports: forwarding, chunked 413, edge 502/503/504")
    public_ports = (ports.ingest, ports.ingest_b)
    ops_ports = (ports.ingest_ops, ports.ingest_ops_b)
    seen: list[dict[str, str]] = []
    marker = uuid.uuid4().hex

    def echo(handler: BaseHTTPRequestHandler) -> None:
        seen.append({k.lower(): v for k, v in handler.headers.items()})
        reply(202, b'{"accepted":1}', {
            "Set-Cookie": "leak=1", "Access-Control-Allow-Credentials": "true",
            "Timing-Allow-Origin": "*", "Server": "stub/1.0",
        })(handler)

    with ExitStack() as ops:
        # Caddy's health_port is shared: both public upstreams probe ops A.
        # Keep B's ops listener running too, as for the real two-instance phase.
        start_stubs(ops, bind, ops_ports, reply(200))
        with ExitStack() as upstreams:
            start_stubs(upstreams, bind, public_ports, echo)
            healthy = wait_for(lambda: request(ports.https, INGEST, "POST", "/v1/events", body=b"{}").status == 202)
            if not results.check(healthy, "Caddy routes to healthy stub upstreams"):
                return
            seen.clear()
            response = request(ports.https, INGEST, "POST", f"/v1/events?pid=pid{marker}", body=b"{}", headers={
                "Cookie": f"session=cookie{marker}", "Referer": f"https://customer.example/page?email=referer{marker}",
                "X-Request-Id": f"client{marker}",
            })
            results.ingest_response("202 passed through from the upstream", response, 202)
            results.check(len(seen) == 1, "exactly one upstream received the forwarding probe")
            received = seen[-1] if seen else {}
            results.check("cookie" not in received, "Cookie never reaches the upstream")
            results.check("referer" not in received, "Referer never reaches the upstream")
            results.check(received.get("x-request-id") == response.headers.get("x-request-id"),
                          "upstream and response carry Caddy's X-Request-Id")
            results.ingest_response("413 for a chunked body over 512 KiB",
                                    request_chunked(ports, b"x" * (512 * 1024 + 1)), 413, code="payload_too_large")

        with ExitStack() as upstreams:
            start_stubs(upstreams, bind, public_ports, close_connection)
            failed = request(ports.https, INGEST, "POST", f"/v1/events?pid=pid{marker}", body=b"{}", headers={
                "Cookie": f"session=cookie{marker}", "Referer": f"https://customer.example/?e=referer{marker}",
                "X-Request-Id": f"client{marker}",
            })
            results.ingest_response("502 (upstream closes the connection)", failed, 502, code="temporarily_unavailable")
            results.check(marker not in caddy_logs(), "ingest logs contain no request markers (log_skip)")

        with ExitStack() as upstreams:
            start_stubs(upstreams, bind, public_ports, hang)
            started = time.monotonic()
            timed_out = request(ports.https, INGEST, "POST", "/v1/events", body=b"{}", timeout=45)
            elapsed = time.monotonic() - started
            results.ingest_response("504 (upstream hangs)", timed_out, 504, code="temporarily_unavailable")
            results.check(39 <= elapsed < 45, f"ingest response-header timeout: {elapsed:.1f}s (40s, before write deadline)")

    with ExitStack() as unhealthy:
        start_stubs(unhealthy, bind, ops_ports, reply(503))
        start_stubs(unhealthy, bind, public_ports, reply(202))
        unavailable = Response(0, {}, b"")

        def marked_down() -> bool:
            nonlocal unavailable
            unavailable = request(ports.https, INGEST, "POST", "/v1/events", body=b"{}")
            return unavailable.status == 503

        results.check(wait_for(marked_down), "Caddy marks both upstreams down when shared ops A returns 503")
        results.ingest_response("503 (no ready upstream)", unavailable, 503, code="temporarily_unavailable")


WEBHOOK = "/api/v1/billing/webhooks/fake"
WEBHOOK_BODY_MAX = 64 * 1024


def check_webhook_route(ports: Ports, results: Results, bind: str) -> None:
    """4-04 S6: the provider webhook route strips Cookie and Authorization and
    caps the body at 64 KiB in Caddy; the rest of /api still forwards cookies."""
    print("Stub api upstream: billing webhook header stripping and 64 KiB cap")
    seen: list[tuple[str, dict[str, str], int]] = []
    marker = uuid.uuid4().hex

    def echo(handler: BaseHTTPRequestHandler) -> None:
        headers = {k.lower(): v for k, v in handler.headers.items()}
        seen.append((handler.path, headers, _support.read_body(handler)))
        _support.respond(handler, 200, b"{}", None)

    secrets = {"Cookie": f"__Host-mlk_session=cookie{marker}", "Authorization": f"Bearer auth{marker}",
               "Content-Type": "application/json"}
    with ExitStack() as upstreams:
        start_stubs(upstreams, bind, (ports.api_ops,), reply(200))
        start_stubs(upstreams, bind, (ports.api,), echo)
        healthy = wait_for(lambda: request(ports.https, APP, "POST", WEBHOOK, body=b"{}").status == 200)
        if not results.check(healthy, "Caddy routes the webhook to a healthy stub api"):
            return
        seen.clear()
        request(ports.https, APP, "POST", "/api/session", body=b"{}", headers=secrets)
        control = seen[-1][1] if seen else {}
        results.check(f"cookie{marker}" in control.get("cookie", ""), "control: other /api paths forward Cookie")
        seen.clear()
        exact = request(ports.https, APP, "POST", WEBHOOK, body=b" " * WEBHOOK_BODY_MAX, headers=secrets)
        results.check(exact.status == 200 and len(seen) == 1, f"webhook: 64 KiB body reaches the upstream (got {exact.status})")
        received = seen[-1][1] if seen else {}
        results.check("cookie" not in received, "webhook: Cookie never reaches the upstream")
        results.check("authorization" not in received, "webhook: Authorization never reaches the upstream")
        results.check(bool(seen) and seen[-1][2] == WEBHOOK_BODY_MAX, "webhook: the upstream got the whole 64 KiB body")
        seen.clear()
        big = request(ports.https, APP, "POST", WEBHOOK, body=b" " * (WEBHOOK_BODY_MAX + 1), headers=secrets)
        results.check(big.status == 413, f"webhook: Caddy 413 over 64 KiB (got {big.status})")
        results.check(big.json().get("code") == "payload_too_large", "webhook: 413 code payload_too_large")
        results.check(not seen, "webhook: an oversized body never reaches the upstream")


DOWNLOAD = "/api/v1/orgs/org_00000000000000000000000000/exports/exp_00000000000000000000000000/file"
DOWNLOAD_FILE = bytes(range(256)) * 4
DOWNLOAD_ETAG = '"0123456789abcdef0123456789abcdef"'


def check_download_ranges(ports: Ports, results: Results, bind: str) -> None:
    """4-06 S12 (B2-10): Range and If-Range reach the API as sent, and 206,
    416, Content-Range, Content-Length and the strong ETag come back as the
    API wrote them. The Caddyfile is unchanged; a long download that Caddy's
    55 s write deadline cuts is resumed with Range and If-Range."""
    print("Stub api upstream: downloadExport Range/If-Range/206/416/ETag pass through")
    seen: list[dict[str, str]] = []
    size = len(DOWNLOAD_FILE)

    def serve(handler: BaseHTTPRequestHandler) -> None:
        headers = {k.lower(): v for k, v in handler.headers.items()}
        seen.append(headers)
        start = None
        match = re.fullmatch(r"bytes=(\d+)-", headers.get("range", ""))
        if match and headers.get("if-range", DOWNLOAD_ETAG) == DOWNLOAD_ETAG:
            start = int(match[1])
        if start is not None and start >= size:
            send(handler, 416, b"", {"Content-Range": f"bytes */{size}"})
        elif start is not None:
            send(handler, 206, DOWNLOAD_FILE[start:], {"Content-Range": f"bytes {start}-{size - 1}/{size}"})
        else:
            send(handler, 200, DOWNLOAD_FILE, {})

    def send(handler: BaseHTTPRequestHandler, status: int, body: bytes, extra: dict[str, str]) -> None:
        handler.send_response(status)
        for name, value in {"Content-Type": "application/zip", "Accept-Ranges": "bytes", "ETag": DOWNLOAD_ETAG,
                            "Content-Length": str(len(body)), **extra}.items():
            handler.send_header(name, value)
        handler.end_headers()
        handler.wfile.write(body)

    with ExitStack() as upstreams:
        start_stubs(upstreams, bind, (ports.api_ops,), reply(200))
        start_stubs(upstreams, bind, (ports.api,), serve)
        healthy = wait_for(lambda: request(ports.https, APP, "GET", DOWNLOAD).status == 200)
        if not results.check(healthy, "Caddy routes the download to a healthy stub api"):
            return
        whole = request(ports.https, APP, "GET", DOWNLOAD)
        results.check(whole.body == DOWNLOAD_FILE and whole.headers.get("content-length") == str(size),
                      "download: 200 with the whole file and its Content-Length")
        results.check(whole.headers.get("etag") == DOWNLOAD_ETAG, "download: the strong ETag is not weakened or dropped")
        results.check(whole.headers.get("accept-ranges") == "bytes", "download: Accept-Ranges bytes passes through")
        seen.clear()
        part = request(ports.https, APP, "GET", DOWNLOAD, headers={"Range": "bytes=1000-", "If-Range": DOWNLOAD_ETAG})
        received = seen[-1] if seen else {}
        results.check(received.get("range") == "bytes=1000-" and received.get("if-range") == DOWNLOAD_ETAG,
                      "download: Range and If-Range reach the upstream unchanged")
        results.check(part.status == 206 and part.body == DOWNLOAD_FILE[1000:],
                      f"download: 206 with the rest of the file (got {part.status})")
        results.check(part.headers.get("content-range") == f"bytes 1000-{size - 1}/{size}"
                      and part.headers.get("content-length") == str(size - 1000),
                      "download: Content-Range and Content-Length of the part pass through")
        foreign = request(ports.https, APP, "GET", DOWNLOAD, headers={"Range": "bytes=1000-", "If-Range": '"other"'})
        results.check(foreign.status == 200 and foreign.body == DOWNLOAD_FILE,
                      f"download: If-Range with another ETag gets the whole file (got {foreign.status})")
        past = request(ports.https, APP, "GET", DOWNLOAD, headers={"Range": f"bytes={size}-"})
        results.check(past.status == 416 and past.headers.get("content-range") == f"bytes */{size}",
                      f"download: 416 and its Content-Range come from the upstream (got {past.status})")


def check_app_log_filter(ports: Ports, results: Results) -> None:
    """Dashboard access log (ADR-0010 §7 «Тест cookie и Referer», privacy.md):
    the path is logged, the query, Cookie, Referer and client request id are not."""
    marker = uuid.uuid4().hex
    request(ports.https, APP, "GET", f"/api/probe{marker}?email=query{marker}", headers={
        "Cookie": f"__Host-mlk_session=cookie{marker}", "Referer": f"https://app.example/?t=referer{marker}",
        "X-Request-Id": f"client{marker}", "User-Agent": f"agent{marker}",
    })
    time.sleep(1)
    logs = caddy_logs()
    results.check(f"probe{marker}" in logs, "control: the dashboard access log has the request path, so there is a log to search")
    leaked = [part for part in ("query", "cookie", "referer", "client", "agent") if f"{part}{marker}" in logs]
    results.check(not leaked, f"dashboard log holds no query, Cookie, Referer, client request id or User-Agent ({leaked or 'none'})")


def main() -> int:
    if sys.argv[1:] not in ([], ["--static-only"]):
        raise SystemExit("usage: caddy_contract.py [--static-only]")
    results = Results()
    check_timeout_order(results)
    if results.failures:
        return 1
    if sys.argv[1:] == ["--static-only"]:
        print("Caddy static timeout contract: all passed")
        return 0
    ports = Ports()
    bind = os.environ.get("CI_BIND", "127.0.0.1")
    check_static(ports, results)
    sibling("caddy_rust").check_rust(ports, results, bind)
    check_stubs(ports, results, bind)
    check_webhook_route(ports, results, bind)
    check_download_ranges(ports, results, bind)
    if results.failures:
        print(f"Caddy contract: {len(results.failures)} failed", file=sys.stderr)
        return 1
    print("Caddy contract: all passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
