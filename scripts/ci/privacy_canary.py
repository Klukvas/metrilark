#!/usr/bin/env python3
"""Canary «Данные» (privacy.md), the part that applies before any feature code.

A unique value goes into each database the way the application sends values:
as a server-side parameter. Afterwards it must not appear in any log.

* ClickHouse: a query with `{v:String}`; after SYSTEM FLUSH LOGS the value is
  absent from every system.*_log table, system.processes, system.mutations and
  the server's stdout/stderr.
* PostgreSQL (control-pg and journal-pg): a unique-key violation on a
  parameterised INSERT; the value is absent from the server log, where
  log_parameter_max_length_on_error = 0 and terse verbosity must keep it out.

Controls prove each search can find something: a marker in ClickHouse's
log_comment must be found in system.query_log, and a marker in a PostgreSQL
error message must be found in that server's log.

Searches pass the needle reversed, so a search can never plant the value in the
logs it is about to read.

ClickHouse 26.8 writes a query with its parameter values substituted into
system.query_log.query and system.text_log, and logs the request URI with
`param_v=…`. What keeps values out is server configuration from ADR-0006 п. 11
(query_masking_rules, text_log off, logger level warning), which arrives with
ticket 3-01 in config/clickhouse/. Until that directory exists the ClickHouse
part reports what it finds without failing; from then on it is enforced.

The real-ingest canary additionally checks decoded journal rows, public
responses, both Rust stdout/stderr streams, ordinary Caddy access logs and an
isolated DEBUG Caddy copy. It then runs the real worker on the same journal
and checks events_raw, events_raw_staging, quarantine and the worker's own
output (privacy_canary_raw.py). Loki and pg_statistic have separate feature
gates (4-08 and ADR-0008).

Report requests with the canary as a filter and search value run through the
real `api` process (privacy_canary_reports.py), inside the worker's cycle so
the day builder is alive: every route that takes a caller value, the refusals
that echo-check it, then the API's own output, system.*_log and the query text
of the report role. Filter and search values are matched in Rust and never
reach ClickHouse, so the query-text check guards a future splice, not a present
one. The `{v:String}` query on numbers() above stays as the control of
ClickHouse's own parameter logging.
Known gaps of the report part: refusals carry only the plain marker; a funnel
filter is not parsed on the 404 path (no funnel exists in the fixture); the api
runs at RUST_LOG=info, so debug output is not scanned; POST routes
(createExport) are not called.

Needs the compose project from scripts/ci.sh and METRILARK__CLICKHOUSE__*.
"""
from __future__ import annotations

import argparse
import base64
import copy
import importlib.util
import ipaddress
import json
import os
import re
import secrets
import subprocess
import sys
import tempfile
import uuid
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from typing import Any, Callable, Iterator
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
COMPOSE = ["docker", "compose", "-f", str(ROOT / "docker-compose.dev.yml")]


class Results:
    def __init__(self) -> None:
        self.failures: list[str] = []

    def check(self, ok: bool, message: str) -> None:
        print(f"  {'ok  ' if ok else 'FAIL'} {message}")
        if not ok:
            self.failures.append(message)


class ClickHouseError(RuntimeError):
    """A refused ClickHouse query: HTTP status and the server's own error text.

    The text carries the exception code and message, never the credentials,
    which travel only in the Authorization header.
    """

    def __init__(self, status: int, body: str) -> None:
        super().__init__(f"ClickHouse HTTP {status}: {' '.join(body.split())[:600]}")
        self.status = status


def clickhouse(query: str, params: dict[str, str] | None = None, settings: dict[str, str] | None = None) -> str:
    url = os.environ["METRILARK__CLICKHOUSE__URL"]
    user = os.environ.get("METRILARK__CLICKHOUSE__USER", "metrilark")
    token = base64.b64encode(f"{user}:{os.environ['METRILARK__CLICKHOUSE__PASSWORD']}".encode()).decode()
    # Unqualified application tables (events_raw, quarantine) live in the
    # configured database, not in the HTTP user's default one.
    query_args = ({"database": os.environ.get("METRILARK__CLICKHOUSE__DATABASE", "metrilark")}
                  | {f"param_{k}": v for k, v in (params or {}).items()} | (settings or {}))
    request = urllib.request.Request(f"{url}/?{urllib.parse.urlencode(query_args)}", data=query.encode(), method="POST")
    request.add_header("Authorization", f"Basic {token}")
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return response.read().decode().strip()
    except urllib.error.HTTPError as error:
        with error:
            body = error.read().decode(errors="replace")
        raise ClickHouseError(error.code, body) from None


