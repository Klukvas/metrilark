"""Caddy rules of infra-policy (4-09 S11), on the rendered nodes.

  caddy-hsts        Caddy runs with METRILARK_ENV of its environment, so it imports
                    hsts_<env>, whose max-age is the environment's hsts.max_age
                    (300 in staging, 63072000 in production); neither Caddyfile
                    carries includeSubDomains or preload (ADR-0010 §6);
  caddy-ingest-log  the ingest. sites skip the access log and never open one
                    (ADR-0009: no access log on ingest.);
  caddy-edge        Caddy is the only service on a public address, there with 80,
                    443 and 443/udp only, plus /metrics (2020) on WireGuard
                    for Prometheus (S12); it takes the zone token as a file, the
                    deployed Caddyfile defines tls_dns with it before the
                    repository Caddyfile, its data-network address is the one
                    the applications trust, and only the main node serves the
                    dashboard host.

Loaded by infra_compose_policy.py; the functions take plain data so the tests
need no render.
"""
from __future__ import annotations

import re
from collections.abc import Mapping

EDGE = "caddy"
DEPLOYED = "caddy/Caddyfile"
COMMON = "caddy/Caddyfile.common"
COMMON_MOUNT = "/etc/caddy/Caddyfile.common"
TOKEN_SECRET = "dns-acme-token"
TOKEN_DIRECTIVE = re.compile(r"^\s*dns\s+(?:hetzner|cloudflare)\s+\{file\./run/secrets/dns-acme-token\}\s*$", re.M)
EDGE_PORTS = frozenset({("80", "tcp"), ("443", "tcp"), ("443", "udp")})
METRICS_PORT = ("2020", "tcp")
FORBIDDEN_HSTS = re.compile(r"includeSubDomains|preload", re.I)
INGEST_SITE = re.compile(r"^(?:https?)://\{\$METRILARK_INGEST_HOST[^}]*\}\s*\{", re.M)
ACCESS_LOG = re.compile(r"^\s*log(?:\s|\{|$)", re.M)
# The nodes that serve the dashboard host: main, and the single host (stage 6).
DASHBOARD_NODES = frozenset({"main", "single"})


def without_comments(text: str) -> str:
    return re.sub(r"(?m)(^|\s)#.*$", r"\1", text)


def block_after(text: str, start: int) -> str:
    """The body of the brace block whose `{` is the last character before start."""
    depth, index = 1, start
    while depth and index < len(text):
        depth += {"{": 1, "}": -1}.get(text[index], 0)
        index += 1
    return text[start:index - 1]


def snippet(text: str, name: str) -> str | None:
    match = re.search(rf"^\({re.escape(name)}\)\s*\{{", text, re.M)
    return block_after(text, match.end()) if match else None


def check_hsts(label: str, environment: str, max_age: str, files: Mapping[str, str],
               caddy: Mapping | None) -> list[str]:
    common = without_comments(files.get(COMMON, ""))
    problems = []
    env = str(((caddy or {}).get("environment") or {}).get("METRILARK_ENV"))
    if env != environment:
        problems.append(f"{label} caddy: METRILARK_ENV is {env!r}, so it would not import hsts_{environment}")
    body = snippet(common, f"hsts_{environment}")
    found = re.search(r"max-age=([0-9]+)", body or "")
    if found is None or found.group(1) != str(max_age):
        problems.append(f"{label}: hsts_{environment} sets max-age={found.group(1) if found else None}, "
                        f"the environment's hsts.max_age is {max_age}")
    for path in (DEPLOYED, COMMON):
        if FORBIDDEN_HSTS.search(without_comments(files.get(path, ""))):
            problems.append(f"{label} {path}: includeSubDomains or preload is forbidden (ADR-0010 §6)")
    return problems


def check_ingest_log(label: str, files: Mapping[str, str]) -> list[str]:
    common = without_comments(files.get(COMMON, ""))
    sites = [block_after(common, match.end()) for match in INGEST_SITE.finditer(common)]
    if len(sites) != 2:
        return [f"{label}: expected the https and http ingest. sites, found {len(sites)}"]
    problems = []
    for body in sites:
        if "log_skip" not in body.split():
            problems.append(f"{label}: an ingest. site lacks log_skip")
        if ACCESS_LOG.search(body):
            problems.append(f"{label}: an ingest. site opens an access log")
    return problems


def published(service: Mapping) -> list[tuple[str, str, str]]:
    """(host, published port, protocol) of each port, short or long form."""
    result = []
    for port in service.get("ports") or []:
        if isinstance(port, Mapping):
            result.append((str(port.get("host_ip", "")), str(port.get("published", "")),
                           str(port.get("protocol", "tcp"))))
            continue
        text, _, protocol = str(port).partition("/")
        parts = text.rsplit(":", 2)
        host = parts[0] if len(parts) == 3 else ""
        result.append((host, parts[-2] if len(parts) > 1 else parts[-1], protocol or "tcp"))
    return result


def secret_names(service: Mapping) -> set[str]:
    return {str(item if isinstance(item, str) else item.get("source")) for item in service.get("secrets") or []}


def check_edge(label: str, node: str, caddy_address: str, files: Mapping[str, str],
               services: Mapping[str, Mapping], wireguard: str = "") -> list[str]:
    caddy = services.get(EDGE)
    if caddy is None:
        return [f"{label}: no caddy service"]
    problems = []
    ports = published(caddy)
    public = {(port, protocol) for host, port, protocol in ports if not host}
    private_ok = all(host == wireguard and (port, protocol) == METRICS_PORT for host, port, protocol in ports if host)
    if public != EDGE_PORTS or not private_ok:
        problems.append(f"{label} caddy: publishes {sorted(ports)}, only 80, 443 and 443/udp on every address "
                        f"and {METRICS_PORT[0]} on WireGuard")
    if TOKEN_SECRET not in secret_names(caddy):
        problems.append(f"{label} caddy: lacks the secret {TOKEN_SECRET}")
    deployed = without_comments(files.get(DEPLOYED, ""))
    tls_dns = snippet(deployed, "tls_dns")
    if tls_dns is None or not TOKEN_DIRECTIVE.search(tls_dns):
        problems.append(f"{label} {DEPLOYED}: tls_dns must use dns hetzner or dns cloudflare with the {TOKEN_SECRET} file")
    imported = re.search(rf"^import\s+{re.escape(COMMON_MOUNT)}\s*$", deployed, re.M)
    if imported is None or (tls_dns is not None and deployed.index("(tls_dns)") > imported.start()):
        problems.append(f"{label} {DEPLOYED}: must define tls_dns, then import {COMMON_MOUNT}")
    address = ((caddy.get("networks") or {}).get("data") or {}).get("ipv4_address") \
        if isinstance(caddy.get("networks"), Mapping) else None
    if address != caddy_address:
        problems.append(f"{label} caddy: data-network address {address!r}, the trusted proxy is {caddy_address!r}")
    dashboard = str((caddy.get("environment") or {}).get("METRILARK_DASHBOARD", "on"))
    expected = "on" if node in DASHBOARD_NODES else "off"
    if dashboard != expected:
        problems.append(f"{label} caddy: METRILARK_DASHBOARD is {dashboard!r}, {expected!r} on the {node} node")
    return problems
