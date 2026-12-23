#!/usr/bin/env python3
"""Offline configuration checks of observability access (4-08 S2), run by the
alert-rules step.

observability_compose_binds_only_loopback_or_wg (finding S-16): in every
compose file under deploy/ and ops/observability/, each service of profile
`observability` (every service in ops/observability/) publishes ports only on
127.0.0.1 or ${METRILARK_WG_ADDRESS}, never uses the host network, runs an
image pinned by digest exactly as scripts/ci/versions.sh pins it, and Grafana
states GF_AUTH_ANONYMOUS_ENABLED "false".

journal_guard_metrics_unpublished (4-08 S5b): in every compose file under
deploy/, a journal-guard whose METRILARK__JOURNAL_GUARD__OPS_LISTEN_ADDR is
not a loopback address (the stand's guards, scraped on the observability
network) publishes no port, also through the service it `extends`, and never
uses the host network: its /metrics stays inside the container networks.

caddy_access_logs_without_client_ip (privacy.md, ADR-0009): in every
Caddyfile of config/caddy/ and deploy/local-staging/, the ingest. site has
`log_skip` and no `log`, and every `log` filters out the client address and
headers (request>remote_ip, request>client_ip, request>headers).

    python3 scripts/ci/observability_config.py              # the check
    python3 scripts/ci/observability_config.py --self-test  # mutations, no Docker
"""

from __future__ import annotations

import argparse
import copy
import re
import sys
from collections.abc import Iterator
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
COMPOSE_GLOBS = ("deploy/*.yml", "ops/observability/**/*.yml")
CADDYFILE_GLOBS = ("config/caddy/Caddyfile", "deploy/local-staging/*.Caddyfile")
VERSIONS = ROOT / "scripts/ci/versions.sh"
PROFILE = "observability"
WG_ADDRESS = re.compile(r"\$\{METRILARK_WG_ADDRESS(?::?[?-][^}]*)?\}:")
PINNED = re.compile(r"^([A-Z0-9_]+_IMAGE)=\"([^\"]+)\"$", re.M)
GUARD_LISTEN = "METRILARK__JOURNAL_GUARD__OPS_LISTEN_ADDR"
LOOPBACK_LISTEN = ("127.", "[::1]:")
INGEST_SITE = "INGEST_HOST"
CLIENT_FIELDS = ("request>remote_ip delete", "request>client_ip delete", "request>headers delete")


def pinned_images(text: str) -> set[str]:
    return {image for _, image in PINNED.findall(text)}


def compose_documents() -> dict[str, dict]:
    documents = {}
    for pattern in COMPOSE_GLOBS:
        for path in sorted(ROOT.glob(pattern)):
            document = yaml.safe_load(path.read_text())
            if isinstance(document, dict) and isinstance(document.get("services"), dict):
                documents[str(path.relative_to(ROOT))] = document
    return documents


def observability_services(path: str, document: dict) -> Iterator[tuple[str, dict]]:
    everything = path.startswith("ops/observability/")
    for name, service in document["services"].items():
        if everything or PROFILE in (service or {}).get("profiles", []):
            yield name, service or {}


def binding_ok(port: object) -> bool:
    if isinstance(port, dict):
        return str(port.get("host_ip", "")) == "127.0.0.1" or bool(WG_ADDRESS.fullmatch(f"{port.get('host_ip', '')}:"))
    text = str(port)
    return text.startswith("127.0.0.1:") or bool(WG_ADDRESS.match(text))


def environment(service: dict) -> dict[str, str]:
    values = service.get("environment") or {}
    if isinstance(values, list):
        values = dict(item.split("=", 1) if "=" in item else (item, "") for item in values)
    return {key: str(value) for key, value in values.items()}


def observability_compose_binds_only_loopback_or_wg(documents: dict[str, dict], pinned: set[str]) -> list[str]:
    errors = []
    for path, document in documents.items():
        for name, service in observability_services(path, document):
            where = f"{path}: {name}"
            errors += [f"{where}: port {port!r} binds beyond loopback or WireGuard"
                       for port in service.get("ports", []) if not binding_ok(port)]
            if service.get("network_mode") == "host":
                errors.append(f"{where}: network_mode host binds every interface")
            image = service.get("image")
            if image is not None and image not in pinned:
                errors.append(f"{where}: image {image!r} is not a digest of scripts/ci/versions.sh")
            anonymous = environment(service).get("GF_AUTH_ANONYMOUS_ENABLED")
            is_grafana = str(image or "").startswith("grafana/grafana:") or name == "grafana"
            if (is_grafana and image is not None or anonymous is not None) and anonymous != "false":
                errors.append(f"{where}: GF_AUTH_ANONYMOUS_ENABLED must be \"false\"")
    if not any(True for path, document in documents.items() for _ in observability_services(path, document)):
        errors.append("no observability services found")
    return errors


