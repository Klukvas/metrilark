#!/usr/bin/env python3
"""infra-policy rules on the rendered node configuration (4-09 S8), for
staging and production, both nodes. Part of the step infra-policy; the plan
rules live in infra_policy.py.

  hardening        every container: read_only, cap_drop [ALL], no-new-privileges,
                   ulimits.core 0, a numeric non-zero user, a mem_limit; no
                   cap_add, privileged, host network, pid or ipc (ADR-0009);
  data-ports       every service but Caddy publishes ports on the node's WireGuard
                   address only (S11 widened it from the data services to all),
                   and journal-pg does publish;
  clickhouse-auth  no service gets a ClickHouse password through its environment
                   (a *_FILE path is not one), the operator's metrilark or reprocess
                   login, or a mount of the hashes; every user of users.xml loses its
                   from_env password for an included hash; no user keeps ::/0,
                   and metrilark answers on the loopback only (B2-5, D-6);
  journal-slots    the slots' PGDATA, mounts and accounts are the constants of
                   crates/ops/src/restore/core/promote_actor.rs;
  pg-logging       both clusters include the logging file of ADR-0001 §12, and
                   it holds exactly its settings;
  pg-hba           no trust over TCP, no whole-world address, and an exact
                   first-match evaluation of both files against the table of
                   4-08 P4 (replication only for the replicator from the peer
                   node, operator-only logins from the operator's address,
                   the monitor from the data network);
  app-env, app-secrets, app-settings, ingest, standby-worker
                   the application services (S10), in infra_app_rules.py;
  caddy-hsts, caddy-ingest-log, caddy-edge
                   Caddy (S11), in infra_caddy_rules.py;
  observability-prod, observability-place, observability-images, grafana-auth,
  docker-socket, prometheus-targets, postgres-exporter
                   monitoring (S12, 4-08 R3), in infra_observability_rules.py;
  host-firewall, worker-isolation, actor-sockets, slot-actors, no-snapshots
                   the hosts (S13), in infra_host_rules.py;
  journal-guards   the guards keep network_mode none and one writable metrics
                   directory each, read by node_exporter (4-08 S5b), in
                   infra_guard_rules.py;
  host-disks, tang the disks and the unlock path (S13b), in infra_disk_rules.py;
  docker-pins      Docker Engine and Compose of the nodes (S14), in infra_host_rules.py;
  pg-archive, backup-schedule
                   control-pg's WAL archive and pgBackRest options (S15b), the
                   copies' timers and sidecar (S15c), in infra_backup_rules.py;
  release-data-step
                   no service the data step of scripts/release.sh brings up
                   depends on an application, unless that step runs Compose
                   with --no-deps; the services it judges by Compose's hash,
                   and the sentinel of its self-test, have no depends_on;
                   the sentinel no healthcheck, ./ mount or env_file (5);
  release-ingest-gate
                   ingest's ops port is the one the release's ingest gate asks
                   /readyz on: its listener, published on the node's WireGuard
                   address, and Caddy's health-check port (5).
  release-api-gate the same for api: the ops port the release's api gate asks
                   /readyz on is api's listener, published on main's WireGuard
                   address, and Caddy's health-check port (5).

    python3 scripts/ci/infra_compose_policy.py        (needs PyYAML: the CI venv)
"""
from __future__ import annotations

import importlib.util
import ipaddress
import json
import re
import shlex
import sys
import xml.etree.ElementTree as ElementTree
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from ipaddress import IPv4Address, IPv6Address
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[2]
ADR_0009 = ROOT / "docs/adr/0009-tech-stack-hosting.md"
ENVIRONMENTS = ("staging", "production")
PROMOTE_ACTOR = "crates/ops/src/restore/core/promote_actor.rs"
SLOTS = ("a", "b")
NUMERIC_USER = re.compile(r"^(?P<uid>[0-9]+):[0-9]+$")
WHOLE_WORLD = ("::/0", "0.0.0.0/0")
CLICKHOUSE_SECRET = re.compile(r"CLICKHOUSE.*PASSWORD|PASSWORD.*CLICKHOUSE", re.IGNORECASE)
HASHES_FILE = "clickhouse-password-hashes.xml"
# The migration identity (B2-5) and the reprocess login: the operator's only.
OPERATOR_CLICKHOUSE = frozenset({"clickhouse-metrilark", "clickhouse-reprocess"})
LOOPBACK = ["127.0.0.1", "::1"]
# The one mount of the logging file: production's own, never another file at its target.
LOGGING_MOUNT = "./postgresql/logging.conf:/etc/postgresql/logging.conf:ro"
LOGGING = {
    "log_parameter_max_length": "0",
    "log_parameter_max_length_on_error": "0",
    "log_error_verbosity": "terse",
    "log_statement": "'none'",
    "log_min_duration_statement": "-1",
    "logging_collector": "off",
    "log_destination": "'stderr'",
}
POSTGRES_CONFIGS = ("postgresql/control.conf", "postgresql/journal.conf")
HBA_FILES = ("postgresql/control-hba.conf", "postgresql/journal-hba.conf")
# Read where this file is, not under a patched ROOT: the release script is not
# part of a synthetic tree.
RELEASE_SCRIPT = Path(__file__).resolve().parents[2] / "scripts/release.sh"
DATA_FUNCTION = "data_services"


