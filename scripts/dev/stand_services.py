#!/usr/bin/env python3
"""Host processes of the local staging stand (ticket 4-14) and their settings.

    python3 -I stand_services.py allocate --state-dir DIR --repo ROOT --stand-id ID
                                          [--journal light|full] [--ingest-replicas 1|2] [--observability]
                                          [--journal-resources cpus=2,mem=2g,standby-cpus=1,standby-mem=1g]
    python3 -I stand_services.py resources-budget --journal light|full --journal-resources SPEC
    python3 -I stand_services.py discover --services-file DIR/services.env
    python3 -I stand_services.py set --services-file F KEY=VALUE...
    python3 -I stand_services.py compose-env --services-file F
    python3 -I stand_services.py get --services-file F KEY
    python3 -I stand_services.py compose-args --services-file F [--without-journal-profile]

`services.env` holds the stand's non-secret facts (`STAND_*`: ports, paths,
the compose project, the journal mode and epoch). Every secret reaches a process as a
`*_FILE`/`__FILE` path into <state>/secrets: the services run with
`METRILARK__ENV=staging-local` (4-14 S4), which accepts secrets only from
files. The ClickHouse admin password never reaches a service (B2-5): the API
reads as `query_ro`, the worker writes as `worker`.

The binaries are the stand's artifact of scripts/ci/staging_build.py
(release, `fake-providers`, never `test-hooks`) in target/staging-local.
Every service gets the fake provider's signing key, without which a build
with `fake-providers` does not start (4-04 S3); only the API lists `fake`.
The `fake-provider` process (4-04 S5) gets its `METRILARK__FAKE_PROVIDER__*`
settings and the key, and nothing else: the services refuse unknown keys,
and the fake needs no database. The API calls it on loopback, while the
payer's browser opens its checkout page at https://fake-provider.<host> on
the stand's Caddy (deploy/local-staging/stand.Caddyfile, 4-04 S15 B1): that
origin is the API's billing.fake.page_url and the dashboard's one provider
origin (METRILARK_BILLING_PROVIDER_ORIGINS, B2).

`live_stack.py up --profile staging-local` calls `start`: fake-provider,
api, ingest (and its second replica with `--ingest-replicas 2`, for the 504
drill of 4-08), worker, salt-rotator (the worker binary under that name,
ADR-0005 §3) and the Next standalone server, in that order, each until it
serves (/readyz 200).

Nothing an operator exported reaches a process: neither `METRILARK__*` nor
the `METRILARK_OPERATOR_*` superuser access of `staging-up.sh operator-env`
(stand_operator.py) is inherited.
"""
from __future__ import annotations

import argparse
import importlib.util
import ipaddress
import os
import re
import shlex
import subprocess
import sys
from collections.abc import Callable, Mapping
from pathlib import Path
from types import ModuleType

APP_HOST = "app.metrilark.localhost"
INGEST_HOST = "ingest.metrilark.localhost"
DEMO_HOST = "demo.metrilark.localhost"
FAKE_PROVIDER_HOST = "fake-provider.metrilark.localhost"
# What the dashboard accepts as an origin it sends a browser to (4-03 S2, 4-05 R2).
HTTPS_ORIGIN = re.compile(r"https://[a-z0-9.-]+:[1-9][0-9]{0,4}")
COMPOSE_FILE = "deploy/local-staging.yml"
# The journal beside it (decision D-8): light, or the dev-compose 2-01 one (4-14 S6).
JOURNAL_FILES = {"light": "deploy/local-staging.journal-light.yml", "full": "deploy/local-staging.journal-full.yml"}
# A diagnostic stand only (5-02): raised limits of the journal's containers for one run, without
# touching the committed files. Written to <state>/JOURNAL_RESOURCES_FILE, a compose file added last;
# the load runner copies STAND_JOURNAL_RESOURCES into facts.json and marks the verdict diagnostic.
# shared_buffers stays as the journal set it (256 MB light, journal-primary-init.sh): the extra memory
# is the page cache the container may keep.
JOURNAL_RESOURCES_FILE = "journal-resources.yml"
JOURNAL_RESOURCES = {"cpus": ("journal-pg", "cpus"), "mem": ("journal-pg", "mem_limit"),
                     "standby-cpus": ("journal-pg-standby", "cpus"),
                     "standby-mem": ("journal-pg-standby", "mem_limit")}
# The committed memory of each mode, MiB (journal-light.yml, docker-compose.dev.yml): the preflight
# budget grows by what a raised limit adds.
JOURNAL_DEFAULT_MIB = {"light": {"mem": 1024, "standby-mem": 512}, "full": {"mem": 3072, "standby-mem": 1024}}
RESOURCE_CPUS = re.compile(r"(?:[1-9][0-9]?|0\.[1-9]|[1-9][0-9]?\.[0-9])")
RESOURCE_MEMORY = re.compile(r"([1-9][0-9]{0,5})([mg])")
# Opt-in: the default network on a subnet the caller declares (STAND_SUBNET),
# so the declared operator address can be one of its hosts. Added only when
# both are declared; a stand that declares nothing keeps Docker's own subnet.
OPERATOR_NET_FILE = "deploy/local-staging.operator-net.yml"
# The profile the full journal's services keep from docker-compose.dev.yml.
JOURNAL_PROFILE = "journal"
# What those containers execute: scripts/ci/staging_build.py --linux.
LINUX_BIN_DIR = "target/staging-local/linux"
# The full journal's superuser, on the unix socket only (its pg_hba rejects it
# over TCP); the light journal's is the same name, so every `exec psql` holds.
JOURNAL_SUPERUSER = "postgres"
# Host ports of the full journal, which docker-compose.dev.yml publishes as fixed ones.
JOURNAL_PUBLISHED = {"METRILARK__JOURNAL_DB__PORT": "STAND_JOURNAL_PUBLISH_PORT",
                     "METRILARK_DEV_JOURNAL_STANDBY_PORT": "STAND_JOURNAL_STANDBY_PUBLISH_PORT"}