def clickhouse_hits(needle: str) -> list[str]:
    """Places in system tables and container output that contain `needle`."""
    clickhouse("SYSTEM FLUSH LOGS")
    tables = clickhouse(
        "SELECT name FROM system.tables WHERE database = 'system' "
        "AND (name LIKE '%\\_log' OR name IN ('processes', 'mutations')) ORDER BY name"
    ).split("\n")
    hits = []
    for table in filter(None, tables):
        count = clickhouse(
            f"SELECT count() FROM system.`{table}` WHERE position(toString(tuple(*)), reverse({{r:String}})) > 0",
            {"r": needle[::-1]},
        )
        if count != "0":
            hits.append(f"system.{table} ({count} rows)")
    if needle in container_logs("clickhouse"):
        hits.append("clickhouse container output")
    return hits


def container_logs(service: str) -> str:
    result = subprocess.run([*COMPOSE, "logs", "--no-color", "--no-log-prefix", service], capture_output=True, text=True, check=True)
    return result.stdout + result.stderr


CLICKHOUSE_CONFIG = ROOT / "config" / "clickhouse"


def check_clickhouse(results: Results) -> None:
    # Ticket 3-01 ships config/clickhouse/: the log-leak finding becomes a hard check.
    enforced = CLICKHOUSE_CONFIG.is_dir()
    assert enforced, "config/clickhouse/ is required from 3-01; privacy canary must enforce"
    print("ClickHouse (enforced)")
    canary = f"canary_{secrets.token_hex(12)}"
    control = f"control_{secrets.token_hex(12)}"
    clickhouse("SELECT count() FROM numbers(10) WHERE toString(number) = {v:String}", {"v": canary}, {"log_comment": control})
    try:
        clickhouse("SELECT throwIf(length({v:String}) > 0, 'canary error')", {"v": canary})
    except ClickHouseError:
        pass  # the error path must not log the value either
    results.check(any("query_log" in hit for hit in clickhouse_hits(control)),
                  "control: log_comment marker found in system.query_log, the search works")
    hits = clickhouse_hits(canary)
    where = ", ".join(hits)
    results.check(not hits, f"parameter value absent from system.query_log, text_log and Request URI{': found in ' + where if hits else ''}")


def psql(service: str, script: str) -> subprocess.CompletedProcess[str]:
    database = {"control-pg": "METRILARK__CONTROL_DB__DATABASE", "journal-pg": "METRILARK__JOURNAL_DB__DATABASE"}[service]
    default = {"control-pg": "metrilark", "journal-pg": "metrilark_journal"}[service]
    # The superuser each cluster was created with, as docker-compose.dev.yml names it.
    superuser = {"control-pg": "METRILARK__CONTROL_DB__USER", "journal-pg": "METRILARK_DEV_JOURNAL_ADMIN_USER"}[service]
    return subprocess.run(
        [*COMPOSE, "exec", "-T", service, "psql", "-X", "-q", "-U", os.environ.get(superuser, "metrilark"),
         "-d", os.environ.get(database, default)],
        input=script, capture_output=True, text=True, check=False,
    )


def check_postgres(results: Results, service: str) -> None:
    print(f"PostgreSQL {service}")
    canary = f"canary_{secrets.token_hex(12)}"
    control = f"control_{secrets.token_hex(12)}"
    table = f"canary_{secrets.token_hex(4)}"
    # Extended protocol through \bind, as sqlx sends parameters.
    outcome = psql(service, f"""
CREATE TEMP TABLE {table} (v text UNIQUE);
INSERT INTO {table} VALUES ($1) \\bind {canary} \\g
INSERT INTO {table} VALUES ($1) \\bind {canary} \\g
SELECT * FROM "{control}";
""")
    results.check("duplicate key" in outcome.stderr, "a unique-key violation happened (the canary path ran)")
    logs = container_logs(service)
    results.check(control in logs, "control: an error message marker reached the server log, the search works")
    results.check(canary not in logs, "parameter value absent from the server log")