def inherited_ports(path: Path, service: dict) -> list[object]:
    """Ports of the service and of what it `extends`, which Compose adds up."""
    ports = list(service.get("ports") or [])
    base = service.get("extends")
    if isinstance(base, dict):
        base_path = (path.parent / base["file"]).resolve() if base.get("file") else path
        base_service = yaml.safe_load(base_path.read_text())["services"][base["service"]] or {}
        ports += inherited_ports(base_path, base_service)
    return ports


def journal_guard_metrics_unpublished(documents: dict[str, dict]) -> list[str]:
    errors = []
    for path, document in documents.items():
        if not path.startswith("deploy/"):
            continue
        for name, service in document["services"].items():
            listen = environment(service or {}).get(GUARD_LISTEN)
            if listen is None or listen.startswith(LOOPBACK_LISTEN):
                continue
            where = f"{path}: {name}"
            errors += [f"{where}: guard /metrics on {listen} is published as {port!r}"
                       for port in inherited_ports(ROOT / path, service)]
            if service.get("network_mode") == "host":
                errors.append(f"{where}: guard /metrics on {listen} with network_mode host binds every interface")
    if not any(GUARD_LISTEN in environment(service or {}) for path, document in documents.items()
               if path.startswith("deploy/") for service in document["services"].values()):
        errors.append(f"no deploy/ service sets {GUARD_LISTEN}: the stand's guards are not scraped")
    return errors


def caddy_blocks(text: str) -> list[tuple[str, list[tuple[int, str]]]]:
    """Top-level blocks: header and (depth, line) of every line inside."""
    blocks: list[tuple[str, list[tuple[int, str]]]] = []
    depth = 0
    for raw in text.splitlines():
        line = re.sub(r"(^|\s)#.*$", "", raw).strip()
        if not line:
            continue
        if line.startswith("}"):
            depth -= 1
        elif depth == 0 and line.endswith("{"):
            blocks.append((line[:-1].strip(), []))
            depth = 1
            continue
        elif depth > 0:
            blocks[-1][1].append((depth, line))
        if line.endswith("{") and depth > 0:
            depth += 1
    return blocks


def log_directives(body: list[tuple[int, str]]) -> Iterator[list[str]]:
    for index, (depth, line) in enumerate(body):
        if line.split()[0] != "log":
            continue
        inside = []
        for inner_depth, inner in body[index + 1:]:
            if inner_depth <= depth:
                break
            inside.append(inner)
        yield inside


def caddy_access_logs_without_client_ip(caddyfiles: dict[str, str]) -> list[str]:
    errors, ingest_sites = [], 0
    for path, text in caddyfiles.items():
        for header, body in caddy_blocks(text):
            where = f"{path}: {header or 'global options'}"
            if INGEST_SITE in header:
                ingest_sites += 1
                top = [line.split()[0] for depth, line in body if depth == 1]
                if "log_skip" not in top or "log" in top:
                    errors.append(f"{where}: the ingest. access log must be off (log_skip, no log)")
            for inside in log_directives(body):
                missing = [field for field in CLIENT_FIELDS if field not in inside]
                if "format filter {" not in inside or missing:
                    errors.append(f"{where}: log without the client-address filter {missing or 'format filter'}")
    if ingest_sites == 0:
        errors.append("no ingest. site found in the Caddyfiles")
    return errors


def read_caddyfiles() -> dict[str, str]:
    return {str(path.relative_to(ROOT)): path.read_text()
            for pattern in CADDYFILE_GLOBS for path in sorted(ROOT.glob(pattern))}


def run_check() -> int:
    errors = observability_compose_binds_only_loopback_or_wg(compose_documents(), pinned_images(VERSIONS.read_text()))
    errors += journal_guard_metrics_unpublished(compose_documents())
    errors += caddy_access_logs_without_client_ip(read_caddyfiles())
    for error in errors:
        print(f"observability-config: {error}", file=sys.stderr)
    if not errors:
        print("observability-config: compose binds loopback/WireGuard only, Grafana anonymous off, "
              "guard /metrics unpublished, ingest. access log off, access logs without client IP")
    return 1 if errors else 0