# Required by docker-compose.dev.yml for services the stand does not extend;
# extending interpolates the whole file, and nothing reads these values.
DEV_UNUSED = ("METRILARK__CONTROL_DB__PASSWORD", "METRILARK_DEV_CLICKHOUSE_MIGRATION_PASSWORD",
              "METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD", "METRILARK_DEV_CLICKHOUSE_BUILDER_PASSWORD",
              "METRILARK_DEV_CLICKHOUSE_QUERY_RO_PASSWORD", "METRILARK_DEV_CLICKHOUSE_MAINT_PASSWORD",
              "METRILARK_DEV_CLICKHOUSE_REPROCESS_PASSWORD", "METRILARK_DEV_CLICKHOUSE_BACKUP_PASSWORD",
              "METRILARK_DEV_GARAGE_RPC_SECRET", "METRILARK_DEV_GARAGE_ADMIN_TOKEN")
DEV_UNUSED_VALUE = "unused-by-the-stand"
CONTROL_DATABASE = "metrilark"
JOURNAL_DATABASE = "metrilark_journal"
CLICKHOUSE_DATABASE = "metrilark"
GARAGE_BUCKET, GARAGE_REGION = "evidence", "garage"
# Encrypted export files (4-06 S8, ADR-0007 п. 9); staging-up.sh creates it.
EXPORTS_BUCKET = "exports"
SDK_RELEASES = '["browser/0.1.0","node/0.1.0"]'
# Docker Desktop delivers Caddy's connections from 127.0.0.1.
TRUSTED_PROXIES = '["127.0.0.1"]'
# Same journal volume as .env.example's development value.
SAMPLER_VOLUME_BYTES = "42949672960"
SERVICES_KEY = re.compile(r"STAND_[A-Z0-9_]+")
# Host ports chosen before `compose up`: Caddy's HTTPS and its upstreams (D-9).
HOST_PORTS = ("HTTPS", "API", "API_OPS", "INGEST", "INGEST_OPS", "WORKER_OPS", "SALT_ROTATOR_OPS", "WEB",
              "FAKE_PROVIDER")
# The second ingest replica's listeners, with --ingest-replicas 2 only.
REPLICA_PORTS = ("INGEST_B", "INGEST_B_OPS")
INGEST_REPLICAS = (1, 2)
# What `staging-up.sh operator-env` exports; never inherited by a process.
OPERATOR_PREFIX = "METRILARK_OPERATOR_"
# Container ports Docker picks on 127.0.0.1, read back after `up`.
CONTAINER_PORTS = {
    "CONTROL_PG_PORT": ("control-pg", 5432),
    "JOURNAL_PORT": ("journal-pg", 5432),
    "JOURNAL_STANDBY_PORT": ("journal-pg-standby", 5432),
    "CLICKHOUSE_PORT": ("clickhouse", 8123),
    "GARAGE_PORT": ("garage", 3900),
    "SMTP_PORT": ("mailpit", 1025),
    "MAILPIT_PORT": ("mailpit", 8025),
    "DEMO_PORT": ("demo", 80),
}
# compose.env name -> secret file. Only the containers see these values.
COMPOSE_SECRETS = {
    "STAND_CONTROL_PG_PASSWORD": "control-pg-admin",
    "STAND_CH_ADMIN_PASSWORD": "clickhouse-admin",
    "STAND_CH_WORKER_PASSWORD": "clickhouse-worker",
    "STAND_CH_BUILDER_PASSWORD": "clickhouse-builder",
    "STAND_CH_QUERY_RO_PASSWORD": "clickhouse-query-ro",
    "STAND_CH_MAINT_PASSWORD": "clickhouse-maint",
    "STAND_CH_REPROCESS_PASSWORD": "clickhouse-reprocess",
    "STAND_CH_BACKUP_PASSWORD": "clickhouse-backup",
    "STAND_GARAGE_RPC_SECRET": "garage-rpc-secret",
    "STAND_GARAGE_ADMIN_TOKEN": "garage-admin-token",
    "STAND_GRAFANA_ADMIN_PASSWORD": "grafana-admin-password",
}
# The `fake` provider's webhook route on the API (OpenAPI receiveBillingWebhook).
FAKE_WEBHOOK_PATH = "/api/v1/billing/webhooks/fake"
FAKE_SIGNING_KEY = "fake-provider-signing-key"
# Secrets that only staging-up.sh and restore drills may read (B2-5).
OPERATOR_SECRETS = frozenset({"clickhouse-admin", "control-pg-admin", "journal-admin", "journal-operator"})


# --- services.env ------------------------------------------------------------

def read_services(path: Path) -> dict[str, str]:
    values: dict[str, str] = {}
    for number, line in enumerate(path.read_text().splitlines(), 1):
        key, separator, raw = line.partition("=")
        tokens = shlex.split(raw) if separator else []
        if not SERVICES_KEY.fullmatch(key) or len(tokens) != 1 or key in values:
            raise RuntimeError(f"{path}:{number}: invalid services entry")
        values[key] = tokens[0]
    return values


def write_services(path: Path, values: Mapping[str, str]) -> None:
    for key in values:
        if not SERVICES_KEY.fullmatch(key):
            raise RuntimeError(f"invalid services key {key!r}")
    body = "".join(f"{key}={shlex.quote(value)}\n" for key, value in values.items())
    temporary = path.with_suffix(".tmp")
    temporary.unlink(missing_ok=True)
    with open(temporary, "x", opener=lambda name, flags: os.open(name, flags, 0o600)) as sink:
        sink.write(body)
    temporary.replace(path)