def support() -> Any:
    """Resolve the common harness without depending on the caller's sys.path."""
    name = "caddy_support"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


def reports() -> Any:
    return support().sibling("privacy_canary_reports")


def decoded_text(source: str) -> str:
    """Expose literal, JSON escaped and percent-encoded representations."""
    for _ in range(2):
        source = urllib.parse.unquote(source)
        source = re.sub(r"\\u([0-9a-fA-F]{4})", lambda match: chr(int(match[1], 16)), source)
    return source


def has_any_address(text: str) -> bool:
    return support().has_address(text)


def check_source(results: Results, name: str, source: str, controls: tuple[str, ...] | None,
                 reversed_needles: dict[str, str], *, reject_addresses: bool = False) -> bool:
    """Each searched source proves its own collection, even when no leak exists.

    Diagnostics name only the class and source, never a raw canary or response.
    Reverse needles match the database searches' convention and cannot become
    raw sensitive literals in diagnostic SQL.
    None controls allow a nonempty process stream without routed requests;
    the combined Rust request-ID check proves those controls separately.
    Returns whether the source is free of every raw class.
    """
    results.check(bool(source) and (controls is None or bool(controls)
                  and all(control and control in source for control in controls)),
                  f"{name}: {'positive controls in this source' if controls is not None else 'process output collected'}")
    unescaped = decoded_text(source)
    folded = unescaped.casefold()
    hits = [label for label, reverse in reversed_needles.items() if reverse[::-1].casefold() in folded]
    results.check(not hits, f"{name}: raw classes absent ({', '.join(hits) if hits else 'none'})")
    if reject_addresses:
        # These documents contain only this test's controlled events/results,
        # which have no legitimate literal addresses. Rejecting every IP also
        # covers Docker's actual TCP peer without guessing its NAT mapping.
        results.check(not has_any_address(unescaped), f"{name}: no literal IPv4 or IPv6 address")
    return not hits


def request_log_lines(lines: list[str], request_ids: tuple[str, ...]) -> str:
    """Select this canary's Rust records, excluding bind/startup diagnostics."""
    return "\n".join(line for line in lines if any(request_id and request_id in line for request_id in request_ids))


def check_rust_streams(results: Results, processes: tuple[Any, ...], request_ids: tuple[str, ...],
                       reversed_needles: dict[str, str], *, timeout: float = 5) -> None:
    complete = support().wait_for(lambda: all(
        request_id and any(process.logged(request_id) for process in processes)
        for request_id in request_ids), timeout)
    results.check(len(processes) == 2 and bool(request_ids)
                  and len(set(request_ids)) == len(request_ids) and complete,
                  "Rust ingest combined streams: every accepted/refused request ID observed")
    for index, process in enumerate(processes):
        own_ids = tuple(request_id for request_id in request_ids if request_id and process.logged(request_id))
        check_source(results, f"Rust ingest {index + 1} stdout+stderr", "".join(process.lines), own_ids or None, reversed_needles)
    for index, request_id in enumerate(request_ids):
        source = "\n".join(request_log_lines(process.lines, (request_id,)) for process in processes)
        check_source(results, f"Rust canary request {index + 1} records", source, (request_id,),
                     reversed_needles, reject_addresses=True)


def cleaned_payload_ok(payload: str, control: str) -> bool:
    try:
        document = json.loads(payload)
    except ValueError:
        return False
    if not isinstance(document, dict) or not isinstance(document.get("url"), dict):
        return False
    properties = document.get("properties", {})
    return (isinstance(properties, dict) and properties.get("plan") == control
            and properties.get("contact") == "[redacted]" and "email" not in properties
            and properties.get("network") == "[redacted]"
            and document.get("url", {}).get("path") == "/profile/:redacted")


