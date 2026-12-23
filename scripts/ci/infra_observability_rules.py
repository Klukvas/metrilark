"""Observability rules of infra-policy (4-09 S12), on the rendered nodes.

  observability-prod     each service of ops/observability/prod/observability.override.yml
                         that a node runs has its mem_limit, command, environment and
                         ports (4-08 D-10: the production values live there);
  observability-place    Prometheus, Loki, Grafana and the blackbox probe run on the
                         secondary only; Alloy, node_exporter, cAdvisor and the two
                         PostgreSQL exporters on both;
  observability-images   every observability image is the pin of scripts/ci/versions.sh;
  grafana-auth           no anonymous access, no sign-up, the admin password as a file;
  docker-socket          only Alloy and cAdvisor mount the Docker socket, read-only:
                         the API behind it is the host's root, so the list stays short;
  postgres-exporter      each node runs a PostgreSQL exporter per cluster (4-08 R3): the
                         monitor login with the password only as a secret file, no default
                         metrics, only the collectors the PG alert rules read, the query
                         file read-only;
  prometheus-targets     every main-node target of the rendered prometheus.yml is a
                         port the main node publishes on its WireGuard address.

Data services listening on loopback or WireGuard only is the data-ports rule,
which covers every service but Caddy. Loaded by infra_compose_policy.py; the
functions take plain data so the tests need no render.
"""
from __future__ import annotations

import re
from collections.abc import Mapping

SECONDARY_ONLY = ("prometheus", "loki", "grafana", "blackbox-exporter")
POSTGRES_EXPORTERS = ("postgres-exporter-control", "postgres-exporter-journal")
BOTH_NODES = ("alloy", "node-exporter", "cadvisor", *POSTGRES_EXPORTERS)
PIN_OF = {"prometheus": "PROMETHEUS_IMAGE", "loki": "LOKI_IMAGE", "grafana": "GRAFANA_IMAGE",
          "blackbox-exporter": "BLACKBOX_EXPORTER_IMAGE", "alloy": "ALLOY_IMAGE",
          "node-exporter": "NODE_EXPORTER_IMAGE", "cadvisor": "CADVISOR_IMAGE",
          "postgres-exporter-control": "POSTGRES_EXPORTER_IMAGE",
          "postgres-exporter-journal": "POSTGRES_EXPORTER_IMAGE"}
# What each PostgreSQL exporter may do (4-08 R3): its login, secret, port and
# server; the monitor roles hold pg_read_all_stats and pg_ls_waldir() only.
EXPORTER_QUERIES = "/etc/postgres_exporter/queries.yml"
# An allowlist: any other variable could carry a password the name checks miss.
EXPORTER_ENVIRONMENT_KEYS = frozenset({"DATA_SOURCE_URI", "DATA_SOURCE_USER", "DATA_SOURCE_PASS_FILE"})
# Collectors v0.20.1 starts by default, and the three the PG alert rules read.
COLLECTORS_DEFAULT_ON = frozenset({
    "database", "locks", "replication", "replication_slots", "roles", "settings", "stat_activity",
    "stat_archiver", "stat_bgwriter", "stat_database", "stat_progress_vacuum", "stat_replication",
    "stat_user_tables", "statio_user_tables", "wal"})
COLLECTORS_KEPT = frozenset({"replication", "stat_archiver", "wal"})


def exporter_command(port: str) -> list[str]:
    return [f"--web.listen-address=:{port}", "--disable-default-metrics",
            f"--extend.query-path={EXPORTER_QUERIES}",
            *(f"--no-collector.{name}" for name in sorted(COLLECTORS_DEFAULT_ON - COLLECTORS_KEPT))]

DOCKER_SOCKET = "/var/run/docker.sock"
SOCKET_USERS = frozenset({"alloy", "cadvisor"})
OVERRIDE_WG = re.compile(r"\$\{METRILARK_WG_ADDRESS(?::\?[^}]*)?\}")
PINNED = re.compile(r'^([A-Z0-9_]+_IMAGE)="([^"]+)"$', re.M)


def pins(versions_sh: str) -> dict[str, str]:
    return dict(PINNED.findall(versions_sh))


def check_prod(label: str, wireguard: str, override: Mapping[str, Mapping], services: Mapping[str, Mapping]) -> list[str]:
    problems = []
    for name, expected in sorted(override.items()):
        service = services.get(name)
        if service is None:
            continue
        where = f"{label} {name}"
        if "mem_limit" in expected and str(service.get("mem_limit")) != str(expected["mem_limit"]):
            problems.append(f"{where}: mem_limit {service.get('mem_limit')}, the override says {expected['mem_limit']}")
        if "command" in expected and service.get("command") != expected["command"]:
            problems.append(f"{where}: command differs from the override")
        environment = service.get("environment") or {}
        problems += [f"{where}: {key} is {environment.get(key)!r}, the override says {value!r}"
                     for key, value in (expected.get("environment") or {}).items() if environment.get(key) != value]
        ports = {str(port) for port in service.get("ports") or []}
        problems += [f"{where}: lacks the override's port {wanted}"
                     for wanted in (OVERRIDE_WG.sub(wireguard, str(port)) for port in expected.get("ports") or [])
                     if wanted not in ports]
    return problems