def operator_ipv4_problem(address: str) -> str | None:
    """Why `address` is not one IPv4 host an operator can be, or None."""
    try:
        ip = ipaddress.IPv4Address(address)
    except ValueError:
        return "expected one journal operator IPv4 host"
    if not 1 <= ip.packed[0] <= 223 or str(ip) != address:
        return "expected one journal operator IPv4 host"
    return None


def check_operator_network(subnet: str, address: str) -> None:
    """A declared STAND_SUBNET needs a declared operator address that is one of its hosts.

    Both are inputs the caller declares (4-08 S16): nothing here reads a route or
    a Docker network. An operator address alone stays as before (no subnet)."""
    if not subnet:
        return
    if not address:
        raise RuntimeError("STAND_SUBNET is declared without STAND_JOURNAL_OPERATOR_IPV4; declare both or neither")
    try:
        network = ipaddress.IPv4Network(subnet)
    except ValueError as error:
        raise RuntimeError(f"STAND_SUBNET must be one IPv4 network such as 10.0.0.0/24, got {subnet!r}") from error
    if str(network) != subnet or not network.is_private or not 16 <= network.prefixlen <= 28:
        raise RuntimeError(f"STAND_SUBNET must be a private IPv4 network between /16 and /28, got {subnet!r}")
    problem = operator_ipv4_problem(address)
    if problem:
        raise RuntimeError(problem)
    if not network.network_address < ipaddress.IPv4Address(address) < network.broadcast_address:
        raise RuntimeError(f"STAND_JOURNAL_OPERATOR_IPV4 {address} is not a host of STAND_SUBNET {subnet}")


def journal_resources(spec: str) -> dict[str, str]:
    """`cpus=2,mem=2g,…` checked key by key; a refusal names the bad part."""
    values: dict[str, str] = {}
    for part in spec.split(","):
        key, separator, value = part.partition("=")
        if not separator or key not in JOURNAL_RESOURCES or key in values:
            raise RuntimeError(f"journal resources: {part!r} is not one of {sorted(JOURNAL_RESOURCES)}=value, "
                               "each at most once")
        pattern = RESOURCE_CPUS if key.endswith("cpus") else RESOURCE_MEMORY
        if not pattern.fullmatch(value):
            raise RuntimeError(f"journal resources: {key}={value!r} must be "
                               + ("a CPU count such as 2 or 1.5" if key.endswith("cpus") else "a size such as 2g or 768m"))
        values[key] = value
    return {key: values[key] for key in JOURNAL_RESOURCES if key in values}


def memory_mib(value: str) -> int:
    match = RESOURCE_MEMORY.fullmatch(value)
    if not match:
        raise RuntimeError(f"journal resources: {value!r} is not a size")
    return int(match[1]) * (1024 if match[2] == "g" else 1)


def resources_budget_mib(spec: str, journal: str) -> int:
    """What the raised limits add to the stand's container memory; a lower limit adds nothing."""
    defaults = JOURNAL_DEFAULT_MIB[journal]
    return sum(max(0, memory_mib(value) - defaults[key]) for key, value in journal_resources(spec).items()
               if key in defaults)


def journal_resources_compose(services: Mapping[str, str]) -> str:
    """The compose file of STAND_JOURNAL_RESOURCES, added after the journal file."""
    by_service: dict[str, list[str]] = {}
    for key, value in journal_resources(services["STAND_JOURNAL_RESOURCES"]).items():
        service, field = JOURNAL_RESOURCES[key]
        by_service.setdefault(service, []).append(f"    {field}: {value}")
    lines = ["# Written by stand_services.py for this stand only: staging-up.sh up --journal-resources.", "services:"]
    for service, fields in by_service.items():
        lines += [f"  {service}:", *fields]
    return "\n".join(lines) + "\n"


def allocate(state_dir: Path, repo: Path, stand_id: str, processes: ModuleType, ingest_replicas: int = 1,
             observability: bool = False, journal: str = "light", operator_ipv4: str = "",
             subnet: str = "", resources: str = "") -> dict[str, str]:
    check_operator_network(subnet, operator_ipv4)
    if not re.fullmatch(r"[0-9a-f]{12}", stand_id):
        raise RuntimeError("stand id must be 12 hex digits")
    if ingest_replicas not in INGEST_REPLICAS:
        raise RuntimeError(f"ingest replicas must be one of {INGEST_REPLICAS}")
    if journal not in JOURNAL_FILES:
        raise RuntimeError(f"journal must be one of {sorted(JOURNAL_FILES)}")
    values = {
        "STAND_ID": stand_id,
        "STAND_PROJECT": f"metrilark-stand-{stand_id}",
        "STAND_REPO": str(repo),
        "STAND_STATE_DIR": str(state_dir),
        "STAND_SECRETS_DIR": str(state_dir / "secrets"),
        "STAND_BIN_DIR": str(repo / "target/staging-local/release"),
        "STAND_APP_HOST": APP_HOST,
        "STAND_INGEST_HOST": INGEST_HOST,
        "STAND_DEMO_HOST": DEMO_HOST,
        "STAND_INGEST_REPLICAS": str(ingest_replicas),
        # Read back by stop, start and down, so all of them name the profile.
        "STAND_OBSERVABILITY": "1" if observability else "0",
        # Read back by every compose command: which journal file the project has.
        "STAND_JOURNAL": journal,
        "STAND_JOURNAL_OPERATOR_IPV4": operator_ipv4,
    }
    if subnet:
        values["STAND_SUBNET"] = subnet
    if resources:
        values["STAND_JOURNAL_RESOURCES"] = ",".join(f"{key}={value}"
                                                     for key, value in journal_resources(resources).items())
    names = HOST_PORTS + (REPLICA_PORTS if ingest_replicas == 2 else ())
    values.update({f"STAND_{name}_PORT": str(processes.free_port()) for name in names})
    if journal == "full":
        values["STAND_LINUX_BIN_DIR"] = str(repo / LINUX_BIN_DIR)
        values.update({key: str(processes.free_port()) for key in JOURNAL_PUBLISHED.values()})
    return values


