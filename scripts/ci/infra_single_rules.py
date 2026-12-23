"""infra-policy on the single host (stage 6, docs/plans/stage-6/single-host.md п. 3).

The single host gets every rule of production's main node. Where one host
replaces two, a single variant at least as strict judges it instead
(SINGLE_RULE_VARIANTS); a rule whose object does not exist on one host is
skipped (SINGLE_NOT_APPLICABLE). Both lists must equal those of
infra/single-allowlist.yml, each entry with its reason. Added for single only:

  memory-budget   the mem_limit of every service sums to at most the host's
                  budget, values single.memory_budget_mib (the server's RAM less
                  what the kernel, Docker and the page cache keep); at a host
                  size, the budget is at most that size's RAM less 3 GiB;
  database-memory PostgreSQL's and ClickHouse's own memory settings fit their
                  containers' limits in production's proportions
                  (scripts/ci/infra_size_rules.py);
  fixed-addresses the data network's dynamic pool (ip_range) holds none of the
                  fixed addresses pg_hba and the trusted proxy name;
  rewired-values  every field the spec rewires holds exactly its PINNED value
                  (and the spec's absent, added and networks sections are pinned
                  the same way: ABSENT, ADDED, PINNED_NETWORKS);
  primary-alias   only journal-pg-a answers to journal-pg.

Loaded by infra_compose_policy.py (load_rules), which hands over its own names
(use_policy): the Node type, the pg_hba evaluation and the other rule modules.
"""
from __future__ import annotations

import ipaddress
import json
import re
from collections.abc import Callable, Mapping
from pathlib import Path
from types import ModuleType
from typing import Any

SINGLE_HBA = {"control-pg": "postgresql/control-hba-single.conf",
              "journal-pg-a": "postgresql/journal-hba-single.conf",
              "journal-pg-b": "postgresql/journal-hba-single.conf"}
SINGLE_RULE_VARIANTS = frozenset({"data-ports", "pg-hba", "host-firewall", "host-disks", "standby-worker"})
# Only what has no object on one host: no secondary to place monitoring on or
# to scrape, no Tang, no root node key. Every other monitoring rule runs and
# refuses what it refuses on production (a Docker socket, an unpinned image).
SINGLE_NOT_APPLICABLE = frozenset({"observability-place", "prometheus-targets", "tang", "node-step-key"})
SINGLE_ALLOWLIST = "infra/single-allowlist.yml"
MEMORY_BUDGET = "single.memory_budget_mib"
# The ceiling of that value: the contract's server (CCX33, 32 GiB) less 4 GiB
# for the kernel, dockerd and the page cache. Raising the values' budget past
# it is refused, so the budget cannot be lifted to fit a larger limit.
MEMORY_CEILING_MIB = 32768 - 4096
MEMORY_SIZE = re.compile(r"^(?P<amount>[0-9]+)(?P<unit>[bkmg])$")
MEBIBYTES = {"b": 1 / (1 << 20), "k": 1 / 1024, "m": 1, "g": 1024}
DATA_NETWORK = "data"
# The values that name a container's fixed address on the data network.
FIXED_ADDRESS_KEYS = ("app.caddy_address", "single.journal_standby_address")
# An address of the public internet, for the pg_hba evaluation.
INTERNET = "203.0.113.7"

# infra_compose_policy.py's names, set by use_policy before any rule runs.
policy: Any = None


def use_policy(names: object) -> None:
    global policy
    policy = names


def single_hba_roles(hba: str, values: Mapping[str, str]) -> Any:
    return policy.hba_roles(hba.replace("-single", ""), values)


def single_hba_expected_admit(roles: Any, user: str, database: str, source: str, in_compose: bool) -> bool:
    """The single host's table (stage 6, п. 3): replication only for the
    journal's replicator from journal-pg-b's address; no failover or restore
    login anywhere; the operator CLI only from control-pg's loopback; every
    other login from the data network only."""
    if database == "replication":
        return roles.replicator == "replicator" and user == roles.replicator and source == "standby"
    if database != roles.database or user == roles.replicator:
        return False
    if user in roles.operators:
        return user == "cp_operator_cli" and source == "loopback"
    return in_compose


