"""infra-policy rules of the application services (4-09 S10), applied by
infra_compose_policy.py to every rendered node:

  app-env          every Metrilark container has METRILARK__ENV equal to its
                   environment (and web its METRILARK_ENV);
  app-secrets      no secret value in an environment: a secret-looking setting is
                   a *_FILE path under /run/secrets/ that the service mounts, and
                   every mounted secret is a manifest secret of that service on
                   that node (deploy/secrets/manifest.toml);
  app-settings     each service has at least the keys the local stand gives the
                   same role (scripts/dev/stand_services.py), except STAND_ONLY;
  ingest           ingest's control-pg pool has at least 3 connections, and the
                   two ingest replicas of an environment never share a sampler
                   instance id;
  standby-worker   both nodes run a worker (4-07 S19, option B): the secondary's
                   reads the local standby slot and writes to the primary over
                   WireGuard, the main one reaches the standby over WireGuard;
                   the single host's one worker has both slots local and reaches
                   the standby as journal-standby on the data network (stage 6).
"""
from __future__ import annotations

import importlib.util
import re
import sys
import tomllib
from collections.abc import Iterable, Mapping
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = "deploy/secrets/manifest.toml"
STAND_SERVICES = "scripts/dev/stand_services.py"
SECRETS_DIR = "/run/secrets/"
ENV_KEY = "METRILARK__ENV"
PREFIX = "METRILARK__"
# The single host pulls them from a registry namespace (stage 6): `<namespace>/metrilark-app:<tag>`.
METRILARK_IMAGE = re.compile(r"^(?:[a-z0-9]+/)?metrilark-(app|journal|web):")
# A key id (`*_KID`) names a key and is not one.
SECRET_LOOKING = re.compile(r"PASSWORD|SECRET|PEPPER|MASTER|SIGNING|TOKEN|KEY")
KEY_ID = re.compile(r"_KID$")
FILE_SETTING = re.compile(r"(?:__|_)FILE$")
# Stand role -> compose service.
ROLES = {"API": "api", "INGEST": "ingest", "WORKER": "worker", "SALT_ROTATOR": "salt-rotator"}
# Stand settings a deployed node never has: the fake payment provider exists
# only on the stand (4-04 D-1; R-4: staging and production run without one);
# the fake bounce feed's fixture file is the same kind (4-09 dry-run).
STAND_ONLY = frozenset({"BILLING__FAKE__SIGNING_KEY__FILE", "BILLING__FAKE__URL", "BILLING__FAKE__PAGE_URL",
                        "AUTH__BOUNCE_FIXTURE"})
MIN_INGEST_CONTROL_CONNECTIONS = 3
# journal-guard logs in over the socket with `trust`; its pool still wants a
# file, which holds the literal `trust-unused` (docker-compose.dev.yml).
NOT_SECRETS = frozenset({"/tmp/journal-guard.password"})


def load_module(name: str, relative: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / relative)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


class AnyStand(dict):
    """A services.env where every key has a harmless value: only the key set matters."""

    def __missing__(self, key: str) -> str:
        return "1"


def stand_keys() -> dict[str, frozenset[str]]:
    stand = load_module("stand_services_for_policy", STAND_SERVICES)
    return {service: frozenset(stand.settings_for(role, AnyStand())) for role, service in ROLES.items()}


def manifest_secrets() -> dict[str, dict]:
    manifest = tomllib.loads((ROOT / MANIFEST).read_text())
    return {entry["name"]: entry for entry in manifest["secret"]}


def metrilark_services(services: Mapping[str, dict]) -> dict[str, dict]:
    return {name: service for name, service in services.items()
            if METRILARK_IMAGE.match(str(service.get("image", "")))}


def check_env(label: str, environment: str, services: Mapping[str, dict]) -> list[str]:
    problems = []
    for name, service in sorted(metrilark_services(services).items()):
        env = service.get("environment") or {}
        if env.get(ENV_KEY) != environment:
            problems.append(f"{label} {name}: {ENV_KEY} is {env.get(ENV_KEY)!r}, not {environment!r}")
        if name == "web" and env.get("METRILARK_ENV") != environment:
            problems.append(f"{label} web: METRILARK_ENV is {env.get('METRILARK_ENV')!r}, not {environment!r}")
    return problems


def mounted_secrets(service: Mapping) -> set[str]:
    return {item if isinstance(item, str) else str(item.get("source")) for item in service.get("secrets") or []}