SINGLE = "single"
# The service scripts/deploy/host-deploy.sh recreates to prove Compose's
# config --hash (its port of release.sh's compose_hash_self_test): no
# depends_on, no healthcheck, no file of the node directory, no env file.
SINGLE_HASH_SENTINEL = "web"
# Where the single host publishes what the two-node design publishes on
# WireGuard: the host's loopback, for the deploy's gates (stage 6).
SINGLE_PRIVATE_ADDRESS = "127.0.0.1"


@dataclass(frozen=True)
class Node:
    environment: str
    name: str
    values: Mapping[str, str]
    files: Mapping[str, str]
    # The render profile when it is not the environment's own (single).
    profile: str = ""
    # The host size of a single render (`render.py single --size`), "" for the full host.
    size: str = ""

    @property
    def label(self) -> str:
        return f"{self.group}/{self.name}"

    @property
    def group(self) -> str:
        """The nodes judged together (ingest instances, standby workers); each
        size of the single host is a host of its own."""
        return (self.profile or self.environment) + (f"+{self.size}" if self.size else "")

    @property
    def role(self) -> str:
        """The single host carries everything of main: its manifest secrets,
        copies, dashboard and the services release.sh compares."""
        return "main" if self.name == SINGLE else self.name

    @property
    def is_single(self) -> bool:
        return self.name == SINGLE

    @property
    def services(self) -> dict[str, dict]:
        return json.loads(self.files["compose.json"])["services"]

    @property
    def volumes(self) -> dict[str, object]:
        """Top-level named volumes: a bind device is a host path too."""
        return json.loads(self.files["compose.json"]).get("volumes") or {}

    @property
    def wireguard_address(self) -> str:
        if self.is_single:
            return SINGLE_PRIVATE_ADDRESS
        return self.values[f"nodes.{self.name}.wireguard_address"]


def check_hardening(node: Node) -> list[str]:
    problems = []
    for name, service in sorted(node.services.items()):
        where = f"{node.label} {name}"
        core = (service.get("ulimits") or {}).get("core")
        user = NUMERIC_USER.match(str(service.get("user", "")))
        failures = {
            "read_only must be true": service.get("read_only") is not True,
            "cap_drop must be [ALL]": service.get("cap_drop") != ["ALL"],
            "no-new-privileges:true missing": "no-new-privileges:true" not in (service.get("security_opt") or []),
            "ulimits.core must be 0": core not in (0, {"soft": 0, "hard": 0}),
            "user must be a numeric uid:gid other than 0": user is None or int(user.group("uid")) == 0,
            "mem_limit missing": not service.get("mem_limit"),
            "cap_add is forbidden": bool(service.get("cap_add")),
            "privileged is forbidden": service.get("privileged") is True,
        }
        failures.update({f"{key}: host is forbidden": service.get(key) == "host"
                         for key in ("network_mode", "pid", "ipc")})
        problems += [f"{where}: {message}" for message, failed in failures.items() if failed]
    return problems


def published_hosts(service: Mapping) -> list[str]:
    hosts = []
    for port in service.get("ports") or []:
        if isinstance(port, Mapping):
            hosts.append(str(port.get("host_ip", "")))
        else:
            parts = str(port).rsplit(":", 2)
            hosts.append(parts[0] if len(parts) == 3 else "")
    return hosts


def check_data_ports(node: Node) -> list[str]:
    problems = []
    for name, service in sorted(node.services.items()):
        if name == CADDY.EDGE:
            continue
        hosts = published_hosts(service)
        problems += [f"{node.label} {name}: publishes on {host or 'every address'}, "
                     f"only {node.wireguard_address} (WireGuard) is allowed"
                     for host in hosts if host != node.wireguard_address]
        if name.startswith("journal-pg-") and not hosts:
            problems.append(f"{node.label} {name}: the journal port must be published on WireGuard")
    return problems


def clickhouse_users(text: str) -> dict[str, ElementTree.Element]:
    users = ElementTree.fromstring(text).find("users")
    return {user.tag: user for user in (users if users is not None else [])}