def hba_sources(values: Mapping[str, str]) -> dict[str, Any]:
    compose = ipaddress.ip_network(values["data.compose_cidr"], strict=False)
    return {"standby": ipaddress.ip_address(values["single.journal_standby_address"]),
            "loopback": ipaddress.ip_address(policy.SINGLE_PRIVATE_ADDRESS), "compose": compose[1],
            "operator": ipaddress.ip_address(values["network.operator_wireguard_address"]),
            "peer": ipaddress.ip_address(values["nodes.secondary.wireguard_address"]),
            "internet": ipaddress.ip_address(INTERNET)}


def hba_table_problems(where: str, text: str, values: Mapping[str, str], hba: str) -> list[str]:
    """The first-match evaluation of one -single file against the single host's table."""
    roles = single_hba_roles(hba, values)
    rules, parsed = policy.parse_hba(where, text, roles)
    if parsed:
        return parsed
    compose = ipaddress.ip_network(values["data.compose_cidr"], strict=False)
    admits = policy.HBA_ADMITS
    users = (roles.replicator, roles.monitor, *roles.operators, "app_login", "postgres")
    differing = [f"{user}@{database} from {name} {'admitted' if admitted else 'refused'}"
                 for user in users for database in ("replication", roles.database, "postgres")
                 for name, source in hba_sources(values).items()
                 for admitted in [policy.hba_verdict(rules, "host", database, user, source) in admits]
                 if admitted != single_hba_expected_admit(roles, user, database, name, source in compose)]
    differing += [f"{user}@{database} over the socket admitted"
                  for user in roles.operators for database in ("replication", roles.database, "postgres")
                  if policy.hba_verdict(rules, "local", database, user, None) in admits]
    if not differing:
        return []
    return [f"{where}: first match differs from the single host's table in {len(differing)} cases, "
            f"e.g. {'; '.join(differing[:3])}"]


def check_single_pg_hba(node: Any) -> list[str]:
    """pg-hba of the single host: the mounted -single files, no trust over TCP,
    no whole-world address, and the first-match evaluation against its table."""
    problems = [f"{node.label} {name}: must mount ./{hba} as its pg_hba"
                for name, hba in SINGLE_HBA.items()
                if f"./{hba}:/etc/postgresql/pg_hba.conf:ro" not in (node.services.get(name) or {}).get("volumes", [])]
    for hba in sorted(set(SINGLE_HBA.values())):
        where = f"{node.label} {hba}"
        text = node.files.get(hba, "")
        for number, line in enumerate(text.splitlines(), 1):
            fields = line.split("#", 1)[0].split()
            if fields[:1] == ["host"] and (fields[-1] == "trust" or any(field in policy.WHOLE_WORLD
                                                                         for field in fields)):
                problems.append(f"{where}:{number}: trust over TCP or a whole-world address")
        problems += hba_table_problems(where, text, node.values, hba)
    return problems


def check_single_data_ports(node: Any) -> list[str]:
    return policy.HOST.check_single_ports(node.label, node.services)


def mebibytes(size: str) -> float | None:
    match = MEMORY_SIZE.fullmatch(str(size).lower())  # no strip: Compose gets the value as written
    return int(match["amount"]) * MEBIBYTES[match["unit"]] if match else None


def check_memory_budget(node: Any) -> list[str]:
    """memory-budget: the containers' limits fit the host, so none of them is
    killed by the kernel before its own limit (one host has no peer to fail to)."""
    budget = node.values.get(MEMORY_BUDGET, "")
    if not policy.SIZE.NUMBER.fullmatch(str(budget)):
        return [f"{node.label}: values {MEMORY_BUDGET} must be a number of MiB, not {budget!r}"]
    if int(budget) > MEMORY_CEILING_MIB:
        return [f"{node.label}: values {MEMORY_BUDGET} {budget} MiB is over the server's "
                f"{MEMORY_CEILING_MIB} MiB (MEMORY_CEILING_MIB)"]
    if node.size:
        ceiling = policy.SIZE.memory_ceiling_mib(node.size)
        if ceiling is None or int(budget) > ceiling:
            return [f"{node.label}: values {MEMORY_BUDGET} {budget} MiB is over size {node.size}'s server less "
                    f"{policy.SIZE.RESERVED_MIB} MiB ({ceiling}, infra_size_rules.SIZE_RAM_MIB)"]
    sizes = {name: mebibytes(service.get("mem_limit", "")) for name, service in node.services.items()}
    unreadable = sorted(name for name, size in sizes.items() if size is None)
    if unreadable:
        return [f"{node.label}: mem_limit of {unreadable} is not <number><b|k|m|g>"]
    total = sum(size for size in sizes.values() if size is not None)
    if total > int(budget):
        largest = sorted(sizes.items(), key=lambda item: -(item[1] or 0))[:3]
        return [f"{node.label}: mem_limit sums to {total:.0f} MiB, over the host's {budget} MiB "
                f"({MEMORY_BUDGET}); largest {largest}"]
    return []