def journal_mode(services: Mapping[str, str]) -> str:
    """A stand made before the full journal existed has the light one."""
    return services.get("STAND_JOURNAL", "light")


def host_port_names(services: Mapping[str, str]) -> tuple[str, ...]:
    """The host ports this stand allocated; the replica's only if it has one."""
    return HOST_PORTS + tuple(name for name in REPLICA_PORTS if f"STAND_{name}_PORT" in services)


def compose_files(services: Mapping[str, str]) -> list[Path]:
    repo = Path(services["STAND_REPO"])
    files = [repo / COMPOSE_FILE, repo / JOURNAL_FILES[journal_mode(services)]]
    if services.get("STAND_SUBNET") and services.get("STAND_JOURNAL_OPERATOR_IPV4"):
        files.append(repo / OPERATOR_NET_FILE)
    if services.get("STAND_JOURNAL_RESOURCES"):
        files.append(Path(services["STAND_STATE_DIR"]) / JOURNAL_RESOURCES_FILE)
    return files


def compose_profiles(services: Mapping[str, str], journal_profile: bool = True) -> list[str]:
    profiles = ["observability"] if services.get("STAND_OBSERVABILITY") == "1" else []
    if journal_mode(services) == "full" and journal_profile:
        profiles.append(JOURNAL_PROFILE)
    return profiles


def compose_command(services: Mapping[str, str], journal_profile: bool = True) -> list[str]:
    """The stand's compose project with its journal file and profiles.

    `journal_profile=False` is for a plain `up`: the full journal's services
    keep the dev profile, so `up` leaves them to staging-up.sh's ordered start,
    while exec, port, stop, logs and down see them."""
    return ["docker", "compose", "-p", services["STAND_PROJECT"],
            *(argument for path in compose_files(services) for argument in ("-f", str(path))),
            "--env-file", str(Path(services["STAND_STATE_DIR"]) / "compose.env"),
            *(argument for profile in compose_profiles(services, journal_profile) for argument in ("--profile", profile))]


def discover(services: Mapping[str, str]) -> dict[str, str]:
    found = {}
    for key, (service, port) in CONTAINER_PORTS.items():
        result = subprocess.run([*compose_command(services), "port", service, str(port)],
                                capture_output=True, text=True, timeout=60)
        binding = result.stdout.strip()
        if result.returncode or not re.fullmatch(r"127\.0\.0\.1:[1-9][0-9]{0,4}", binding):
            raise RuntimeError(f"{service}:{port} is not published on loopback: {binding or result.stderr.strip()}")
        found[f"STAND_{key}"] = binding.rsplit(":", 1)[1]
    return found


def hex_secret(secrets_dir: Path, name: str) -> str:
    value = (secrets_dir / name).read_text()
    if not re.fullmatch(r"[0-9a-f]{32,128}", value):
        raise RuntimeError(f"{name}: compose secrets must be hex")
    return value


def journal_compose_env(services: Mapping[str, str], secrets_dir: Path) -> dict[str, str]:
    """What the dev-compose journal interpolates; nothing for the light one."""
    if journal_mode(services) != "full":
        return {}
    binaries = Path(services["STAND_LINUX_BIN_DIR"])
    return {
        **dict.fromkeys(DEV_UNUSED, DEV_UNUSED_VALUE),
        "METRILARK_DEV_JOURNAL_ADMIN_USER": JOURNAL_SUPERUSER,
        "METRILARK_DEV_JOURNAL_ADMIN_PASSWORD": hex_secret(secrets_dir, "journal-admin"),
        "METRILARK__JOURNAL_DB__DATABASE": JOURNAL_DATABASE,
        **{variable: services[key] for variable, key in JOURNAL_PUBLISHED.items()},
        "METRILARK_DEV_JOURNAL_BIN": str(binaries / "metrilark"),
        "METRILARK_DEV_JOURNAL_INIT_BIN": str(binaries / "metrilark-journal-init"),
    }


def compose_env(services: Mapping[str, str], secrets_dir: Path) -> str:
    """Interpolation values of the stand's compose files, including container secrets."""
    values = {key: services[key] for key in ("STAND_ID", *(f"STAND_{name}_PORT" for name in host_port_names(services)))}
    values.update({key: hex_secret(secrets_dir, name) for key, name in COMPOSE_SECRETS.items()})
    values.update(journal_compose_env(services, secrets_dir))
    # Freeze the explicit source address (including a closed default) for this stand.
    address = services.get("STAND_JOURNAL_OPERATOR_IPV4", "")
    problem = operator_ipv4_problem(address) if address else None
    if problem:
        raise RuntimeError(problem)
    values["STAND_JOURNAL_OPERATOR_IPV4"] = address
    subnet = services.get("STAND_SUBNET", "")
    check_operator_network(subnet, address)
    if subnet:
        values["STAND_SUBNET"] = subnet
    # Prometheus scrapes the journal guards only where they exist (4-08 S5b).
    values["STAND_JOURNAL_GUARDS"] = "1" if journal_mode(services) == "full" else "0"
    return "".join(f"{key}={value}\n" for key, value in values.items())


# --- process settings --------------------------------------------------------

def secret_path(services: Mapping[str, str], name: str) -> str:
    if name in OPERATOR_SECRETS:
        raise RuntimeError(f"{name} is an operator secret; no service receives it")
    return str(Path(services["STAND_SECRETS_DIR"]) / name)