def check_business_key_store(results: Results, rows: list[dict[str, Any]], server_event_id: str,
                             reversed_needles: dict[str, str]) -> None:
    # privacy.md: the key store keeps only bk_tag (HMAC), never the plaintext.
    results.check([row.get("original_event_id") for row in rows] == [server_event_id]
                  and all(re.fullmatch(r"\\x[0-9a-f]{32}", str(row.get("bk_tag", ""))) for row in rows),
                  "journal.dedup_business_key: one 16-byte tag, only for the server event")
    check_source(results, "journal.dedup_business_key all columns", json.dumps(rows), (server_event_id,),
                 reversed_needles, reject_addresses=True)


def caddy_debug_issues(records: list[dict[str, Any]], control: str) -> list[str]:
    debug = [record for record in records if str(record.get("level", "")).upper() == "DEBUG"]
    issues = []
    if not debug:
        issues.append("empty DEBUG stream")
    if not any(record.get("logger") == "http.handlers.reverse_proxy"
               and isinstance(record.get("request"), dict)
               and str(record["request"].get("uri", "")).split("?", 1)[0] == f"/{control}" for record in debug):
        issues.append("missing real reverse-proxy DEBUG request control")
    if any(str(record.get("logger", "")).split(".")[0] == "events"
           or str(record.get("logger", "")) == "http.stdlib"
           or str(record.get("logger", "")).startswith("http.stdlib.") for record in records):
        issues.append("excluded http.stdlib/events logger reached the stream")
    return issues


def has_debug_client_ip(source: str, client_ip: str) -> bool:
    # Check every field and record, while allowing unrelated infrastructure IPs.
    source = decoded_text(source)
    return bool(client_ip) and re.search(r"(?<!\d)" + re.escape(client_ip) + r"(?!\d)", source) is not None


def caddy_control_issues(records: list[dict[str, Any]], client_ip: str) -> list[str]:
    # The peer must come from net/http's TCP error, never a spoofed header.
    pattern = r"TLS handshake error from " + re.escape(client_ip) + r":[0-9]+:"
    if not client_ip or not any(record.get("logger") == "http.stdlib"
                                and re.search(pattern, str(record.get("msg", ""))) for record in records):
        return ["missing http.stdlib TCP probe message with actual client IP (non-vacuity)"]
    return []


def record_strings(value: Any) -> Iterator[str]:
    if isinstance(value, dict):
        for key, item in value.items():
            yield str(key)
            yield from record_strings(item)
    elif isinstance(value, list):
        for item in value:
            yield from record_strings(item)
    elif value is not None:
        yield str(value)


def check_caddy_stream(results: Results, name: str, source: str, controls: tuple[str, ...],
                       reversed_needles: dict[str, str], *, client_ip: str | None = None) -> None:
    # Parsing JSON first would discard a foreign logger's plaintext leak.
    check_source(results, name, source, controls, reversed_needles)
    records = support().log_records(source)
    results.check(bool(controls) and all(any(
        isinstance(record.get("request"), dict) and record["request"].get("uri") == f"/{control}"
        for record in records) for control in controls),
        f"{name}: parsed exact request URI controls")
    if client_ip is not None:
        results.check(bool(client_ip) and not has_debug_client_ip(source, client_ip),
                      f"{name}: actual probe client IP absent from the raw stream")
        return
    # Other requests/startup may legitimately name upstream or listening
    # sockets, so only this request's records must hold no address at all.
    # Match decoded text: an escaped control must not hide a second record.
    request_records = [record for record in records
                       if any(control in decoded_text(json.dumps(record)) for control in controls)]
    results.check(bool(request_records) and not any(
        has_any_address(decoded_text(text)) for record in request_records for text in record_strings(record)),
        f"{name}: no address in any field of the request records")
    # Keep Compose prefixes and non-JSON request lines: parsing alone can
    # discard an address beside an otherwise clean request record.
    request_source = "\n".join(line for line in source.splitlines()
                               if any(control and control in decoded_text(line) for control in controls))
    check_source(results, f"{name} request raw records", request_source, controls, {}, reject_addresses=True)