def check_database_memory(node: Any) -> list[str]:
    return policy.SIZE.database_memory_problems(node.label, node.services, node.files, node.size)


def fixed_address(service: Mapping) -> str | None:
    """A service's ipv4_address on the data network; a list of networks has none."""
    networks = service.get("networks")
    attached = networks.get(DATA_NETWORK) if isinstance(networks, dict) else None
    return attached.get("ipv4_address") if isinstance(attached, dict) else None


def check_fixed_addresses(node: Any) -> list[str]:
    """fixed-addresses: Docker's dynamic pool of the data network (ip_range)
    holds none of the fixed addresses (Caddy's, the standby's), which pg_hba
    and the trusted proxy name, so no other container can take one."""
    data = (json.loads(node.files["compose.json"]).get("networks") or {}).get(DATA_NETWORK) or {}
    config = ((data.get("ipam") or {}).get("config") or [{}])[0]
    if "ip_range" not in config:
        return [f"{node.label}: the {DATA_NETWORK} network needs an ip_range apart from its fixed addresses"]
    pool = ipaddress.ip_network(config["ip_range"])
    subnet = ipaddress.ip_network(config.get("subnet", node.values["data.compose_cidr"]))
    fixed = {name: ipaddress.ip_address(address) for name, service in node.services.items()
             if (address := fixed_address(service))}
    problems = [f"{node.label} {name}: {address} is in Docker's dynamic pool {pool} or outside {subnet}"
                for name, address in sorted(fixed.items()) if address in pool or address not in subnet]
    wanted = [ipaddress.ip_address(node.values[key]) for key in FIXED_ADDRESS_KEYS]
    if len(set(wanted)) != len(wanted):
        problems.append(f"{node.label}: the values {list(FIXED_ADDRESS_KEYS)} must be distinct addresses, "
                        f"both are {wanted[0]}")
    if not set(wanted) <= set(fixed.values()):
        problems.append(f"{node.label}: {sorted(map(str, set(wanted) - set(fixed.values())))} of the values is no "
                        "service's fixed address")
    if len(set(fixed.values())) != len(fixed):
        problems.append(f"{node.label}: two services share a fixed address on the {DATA_NETWORK} network")
    return problems