# Where a login connects: the services.env port key and the database.
CONTROL = ("STAND_CONTROL_PG_PORT", CONTROL_DATABASE)
JOURNAL = ("STAND_JOURNAL_PORT", JOURNAL_DATABASE)
JOURNAL_STANDBY = ("STAND_JOURNAL_STANDBY_PORT", JOURNAL_DATABASE)


def postgres(services: Mapping[str, str], section: str, cluster: tuple[str, str], user: str,
             secret: str, **extra: str) -> dict[str, str]:
    port_key, database = cluster
    values = {"HOST": "127.0.0.1", "PORT": services[port_key], "USER": user, "DATABASE": database,
              "PASSWORD_FILE": secret_path(services, secret), **extra}
    return {f"{section}__{key}": value for key, value in values.items()}


def clickhouse(services: Mapping[str, str], section: str, user: str, secret: str) -> dict[str, str]:
    values = {"URL": f"http://127.0.0.1:{services['STAND_CLICKHOUSE_PORT']}", "USER": user,
              "DATABASE": CLICKHOUSE_DATABASE, "PASSWORD_FILE": secret_path(services, secret)}
    return {f"{section}__{key}": value for key, value in values.items()}


def listen(services: Mapping[str, str], name: str) -> str:
    return f"127.0.0.1:{services[f'STAND_{name}_PORT']}"


def base_settings(services: Mapping[str, str]) -> dict[str, str]:
    """What every service of the stand's artifact needs to start: the
    environment, JSON logs, and the fake signing key its feature requires."""
    return {"ENV": "staging-local", "LOG__FORMAT": "json",
            "BILLING__FAKE__SIGNING_KEY__FILE": secret_path(services, FAKE_SIGNING_KEY)}


def garage(services: Mapping[str, str], section: str, bucket: str) -> dict[str, str]:
    """One Garage bucket of the stand, under the stand's one S3 key."""
    return {
        f"{section}__ENDPOINT": f"http://127.0.0.1:{services['STAND_GARAGE_PORT']}",
        f"{section}__BUCKET": bucket,
        f"{section}__REGION": GARAGE_REGION,
        f"{section}__ACCESS_KEY_ID__FILE": secret_path(services, "s3-access-key-id"),
        f"{section}__SECRET_ACCESS_KEY__FILE": secret_path(services, "s3-secret-key"),
    }


def fake_provider_origin(services: Mapping[str, str]) -> str:
    return f"http://{listen(services, 'FAKE_PROVIDER')}"


def fake_page_origin(services: Mapping[str, str]) -> str:
    """The fake checkout page as the stand's Caddy serves it over https."""
    return f"https://{FAKE_PROVIDER_HOST}:{services['STAND_HTTPS_PORT']}"


def api_settings(services: Mapping[str, str]) -> dict[str, str]:
    origin = f"https://{services['STAND_APP_HOST']}:{services['STAND_HTTPS_PORT']}"
    return {
        **base_settings(services),
        "API__LISTEN_ADDR": listen(services, "API"),
        "API__OPS_LISTEN_ADDR": listen(services, "API_OPS"),
        **postgres(services, "CONTROL_DB", CONTROL, "cp_api", "control-pg-cp-api"),
        # The readiness probe of [clickhouse] reads as the report role, not the admin.
        **clickhouse(services, "CLICKHOUSE", "query_ro", "clickhouse-query-ro"),
        **clickhouse(services, "CLICKHOUSE_QUERY", "query_ro", "clickhouse-query-ro"),
        "AUTH__ORIGIN": origin,
        "AUTH__TRUSTED_PROXIES": TRUSTED_PROXIES,
        "AUTH__MASTER_KID": "1",
        "AUTH__MASTER__FILE": secret_path(services, "auth-master"),
        "AUTH__PEPPER_KID": "1",
        "AUTH__PEPPER__FILE": secret_path(services, "auth-pepper"),
        "AUTH__SUPPRESSION_KEY__FILE": secret_path(services, "auth-suppression"),
        "AUTH__BOUNCE_PROVIDER": "fake",
        "AUTH__BOUNCE_READ_KEY__FILE": secret_path(services, "bounce-read-key"),
        "AUTH__BOUNCE_FIXTURE": str(Path(services["STAND_STATE_DIR"]) / "bounces.jsonl"),
        "AUTH__SMTP__HOST": "127.0.0.1",
        "AUTH__SMTP__PORT": services["STAND_SMTP_PORT"],
        "AUTH__SMTP__FROM": "robot@metrilark.localhost",
        # Mailpit has no certificate rustls trusts: plain SMTP with AUTH, which
        # the sender allows only to a loopback relay (4-14 D-3; staging and
        # production never). staging-local requires the AUTH (S4 switches ENV).
        "AUTH__SMTP__STARTTLS": "false",
        "AUTH__SMTP__USERNAME__FILE": secret_path(services, "smtp-username"),
        "AUTH__SMTP__PASSWORD__FILE": secret_path(services, "smtp-password"),
        **garage(services, "LIFECYCLE_COPY", GARAGE_BUCKET),
        # The API reads export files (downloadExport), the worker writes them.
        **garage(services, "EXPORTS", EXPORTS_BUCKET),
        # staging-local accepts the fake provider (4-04 D-1); staging and production refuse it.
        "BILLING__PROVIDERS": '["fake"]',
        "BILLING__FAKE__URL": fake_provider_origin(services),
        "BILLING__FAKE__PAGE_URL": fake_page_origin(services),
    }