def private_docker(*args: str, input: str | None = None, check: bool = True, discard_output: bool = False) -> str:
    destination = subprocess.DEVNULL if discard_output else subprocess.PIPE
    outcome = subprocess.run(["docker", *args], input=input, stdout=destination, stderr=destination, text=True, timeout=30)
    if check and outcome.returncode:
        raise RuntimeError(f"privacy-canary: private Docker {args[0]} failed (exit {outcome.returncode})")
    return (outcome.stdout or "") + (outcome.stderr or "")


def caddy_debug_configs(adapted: dict[str, Any]) -> tuple[dict[str, Any], dict[str, Any]]:
    main = copy.deepcopy(adapted)
    main["logging"]["logs"]["default"]["level"] = "DEBUG"
    control = copy.deepcopy(main)
    default = control["logging"]["logs"]["default"]
    if "exclude" in default:
        default["exclude"] = [logger for logger in default["exclude"] if logger not in ("http.stdlib", "events")]
    return main, control


def bridge_ip(container: str) -> str:
    address = private_docker("inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", container).strip()
    try:
        peer = ipaddress.IPv4Address(address)
    except ipaddress.AddressValueError as error:
        raise RuntimeError("privacy-canary: private container needs one bridge IPv4 address") from error
    if peer.is_loopback or peer.is_unspecified:
        raise RuntimeError("privacy-canary: private client must be distinct from the loopback upstream")
    return str(peer)


@dataclass(frozen=True)
class DebugCaddy:
    main: str
    control: str
    client: str
    client_ip: str


def probe_debug_caddy(client: str, target: str, control: str, email: str,
                      headers: dict[str, str], *, query: str | None = None) -> None:
    # Keep Host/SNI and every probe input identical while changing only the target.
    private_docker("exec", client, "sh", "-c",
                   "printf '127.0.0.1 localhost\\n%s %s\\n' \"$1\" \"$2\" > /etc/hosts",
                   "privacy-client", target, support().APP)
    plain = private_docker("exec", "-i", client, "nc", "-w", "2", support().APP, "443",
                           input="GET / HTTP/1.0\r\n\r\n", check=False)
    if re.search(r"(?m)^HTTP/1\.[01] 400\b", plain) is None:
        raise RuntimeError("privacy-canary: plain HTTP on private TLS listener did not return HTTP 400")
    private_docker("exec", "-i", client, "nc", "-w", "2", support().APP, "80",
                   input="PRI * HTTP/2.0\r\n\r\nXX\r\n\r\n", discard_output=True)
    private_docker("exec", client, "wget", "-qO-", "-T", "5", "--no-check-certificate",
                   "--header", f"User-Agent: {headers['User-Agent']}",
                   "--header", f"X-Forwarded-For: {headers['X-Forwarded-For']}",
                   f"https://{support().APP}/{control}?{query or 'contact=' + email}", check=False)