# rewired-values: the rendered value of every field infra/single-allowlist.yml
# rewires, fixed here independently of the spec, so the spec can change which
# file, address or flag a field holds only together with this table. REMOVED
# means the field is dropped; ${METRILARK_*:?values} names a value of
# values.toml; STANDBY_ENTRYPOINT is infra_guard_rules.standby_entrypoint.
REMOVED = "<removed>"
STANDBY_ENTRYPOINT = "<standby entrypoint>"
JOURNAL_ROOT = "${METRILARK_JOURNAL_ROOT:?values}"
PG_FILES = "./postgresql"
PINNED: Mapping[tuple[str, str], object] = {
    ("control-pg", "ports"): REMOVED,
    ("control-pg", "volumes"): [
        "${METRILARK_DATA_CONTROL_PG_DIR:?values}:/var/lib/postgresql/data",
        f"{PG_FILES}/control.conf:/etc/postgresql/postgresql.conf:ro",
        f"{PG_FILES}/control-hba-single.conf:/etc/postgresql/pg_hba.conf:ro",
        f"{PG_FILES}/logging.conf:/etc/postgresql/logging.conf:ro",
        f"{PG_FILES}/control-memory.conf:/etc/postgresql/memory.conf:ro",
        "/etc/metrilark/pgbackrest:/etc/pgbackrest:ro",
        "/etc/metrilark/secrets/pgbackrest-secrets.conf:/etc/pgbackrest/conf.d/secrets.conf:ro",
        "${METRILARK_DATA_PGBACKREST_SPOOL_DIR:?values}:/var/spool/pgbackrest"],
    ("journal-pg-a", "profiles"): REMOVED,
    ("journal-pg-a", "ports"): REMOVED,
    ("journal-pg-a", "volumes"): [
        f"{JOURNAL_ROOT}/slot_a:{JOURNAL_ROOT}/slot_a", f"{JOURNAL_ROOT}/slot_a/run:/var/run/postgresql",
        f"{PG_FILES}/journal.conf:/etc/postgresql/postgresql.conf:ro",
        f"{PG_FILES}/journal-hba-single.conf:/etc/postgresql/pg_hba.conf:ro",
        f"{PG_FILES}/logging.conf:/etc/postgresql/logging.conf:ro",
        f"{PG_FILES}/journal-memory.conf:/etc/postgresql/memory.conf:ro"],
    ("journal-guard-a", "profiles"): REMOVED,
    ("journal-pg-b", "profiles"): REMOVED,
    ("journal-pg-b", "ports"): REMOVED,
    ("journal-pg-b", "networks"): {"data": {"aliases": ["journal-standby"],
                                            "ipv4_address": "${METRILARK_SINGLE_JOURNAL_STANDBY_ADDRESS:?values}"}},
    ("journal-pg-b", "mem_limit"): "${METRILARK_MEMORY_SECONDARY_JOURNAL_PG:?values}",
    ("journal-pg-b", "volumes"): [
        f"{JOURNAL_ROOT}/slot_b:{JOURNAL_ROOT}/slot_b", f"{JOURNAL_ROOT}/slot_b/run:/var/run/postgresql",
        f"{PG_FILES}/journal.conf:/etc/postgresql/postgresql.conf:ro",
        f"{PG_FILES}/journal-hba-single.conf:/etc/postgresql/pg_hba.conf:ro",
        f"{PG_FILES}/logging.conf:/etc/postgresql/logging.conf:ro",
        "./standby/postgresql/journal-memory.conf:/etc/postgresql/memory.conf:ro",
        "/etc/metrilark/secrets/journal-replicator:/run/secrets/journal-replicator:ro"],
    ("journal-pg-b", "entrypoint"): STANDBY_ENTRYPOINT,
    ("journal-guard-b", "profiles"): REMOVED,
    ("clickhouse", "ports"): REMOVED,
    ("api", "ports"): ["127.0.0.1:9101:9101"],
    ("ingest", "environment.METRILARK__INGEST__TRUSTED_PROXIES"): '["${METRILARK_APP_CADDY_ADDRESS:?values}"]',
    ("ingest", "ports"): ["127.0.0.1:9102:9102"],
    ("worker", "environment.METRILARK__JOURNAL_MAINT__LOCAL_SLOTS"): "both",
    ("worker", "environment.METRILARK__JOURNAL_MAINT_STANDBY_DB__HOST"): "journal-standby",
    ("worker", "environment.METRILARK__JOURNAL_MAINT_STANDBY_DB__PORT"): "5432",
    # The ledger archive runs on production's secondary; one host has no second copy to archive to.
    ("worker", "environment.METRILARK__LEDGER_ARCHIVE__ENABLED"): "false",
    ("worker", "ports"): ["127.0.0.1:9103:9103"],
    ("salt-rotator", "ports"): ["127.0.0.1:9104:9104"],
    ("caddy", "environment.METRILARK_INGEST_UPSTREAMS"): "ingest:8081",
    ("caddy", "ports"): ["80:80", "443:443", "443:443/udp"],
}
VALUES_VARIABLE = re.compile(r"\$\{(METRILARK_[A-Z0-9_]+):\?values\}")
PRIMARY_ALIAS, PRIMARY = "journal-pg", "journal-pg-a"


def with_values(pinned: object, names: Mapping[str, str]) -> object:
    """The pinned value with each ${METRILARK_*:?values} replaced as the render does."""
    if isinstance(pinned, str):
        return VALUES_VARIABLE.sub(lambda match: names[match[1]], pinned)
    if isinstance(pinned, list):
        return [with_values(item, names) for item in pinned]
    if isinstance(pinned, dict):
        return {key: with_values(item, names) for key, item in pinned.items()}
    return pinned


def field_of(service: Mapping, path: str) -> object:
    current: object = service
    for part in path.split("."):
        if not isinstance(current, dict) or part not in current:
            return REMOVED
        current = current[part]
    return current


def check_rewired_values(node: Any) -> list[str]:
    """rewired-values: each rewired field of the single host holds exactly its
    PINNED value, so no listed field can carry a harmful one (a proxy of the
    whole world, an upstream elsewhere, the primary's alias on the standby)."""
    names = {"METRILARK_" + key.upper().replace(".", "_").replace("-", "_"): value
             for key, value in node.values.items()}
    standby = policy.GUARD.standby_entrypoint(node.values["journal.root"])
    problems = []
    for (name, path), pinned in sorted(PINNED.items()):
        wanted = standby if pinned == STANDBY_ENTRYPOINT else with_values(pinned, names)
        actual = field_of(node.services.get(name) or {}, path)
        if actual != wanted:
            problems.append(f"{node.label} {name} {path}: {actual!r}, exactly {wanted!r}")
    return problems