def check_clickhouse_auth(node: Node) -> list[str]:
    problems = []
    for name, service in sorted(node.services.items()):
        environment = service.get("environment") or {}
        # A path to a mounted file is how a service gets its own login (S10);
        # a value in the environment never is.
        problems += [f"{node.label} {name}: environment {key} carries a ClickHouse password"
                     for key in sorted(environment) if CLICKHOUSE_SECRET.search(key) and not key.endswith("FILE")]
        problems += [f"{node.label} {name}: gets the operator's ClickHouse login {secret}"
                     for secret in sorted(str(item if isinstance(item, str) else item.get("source"))
                                          for item in service.get("secrets") or [])
                     if secret in OPERATOR_CLICKHOUSE]
        if name != "clickhouse":
            problems += [f"{node.label} {name}: mounts the ClickHouse password hashes"
                         for volume in service.get("volumes") or [] if HASHES_FILE in str(volume)]
    if "clickhouse/users.xml" not in node.files:
        return problems
    base = clickhouse_users(node.files["clickhouse/users.xml"])
    deployed = clickhouse_users(node.files.get("clickhouse/users.d/deployed.xml", "<clickhouse/>"))
    for user in sorted(set(base) - {"default"}):
        override = deployed.get(user)
        removed = override is not None and any(element.get("remove") == "remove"
                                               for element in override.findall("password"))
        hashed_element = override.find("password_sha256_hex") if override is not None else None
        hashed = hashed_element is not None and bool(hashed_element.get("incl"))
        if not (removed and hashed):
            problems.append(f"{node.label} users.d: {user} must drop its password for an included hash")
    for user, override in sorted(deployed.items()):
        networks = [ip.text for ip in override.iter("ip")]
        if any(network in WHOLE_WORLD for network in networks):
            problems.append(f"{node.label} users.d: {user} keeps a whole-world network")
        if user == "metrilark" and networks != LOOPBACK:
            problems.append(f"{node.label} users.d: metrilark answers on {networks}, the loopback only")
    return problems


def promote_actor_constants(root: Path = ROOT) -> dict[str, str]:
    text = (root / PROMOTE_ACTOR).read_text()
    return dict(re.findall(r'pub const ((?:PGDATA|SERVICE)_SLOT_[AB]): &str = "([^"]+)";', text))


SHELL_WRAPPER = ["/bin/bash", "-euo", "pipefail", "-c"]


def postgres_argv(service: Mapping) -> list[str]:
    """The server's command line: the entrypoint, or, for a shell wrapper that
    prepares a file first (the single host's standby, stage 6), the words of
    its one `exec postgres …` line. Anything else is returned as is, so a rule
    that looks for `-D` fails on it rather than guessing."""
    entrypoint = [str(word) for word in service.get("entrypoint") or []]
    if entrypoint[:4] != SHELL_WRAPPER:
        return entrypoint
    script = entrypoint[4] if len(entrypoint) == 5 else "\n".join(str(word) for word in service.get("command") or [])
    execs = [line.strip() for line in script.splitlines() if line.strip().startswith("exec postgres ")]
    return shlex.split(execs[0])[1:] if len(execs) == 1 else entrypoint


def check_journal_slots(node: Node, constants: Mapping[str, str]) -> list[str]:
    problems = []
    for slot in SLOTS:
        pgdata = constants.get(f"PGDATA_SLOT_{slot.upper()}", "")
        account = constants.get(f"SERVICE_SLOT_{slot.upper()}", "")
        uid = node.values.get(f"journal.slot_{slot}_uid", "")
        where = f"{node.label} slot {slot}"
        if node.values.get(f"journal.slot_{slot}_account") != account:
            problems.append(f"{where}: values.toml account is not {account!r} of {PROMOTE_ACTOR}")
        server, guard = node.services.get(f"journal-pg-{slot}"), node.services.get(f"journal-guard-{slot}")
        if server is None or guard is None:
            problems.append(f"{where}: journal-pg-{slot} and journal-guard-{slot} are required")
            continue
        slot_root = str(Path(pgdata).parent)
        entrypoint = postgres_argv(server)
        guard_pgdata = (guard.get("environment") or {}).get("METRILARK__JOURNAL_GUARD__PGDATA_PATH")
        failures = {
            f"journal-pg-{slot} must start with -D {pgdata}": "-D" not in entrypoint
            or entrypoint[entrypoint.index("-D") + 1:entrypoint.index("-D") + 2] != [pgdata],
            f"journal-pg-{slot} must mount {slot_root} at the same path":
                f"{slot_root}:{slot_root}" not in server.get("volumes", []),
            f"journal-guard-{slot} must read {pgdata}": guard_pgdata != pgdata,
            f"both containers must run as the uid of {account}":
                {server.get("user"), guard.get("user")} != {f"{uid}:{uid}"},
        }
        problems += [f"{where}: {message}" for message, failed in failures.items() if failed]
    return problems


def settings(text: str) -> dict[str, str]:
    found = {}
    for line in text.splitlines():
        match = re.match(r"^\s*([a-z_]+)\s*=\s*(.+?)\s*$", line.split("#", 1)[0])
        if match:
            found[match.group(1)] = match.group(2)
    return found