def check_secrets(label: str, node: str, services: Mapping[str, dict], manifest: Mapping[str, dict]) -> list[str]:
    problems = []
    for name, service in sorted(services.items()):
        mounted = mounted_secrets(service)
        for key, value in sorted((service.get("environment") or {}).items()):
            text = str(value)
            if FILE_SETTING.search(key) and text in NOT_SECRETS:
                continue
            if FILE_SETTING.search(key):
                secret = text.removeprefix(SECRETS_DIR)
                if not text.startswith(SECRETS_DIR) or secret not in mounted:
                    problems.append(f"{label} {name}: {key} must name a mounted secret under {SECRETS_DIR}")
            elif SECRET_LOOKING.search(key.removeprefix(PREFIX)) and not KEY_ID.search(key):
                problems.append(f"{label} {name}: {key} holds a value; secrets come only as *_FILE")
        for secret in sorted(mounted):
            entry = manifest.get(secret)
            if entry is None or name not in entry.get("services", []) or node not in entry.get("nodes", []):
                problems.append(f"{label} {name}: secret {secret} is not a manifest secret of {name} on {node}")
    return problems


def check_settings(label: str, services: Mapping[str, dict], stand: Mapping[str, frozenset[str]]) -> list[str]:
    problems = []
    for name, keys in sorted(stand.items()):
        if name not in services:
            continue
        deployed = {key.removeprefix(PREFIX) for key in services[name].get("environment") or {}}
        missing = sorted(keys - deployed - STAND_ONLY)
        if missing:
            problems.append(f"{label} {name}: lacks the stand's settings {missing}")
    return problems


def check_ingest_pool(label: str, services: Mapping[str, dict]) -> list[str]:
    ingest = services.get("ingest")
    if ingest is None:
        return []
    value = str((ingest.get("environment") or {}).get("METRILARK__CONTROL_DB__MAX_CONNECTIONS", ""))
    if not value.isdigit() or int(value) < MIN_INGEST_CONTROL_CONNECTIONS:
        return [f"{label} ingest: CONTROL_DB__MAX_CONNECTIONS is {value or 'unset'}, "
                f"at least {MIN_INGEST_CONTROL_CONNECTIONS}"]
    return []


def check_ingest_instances(environment: str, ingests: Iterable[tuple[str, Mapping]]) -> list[str]:
    seen: dict[str, str] = {}
    problems = []
    for node, service in ingests:
        instance = str((service.get("environment") or {}).get("METRILARK__JOURNAL_SAMPLER__INSTANCE_ID", ""))
        if not instance:
            problems.append(f"{environment}/{node} ingest: no JOURNAL_SAMPLER__INSTANCE_ID")
        elif instance in seen:
            problems.append(f"{environment}: ingest on {seen[instance]} and {node} share the instance id {instance}")
        else:
            seen[instance] = node
    return problems


SINGLE_NODE = "single"
# The single host (stage 6): one worker with both slots local, the primary by
# its alias and the standby (slot B) by its own name on the data network.
SINGLE_STANDBY_WORKER = {"JOURNAL_MAINT_DB__HOST": "journal-pg", "JOURNAL_MAINT_DB__PORT": "5432",
                         "JOURNAL_MAINT_STANDBY_DB__HOST": "journal-standby",
                         "JOURNAL_MAINT_STANDBY_DB__PORT": "5432", "JOURNAL_MAINT__LOCAL_SLOTS": "both"}


def check_standby_worker(environment: str, workers: Mapping[str, Mapping], wireguard: Mapping[str, str]) -> list[str]:
    """workers and wireguard by node name (main, secondary; or single alone)."""
    if SINGLE_NODE in wireguard:
        expected = {SINGLE_NODE: SINGLE_STANDBY_WORKER}
    else:
        expected = {
            "main": {"JOURNAL_MAINT_DB__HOST": "journal-pg",
                     "JOURNAL_MAINT_STANDBY_DB__HOST": wireguard.get("secondary")},
            "secondary": {"JOURNAL_MAINT_DB__HOST": wireguard.get("main"),
                          "JOURNAL_MAINT_STANDBY_DB__HOST": "journal-pg"},
        }
    problems = []
    for node, settings in expected.items():
        worker = workers.get(node)
        if worker is None:
            problems.append(f"{environment}/{node}: no worker; both nodes run one (4-07 S19, option B)")
            continue
        env = worker.get("environment") or {}
        problems += [f"{environment}/{node} worker: {key} is {env.get(PREFIX + key)!r}, expected {value!r}"
                     for key, value in settings.items() if env.get(PREFIX + key) != value]
    return problems