def check_place(label: str, node: str, services: Mapping[str, Mapping]) -> list[str]:
    problems = [f"{label}: {name} runs on the secondary only" for name in SECONDARY_ONLY
                if (name in services) != (node == "secondary")]
    problems += [f"{label}: {name} missing; every node runs it" for name in BOTH_NODES if name not in services]
    return problems


def check_images(label: str, services: Mapping[str, Mapping], pinned: Mapping[str, str]) -> list[str]:
    return [f"{label} {name}: image {service.get('image')!r} is not the pin {variable} of versions.sh"
            for name, service in sorted(services.items())
            if (variable := PIN_OF.get(name)) and service.get("image") != pinned.get(variable)]


def check_grafana(label: str, services: Mapping[str, Mapping]) -> list[str]:
    grafana = services.get("grafana")
    if grafana is None:
        return []
    environment = grafana.get("environment") or {}
    expected = {"GF_AUTH_ANONYMOUS_ENABLED": "false", "GF_USERS_ALLOW_SIGN_UP": "false"}
    problems = [f"{label} grafana: {key} is {environment.get(key)!r}, must be {value!r}"
                for key, value in expected.items() if str(environment.get(key)) != value]
    if "GF_SECURITY_ADMIN_PASSWORD" in environment or not environment.get("GF_SECURITY_ADMIN_PASSWORD__FILE"):
        problems.append(f"{label} grafana: the admin password comes only as GF_SECURITY_ADMIN_PASSWORD__FILE")
    return problems


def volume_parts(volume: object) -> tuple[str, str, str]:
    if isinstance(volume, Mapping):
        return str(volume.get("source", "")), str(volume.get("target", "")), "ro" if volume.get("read_only") else ""
    parts = str(volume).split(":")
    return parts[0], parts[1] if len(parts) > 1 else parts[0], parts[2] if len(parts) > 2 else ""


def check_docker_socket(label: str, services: Mapping[str, Mapping]) -> list[str]:
    problems = []
    for name, service in sorted(services.items()):
        for source, _, mode in map(volume_parts, service.get("volumes") or []):
            if source != DOCKER_SOCKET:
                continue
            if name not in SOCKET_USERS:
                problems.append(f"{label} {name}: mounts the Docker socket; only {sorted(SOCKET_USERS)} may")
            elif "ro" not in mode.split(","):
                problems.append(f"{label} {name}: the Docker socket must be mounted read-only")
    return problems


def check_postgres_exporters(label: str, services: Mapping[str, Mapping], journal_database: str) -> list[str]:
    """Each node's two PostgreSQL exporters (4-08 R3): the monitor login with its
    password only as a mounted secret file, no default metrics, only the
    collectors the alert rules read, the query file read-only."""
    expected = {
        "postgres-exporter-control": ("9187", "cp_monitor", "control-pg-monitor",
                                      "control-pg:5432/metrilark?sslmode=disable"),
        "postgres-exporter-journal": ("9188", "monitor", "journal-monitor",
                                      f"journal-pg:5432/{journal_database}?sslmode=disable"),
    }
    problems = []
    for name, (port, login, secret, uri) in expected.items():
        service = services.get(name)
        if service is None:
            continue
        where = f"{label} {name}"
        command = [str(item) for item in service.get("command") or []]
        environment = service.get("environment") or {}
        failures = {
            "must run as 65534:65534": service.get("user") != "65534:65534",
            f"command must be exactly {exporter_command(port)} (port, no default metrics, the query file, "
            f"every default collector off but {sorted(COLLECTORS_KEPT)}; no other flag)":
                command != exporter_command(port),
            f"must log in as {login} from the secret {secret} (DATA_SOURCE_USER, DATA_SOURCE_PASS_FILE)":
                environment.get("DATA_SOURCE_USER") != login
                or environment.get("DATA_SOURCE_PASS_FILE") != f"/run/secrets/{secret}"
                or [item if isinstance(item, str) else item.get("source") for item in service.get("secrets") or []]
                != [secret],
            f"must connect to {uri} without credentials in it": environment.get("DATA_SOURCE_URI") != uri,
            f"must carry exactly the variables {sorted(EXPORTER_ENVIRONMENT_KEYS)} and nothing else":
                set(environment) != EXPORTER_ENVIRONMENT_KEYS,
            f"must mount its query file read-only at {EXPORTER_QUERIES}":
                not any(str(volume).endswith(f":{EXPORTER_QUERIES}:ro") for volume in service.get("volumes") or []),
        }
        problems += [f"{where}: {message}" for message, failed in failures.items() if failed]
    return problems


def check_targets(environment: str, prometheus_yml: str, main_wireguard: str,
                  main_services: Mapping[str, Mapping]) -> list[str]:
    wanted = set(re.findall(rf"{re.escape(main_wireguard)}:([0-9]+)", prometheus_yml))
    published = set()
    for service in main_services.values():
        for port in service.get("ports") or []:
            parts = str(port).split("/")[0].rsplit(":", 2)
            if len(parts) == 3 and parts[0] == main_wireguard:
                published.add(parts[1])
    return [f"{environment}: Prometheus scrapes {main_wireguard}:{port}, which the main node does not "
            "publish on WireGuard" for port in sorted(wanted - published)]