def ingest_settings(services: Mapping[str, str], replica: int = 1) -> dict[str, str]:
    """One ingest replica; the second differs only in its listeners and its
    sampler instance id, as two production replicas do."""
    # Letters, not digits: stack.env keys are METRILARK_LIVE_[A-Z_]+.
    name = "INGEST" if replica == 1 else "INGEST_B"
    return {
        **base_settings(services),
        "INGEST__LISTEN_ADDR": listen(services, name),
        "INGEST__OPS_LISTEN_ADDR": listen(services, f"{name}_OPS"),
        "INGEST__JOURNAL_EPOCH": services["STAND_JOURNAL_EPOCH"],
        "INGEST__FINGERPRINT_CURRENT_KID": "1",
        "INGEST__FINGERPRINT_KEY_FILE": secret_path(services, "ingest-fingerprint"),
        "INGEST__TRUSTED_PROXIES": TRUSTED_PROXIES,
        "INGEST__SDK_RELEASES": SDK_RELEASES,
        "JOURNAL_SAMPLER__VOLUME_BYTES": SAMPLER_VOLUME_BYTES,
        "JOURNAL_SAMPLER__INSTANCE_ID": f"stand-{services['STAND_ID']}-ingest-{replica}",
        **postgres(services, "CONTROL_DB", CONTROL, "cp_ingest", "control-pg-cp-ingest",
                   MAX_CONNECTIONS="4"),
        **postgres(services, "JOURNAL_DB", JOURNAL, "ingest_writer", "journal-ingest-writer"),
        **postgres(services, "JOURNAL_SAMPLER_DB", JOURNAL, "budget_sampler", "journal-budget-sampler"),
    }


def worker_ops(services: Mapping[str, str]) -> dict[str, str]:
    # Both processes validate that the two ops listeners differ.
    return {"WORKER__OPS_LISTEN_ADDR": listen(services, "WORKER_OPS"),
            "SALT_ROTATOR__OPS_LISTEN_ADDR": listen(services, "SALT_ROTATOR_OPS")}


def worker_settings(services: Mapping[str, str]) -> dict[str, str]:
    return {
        **base_settings(services),
        **worker_ops(services),
        # `enabled` needs the readback actor under the PGDATA owner's uid in
        # the slot containers (4-07 S19b); the stand's native services run
        # forward_only with a WARN until its worker moves there (4-14).
        "JOURNAL_MAINT__ROUNDS": "forward_only",
        **postgres(services, "CONTROL_DB", CONTROL, "cp_janitor", "control-pg-cp-janitor"),
        **postgres(services, "COLLECTOR_DB", CONTROL, "cp_collector", "control-pg-cp-collector"),
        **postgres(services, "LEDGER_DB", CONTROL, "ledger_writer", "control-pg-ledger-writer"),
        # The deletion runner of the worker (4-06 S21) logs in as its own role.
        **postgres(services, "DELETION_RUNNER_DB", CONTROL, "cp_deletion_runner", "control-pg-cp-deletion-runner"),
        **postgres(services, "JOURNAL_MAINT_DB", JOURNAL, "journal_maint", "journal-maint"),
        **postgres(services, "JOURNAL_MAINT_STANDBY_DB", JOURNAL_STANDBY, "journal_maint", "journal-maint"),
        **postgres(services, "JOURNAL_WORKER_DB", JOURNAL, "worker_reader", "journal-worker-reader"),
        **postgres(services, "JOURNAL_LEDGER_DB", JOURNAL, "ledger_journal", "journal-ledger"),
        # Raw writes as `worker` (users.xml grants), never the admin (B2-5).
        **clickhouse(services, "CLICKHOUSE", "worker", "clickhouse-worker"),
        **clickhouse(services, "CLICKHOUSE_BUILDER", "builder", "clickhouse-builder"),
        # Deletion mutations and verifying (4-06 S16); the same file users.xml reads.
        **clickhouse(services, "CLICKHOUSE_MAINT", "maint", "clickhouse-maint"),
        **garage(services, "EXPORTS", EXPORTS_BUCKET),
        # The deletion runner's lifecycle/ copy (4-06 S21).
        **garage(services, "LIFECYCLE_COPY", GARAGE_BUCKET),
    }


def registry_run_settings(services: Mapping[str, str]) -> dict[str, str]:
    """`metrilark registry run` (4-13 B1): the worker's collector and ClickHouse
    logins and nothing else; in the CLI the ClickHouse section has its own name."""
    return {
        **postgres(services, "COLLECTOR_DB", CONTROL, "cp_collector", "control-pg-cp-collector"),
        **clickhouse(services, "CLICKHOUSE_WORKER", "worker", "clickhouse-worker"),
    }


def salt_rotator_settings(services: Mapping[str, str]) -> dict[str, str]:
    return {
        **base_settings(services),
        **worker_ops(services),
        **postgres(services, "CONTROL_DB", CONTROL, "salt_rotator", "control-pg-salt-rotator"),
    }


def fake_provider_settings(services: Mapping[str, str]) -> dict[str, str]:
    """Its own three settings only (crates/testkit/src/fake_provider/config.rs)."""
    return {
        "FAKE_PROVIDER__LISTEN": listen(services, "FAKE_PROVIDER"),
        "FAKE_PROVIDER__WEBHOOK_URL": f"http://{listen(services, 'API')}{FAKE_WEBHOOK_PATH}",
        "BILLING__FAKE__SIGNING_KEY__FILE": secret_path(services, FAKE_SIGNING_KEY),
    }


# Start order: the fake first, so the API's provider origin answers from the start.
SETTINGS = {"FAKE_PROVIDER": fake_provider_settings, "API": api_settings, "INGEST": ingest_settings,
            "WORKER": worker_settings, "SALT_ROTATOR": salt_rotator_settings}


