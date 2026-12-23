#!/usr/bin/env python3
"""Canary «Данные», the Loki part (privacy.md; 4-08 S2). Live, on a stand
started with `staging-up.sh up --observability`; there is no offline form,
because what it proves is Alloy's pipeline into Loki.

    python3 -I scripts/ci/loki_canary.py --state-dir <stand state dir>

Unique values go where the stand's containers would log them: the
dashboard's Caddy access log (query, User-Agent, Referer, Cookie,
X-Forwarded-For with a client address), the ingest. host (whose access log
is off), a unique-key violation in control-pg, and an unfiltered Caddy-shaped
line that only Alloy can clean (client address, User-Agent, query, email,
an address in `msg`). Afterwards no value may be
in Loki, no Caddy line may hold an IP literal, and no line may hold a client
address, User-Agent, header or cookie key with a value other than
"[redacted]". Controls prove the search finds something: the request paths
(allowed) and a PostgreSQL error message must arrive.

Values are never sent to Loki: the script reads every line of the stand
since its start and searches them itself, so a search cannot plant a value
in Loki's own logs.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import re
import subprocess
import sys
import time
import urllib.parse
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ARRIVAL_TIMEOUT = 120
PAGE = 5000
IPV4 = re.compile(r"(?<![0-9.])(?:[0-9]{1,3}\.){3}[0-9]{1,3}(?![0-9.])")
FORBIDDEN_KEY = re.compile(r'(?i)"(?:remote_ip|client_ip|user[-_]agent|referr?er|headers|cookies?|x[-_]forwarded[-_]for)"'
                           r'\s*:(?!\s*"\[redacted\]")')


def stand_services():
    spec = importlib.util.spec_from_file_location("stand_services", ROOT / "scripts/dev/stand_services.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def compose(services: dict[str, str], module, *args: str, stdin: str | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run([*module.compose_command(services), *args], input=stdin, capture_output=True,
                          text=True, timeout=60)


def caddy_get(services: dict[str, str], host: str, path: str, headers: dict[str, str], method: str = "GET") -> None:
    port = services["STAND_HTTPS_PORT"]
    command = ["curl", "-sk", "-o", "/dev/null", "-X", method, "--max-time", "10",
               "--resolve", f"{host}:{port}:127.0.0.1", f"https://{host}:{port}{path}"]
    for name, value in headers.items():
        command += ["-H", f"{name}: {value}"]
    subprocess.run(command, check=True, timeout=30)


def loki_lines(port: str, start_ns: int) -> list[tuple[str, str]]:
    """Every (service, line) of the stand since start_ns, oldest first."""
    lines: list[tuple[str, str]] = []
    cursor = start_ns
    while True:
        query = urllib.parse.urlencode({"query": '{service=~".+"}', "start": cursor, "end": time.time_ns(),
                                        "limit": PAGE, "direction": "forward"})
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/loki/api/v1/query_range?{query}", timeout=30) as reply:
            streams = json.load(reply)["data"]["result"]
        page = sorted((int(ts), stream["stream"].get("service", ""), line)
                      for stream in streams for ts, line in stream["values"])
        lines += [(service, line) for _, service, line in page]
        if len(page) < PAGE:
            return lines
        cursor = page[-1][0] + 1


def plant(services: dict[str, str], module, needles: dict[str, str], controls: dict[str, str]) -> None:
    app, ingest = services["STAND_APP_HOST"], services["STAND_INGEST_HOST"]
    caddy_get(services, app, f"/api/{controls['path']}?q={needles['query']}", {
        "User-Agent": f"agent-{needles['agent']}", "Referer": f"https://referer.example/{needles['referer']}",
        "Cookie": f"__Host-mlk_session={needles['cookie']}", "X-Forwarded-For": needles["address"]})
    caddy_get(services, ingest, f"/v1/events?pid={needles['ingest']}", {"User-Agent": needles["ingest"]}, "POST")
    # The value travels as a bound parameter, the way the services send it.
    insert = f"INSERT INTO canary VALUES ($1) \\bind '{needles['postgres']}' \\g\n"
    script = ("CREATE TEMP TABLE canary (v text UNIQUE);\n" + insert * 2
              + f"DO $$ BEGIN RAISE EXCEPTION '{controls['postgres']}'; END $$;\n")
    compose(services, module, "exec", "-T", "control-pg", "psql", "-X", "-q", "-U", "postgres", "-d", "metrilark",
            "-f", "-", stdin=script)
    unfiltered_caddy_line(services, module, needles, controls)


def unfiltered_caddy_line(services: dict[str, str], module, needles: dict[str, str], controls: dict[str, str]) -> None:
    """What Caddy's own filter would have stopped, written by a short-lived
    container that Alloy reads as the stand's caddy: only Alloy stands in
    the way, so this tests the second line alone."""
    line = json.dumps({"level": "error", "logger": "http.log", "remote_ip": needles["raw_address"],
                       "msg": f"TLS handshake error from {needles['raw_address']}:44321: EOF",
                       "email": f"{needles['raw_email']}@example.test",
                       "request": {"uri": f"/{controls['raw_path']}?q={needles['raw_query']}",
                                   "headers": {"User-Agent": [needles["raw_agent"]]}}})
    image = subprocess.run(["docker", "inspect", "-f", "{{.Config.Image}}",
                            compose(services, module, "ps", "-q", "caddy").stdout.strip()],
                           capture_output=True, text=True, check=True, timeout=30).stdout.strip()
    # Alloy discovers containers every few seconds; the line must still be there.
    subprocess.run(["docker", "run", "--rm", "--network", "none", "--label", f"metrilark.stand={services['STAND_ID']}",
                    "--label", "com.docker.compose.service=caddy", "--entrypoint", "sh", image, "-c",
                    'sleep 8; printf "%s\\n" "$0"; sleep 12', line], check=True, capture_output=True, timeout=60)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--state-dir", type=Path, required=True)
    args = parser.parse_args()
    module = stand_services()
    services = module.read_services(args.state_dir / "services.env")
    binding = compose(services, module, "port", "loki", "3100").stdout.strip()
    if not re.fullmatch(r"127\.0\.0\.1:[0-9]+", binding):
        print(f"loki-canary: Loki is not published on loopback ({binding!r}); is --observability on?", file=sys.stderr)
        return 1
    port = binding.rsplit(":", 1)[1]
    token = uuid.uuid4().hex
    needles = {name: f"{name}{token}" for name in ("query", "agent", "referer", "cookie", "ingest", "postgres",
                                                     "raw_query", "raw_agent", "raw_email")}
    needles["address"] = f"198.51.100.{int(token[:2], 16) % 250 + 1}"
    needles["raw_address"] = f"203.0.113.{int(token[2:4], 16) % 250 + 1}"
    controls = {"path": f"probe{token}", "postgres": f"control{token}", "raw_path": f"raw{token}"}
    start = time.time_ns() - 5_000_000_000
    plant(services, module, needles, controls)

    deadline = time.monotonic() + ARRIVAL_TIMEOUT
    while True:
        lines = loki_lines(port, start)
        text = "\n".join(line for _, line in lines)
        arrived = all(value in text for value in controls.values())
        if arrived or time.monotonic() > deadline:
            break
        time.sleep(5)
    failures = [f"control {name} never reached Loki" for name, value in controls.items() if value not in text]
    failures += [f"{name} value reached Loki" for name, value in needles.items() if value in text]
    failures += [f"Caddy line with an IP literal: {line[:160]}" for service, line in lines
                 if service == "caddy" and IPV4.search(line)][:3]
    failures += [f"forbidden key with a value: {line[:160]}" for _, line in lines if FORBIDDEN_KEY.search(line)][:3]
    for failure in failures:
        print(f"loki-canary: {failure}", file=sys.stderr)
    if not failures:
        print(f"loki-canary: {len(lines)} lines, controls arrived, no canary value, IP or forbidden field in Loki")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