@contextmanager
def debug_caddy() -> Iterator[DebugCaddy]:
    """Run main and exclusion-free control from one adaptation in isolation.

    A separate client puts every probe on one real bridge IP, so a legitimate
    loopback upstream cannot be mistaken for the client's address. No published ports.
    """
    adapted = subprocess.run([*COMPOSE, "exec", "-T", "caddy", "caddy", "adapt",
                              "--config", "/etc/caddy/Caddyfile", "--adapter", "caddyfile"],
                             capture_output=True, text=True, timeout=30)
    if adapted.returncode:
        raise RuntimeError("privacy-canary: could not adapt borrowed Caddy configuration")
    # Caddy's adapt warnings belong to stderr, not to the JSON document.
    main, control = caddy_debug_configs(json.loads(adapted.stdout))
    container = support().caddy_command("ps", "--quiet", "caddy").strip()
    if not container or "\n" in container:
        raise RuntimeError("privacy-canary: expected exactly one borrowed CI Caddy")
    image = private_docker("inspect", "--format", "{{.Config.Image}}", container).strip()
    with ExitStack() as resources:
        directory = Path(resources.enter_context(tempfile.TemporaryDirectory(prefix="privacy-debug-", dir=ROOT / "target")))
        directory.chmod(0o700)
        prefix = f"metrilark-privacy-{uuid.uuid4().hex}"
        network = f"{prefix}-network"
        resources.callback(private_docker, "network", "rm", network, check=False)
        private_docker("network", "create", "--driver", "bridge", network)
        for label, config in (("main", main), ("control", control)):
            target = directory / label
            target.mkdir()
            (target / "caddy.json").write_text(json.dumps(config))
            for child in ("data", "config"):
                (target / child).mkdir()
            name = f"{prefix}-{label}"
            # Register removal first, including Docker failures after creation.
            resources.callback(private_docker, "rm", "-f", "-v", name, check=False)
            private_docker("run", "-d", "--rm", "--name", name, "--network", network,
                           "--user", f"{os.getuid()}:{os.getgid()}",
                           "--sysctl", "net.ipv4.ip_unprivileged_port_start=0",
                           "--add-host", "host.docker.internal:host-gateway",
                           "-v", f"{target / 'caddy.json'}:/etc/caddy/caddy.json:ro",
                           "-v", f"{target / 'data'}:/data", "-v", f"{target / 'config'}:/config",
                           image, "caddy", "run", "--config", "/etc/caddy/caddy.json")
            if not support().wait_for(lambda: "serving initial configuration" in private_docker("logs", name), 15):
                raise RuntimeError("privacy-canary: private DEBUG Caddy did not start")
        client = f"{prefix}-client"
        resources.callback(private_docker, "rm", "-f", "-v", client, check=False)
        private_docker("run", "-d", "--rm", "--name", client, "--network", network,
                       "--entrypoint", "sleep", image, "300")
        yield DebugCaddy(f"{prefix}-main", f"{prefix}-control", client, bridge_ip(client))


def check_caddy(results: Results, fixture: Any, needles: dict[str, str], headers: dict[str, str]) -> None:
    control = f"privacy-probe-{uuid.uuid4().hex}"
    # Caddy removes the whole query, including SDK metadata (privacy.md).
    query = urllib.parse.urlencode({"contact": needles["email"][::-1],
                                   "business_key": needles["business_key"][::-1], "sdk": needles["sdk"][::-1]})
    support().request(fixture.ports.https, support().APP, "GET", f"/{control}?{query}", headers=headers)
    support().wait_for(lambda: control in fixture.caddy_logs(), 5)
    ordinary_logs = fixture.caddy_logs()
    check_caddy_stream(results, "Caddy ordinary logs", ordinary_logs, (control,), needles)
    with debug_caddy() as copies:
        for label, name in (("main", copies.main), ("control", copies.control)):
            probe_debug_caddy(copies.client, bridge_ip(name), control, needles['email'][::-1], headers, query=query)
            support().wait_for(lambda: control in private_docker("logs", name), 5)
            # Disposable copies have no history: keep both raw streams from startup.
            debug_logs = private_docker("logs", name)
            records = support().log_records(debug_logs)
            if label == "control":
                issues = caddy_control_issues(records, copies.client_ip)
                results.check(not issues, f"Caddy DEBUG control non-vacuity ({'; '.join(issues) if issues else 'proved'})")
            else:
                check_caddy_stream(results, "Caddy DEBUG logs", debug_logs, (control,), needles, client_ip=copies.client_ip)
                issues = caddy_debug_issues(records, control)
                results.check(not issues, f"Caddy DEBUG logger exclusions and request ({'; '.join(issues) if issues else 'proved'})")