def roles(services: Mapping[str, str]) -> list[str]:
    """The host processes of this stand in start order (Next comes last)."""
    second = ["INGEST_B"] if services.get("STAND_INGEST_REPLICAS") == "2" else []
    order = list(SETTINGS)
    at = order.index("INGEST") + 1
    return order[:at] + second + order[at:]


def settings_for(role: str, services: Mapping[str, str]) -> dict[str, str]:
    if role == "INGEST_B":
        return ingest_settings(services, replica=2)
    return SETTINGS[role](services)


def inherited_safely(key: str) -> bool:
    """A developer's shell never configures the stand, and an operator's
    exported superuser access never reaches a service."""
    return not key.startswith(("METRILARK__", OPERATOR_PREFIX))


def process_env(settings: Mapping[str, str], inherited: Mapping[str, str]) -> dict[str, str]:
    kept = {key: value for key, value in inherited.items() if inherited_safely(key)}
    return {**kept, "RUST_LOG": "info", **{f"METRILARK__{key}": value for key, value in settings.items()}}


# --- start -------------------------------------------------------------------

def salt_rotator_binary(services: Mapping[str, str]) -> Path:
    """The worker binary under the name salt-rotator, as a hard link owned by the stand."""
    directory = Path(services["STAND_STATE_DIR"]) / "bin"
    directory.mkdir(mode=0o700, exist_ok=True)
    link = directory / "salt-rotator"
    link.unlink(missing_ok=True)
    os.link(Path(services["STAND_BIN_DIR"]) / "worker", link)
    return link


def binaries(services: Mapping[str, str]) -> dict[str, Path]:
    built = Path(services["STAND_BIN_DIR"])
    paths = {"FAKE_PROVIDER": built / "fake-provider", "API": built / "api", "INGEST": built / "ingest",
             "WORKER": built / "worker"}
    for role, path in paths.items():
        if not os.access(path, os.X_OK):
            raise RuntimeError(f"No stand build of {role.lower()} at {path}; run staging-up.sh without --no-build")
    found = {**paths, "INGEST_B": paths["INGEST"], "SALT_ROTATOR": salt_rotator_binary(services)}
    return {role: found[role] for role in roles(services)}


def readiness(role: str) -> tuple[str, float]:
    """The port key each role's /readyz answers on and how long it may take."""
    # The worker is ready only after a processing cycle (CycleAliveProbe);
    # the fake serves /readyz on its one listener (4-14 S7).
    return {"FAKE_PROVIDER": ("FAKE_PROVIDER", 30), "API": ("API_OPS", 60), "INGEST": ("INGEST_OPS", 60),
            "INGEST_B": ("INGEST_B_OPS", 60), "WORKER": ("WORKER_OPS", 180),
            "SALT_ROTATOR": ("SALT_ROTATOR_OPS", 60)}[role]


def ready_probe(processes: ModuleType, port: int) -> Callable[[], bool]:
    return lambda: processes.http_status(port, "/readyz") == 200


def start_service(processes: ModuleType, role: str, binary: Path, services: Mapping[str, str],
                  state: dict[str, str], logs: Path) -> dict[str, str]:
    probe_name, timeout = readiness(role)
    port = int(services[f"STAND_{probe_name}_PORT"])
    values = {f"METRILARK_LIVE_{probe_name}_PORT": str(port)}
    if role in ("API", "INGEST", "INGEST_B"):
        values[f"METRILARK_LIVE_{role}_PORT"] = services[f"STAND_{role}_PORT"]
    log = logs / f"{role.lower().replace('_', '-')}.log"
    env = process_env(settings_for(role, services), os.environ)
    # Ports are fixed by Caddy's upstreams (D-9): a collision fails the stand.
    return processes.start_ready_process(
        [str(binary)], env, Path(services["STAND_REPO"]), log, state, role, str(binary),
        ready_probe(processes, port), timeout, **values)


def ingest_origin(services: Mapping[str, str]) -> str:
    """The stand's ingest as Caddy serves it over https (4-03 S8)."""
    return f"https://{services['STAND_INGEST_HOST']}:{services['STAND_HTTPS_PORT']}"


# Next's own settings: never inherited from the operator's shell.
WEB_SETTINGS = ("METRILARK_ENV", "METRILARK_MOCK_API", "METRILARK_INGEST_ORIGIN", "METRILARK_BILLING_PROVIDER_ORIGINS")


def web_env(inherited: Mapping[str, str], port: int, origin: str, provider_origin: str) -> dict[str, str]:
    """Next gets two public Metrilark settings and no secret: the ingest
    origin its connection screen puts into the snippets (4-03 S2) and the
    one payment provider origin it may send the owner to (4-05 R2), both
    https. Mock builds refuse to start without their opt-in, so that opt-in
    is never inherited either, nor either origin from the operator's shell."""
    if not HTTPS_ORIGIN.fullmatch(origin):
        raise RuntimeError("web: the ingest origin must be the stand's https origin")
    if not HTTPS_ORIGIN.fullmatch(provider_origin):
        raise RuntimeError("web: the payment provider origin must be the stand's https origin")
    kept = {key: value for key, value in inherited.items() if key not in WEB_SETTINGS and inherited_safely(key)}
    return {**kept, "PORT": str(port), "HOSTNAME": "127.0.0.1", "NODE_ENV": "production",
            "METRILARK_INGEST_ORIGIN": origin, "METRILARK_BILLING_PROVIDER_ORIGINS": provider_origin}