def check_pg_logging(node: Node) -> list[str]:
    if "postgresql/logging.conf" not in node.files:
        return [f"{node.label}: postgresql/logging.conf is missing"]
    problems = [] if settings(node.files["postgresql/logging.conf"]) == LOGGING else \
        [f"{node.label} logging.conf: must hold exactly {LOGGING}"]
    for config in POSTGRES_CONFIGS:
        text = node.files.get(config, "")
        if "include = '/etc/postgresql/logging.conf'" not in text:
            problems.append(f"{node.label} {config}: must include the logging file")
        overridden = sorted(set(settings(text)) & set(LOGGING))
        if overridden:
            problems.append(f"{node.label} {config}: overrides {overridden}")
    for name, service in sorted(node.services.items()):
        if "postgres" in str(postgres_argv(service)[:1]) and not any(
                str(volume) == LOGGING_MOUNT for volume in service.get("volumes", [])):
            problems.append(f"{node.label} {name}: does not mount the logging file ({LOGGING_MOUNT})")
    return problems


def hba_sources(node: Node) -> dict[str, IPv4Address | IPv6Address]:
    values = node.values
    peer = next(name for name in ("main", "secondary") if name != node.name)
    return {"operator": ipaddress.ip_address(values["network.operator_wireguard_address"]),
            "peer": ipaddress.ip_address(values[f"nodes.{peer}.wireguard_address"]),
            "self": ipaddress.ip_address(node.wireguard_address),
            "compose": ipaddress.ip_network(values["data.compose_cidr"], strict=False)[1],
            "other-wireguard": ipaddress.ip_network(values["network.wireguard_cidr"], strict=False)[200],
            "internet": ipaddress.ip_address("203.0.113.7")}


def hba_expected_admit(roles: HbaRoles, user: str, database: str, source: str) -> bool:
    """The table of the design: replication only for the replicator from the
    peer node; operator-only logins from the operator's address; the monitor
    from the data network; every other login from the data network and
    WireGuard; nothing from anywhere else, and no other database."""
    if database == "replication":
        return user == roles.replicator and source == "peer"
    if database != roles.database:
        return False
    if user in roles.operators:
        return source == "operator"
    if user == roles.replicator:
        return False
    if user == roles.monitor:
        return source == "compose"
    return source != "internet"


def hba_evaluation_problems(node: Node, hba: str, where: str) -> list[str]:
    roles, sources = hba_roles(hba, node.values), hba_sources(node)
    rules, problems = parse_hba(where, node.files.get(hba, ""), roles)
    if problems:
        return problems
    users = (roles.replicator, roles.monitor, *roles.operators, "app_login", "postgres")
    differing = [f"{user}@{database} from {name} {'admitted' if admitted else 'refused'}"
                 for user in users for database in ("replication", roles.database, "postgres")
                 for name, source in sources.items()
                 for admitted in [hba_verdict(rules, "host", database, user, source) in HBA_ADMITS]
                 if admitted != hba_expected_admit(roles, user, database, name)]
    differing += [f"{user}@{database} over the socket admitted"
                  for user in roles.operators for database in ("replication", roles.database, "postgres")
                  if hba_verdict(rules, "local", database, user, None) in HBA_ADMITS]
    if differing:
        problems.append(f"{where}: first match differs from the expected table in {len(differing)} cases, "
                        f"e.g. {'; '.join(differing[:3])}")
    return problems


def check_pg_hba(node: Node) -> list[str]:
    problems = []
    for hba in HBA_FILES:
        for number, line in enumerate(node.files.get(hba, "").splitlines(), 1):
            fields = line.split("#", 1)[0].split()
            if not fields:
                continue
            where = f"{node.label} {hba}:{number}"
            if fields[0].startswith("host") and fields[-1] == "trust":
                problems.append(f"{where}: trust over TCP")
            if any(field in WHOLE_WORLD or field == "all" and index == 3 for index, field in enumerate(fields)
                   if fields[0].startswith("host")):
                problems.append(f"{where}: whole-world address")
        problems += hba_evaluation_problems(node, hba, f"{node.label} {hba}")
    return problems


NODE_RULES: tuple[tuple[str, Callable[[Node], list[str]]], ...] = (
    ("hardening", check_hardening),
    ("data-ports", check_data_ports),
    ("clickhouse-auth", check_clickhouse_auth),
    ("pg-logging", check_pg_logging),
    ("pg-hba", check_pg_hba),
)


def nodes_of(environment: str, values: Mapping[str, str], files: Mapping[str, str]) -> list[Node]:
    return [Node(environment, name, values,
                 {path.removeprefix(f"{name}/"): text for path, text in files.items() if path.startswith(f"{name}/")})
            for name in ("main", "secondary")]