def check_primary_alias(node: Any) -> list[str]:
    """Only slot A answers to the primary's name: the alias on slot B would
    send primary_conninfo and the app's connections to the standby."""
    return [f"{node.label} {name}: the {PRIMARY_ALIAS} alias belongs to {PRIMARY} only"
            for name, service in sorted(node.services.items())
            if name != PRIMARY and PRIMARY_ALIAS in aliases_of(service)]


def aliases_of(service: Mapping) -> set[str]:
    """Every alias of a service on any network; a list of networks has none."""
    networks = service.get("networks")
    attached = networks.values() if isinstance(networks, dict) else []
    return {str(alias) for network in attached if isinstance(network, dict)
            for alias in network.get("aliases") or []}


def rewired_spec_problems(document: object) -> list[str]:
    """The spec rewires exactly the PINNED fields."""
    entries = document.get("rewired") if isinstance(document, dict) else None
    listed = {(str(entry.get("service")), str(entry.get("path"))) for entry in entries or []
              if isinstance(entry, dict)}
    if listed == set(PINNED):
        return []
    return [f"single-allowlist: {SINGLE_ALLOWLIST} rewires {sorted(listed - set(PINNED))} without a pinned value "
            f"and pins {sorted(set(PINNED) - listed)} it does not rewire (infra_single_rules.PINNED)"]


# The services main.yml has and the single host drops, each with the category
# of its reason. Dropping one more production service, or keeping one of these,
# is a change of this constant too.
ABSENT: Mapping[str, str] = {
    "alloy": "monitoring", "node-exporter": "monitoring", "cadvisor": "monitoring",
    "postgres-exporter-control": "monitoring", "postgres-exporter-journal": "monitoring",
}
# The services the spec adds that main.yml has not: none today. Slot B's
# database and both guards are main.yml's own, rewired only by their profiles.
ADDED: frozenset[str] = frozenset()
# The only changes to the top-level networks of main.yml: the dynamic pool of
# the data network, and the unused monitoring network dropped. (network, field
# or REMOVED, value); nothing else is added, changed or dropped.
PINNED_NETWORKS = frozenset({(DATA_NETWORK, "ipam.config.0.ip_range", "172.30.0.128/25"),
                             ("observability", REMOVED, None)})


def listed_services(document: object, section: str) -> set[str]:
    entries = document.get(section) if isinstance(document, dict) else None
    return {str(entry.get("service")) for entry in entries or [] if isinstance(entry, dict)}


def absent_added_problems(document: object) -> list[str]:
    """The spec drops exactly the ABSENT services and adds exactly ADDED."""
    problems = []
    for section, pinned in (("absent", set(ABSENT)), ("added", set(ADDED))):
        listed = listed_services(document, section)
        if listed != pinned:
            problems.append(f"single-allowlist: {SINGLE_ALLOWLIST} {section} lists {sorted(listed)}, the policy "
                            f"pins {sorted(pinned)} (infra_single_rules.{section.upper()})")
    return problems


def networks_spec_problems(document: object) -> list[str]:
    """The spec changes the networks exactly as PINNED_NETWORKS says."""
    entries = document.get("networks") if isinstance(document, dict) else None
    listed = {(str(entry.get("network")), REMOVED if entry.get("remove") is True else str(entry.get("path")),
               None if entry.get("remove") is True else str(entry.get("value")))
              for entry in entries or [] if isinstance(entry, dict)}
    if listed == PINNED_NETWORKS and len(entries or []) == len(PINNED_NETWORKS):
        return []
    return [f"single-allowlist: {SINGLE_ALLOWLIST} networks changes {sorted(map(str, listed))}, the policy pins "
            f"{sorted(map(str, PINNED_NETWORKS))} (infra_single_rules.PINNED_NETWORKS)"]


def node_rules() -> tuple[tuple[str, Callable[[Any], list[str]]], ...]:
    """The node rules of the single host: production's, data-ports and pg-hba
    in their single variants, plus memory-budget, database-memory,
    fixed-addresses, rewired-values and primary-alias."""
    return (("hardening", policy.check_hardening),
            ("data-ports", check_single_data_ports),
            ("clickhouse-auth", policy.check_clickhouse_auth),
            ("pg-logging", policy.check_pg_logging),
            ("pg-hba", check_single_pg_hba),
            ("memory-budget", check_memory_budget),
            ("database-memory", check_database_memory),
            ("fixed-addresses", check_fixed_addresses),
            ("rewired-values", check_rewired_values),
            ("primary-alias", check_primary_alias))