def start_web(processes: ModuleType, frontend: Path, services: Mapping[str, str],
              state: dict[str, str], logs: Path) -> dict[str, str]:
    server = frontend / ".next/standalone/frontend/server.js"
    if not server.exists():
        raise RuntimeError(f"No Next standalone build at {server}; run staging-up.sh without --no-build.")
    subprocess.run(["node", "scripts/prepare-standalone.mjs"], cwd=frontend, check=True)
    port = int(services["STAND_WEB_PORT"])
    env = web_env(os.environ, port, ingest_origin(services), fake_page_origin(services))
    return processes.start_ready_process(
        ["node", str(server)], env, server.parent, logs / "web.log", state, "WEB", str(server),
        lambda: processes.http_status(port, "/login") < 500, 60, METRILARK_LIVE_WEB_PORT=str(port))


def start(processes: ModuleType, frontend: Path, services_file: Path, state: dict[str, str],
          logs: Path) -> dict[str, str]:
    services = read_services(services_file)
    https = services["STAND_HTTPS_PORT"]
    state = processes.remember(
        state, METRILARK_LIVE_HTTPS_PORT=https, METRILARK_LIVE_INGEST_HOST=services["STAND_INGEST_HOST"],
        METRILARK_LIVE_BASE_URL=f"https://{services['STAND_APP_HOST']}:{https}",
        METRILARK_LIVE_INGEST_URL=ingest_origin(services),
        METRILARK_LIVE_SMTP_PORT=services["STAND_SMTP_PORT"],
        METRILARK_LIVE_FAKE_PROVIDER_URL=fake_provider_origin(services),
        METRILARK_LIVE_FAKE_PROVIDER_PAGE_URL=fake_page_origin(services),
        # Compose's own name of the control plane; `live_stack.py unpaid` (4-05 B3)
        # and `registry-hold` / `registry-release` (4-13 B2).
        METRILARK_LIVE_PG_CONTAINER=f"{services['STAND_PROJECT']}-control-pg-1",
        # The stand's build and logins of `live_stack.py registry-run` (4-13 B1).
        METRILARK_LIVE_SERVICES_FILE=str(services_file),
        METRILARK_LIVE_MAILPIT_URL=f"http://127.0.0.1:{services['STAND_MAILPIT_PORT']}")
    for role, binary in binaries(services).items():
        state = start_service(processes, role, binary, services, state, logs)
    state = start_web(processes, frontend, services, state, logs)
    processes.wait_for("Caddy -> API", lambda: processes.via_caddy(
        services["STAND_APP_HOST"], int(https), "/api/session")[0] == 401, timeout=30)
    return state


# --- CLI -----------------------------------------------------------------------

def load_processes() -> ModuleType:
    """The instance live_stack.py shares, so port reservations are common."""
    name = "metrilark_stack_processes"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name("stack_processes.py"))
        if spec is None or spec.loader is None:
            raise RuntimeError("Cannot load stack_processes.py next to stand_services.py")
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        try:
            spec.loader.exec_module(module)
        except BaseException:
            del sys.modules[name]
            raise
    return sys.modules[name]


def assignment(text: str) -> tuple[str, str]:
    key, separator, value = text.partition("=")
    if not separator or not SERVICES_KEY.fullmatch(key) or not value:
        raise argparse.ArgumentTypeError(f"expected STAND_KEY=value, got {text!r}")
    return key, value


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    create = commands.add_parser("allocate")
    create.add_argument("--state-dir", required=True, type=Path)
    create.add_argument("--repo", required=True, type=Path)
    create.add_argument("--stand-id", required=True)
    create.add_argument("--ingest-replicas", type=int, choices=INGEST_REPLICAS, default=1)
    create.add_argument("--observability", action="store_true")
    create.add_argument("--journal", choices=sorted(JOURNAL_FILES), default="light")
    create.add_argument("--journal-resources", default="")
    budget = commands.add_parser("resources-budget")
    budget.add_argument("--journal", choices=sorted(JOURNAL_FILES), required=True)
    budget.add_argument("--journal-resources", required=True)
    for name in ("discover", "set", "compose-env", "get", "compose-args"):
        command = commands.add_parser(name)
        command.add_argument("--services-file", required=True, type=Path)
        if name == "set":
            command.add_argument("values", nargs="+", type=assignment)
        if name == "get":
            command.add_argument("key")
        if name == "compose-args":
            command.add_argument("--without-journal-profile", action="store_true")
    args = parser.parse_args(argv)
    try:
        if args.command == "allocate":
            state_dir = args.state_dir.resolve()
            write_services(state_dir / "services.env",
                           allocate(state_dir, args.repo.resolve(), args.stand_id, load_processes(),
                                    args.ingest_replicas, args.observability, args.journal,
                                    os.environ.get("STAND_JOURNAL_OPERATOR_IPV4", ""),
                                    os.environ.get("STAND_SUBNET", ""), args.journal_resources))
            return 0
        if args.command == "resources-budget":
            print(resources_budget_mib(args.journal_resources, args.journal))
            return 0
        services = read_services(args.services_file)
        if args.command == "get":
            print(services[args.key])
        elif args.command == "compose-args":
            # One argument per line for staging-up.sh, after `docker`.
            print("\n".join(compose_command(services, not args.without_journal_profile)[1:]))
        elif args.command == "discover":
            write_services(args.services_file, {**services, **discover(services)})
        elif args.command == "set":
            write_services(args.services_file, {**services, **dict(args.values)})
        else:
            # Beside, not inside, secrets/: that directory holds exactly the manifest.
            target = Path(services["STAND_STATE_DIR"]) / "compose.env"
            with open(target, "x", opener=lambda name, flags: os.open(name, flags, 0o600)) as sink:
                sink.write(compose_env(services, Path(services["STAND_SECRETS_DIR"])))
            if services.get("STAND_JOURNAL_RESOURCES"):
                (Path(services["STAND_STATE_DIR"]) / JOURNAL_RESOURCES_FILE).write_text(
                    journal_resources_compose(services))
    except (OSError, KeyError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"stand_services: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