def load_rules(name: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / f"scripts/ci/{name}.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


APP = load_rules("infra_app_rules")
CADDY = load_rules("infra_caddy_rules")
OBSERVABILITY = load_rules("infra_observability_rules")
HOST = load_rules("infra_host_rules")
DISK = load_rules("infra_disk_rules")
BACKUP = load_rules("infra_backup_rules")
# Host sizes of the single profile (stage 6, п. 16): memory-budget and database-memory.
SIZE = load_rules("infra_size_rules")
GUARD = load_rules("infra_guard_rules")
# The pg_hba parser and first-match evaluator live with the host rules.
HbaRule, HbaRoles, hba_roles, parse_hba, hba_verdict = (HOST.HbaRule, HOST.HbaRoles, HOST.hba_roles, HOST.parse_hba,
                                                        HOST.hba_verdict)
HBA_ADMITS = HOST.HBA_ADMITS


class PolicyNames:
    """This module's own names, read when infra_single_rules.py calls them."""

    def __getattr__(self, name: str) -> object:
        try:
            return globals()[name]
        except KeyError:
            raise AttributeError(name) from None


# The single host (stage 6) in infra_single_rules.py: its rule list, variants
# and skipped rules (which must equal infra/single-allowlist.yml's) and its node.
SINGLE_RULES = load_rules("infra_single_rules")
SINGLE_RULES.use_policy(PolicyNames())
SINGLE_NODE_RULES = SINGLE_RULES.node_rules()
SINGLE_RULE_VARIANTS = SINGLE_RULES.SINGLE_RULE_VARIANTS
SINGLE_NOT_APPLICABLE = SINGLE_RULES.SINGLE_NOT_APPLICABLE
single_spec_problems = SINGLE_RULES.single_spec_problems
single_node = SINGLE_RULES.single_node


def release_secrets() -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location("release_secrets", ROOT / "scripts/release_secrets.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# The options release_secrets.py writes into control-pg's conf.d (S15b).
PGBACKREST_SECRET_OPTIONS = tuple(option for option, _ in release_secrets().PGBACKREST_OPTIONS)
PROD_OVERRIDE = "ops/observability/prod/observability.override.yml"


@dataclass(frozen=True)
class AppInputs:
    """What the application rules compare against (S10)."""
    manifest: Mapping[str, dict]
    stand: Mapping[str, frozenset[str]]


def app_problems(node: Node, inputs: AppInputs) -> list[str]:
    services = node.services
    return ([f"app-env: {p}" for p in APP.check_env(node.label, node.environment, services)]
            + [f"app-secrets: {p}" for p in APP.check_secrets(node.label, node.role, services, inputs.manifest)]
            + [f"app-settings: {p}" for p in APP.check_settings(node.label, services, inputs.stand)]
            + [f"ingest: {p}" for p in APP.check_ingest_pool(node.label, services)])


@dataclass(frozen=True)
class ObservabilityInputs:
    """The production values of 4-08 D-10 and the image pins (S12)."""
    override: Mapping[str, Mapping]
    pins: Mapping[str, str]


def observability_inputs(root: Path = ROOT) -> ObservabilityInputs:
    pinned = OBSERVABILITY.pins((root / "scripts/ci/versions.sh").read_text())
    try:
        import yaml
    except ModuleNotFoundError:
        # Only the offline tests run without the CI venv; main() renders with
        # PyYAML, so the step itself always reads the override.
        return ObservabilityInputs({}, pinned)
    return ObservabilityInputs(yaml.safe_load((root / PROD_OVERRIDE).read_text())["services"], pinned)


def observability_problems(node: Node, inputs: ObservabilityInputs) -> list[str]:
    services = node.services
    return ([f"observability-prod: {p}" for p in OBSERVABILITY.check_prod(node.label, node.wireguard_address,
                                                                          inputs.override, services)]
            + [f"observability-place: {p}" for p in OBSERVABILITY.check_place(node.label, node.name, services)]
            + [f"observability-images: {p}" for p in OBSERVABILITY.check_images(node.label, services, inputs.pins)]
            + [f"grafana-auth: {p}" for p in OBSERVABILITY.check_grafana(node.label, services)]
            + [f"docker-socket: {p}" for p in OBSERVABILITY.check_docker_socket(node.label, services)]
            + [f"postgres-exporter: {p}" for p in OBSERVABILITY.check_postgres_exporters(
                node.label, services, node.values["journal.database"])])


def host_problems(node: Node) -> list[str]:
    values = node.values
    accounts = {slot: values[f"journal.slot_{slot}_account"] for slot in HOST.SLOTS}
    slot_uids = [values[f"journal.slot_{slot}_uid"] for slot in HOST.SLOTS]
    return ([f"host-firewall: {p}" for p in HOST.check_firewall(node.label, node.files.get("host/etc/nftables.conf", ""),
                                                                node.services, node.wireguard_address,
                                                                values.get(f"nodes.{node.name}.local_ports", ""))]
            + [f"worker-isolation: {p}" for p in HOST.check_worker(node.label, node.services, slot_uids,
                                                                    values["journal.root"])]
            + [f"actor-sockets: {p}" for p in HOST.check_actor_sockets(node.label, node.services,
                                                                              values["host.worker_gid"],
                                                                              node.volumes)]
            + [f"slot-actors: {p}" for p in HOST.check_actors(node.label, node.files, accounts, values["journal.root"])]
            + [f"host-disks: {p}" for p in DISK.check_disks(node.label, node.files.get(DISK.INSTALLIMAGE, ""),
                                                             values["journal.root"], values["host.journal_lv_size"])]
            + [f"tang: {p}" for p in DISK.check_tang(node.label, node.name, node.files, values)]
            + [f"docker-pins: {p}" for p in HOST.check_docker(node.label, node.files.get(HOST.DOCKER_SETTINGS, ""),
                                                               ADR_0009.read_text())]
            # node-step-key and host-binary-paths, prefixed by the rules themselves.
            + HOST.install_problems(ROOT, node.label, node.files, values))


def guard_problems(node: Node) -> list[str]:
    values = node.values
    problems = [f"journal-guards: {p}" for p in GUARD.check_guards(node.label, node.services, values["journal.root"],
                                                                   values["data.textfile_dir"])]
    if node.is_single:
        problems += [f"single-journal: {p}" for p in GUARD.check_single_journal(
            node.label, node.services, postgres_argv, node.values["journal.root"])]
    return problems


def backup_problems(node: Node) -> list[str]:
    return ([f"pg-archive: {p}" for p in BACKUP.check_archive(node.label, node.files, node.services, node.values,
                                                               PGBACKREST_SECRET_OPTIONS)]
            + [f"backup-schedule: {p}" for p in BACKUP.check_schedule(node.label, node.role, node.files,
                                                                       node.services, node.values)])


def release_data_step(release_text: str) -> tuple[re.Pattern[str], re.Pattern[str], bool]:
    """From scripts/release.sh: the services its data step leaves out, the
    application services, and whether every `compose.sh up` there has --no-deps."""
    assigned = dict(re.findall(r"^([A-Z_]+)='([^']*)'$", release_text, re.M))
    body = re.search(rf"^{DATA_FUNCTION}\(\) \{{\n(.*?)^\}}\n", release_text, re.M | re.S)
    if body is None or "APP_SERVICES" not in assigned:
        raise ValueError(f"scripts/release.sh: no {DATA_FUNCTION}() or APP_SERVICES")
    left_out = re.search(r"grep -vE '([^']*)'", body.group(1))
    if left_out is None:
        raise ValueError(f"scripts/release.sh: {DATA_FUNCTION}() names no services it leaves out (grep -vE)")
    unknown = [name for name in re.findall(r"\$([A-Z_]+)", left_out.group(1)) if name not in assigned]
    if unknown:
        raise ValueError(f"scripts/release.sh: {DATA_FUNCTION}() leaves out ${unknown[0]}, which is not assigned")
    expression = re.sub(r"\$([A-Z_]+)", lambda match: assigned[match.group(1)], left_out.group(1))
    ups = re.findall(r"compose\.sh up [^\n]*", body.group(1))
    return re.compile(expression), re.compile(assigned["APP_SERVICES"]), bool(ups) and all(
        "--no-deps" in up for up in ups)


def check_data_step(node: Node, release_text: str) -> list[str]:
    """release-data-step: no service the data step brings up depends on an
    application unless the step uses --no-deps; Compose would otherwise
    recreate the applications on the new image before migrate (5)."""
    try:
        left_out, applications, no_deps = release_data_step(release_text)
    except ValueError as error:
        return [f"{node.label}: {error}"]
    if no_deps:
        return []
    problems = []
    for name, service in sorted(node.services.items()):
        if left_out.search(name):
            continue
        depends = service.get("depends_on") or []
        found = sorted(dependency for dependency in depends if applications.search(str(dependency)))
        if found:
            problems.append(f"{node.label} {name}: the data step brings it up without --no-deps and it depends on "
                            f"{found}, so Compose would recreate them there, before migrate")
    return problems


def check_hash_services(node: Node, release_text: str) -> list[str]:
    """release-data-step: a service release.sh judges by comparing Compose's
    hash with its container's label has no depends_on (`up --no-deps` leaves
    it out of the label; Compose 2.21 printed a dependency's hash for a
    dependent service). The self-test's sentinel, recreated with `up --wait`
    at the start of the data step, also has no healthcheck (`--wait` then
    waits only for it to run, it cannot hang on a check), mounts no file of
    the node directory and reads no env file. All of them run on main (5)."""
    assigned = dict(re.findall(r"^([A-Z_]+)='([^']*)'$", release_text, re.M))
    if "COMPOSE_HASH_GUARDED" not in assigned or "COMPOSE_HASH_SENTINEL" not in assigned:
        return [f"{node.label}: scripts/release.sh assigns no COMPOSE_HASH_GUARDED or COMPOSE_HASH_SENTINEL"]
    guarded, sentinels = assigned["COMPOSE_HASH_GUARDED"].split(), assigned["COMPOSE_HASH_SENTINEL"].split()
    if node.is_single:
        # release.sh's sentinel (node-exporter) is absent there; the host deploy's
        # self-test recreates SINGLE_HASH_SENTINEL instead, held to the same conditions.
        sentinels = [SINGLE_HASH_SENTINEL]
    problems = []
    for name in guarded + sentinels:
        service = node.services.get(name)
        if service is None:
            if node.role == "main":
                problems.append(f"{node.label}: release.sh compares Compose's hash of {name}, which main does not run")
            continue
        if service.get("depends_on"):
            problems.append(f"{node.label} {name}: release.sh compares Compose's hash with its label, so it must "
                            f"have no depends_on")
        if name in sentinels and (service.get("env_file") or service.get("healthcheck") or any(
                str(volume).startswith("./") for volume in service.get("volumes") or [])):
            problems.append(f"{node.label} {name}: the self-test sentinel must have no healthcheck, mount no file "
                            f"of the node directory and read no env file")
    return problems


def check_ingest_gate(node: Node, release_text: str) -> list[str]:
    """release-ingest-gate: the release's ingest gate asks /readyz at the
    node's WireGuard address and INGEST_OPS_PORT of scripts/release.sh, where
    both Caddies health-check the ingest: the ingest listens for ops on that
    port, publishes it there, and Caddy's METRILARK_INGEST_OPS_PORT names it (5)."""
    port = re.search(r"^INGEST_OPS_PORT=([0-9]+)$", release_text, re.M)
    if port is None:
        return [f"{node.label}: scripts/release.sh assigns no INGEST_OPS_PORT"]
    ingest, caddy = node.services.get("ingest"), node.services.get(CADDY.EDGE)
    if ingest is None:
        return []
    wanted, problems = port.group(1), []
    listen = str((ingest.get("environment") or {}).get("METRILARK__INGEST__OPS_LISTEN_ADDR", ""))
    if not listen.endswith(f":{wanted}"):
        problems.append(f"{node.label} ingest: its ops listener '{listen}' is not on port {wanted}, which the "
                        f"release's ingest gate asks")
    if f"{node.wireguard_address}:{wanted}:{wanted}" not in [str(item) for item in ingest.get("ports") or []]:
        problems.append(f"{node.label} ingest: does not publish {wanted}:{wanted} on its WireGuard address "
                        f"{node.wireguard_address}, where the release's ingest gate asks /readyz")
    caddy_port = str(((caddy or {}).get("environment") or {}).get("METRILARK_INGEST_OPS_PORT", ""))
    if caddy is not None and caddy_port != wanted:
        problems.append(f"{node.label} caddy: health-checks ingest on port '{caddy_port}', the release's ingest "
                        f"gate on {wanted}")
    return problems


def check_api_gate(node: Node, release_text: str) -> list[str]:
    """release-api-gate: the release's api gate asks /readyz at the node's
    WireGuard address and API_OPS_PORT of scripts/release.sh: the api listens
    for ops on that port, publishes it there, and Caddy's METRILARK_API_OPS_PORT
    names it (5)."""
    port = re.search(r"^API_OPS_PORT=([0-9]+)$", release_text, re.M)
    if port is None:
        return [f"{node.label}: scripts/release.sh assigns no API_OPS_PORT"]
    api, caddy = node.services.get("api"), node.services.get(CADDY.EDGE)
    if api is None:
        return []
    wanted, problems = port.group(1), []
    listen = str((api.get("environment") or {}).get("METRILARK__API__OPS_LISTEN_ADDR", ""))
    if not listen.endswith(f":{wanted}"):
        problems.append(f"{node.label} api: its ops listener '{listen}' is not on port {wanted}, which the "
                        f"release's api gate asks")
    if f"{node.wireguard_address}:{wanted}:{wanted}" not in [str(item) for item in api.get("ports") or []]:
        problems.append(f"{node.label} api: does not publish {wanted}:{wanted} on its WireGuard address "
                        f"{node.wireguard_address}, where the release's api gate asks /readyz")
    if caddy is None:
        problems.append(f"{node.label} caddy: service not found, cannot tie the port the release's api gate "
                        f"asks ({wanted}) to Caddy's health check of api")
        return problems
    caddy_port = str((caddy.get("environment") or {}).get("METRILARK_API_OPS_PORT", ""))
    if caddy_port != wanted:
        problems.append(f"{node.label} caddy: health-checks api on port '{caddy_port}', the release's api "
                        f"gate on {wanted}")
    return problems


def caddy_problems(node: Node) -> list[str]:
    services = node.services
    return ([f"caddy-hsts: {p}" for p in CADDY.check_hsts(node.label, node.environment, node.values["hsts.max_age"],
                                                         node.files, services.get(CADDY.EDGE))]
            + [f"caddy-ingest-log: {p}" for p in CADDY.check_ingest_log(node.label, node.files)]
            + [f"caddy-edge: {p}" for p in CADDY.check_edge(node.label, node.name, node.values["app.caddy_address"],
                                                           node.files, services, node.wireguard_address)])


def run_nodes(nodes: list[Node], constants: Mapping[str, str], inputs: AppInputs | None = None,
              observability: ObservabilityInputs | None = None, release_text: str | None = None) -> list[str]:
    inputs = inputs or AppInputs(APP.manifest_secrets(), APP.stand_keys())
    observability = observability or observability_inputs()
    release_text = RELEASE_SCRIPT.read_text() if release_text is None else release_text
    problems = []
    for node in nodes:
        for name, rule in SINGLE_NODE_RULES if node.is_single else NODE_RULES:
            problems += [f"{name}: {problem}" for problem in rule(node)]
        problems += [f"release-data-step: {problem}" for problem in check_data_step(node, release_text)
                     + check_hash_services(node, release_text)]
        problems += [f"release-ingest-gate: {problem}" for problem in check_ingest_gate(node, release_text)]
        problems += [f"release-api-gate: {problem}" for problem in check_api_gate(node, release_text)]
        problems += [f"journal-slots: {problem}" for problem in check_journal_slots(node, constants)]
        problems += app_problems(node, inputs)
        problems += caddy_problems(node)
        if node.is_single:
            problems += SINGLE_RULES.single_observability_problems(node, observability)
            problems += SINGLE_RULES.single_host_problems(node)
        else:
            problems += observability_problems(node, observability)
            problems += host_problems(node)
        problems += guard_problems(node)
        problems += backup_problems(node)
    for environment in sorted({node.group for node in nodes}):
        ingests = [(node.name, node.services["ingest"]) for node in nodes
                   if node.group == environment and "ingest" in node.services]
        if ingests:
            problems += [f"ingest: {p}" for p in APP.check_ingest_instances(environment, ingests)]
        same = [node for node in nodes if node.group == environment]
        if any(APP.metrilark_services(node.services) for node in same):
            workers = {node.name: node.services["worker"] for node in same if "worker" in node.services}
            wireguard = {node.name: node.wireguard_address for node in same}
            problems += [f"standby-worker: {p}" for p in APP.check_standby_worker(environment, workers, wireguard)]
        nodes_by_name = {node.name: node for node in same}
        if "main" in nodes_by_name and "observability/prometheus.yml" in nodes_by_name.get("secondary", same[0]).files:
            main = nodes_by_name["main"]
            problems += [f"prometheus-targets: {p}" for p in OBSERVABILITY.check_targets(
                environment, nodes_by_name["secondary"].files["observability/prometheus.yml"],
                main.wireguard_address, main.services)]
    return problems


def load_render() -> ModuleType:
    sys.dont_write_bytecode = True  # infra-secrets refuses binary files under infra/
    name = "infra_render"
    spec = importlib.util.spec_from_file_location(name, ROOT / "infra/render.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def policy_problems(nodes: list[Node], constants: Mapping[str, str]) -> list[str]:
    """Every rule over the rendered nodes of all environments: the per-node
    rules, the repository's snapshot scan and test-gate-off, which looks at
    the files of every node at once."""
    return (run_nodes(nodes, constants) + [f"no-snapshots: {p}" for p in HOST.check_no_snapshots(ROOT)]
            + HOST.gate_problems(ROOT, {node.label: list(node.files) for node in nodes}))


def main() -> int:
    render = load_render()
    constants = promote_actor_constants()
    if len(constants) != 4:
        print(f"infra-policy: {PROMOTE_ACTOR}: expected 4 slot constants, found {sorted(constants)}", file=sys.stderr)
        return 1
    nodes = []
    try:
        for environment in ENVIRONMENTS:
            values = render.load_values(environment)
            nodes += nodes_of(environment, values, render.render(values))
        nodes.append(single_node(render))
        nodes += [single_node(render, size) for size in render.SINGLE_SIZES]
    except render.RenderError as error:
        print(f"infra-policy: render: {error}", file=sys.stderr)
        return 1
    problems = policy_problems(nodes, constants) + single_spec_problems(render.load_yaml)
    for problem in problems:
        print(f"infra-policy: {problem}", file=sys.stderr)
    if problems:
        return 1
    print(f"infra-policy: {len(NODE_RULES) + 31} compose rules on {len(nodes)} rendered nodes passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