def compose_mutations(documents: dict[str, dict]) -> dict[str, dict[str, dict]]:
    path = "deploy/local-staging.yml"

    def mutate(change) -> dict[str, dict]:
        copied = copy.deepcopy(documents)
        change(copied[path]["services"])
        return copied

    def set_env(services: dict, value: str) -> None:
        services["grafana"]["environment"]["GF_AUTH_ANONYMOUS_ENABLED"] = value

    return {
        "port without address": mutate(lambda s: s["prometheus"].update(ports=["9090:9090"])),
        "port on every interface": mutate(lambda s: s["loki"].update(ports=["0.0.0.0::3100"])),
        "long syntax on every interface": mutate(lambda s: s["grafana"].update(
            ports=[{"target": 3000, "published": 3000, "host_ip": "0.0.0.0"}])),
        "host network": mutate(lambda s: s["node-exporter"].update(network_mode="host")),
        "anonymous Grafana": mutate(lambda s: set_env(s, "true")),
        "anonymous unset": mutate(lambda s: s["grafana"]["environment"].pop("GF_AUTH_ANONYMOUS_ENABLED")),
        "unpinned image": mutate(lambda s: s["alloy"].update(image="grafana/alloy:latest")),
        "digest not in versions.sh": mutate(lambda s: s["loki"].update(
            image="grafana/loki:3.7.9@sha256:" + "0" * 64)),
    }


def guard_mutations(documents: dict[str, dict]) -> dict[str, dict[str, dict]]:
    path = "deploy/local-staging.journal-full.yml"

    def mutate(change) -> dict[str, dict]:
        copied = copy.deepcopy(documents)
        change(copied[path]["services"])
        return copied

    def base_published(services: dict) -> None:
        services["journal-guard"]["extends"] = {"file": "../docker-compose.dev.yml", "service": "control-pg"}

    return {
        "guard metrics published": mutate(lambda s: s["journal-guard"].update(ports=["9184:9184"])),
        "guard metrics published on loopback": mutate(lambda s: s["journal-guard-standby"].update(
            ports=["127.0.0.1:9184:9184"])),
        "guard extends a published service": mutate(base_published),
        "guard on host network": mutate(lambda s: s["journal-guard"].update(network_mode="host")),
        "guard listener dropped": mutate(lambda s: [s[n].update(environment={})
                                                    for n in ("journal-guard", "journal-guard-standby")]),
    }


def caddy_mutations(caddyfiles: dict[str, str]) -> dict[str, dict[str, str]]:
    path = "config/caddy/Caddyfile"
    text = caddyfiles[path]
    ingest = text.index("{$METRILARK_INGEST_HOST")
    skip = text.index("log_skip", ingest)
    app_log = text.index("request>client_ip delete", text.index("{$METRILARK_APP_HOST:app"))
    return {
        "ingest log_skip removed": {**caddyfiles, path: text[:skip] + text[skip + len("log_skip"):]},
        "ingest access log added": {**caddyfiles, path: text[:skip] + "log {\n\t\toutput stdout\n\t}\n\t" + text[skip:]},
        "dashboard log keeps client_ip": {**caddyfiles, path: text[:app_log] + text[app_log + 24:]},
    }


def self_test() -> int:
    documents, pinned, caddyfiles = compose_documents(), pinned_images(VERSIONS.read_text()), read_caddyfiles()
    failures = []
    clean = observability_compose_binds_only_loopback_or_wg(documents, pinned)
    clean += journal_guard_metrics_unpublished(documents)
    clean += caddy_access_logs_without_client_ip(caddyfiles)
    if clean:
        failures.append(f"the repository fails: {clean}")
    wg = {"x.yml": {"services": {"loki": {"profiles": [PROFILE], "ports": ["${METRILARK_WG_ADDRESS:?wg}:3100:3100"]}}}}
    if observability_compose_binds_only_loopback_or_wg(wg, pinned):
        failures.append("a WireGuard binding was rejected")
    for name, mutated in compose_mutations(documents).items():
        if not observability_compose_binds_only_loopback_or_wg(mutated, pinned):
            failures.append(f"compose mutation passed: {name}")
    for name, mutated in guard_mutations(documents).items():
        if not journal_guard_metrics_unpublished(mutated):
            failures.append(f"guard mutation passed: {name}")
    for name, mutated in caddy_mutations(caddyfiles).items():
        if not caddy_access_logs_without_client_ip(mutated):
            failures.append(f"Caddyfile mutation passed: {name}")
    for failure in failures:
        print(f"observability-config self-test: {failure}", file=sys.stderr)
    if not failures:
        print("observability-config self-test: every mutation rejected")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    return self_test() if args.self_test else run_check()


if __name__ == "__main__":
    sys.exit(main())