def canary_values(token: str, server_key: str, diagnostic_token: str) -> dict[str, str]:
    """A unique value in every place privacy.md says ingest strips or never stores.

    The URL also carries the one allowed marker, a utm_campaign value the
    contract stores; it is no needle, the report canary must find it again.
    """
    raw = {"email": f"canary.{token}@example.test", "query": f"query-{token}", "server-key": server_key,
           "ua": f"Mozilla/5.0 privacy-canary/{token}", "xff": f"198.51.100.{secrets.randbelow(250) + 1}",
           "dropped-property": f"drop-{token}", "invalid-key": f"mlk_prod_sk_{secrets.token_hex(24)}",
           "business_key": f"order-{token}",
           "sdk": f"node/{int(token[:6], 16)}.{int(token[6:12], 16)}.{int(token[12:18], 16)}",
           "userinfo-user": f"user-{token}", "userinfo-password": f"pass-{token}", "click-id": f"click-{token}",
           "fragment": f"fragment-{token}", "referrer-path": f"source-{token}", "diagnostic-token": diagnostic_token}
    raw["url"] = (f"https://{raw['userinfo-user']}:{raw['userinfo-password']}@example.com/profile/{raw['email']}"
                  f"?secret={raw['query']}&gclid={raw['click-id']}&utm_campaign={reports().allowed_marker(token)}"
                  f"#{raw['fragment']}")
    raw["referrer"] = f"https://referrer.example/{raw['referrer-path']}?secret={raw['query']}"
    return raw


def check_report_api(results: Results, fixture: Any, values: Any, needles: dict[str, str]) -> None:
    """Report requests through the real API while the worker still runs."""
    probes = reports().Probes(check_source=check_source, clickhouse=clickhouse, clickhouse_hits=clickhouse_hits)
    reports().run(results, fixture, probes, values, needles, support())


def check_clickhouse_lanes(results: Results, fixture: Any, accepted_ids: tuple[str, ...],
                           needles: dict[str, str], control: str, report: Callable[[], None]) -> None:
    """Carry the accepted canary events through the real worker into ClickHouse."""
    raw = support().sibling("privacy_canary_raw")
    production, browser, diagnostic = accepted_ids
    twin = raw.plant_quarantine_twin(fixture.nodes, production)
    lanes = raw.Lanes(events_raw=(production, browser), events_raw_staging=(diagnostic,), quarantine=(twin,))
    with raw.worker_cycle(fixture) as worker:
        raw.check_raw_and_quarantine(results, clickhouse, lanes, needles, control,
                                     alive=lambda: worker.child.poll() is None)
        report()
        # Taken before worker_cycle stops it: only an exit of its own counts.
        returncode = worker.child.poll()
    is_clean = check_source(results, "Rust worker stdout+stderr", "".join(worker.lines), None, needles)
    for line in raw.early_exit_report(returncode, worker.lines, output_is_clean=is_clean):
        print(line)