def single_spec_problems(load: Callable[[str], object], root: Path | None = None) -> list[str]:
    """The single host's skipped rules and rule variants are exactly the ones
    infra/single-allowlist.yml lists, each once and with a reason, and it
    rewires exactly the fields PINNED holds a value for, drops exactly the
    ABSENT services, adds exactly ADDED and changes the networks as
    PINNED_NETWORKS says."""
    document = load(((root or policy.ROOT) / SINGLE_ALLOWLIST).read_text())
    problems = rewired_spec_problems(document) + absent_added_problems(document) + networks_spec_problems(document)
    for section, wanted in (("rules_not_applicable", SINGLE_NOT_APPLICABLE), ("rule_variants", SINGLE_RULE_VARIANTS)):
        entries = document.get(section) if isinstance(document, dict) else None
        entries = entries if isinstance(entries, list) else []
        listed = {str(entry.get("rule")) for entry in entries if isinstance(entry, dict)
                  and str(entry.get("reason") or "").strip()}
        if listed != wanted or len(entries) != len(wanted):
            problems.append(f"single-allowlist: {SINGLE_ALLOWLIST} {section} lists {sorted(listed)}, the policy "
                            f"applies {sorted(wanted)} (each once, with a reason)")
    return problems


def single_node(render: ModuleType, size: str = "") -> Any:
    """The single host as the release renders it, with the placeholders of git
    (no override), at a host size or (without one) the full host."""
    single = policy.SINGLE
    values = render.profile_values(single, None, {}, size=size)
    files = render.render(values, profile=single, size=size)
    return policy.Node("production", single, values,
                       {path.removeprefix(f"{single}/"): text for path, text in files.items()}, profile=single,
                       size=size)


def single_observability_problems(node: Any, inputs: Any) -> list[str]:
    """Production's monitoring rules on the single host, but observability-place
    (no secondary to place them on): its services keep production's settings
    and images, and none mounts the Docker socket."""
    services, observability = node.services, policy.OBSERVABILITY
    return ([f"observability-prod: {p}" for p in observability.check_prod(node.label, node.wireguard_address,
                                                                          inputs.override, services)]
            + [f"observability-images: {p}" for p in observability.check_images(node.label, services, inputs.pins)]
            + [f"grafana-auth: {p}" for p in observability.check_grafana(node.label, services)]
            + [f"docker-socket: {p}" for p in observability.check_docker_socket(node.label, services)]
            + [f"postgres-exporter: {p}" for p in observability.check_postgres_exporters(
                node.label, services, node.values["journal.database"])])


def single_host_problems(node: Any) -> list[str]:
    """The host rules of the single host: its own firewall and disk variants,
    the rest as on main; no tang and no node-step-key (SINGLE_NOT_APPLICABLE)."""
    values, host, disk = node.values, policy.HOST, policy.DISK
    accounts = {slot: values[f"journal.slot_{slot}_account"] for slot in host.SLOTS}
    slot_uids = [values[f"journal.slot_{slot}_uid"] for slot in host.SLOTS]
    return ([f"host-firewall: {p}" for p in host.check_single_firewall(node.label,
                                                                       node.files.get(host.SINGLE_NFTABLES, ""))]
            + [f"worker-isolation: {p}" for p in host.check_worker(node.label, node.services, slot_uids,
                                                                    values["journal.root"])]
            + [f"actor-sockets: {p}" for p in host.check_actor_sockets(node.label, node.services,
                                                                        values["host.worker_gid"], node.volumes)]
            + [f"slot-actors: {p}" for p in host.check_actors(node.label, node.files, accounts, values["journal.root"])]
            + [f"host-disks: {p}" for p in disk.check_single_disks(node.label, node.files.get(disk.INSTALLIMAGE, ""),
                                                                    values["journal.root"],
                                                                    values["host.journal_lv_size"])]
            + [f"docker-pins: {p}" for p in host.check_docker(node.label, node.files.get(host.DOCKER_SETTINGS, ""),
                                                               policy.ADR_0009.read_text())]
            + host.install_problems(policy.ROOT, node.label, node.files, values, with_node_step_key=False))