def check_ingest(results: Results) -> None:
    harness = support().sibling("ingest_fixture")
    with harness.stack() as fixture:
        token = secrets.token_hex(10)
        control = f"control.{token}"
        raw = canary_values(token, fixture.server_key, fixture.issue_diagnostic_tokens()["trusted_server"])
        needles = {label: value[::-1] for label, value in raw.items()}
        headers = {"Content-Type": "application/json", "User-Agent": raw["ua"], "X-Forwarded-For": raw["xff"]}
        path = "/v1/events?" + urllib.parse.urlencode({"sdk": raw["sdk"]})
        # Server with business key, browser, and a diagnostic server event: the
        # diagnostic bill class is the staging-raw lane of the worker.
        senders = (({"Authorization": f"Bearer {fixture.server_key}"}, {"business_key": raw["business_key"]}),
                   ({"X-Metrilark-Project": fixture.public_id, "Origin": fixture.browser_origin}, {}),
                   ({"Authorization": f"Bearer {fixture.server_key}",
                     "X-Metrilark-Diagnostic": raw["diagnostic-token"]}, {}))
        accepted_ids = tuple(f"privacy-{uuid.uuid4().hex}" for _ in senders)
        refused_ids = tuple(f"privacy-refused-{uuid.uuid4().hex}" for _ in range(3))
        base = json.loads(harness.event_body())
        event = {**base, "url": raw["url"], "referrer": raw["referrer"],
                 "properties": {"plan": control, "contact": raw["email"], "email": raw["dropped-property"], "network": raw["xff"]}}
        responses = []
        for index, (event_id, (auth, server_fields)) in enumerate(zip(accepted_ids, senders)):
            response = fixture.post(json.dumps({**event, "event_id": event_id, **server_fields}).encode(),
                                    {**headers, **auth}, path=path)
            results.check(response.status == 202, f"privacy accepted {index + 1}: HTTP 202")
            responses.append((response, event_id))
        for event_id, status, auth, extra in (
            (refused_ids[0], 401, {"Authorization": f"Bearer {raw['invalid-key']}"}, {}),
            (refused_ids[1], 400, {"Authorization": f"Bearer {fixture.server_key}"}, {"schema_version": 0}),
            (refused_ids[2], 413, {"Authorization": f"Bearer {fixture.server_key}"}, {"properties": {**event["properties"], "padding": "x" * (17 * 1024)}}),
        ):
            response = fixture.post(json.dumps({**event, "event_id": event_id, "business_key": raw["business_key"], **extra}).encode(),
                                    {**headers, **auth}, path=path)
            results.check(response.status == status, f"privacy rejected: HTTP {status}")
            responses.append((response, response.headers.get("x-request-id", "")))
        for index, (response, body_control) in enumerate(responses):
            request_id = response.headers.get("x-request-id", "")
            check_source(results, f"response {index + 1} body", response.body.decode(), (body_control,), needles,
                         reject_addresses=True)
            check_source(results, f"response {index + 1} headers", json.dumps(response.headers), (request_id,), needles,
                         reject_addresses=True)
        rows = fixture.journal_rows(accepted_ids + refused_ids)
        results.check(len(rows) == len(accepted_ids) and {row.get("event_id") for row in rows} == set(accepted_ids),
                      "journal.event: exactly accepted canary rows; refusals leave none")
        for event_id in accepted_ids:
            matching = [row for row in rows if row.get("event_id") == event_id]
            row = matching[0] if len(matching) == 1 else {}
            payload = row.get("decoded_payload", "")
            check_source(results, "journal.event all columns", json.dumps(row), (event_id, control), needles,
                         reject_addresses=True)
            check_source(results, "journal.event decoded payload", payload, (control,), needles, reject_addresses=True)
            results.check(cleaned_payload_ok(payload, control), "journal payload: retained control, redacted path/contact, forbidden key deleted")
            results.check(row.get("has_business_key") is (event_id == accepted_ids[0]),
                          "journal.event: server business-key flag matches accepted event ID")
        check_business_key_store(results, fixture.business_key_rows(accepted_ids + refused_ids), accepted_ids[0], needles)
        request_ids = tuple(response.headers.get("x-request-id", "") for response, _ in responses)
        check_rust_streams(results, fixture.processes, request_ids, needles)
        check_caddy(results, fixture, needles, headers)
        values = reports().CallerValues.new(token)
        # The report markers are stored nowhere: the worker's output and tables must not hold them either.
        searched = {**needles, **values.never_stored()}
        check_clickhouse_lanes(results, fixture, accepted_ids, searched, control,
                               lambda: check_report_api(results, fixture, values, needles))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--skip-ingest", action="store_true", help="run database canaries without the real ingest/Caddy fixture")
    args = parser.parse_args(argv)
    # Mirrors step_privacy_canary: only an unsafe Linux host outside CI may skip,
    # so a stray flag can never turn a CI run green without ingest and Caddy.
    if args.skip_ingest and (sys.platform != "linux" or os.environ.get("CI") == "true"):
        parser.error("--skip-ingest is only for Linux outside CI")
    results = Results()
    check_clickhouse(results)
    for service in ("control-pg", "journal-pg"):
        check_postgres(results, service)
    if args.skip_ingest:
        # Raw and quarantine are fed only by real ingest canary events.
        print("ingest/Caddy and ClickHouse raw/quarantine: skipped (--skip-ingest)")
    else:
        check_ingest(results)
    if results.failures:
        print(f"privacy canary: {len(results.failures)} failed", file=sys.stderr)
        return 1
    print("privacy canary: database checks passed; ingest/Caddy/raw/quarantine skipped" if args.skip_ingest
          else "privacy canary: all passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
