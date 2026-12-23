"""Host rules of infra-policy (4-09 S13), on the rendered nodes and infra/.

  host-firewall      the ports nftables lets the other node reach over WireGuard,
                     plus the node's local_ports (reached through an SSH tunnel,
                     never over wg0), are exactly the ports it publishes there;
                     the single host's ruleset (stage 6, check_single_firewall)
                     admits 22, 80 and 443 only, drops by default in input and
                     forward, and forwards only Caddy's DNATed 80 and 443;
  worker-isolation   the worker never runs under a journal slot's uid and never
                     mounts anything under the journal root (PGDATA, receipts,
                     the server's socket); it reaches the slot actors only
                     through their sockets (4-07 S19b);
  actor-sockets      only the worker mounts the actor sockets: the apps run as
                     the same uid 65532, and the actors bind their peer by that
                     uid alone (4-08 S19a, decision 2026-12-17); a host-root
                     mount is allowed only to a service that cannot open them;
  slot-actors        each slot's readback and seed-sink socket accepts per
                     connection for the worker's group only, and its service
                     runs as that slot's account with only the slot's directory
                     writable and the slot's own config fixed in ExecStart;
  docker-pins        host/docker names exact package versions of Docker's
                     Debian repository for the node's suite, the Compose plugin
                     at ADR-0009's version, and Docker's key by its fingerprint;
  no-snapshots       nothing under infra/ creates an LVM snapshot or a provider
                     snapshot (ADR-0005 п. 3, ADR-0001: the journal LV has none);
  node-step-key      the operator's node key file is exactly one line,
                     `restrict,command="<FORCED_COMMAND of node_step.rs>",from="<CIDRs>"`
                     and an ed25519 key (or PENDING-6-01), and sshd's drop-in
                     reads it and keeps key-only login (4-09 H1);
  host-binary-paths  the host binary, Compose wrapper, state directories, slot
                     uids and database that metrilark-host compiles in are the
                     ones values.toml and host/apply.sh set up (4-09 H1);
  test-gate-off      no deployed node can have metrilark-host's test gate files
                     (the test environment file and the recovery registrations):
                     nothing in the repo's node inputs creates, installs or
                     names them, and host/apply.sh refuses them first (4-09 H1).

Loaded by infra_compose_policy.py; the functions take plain data so the tests
need no render.
"""
from __future__ import annotations

import ipaddress
import posixpath
import re
from collections.abc import Iterable, Mapping
from dataclasses import dataclass
from ipaddress import IPv4Address, IPv4Network, IPv6Address, IPv6Network
from pathlib import Path

ACTORS = ("journal-readback", "seed-sink")
SLOTS = ("a", "b")
ACTOR_SOCKETS = "/run/metrilark/actors"
ACTOR_BINARIES = "/usr/local/lib/metrilark/bin"
# Each slot's actor configs, owned by the slot's account (decision for 4-08 S19).
SLOT_CONFIG = "/etc/metrilark/slot_{slot}"
# Start timeouts of the actors' oneshot units (4-09 S18): readback answers
# one bounded request; a seed-sink session may wait IDLE (30 min) for a frame
# and move up to 1 GiB, derived in its unit template.
ACTOR_TIMEOUTS = {"journal-readback": "300", "seed-sink": "90min"}
UNIT_DIR = "host/etc/systemd/system"
SNAPSHOT = re.compile(r"lvcreate\b[^\n]*(?:\s--snapshot\b|\s-s\b|\s-[a-zA-Z]*s[a-zA-Z]*\b)|resource\s+\"hcloud_snapshot\"")


DOCKER_SETTINGS = "host/docker"
# Docker's Debian repository key (docs.docker.com/engine/install/debian),
# pinned here a second time so values.toml alone cannot change it.
DOCKER_KEY_FINGERPRINT = "9DC858229FC7DD38854AE2D88D81803C0EBFCD88"
ADR_COMPOSE = re.compile(r"\*\*Docker Compose (?P<version>[0-9]+\.[0-9]+\.[0-9]+)\*\*")


def adr_compose_version(adr_text: str) -> str:
    match = ADR_COMPOSE.search(adr_text)
    return match.group("version") if match else ""


def check_docker(label: str, text: str, adr_text: str) -> list[str]:
    settings = {key: value.strip('"') for key, _, value in
                (line.partition("=") for line in text.splitlines() if "=" in line and not line.startswith("#"))}
    suite = settings.get("DOCKER_SUITE", "")
    exact = re.compile(rf"(?:[0-9]+:)?[0-9]+(?:\.[0-9]+)+-[0-9]+~debian\.[0-9]+~{re.escape(suite)}")
    problems = [f"{label}: {key} is {settings.get(key)!r}, not an exact version of the {suite or '?'} repository"
                for key in ("DOCKER_ENGINE_VERSION", "DOCKER_CONTAINERD_VERSION", "DOCKER_COMPOSE_VERSION")
                if not suite or not exact.fullmatch(settings.get(key, ""))]
    compose = settings.get("DOCKER_COMPOSE_VERSION", "").split("-")[0]
    if compose != adr_compose_version(adr_text):
        problems.append(f"{label}: Compose {compose or '?'} on the node, ADR-0009 pins {adr_compose_version(adr_text) or '?'}")
    if settings.get("DOCKER_KEY_FINGERPRINT") != DOCKER_KEY_FINGERPRINT:
        problems.append(f"{label}: Docker's apt key must be {DOCKER_KEY_FINGERPRINT}")
    if settings.get("DOCKER_REPOSITORY") != "https://download.docker.com/linux/debian":
        problems.append(f"{label}: Docker packages only from https://download.docker.com/linux/debian")
    return problems


def nft_set(text: str, name: str) -> set[str]:
    match = re.search(rf"set {name} \{{[^}}]*elements = \{{([^}}]*)\}}", text)
    return {part.strip() for part in match.group(1).split(",")} if match else set()


def wireguard_ports(services: Mapping[str, Mapping], wireguard: str) -> set[str]:
    ports = set()
    for service in services.values():
        for port in service.get("ports") or []:
            parts = str(port).split("/")[0].rsplit(":", 2)
            if len(parts) == 3 and parts[0] == wireguard:
                ports.add(parts[1])
    return ports


def check_firewall(label: str, nftables: str, services: Mapping[str, Mapping], wireguard: str,
                   local_ports: str = "") -> list[str]:
    allowed = nft_set(nftables, "peer_ports")
    local = {port.strip() for port in local_ports.split(",") if port.strip()}
    published = wireguard_ports(services, wireguard)
    problems = [f"{label}: nftables admits {port} over WireGuard, which nothing publishes"
                for port in sorted(allowed - published)]
    problems += [f"{label}: local port {port} is admitted from the peer too" for port in sorted(allowed & local)]
    problems += [f"{label}: {port} is published on WireGuard but neither the peer's nor a local port"
                 for port in sorted(published - allowed - local)]
    return problems


SINGLE_NFTABLES = "host/etc/nftables-single.conf"
SINGLE_INPUT_PORTS = frozenset({"22", "80", "443"})
# Only Caddy's published ports arrive through forward after Docker's DNAT.
SINGLE_FORWARD_PORTS = frozenset({"80", "443"})
SINGLE_HOOK = re.compile(r"type filter hook (?P<hook>input|forward) priority [^;]*; policy (?P<policy>drop|accept);")
PORT_LIST = r"(?:[0-9]+|\{ [0-9]+(?:, [0-9]+)* \})"
SINGLE_RULES = {
    "input": tuple(re.compile(shape) for shape in (
        r"ct state established,related accept", r"ct state invalid drop", r'iif(?:name)? "lo" accept',
        r"meta l4proto \{ (?:icmp|1), (?:ipv6-icmp|58) \}(?: limit rate [0-9]+/second(?: burst [0-9]+ packets)?)? accept",
        rf"(?:tcp|udp) dport (?P<ports>{PORT_LIST}) accept")),
    "forward": tuple(re.compile(shape) for shape in (
        r"ct state established,related accept", r'iif(?:name)? "(?:docker0|br-[a-z0-9*]+)" accept',
        rf"ct status dnat meta l4proto (?:tcp|udp|6|17) ct original proto-dst (?P<ports>{PORT_LIST}) accept",
        r"ct status dnat drop")),
}


def single_ruleset(text: str) -> tuple[dict[str, tuple[str, list[str]]], list[str]]:
    """chain hook -> (policy, rules) of the single ruleset, and what is outside
    the one table and its chains. Comments and repeated blanks are dropped, as
    host/apply.sh's single_firewall_check reads it."""
    chains: dict[str, tuple[str, list[str]]] = {}
    stray: list[str] = []
    state = "outside"  # outside a chain, at its first line (the hook), or among its rules
    rules: list[str] = []
    for raw in text.splitlines():
        line = " ".join(raw.split("#", 1)[0].split())
        if not line or line in ("table inet metrilark", "delete table inet metrilark", "table inet metrilark {"):
            continue
        hook = SINGLE_HOOK.fullmatch(line)
        if line == "}":
            state = "outside"
        elif state == "outside" and re.fullmatch(r"chain [a-z_]+ \{", line):
            state = "hook"
        elif state == "hook" and hook is not None and hook["hook"] not in chains:
            rules = []
            chains[hook["hook"]] = (hook["policy"], rules)
            state = "rules"
        elif state == "rules":
            rules.append(line)
        else:
            stray.append(line)
    return chains, stray


def check_single_firewall(label: str, nftables: str) -> list[str]:
    """host-firewall of the single host (stage 6): exactly one input chain,
    policy drop, admitting 22, 80 and 443 only; one forward chain, policy drop,
    passing only Caddy's DNATed 80 and 443; only the rule shapes of
    host/apply.sh's single_firewall_check, so no include, set, map or jump."""
    if not nftables:
        return [f"{label}: {SINGLE_NFTABLES} is not rendered"]
    chains, stray = single_ruleset(nftables)
    problems = [f"{label}: '{line}' is outside the known shapes of the single ruleset" for line in stray]
    for hook, ports in (("input", SINGLE_INPUT_PORTS), ("forward", SINGLE_FORWARD_PORTS)):
        if hook not in chains:
            problems.append(f"{label}: no {hook} chain")
            continue
        policy, rules = chains[hook]
        if policy != "drop":
            problems.append(f"{label}: the {hook} chain must be policy drop")
        for rule in rules:
            match = next((found for shape in SINGLE_RULES[hook] if (found := shape.fullmatch(rule))), None)
            if match is None:
                problems.append(f"{label}: {hook} rule '{rule}' is not one of the single host's shapes")
                continue
            admitted = set(re.findall(r"[0-9]+", match.groupdict().get("ports") or ""))
            if admitted - ports:
                problems.append(f"{label}: {hook} admits {sorted(admitted - ports)}; only {sorted(ports)}")
    return problems


SINGLE_EDGE = "caddy"
SINGLE_EDGE_PORTS = frozenset({("80", "80", "tcp"), ("443", "443", "tcp"), ("443", "443", "udp")})
# The ops ports of api, ingest, worker and salt-rotator, which the deploy's gates ask on the loopback.
SINGLE_LOOPBACK_PORTS = frozenset({"9101", "9102", "9103", "9104"})


def port_triples(service: Mapping) -> list[tuple[str, str, str, str]]:
    """(host address, published, target, protocol) of each short-syntax port;
    a long-syntax port is reported whole in the address so it never passes."""
    result = []
    for port in service.get("ports") or []:
        if isinstance(port, Mapping):
            result.append((f"long syntax {dict(port)}", "", "", ""))
            continue
        text, _, protocol = str(port).partition("/")
        parts = text.split(":")
        host = ":".join(parts[:-2]) if len(parts) > 2 else ""
        published = parts[-2] if len(parts) > 1 else ""
        result.append((host, published, parts[-1], protocol or "tcp"))
    return result


def check_single_ports(label: str, services: Mapping[str, Mapping]) -> list[str]:
    """data-ports of the single host (stage 6), stricter than the two-node
    rule: Caddy alone is public, with 80, 443 and 443/udp; every other port is
    published on 127.0.0.1 only, as itself, and only the ops ports 9101-9104;
    no database (control-pg, the journal slots, ClickHouse) publishes at all."""
    problems = []
    for name, service in sorted(services.items()):
        triples = port_triples(service)
        if name == SINGLE_EDGE:
            if {(published, target, protocol) for host, published, target, protocol in triples if not host} \
                    != SINGLE_EDGE_PORTS or any(host for host, *_ in triples):
                problems.append(f"{label} caddy: publishes {triples}, only 80, 443 and 443/udp on every address")
            continue
        for host, published, target, protocol in triples:
            if host != "127.0.0.1" or published != target or published not in SINGLE_LOOPBACK_PORTS \
                    or protocol != "tcp":
                problems.append(f"{label} {name}: publishes {host or 'every address'}:{published}:{target}/{protocol}; "
                                f"only 127.0.0.1 and the ops ports {sorted(SINGLE_LOOPBACK_PORTS)}")
    return problems


def check_worker(label: str, services: Mapping[str, Mapping], slot_uids: Iterable[str], journal_root: str) -> list[str]:
    worker = services.get("worker")
    if worker is None:
        return []
    problems = []
    uid = str(worker.get("user", "")).split(":")[0]
    if uid in set(slot_uids):
        problems.append(f"{label} worker: runs as {uid}, a journal slot's uid")
    sources = [str(volume).split(":")[0] for volume in worker.get("volumes") or []]
    problems += [f"{label} worker: mounts {source}, under the journal root {journal_root}"
                 for source in sources if source == journal_root or source.startswith(journal_root.rstrip("/") + "/")]
    if ACTOR_SOCKETS not in sources:
        problems.append(f"{label} worker: lacks {ACTOR_SOCKETS}, the only way to the slot actors")
    return problems


# Host paths that are the same directory under another name: Debian links
# /var/run to /run.
HOST_ALIASES = (("/var/run", "/run"),)
# A host /proc reaches every process's root (/proc/<pid>/root), so also the
# worker's mount of the sockets, for anyone with the worker's uid.
HOST_PROC = "/proc"
# Sharing these with another container shares its mounts or its processes.
SHARED_NAMESPACE_PREFIXES = ("service:", "container:")


def host_path(path: str) -> str:
    """The host directory a bind source names: normalised (`//run`,
    `/run/./x`, `/run/x/..`) and with /var/run read as /run. A relative or
    named source is returned as is."""
    if not path.startswith("/"):
        return path
    normal = "/" + posixpath.normpath(path).lstrip("/")
    for alias, real in HOST_ALIASES:
        if under(normal, alias):
            normal = real + normal[len(alias):]
    return normal


def named_volume_device(name: str, volumes: Mapping[str, object]) -> str:
    """The host path behind a named volume with `driver_opts.device`
    (`o: bind`), else the name itself."""
    definition = volumes.get(name)
    if not isinstance(definition, Mapping):
        return name
    device = (definition.get("driver_opts") or {}).get("device")
    return str(device) if device else name


def volume_paths(volume: object, volumes: Mapping[str, object] | None = None) -> tuple[str, str]:
    """(host source, target) of a short (`src:dst[:mode]`) or long volume, a
    named volume resolved to its bind device, both normalised."""
    if isinstance(volume, Mapping):
        source, target = str(volume.get("source", "")), str(volume.get("target", ""))
    else:
        parts = str(volume).split(":")
        source, target = parts[0], parts[1] if len(parts) > 1 else parts[0]
    if source and not source.startswith(("/", ".")):
        source = named_volume_device(source, volumes or {})
    return host_path(source), host_path(target)


def under(path: str, root: str) -> bool:
    return path == root or path.startswith(root.rstrip("/") + "/")


def can_connect(service: Mapping, worker_gid: str) -> bool:
    """Whether the service's process may open a socket owned by root with
    group worker_gid and mode 0660: root, the worker uid/gid, or that group.
    Root by name counts as root for the group too (`65534:root`)."""
    user = str(service.get("user", "")).split(":")
    uid, gid = user[0], user[1] if len(user) > 1 else ""
    groups = {str(group) for group in service.get("group_add") or []}
    return (uid in ("", "0", "root", worker_gid) or gid in ("", "0", "root", worker_gid)
            or bool(groups & {"0", "root", worker_gid}))


def reaches_sockets(source: str, target: str, service: Mapping, worker_gid: str) -> bool:
    if under(source, ACTOR_SOCKETS) or under(target, ACTOR_SOCKETS):
        return True
    contains = under(ACTOR_SOCKETS, source) or under(source, HOST_PROC)
    return contains and can_connect(service, worker_gid)


def check_actor_sockets(label: str, services: Mapping[str, Mapping], worker_gid: str,
                        volumes: Mapping[str, object] | None = None) -> list[str]:
    """Only the worker mounts the sockets. A host-root mount (node-exporter's
    `/:/host/root:ro`) or a host /proc also reaches them: allowed only to a
    service that cannot open them (neither root nor the worker's uid, gid or
    group). No other service borrows the worker's mounts or processes:
    `volumes_from`, `pid`/`ipc` of another service or container."""
    problems = []
    for name, service in sorted(services.items()):
        if name == "worker":
            continue
        where = f"{label} {name}"
        for volume in service.get("volumes") or []:
            source, target = volume_paths(volume, volumes)
            if reaches_sockets(source, target, service, worker_gid):
                problems.append(f"{where}: mounts {source}, the slot actors' sockets are the worker's only")
        if service.get("volumes_from"):
            problems.append(f"{where}: volumes_from {service['volumes_from']} may carry the actors' sockets")
        problems += [f"{where}: {key} {service[key]} shares another container's {key} namespace"
                     for key in ("pid", "ipc") if str(service.get(key, "")).startswith(SHARED_NAMESPACE_PREFIXES)]
    return problems


def directives(unit: str) -> dict[str, list[str]]:
    found: dict[str, list[str]] = {}
    for line in unit.splitlines():
        if "=" in line and not line.lstrip().startswith(("#", ";")):
            key, _, value = line.partition("=")
            found.setdefault(key.strip(), []).append(value.strip())
    return found


def check_actors(label: str, files: Mapping[str, str], accounts: Mapping[str, str], journal_root: str) -> list[str]:
    problems = []
    for actor in ACTORS:
        for slot in SLOTS:
            name = f"metrilark-{actor}-{slot}"
            socket = files.get(f"{UNIT_DIR}/{name}.socket")
            service = files.get(f"{UNIT_DIR}/{name}@.service")
            if socket is None or service is None:
                problems.append(f"{label}: {name}.socket or {name}@.service missing")
                continue
            sock, serv = directives(socket), directives(service)
            expected_socket = {"Accept": ["yes"], "SocketGroup": ["metrilark-worker"], "SocketMode": ["0660"],
                               "ListenStream": [f"{ACTOR_SOCKETS}/{actor}-{slot}.sock"]}
            problems += [f"{label} {name}.socket: {key} is {sock.get(key)}, must be {value}"
                         for key, value in expected_socket.items() if sock.get(key) != value]
            expected_service = {"User": [accounts[slot]], "Group": [accounts[slot]],
                                "ExecStart": [f"{ACTOR_BINARIES}/metrilark-{actor} --config "
                                              f"{SLOT_CONFIG.format(slot=slot)}/{actor}.conf"],
                                "ReadWritePaths": [f"{journal_root}/slot_{slot}"], "ProtectSystem": ["strict"],
                                "NoNewPrivileges": ["yes"], "PrivateNetwork": ["yes"],
                                "TimeoutStartSec": [ACTOR_TIMEOUTS[actor]]}
            problems += [f"{label} {name}@.service: {key} is {serv.get(key)}, must be {value}"
                         for key, value in expected_service.items() if serv.get(key) != value]
    return problems


NODE_STEP_KEY_FILE = "host/etc/ssh/metrilark/authorized_keys.root"
SSHD_DROPIN = "host/etc/ssh/sshd_config.d/10-metrilark.conf"
HOST_BINARY_NAME = "metrilark-host"
KEY_PENDING = "PENDING-6-01"
# The restricted file first: a key that is in both files must get the restrictions.
AUTHORIZED_KEYS_DIRECTIVE = "AuthorizedKeysFile /etc/ssh/metrilark/authorized_keys.%u .ssh/authorized_keys"
# Lines of the drop-in that keep key-only login (the S13b policy).
SSHD_POLICY = ("PasswordAuthentication no", "KbdInteractiveAuthentication no", "PermitRootLogin prohibit-password")
# The widest `from=` network by IP version: halves such as 0.0.0.0/1,128.0.0.0/1
# would admit every address.
MIN_SOURCE_PREFIX = {4: 24, 6: 48}
KEY_LINE = re.compile(r'restrict,command="(?P<command>[^"]*)",from="(?P<sources>[^"]*)" (?P<key>[^\n]+)')
# ssh-ed25519 public key blob: 51 bytes, no padding.
ED25519_KEY = re.compile(r"ssh-ed25519 (?P<blob>AAAAC3NzaC1lZDI1NTE5[A-Za-z0-9+/]{48})")
ADMIN_KEY_DEFAULT = re.compile(r'default\s*=\s*"ssh-ed25519 (?P<blob>\S+)')


def forced_command_of(node_step_rs: str) -> str:
    """FORCED_COMMAND of crates/ops/src/fencing/node_step.rs, or ''."""
    match = re.search(r'pub const FORCED_COMMAND: &str = "([^"]*)";', node_step_rs)
    return match.group(1) if match else ""


def admin_key_blobs(inputs_tf: str) -> set[str]:
    """The key blobs infra/envs/*/inputs.tf puts on the nodes for the admin."""
    return {match.group("blob") for match in ADMIN_KEY_DEFAULT.finditer(inputs_tf)}


def source_problems(label: str, sources: str) -> list[str]:
    """`from=` must list explicit, non-empty CIDRs: no wildcard, no negation,
    no host names, no default route."""
    items = sources.split(",")
    if not sources or "" in items:
        return [f"{label}: from= is empty or has an empty item"]
    problems = []
    for item in items:
        try:
            network = ipaddress.ip_network(item, strict=True) if "/" in item else None
        except ValueError:
            network = None
        if network is None:
            problems.append(f"{label}: from= item {item!r} is not an address/prefix CIDR")
        elif network.prefixlen < MIN_SOURCE_PREFIX[network.version]:
            problems.append(f"{label}: from= item {item!r} is wider than /{MIN_SOURCE_PREFIX[network.version]}: "
                            "name the operator's own address range")
    return problems


def check_node_step_key(label: str, key_file: str | None, dropin: str | None, forced_command: str,
                        admin_blobs: Iterable[str] = ()) -> list[str]:
    """The operator's node key (R-21): one restricted line, root-managed."""
    problems = []
    if key_file is None:
        return [f"{label}: {NODE_STEP_KEY_FILE} is not rendered"]
    lines = key_file.splitlines()
    if len(lines) != 1 or not key_file.endswith("\n") or key_file.endswith("\n\n"):
        problems.append(f"{label}: {NODE_STEP_KEY_FILE} must be exactly one line")
    match = KEY_LINE.fullmatch(lines[0]) if lines else None
    if match is None:
        problems.append(f"{label}: {NODE_STEP_KEY_FILE} is not `restrict,command=\"…\",from=\"…\" <key>` "
                        "(no other option, no other order)")
    else:
        if not forced_command or match.group("command") != forced_command:
            problems.append(f"{label}: the forced command is {match.group('command')!r}, "
                            f"node_step.rs says {forced_command!r}")
        problems += source_problems(label, match.group("sources"))
        key = match.group("key")
        blob = ED25519_KEY.fullmatch(key)
        if key != KEY_PENDING and blob is None:
            problems.append(f"{label}: the key must be `ssh-ed25519 <base64>` without a comment, or {KEY_PENDING}")
        if blob is not None and blob.group("blob") in set(admin_blobs):
            problems.append(f"{label}: the node key is the admin key of inputs.tf: use a key of its own")
    if dropin is None:
        return problems + [f"{label}: {SSHD_DROPIN} is not rendered"]
    directives = [line.strip() for line in dropin.splitlines() if line.strip() and not line.lstrip().startswith("#")]
    keyed = [line for line in directives if line.lower().startswith(("authorizedkeys", "pubkeyauthoptions"))]
    if keyed != [AUTHORIZED_KEYS_DIRECTIVE]:
        problems.append(f"{label}: sshd's drop-in must set only `{AUTHORIZED_KEYS_DIRECTIVE}`, found {keyed}")
    problems += [f"{label}: sshd's drop-in lost `{line}`" for line in SSHD_POLICY if line not in directives]
    return problems


def rust_value(text: str, pattern: str) -> str:
    match = re.search(pattern, text)
    return match.group(1) if match else ""


def check_host_binary(label: str, values: Mapping[str, str], sources: Mapping[str, str], apply_text: str) -> list[str]:
    """What metrilark-host compiles in against what the node's values and
    host/apply.sh set up. sources: node_step, services, node, writer_sessions
    (crates/ops/src/fencing/node_step.rs and crates/ops/src/host/…)."""
    binary = rust_value(sources["node_step"], r'pub const HOST_BINARY: &str = "([^"]*)";')
    expected = {
        "HOST_BINARY": (binary, f"{ACTOR_BINARIES}/{HOST_BINARY_NAME}"),
        "FORCED_COMMAND": (forced_command_of(sources["node_step"]), f"{binary} --ssh"),
        "Compose wrapper": (rust_value(sources["services"], r'const COMPOSE: &str = "([^"]*)";'),
                            f"{values['host.deploy_dir']}/host/compose.sh"),
        "journal root": (rust_value(sources["node"], r'journal_root: PathBuf::from\("([^"]*)"\)'), values["journal.root"]),
        "slot a uid": (rust_value(sources["node"], r"slot_a: (\d+),"), values["journal.slot_a_uid"]),
        "slot b uid": (rust_value(sources["node"], r"slot_b: (\d+),"), values["journal.slot_b_uid"]),
        "journal database": (rust_value(sources["writer_sessions"], r'\.database\("([^"]*)"\)'), values["journal.database"]),
        "profiles file": (rust_value(sources["node"], r'profiles: PathBuf::from\("([^"]*)"\)'),
                          "/etc/metrilark/compose-profiles"),
    }
    problems = [f"{label}: {what} is {found!r} in the Rust source, expected {want!r}"
                for what, (found, want) in expected.items() if found != want]
    state_root = rust_value(sources["node"], r'state_root: PathBuf::from\("([^"]*)"\)')
    setup = [f"HOST_BINARY={binary}", "ensure_dir /etc/metrilark 0 0 0755", f"ensure_dir {state_root} 0 0 0700",
             f'ensure_dir "{state_root}/slot_$slot" 0 0 0700']
    # Whole lines, not substrings: `HOST_BINARY=…/metrilark-host-old` is another path.
    lines = {line.strip() for line in apply_text.splitlines()}
    problems += [f"{label}: host/apply.sh lacks the line `{line}`, which metrilark-host requires of the node"
                 for line in setup if line not in lines]
    return problems


GATE_FILES = ("node-environment", "recovery.json", "recovery-compare.json")
GATE_FUNCTION = re.compile(r"^test_gate_absent\(\) \{\n(?P<body>.*?)\n\}\n", re.MULTILINE | re.DOTALL)
# Files of the node inputs that may name the gate files (outside apply.sh: none).
GATE_SCANNED = ("infra", "deploy", "scripts/release.sh", "scripts/release_secrets.py")


def function_statements(body: str) -> list[str]:
    return [line.strip() for line in body.splitlines() if line.strip() and not line.lstrip().startswith("#")]


def check_test_gate_off(root: Path, rendered: Mapping[str, Iterable[str]], apply_text: str) -> list[str]:
    """The production gate-off rule, three parts (4-09 H1): nothing is rendered
    or templated under a gate file's name; no file of the node inputs names a
    gate file but host/apply.sh, once each, inside test_gate_absent; and
    apply.sh's main refuses a gate file before any other step."""
    problems = []
    for label, paths in sorted(rendered.items()):
        problems += [f"{label}: renders {path}, a test gate file of metrilark-host"
                     for path in sorted(paths) if posixpath.basename(path) in GATE_FILES]
    for path in sorted((root / "infra/templates").rglob("*")):
        if path.name.removesuffix(".tmpl") in GATE_FILES:
            problems.append(f"{path.relative_to(root)}: a template of a test gate file of metrilark-host")
    apply_path = (root / "infra/hosts/apply.sh").as_posix()
    for entry in GATE_SCANNED:
        base = root / entry
        for path in sorted(base.rglob("*")) if base.is_dir() else [base]:
            if not path.is_file() or ".terraform" in path.parts or path.suffix in {".pyc", ".hcl"}:
                continue
            if path.as_posix() == apply_path:
                continue
            try:
                text = path.read_text()
            except UnicodeDecodeError:
                continue
            problems += [f"{path.relative_to(root)}: names {name}, a test gate file of metrilark-host"
                         for name in GATE_FILES if name in text]
    function = GATE_FUNCTION.search(apply_text)
    if function is None:
        return problems + ["host/apply.sh: test_gate_absent is missing"]
    for name in GATE_FILES:
        if apply_text.count(name) != 1 or name not in function.group("body"):
            problems.append(f"host/apply.sh: {name} must occur exactly once, inside test_gate_absent")
    body = function.group("body")
    if "die " not in body or "[[ -e " not in body or "-L " not in body:
        problems.append("host/apply.sh: test_gate_absent must die on an existing file or link")
    main = re.search(r"^main\(\) \{\n(?P<body>.*?)\n\}\n", apply_text, re.MULTILINE | re.DOTALL)
    statements = function_statements(main.group("body")) if main else []
    if statements[:2] != ['[[ $EUID -eq 0 ]] || die "run as root on the node"', "test_gate_absent"]:
        problems.append("host/apply.sh: main must refuse a root-less run, then call test_gate_absent, before any other step")
    return problems


def install_problems(root: Path, label: str, files: Mapping[str, str], values: Mapping[str, str],
                     with_node_step_key: bool = True) -> list[str]:
    """node-step-key and host-binary-paths of one rendered node, reading the
    Rust sources, inputs.tf and host/apply.sh of the repository at `root`.
    The single host has no root node key (stage 6): host-binary-paths only."""
    node_step = (root / "crates/ops/src/fencing/node_step.rs").read_text()
    host = root / "crates/ops/src/host"
    sources = {"node_step": node_step, "services": (host / "services.rs").read_text(),
               "node": (host / "node.rs").read_text(), "writer_sessions": (host / "writer_sessions.rs").read_text()}
    admin = set()
    for inputs in sorted((root / "infra/envs").glob("*/inputs.tf")):
        admin |= admin_key_blobs(inputs.read_text())
    apply_text = (root / "infra/hosts/apply.sh").read_text()
    key = [f"node-step-key: {p}" for p in check_node_step_key(label, files.get(NODE_STEP_KEY_FILE),
                                                              files.get(SSHD_DROPIN), forced_command_of(node_step), admin)]
    return ((key if with_node_step_key else [])
            + [f"host-binary-paths: {p}" for p in check_host_binary(label, values, sources, apply_text)])


def gate_problems(root: Path, rendered: Mapping[str, Iterable[str]]) -> list[str]:
    """test-gate-off over every rendered node (rendered: label -> file paths)."""
    return [f"test-gate-off: {p}" for p in
            check_test_gate_off(root, rendered, (root / "infra/hosts/apply.sh").read_text())]


def check_no_snapshots(root: Path, directory: str = "infra") -> list[str]:
    problems = []
    for path in sorted((root / directory).rglob("*")):
        if not path.is_file() or ".terraform" in path.parts or path.suffix in {".hcl", ".pyc"}:
            continue
        try:
            text = path.read_text()
        except UnicodeDecodeError:
            continue
        code = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))
        if SNAPSHOT.search(code):
            problems.append(f"{path.relative_to(root)}: creates a snapshot")
    return problems


# pg-hba of infra_compose_policy.py (4-08 P4): the parser and first-match evaluator
# of a rendered pg_hba file, here so that policy and the single host share them.
HBA_METHODS = frozenset({"scram-sha-256", "reject", "peer", "trust"})
HBA_ADMITS = frozenset({"scram-sha-256", "peer", "trust"})
HBA_FORBIDDEN_TOKENS = frozenset({"samerole", "samegroup", "sameuser"})


@dataclass(frozen=True)
class HbaRule:
    kind: str
    databases: tuple[str, ...]
    users: tuple[str, ...]
    network: IPv4Network | IPv6Network | None
    method: str


@dataclass(frozen=True)
class HbaRoles:
    """The logins one pg_hba file speaks about (4-08 P4, owner delegation 2026-12-19)."""
    database: str
    replicator: str
    monitor: str
    operators: tuple[str, ...]


def hba_roles(hba: str, values: Mapping[str, str]) -> HbaRoles:
    if hba == "postgresql/journal-hba.conf":
        return HbaRoles(values["journal.database"], "replicator", "monitor", ("failover", "journal_operator"))
    return HbaRoles("metrilark", "cp_replicator", "cp_monitor", ("cp_failover", "cp_restore", "cp_operator_cli"))


def hba_name_problem(token: str, known: frozenset[str]) -> str | None:
    """Quoted and /regex names are matched by PostgreSQL in ways the evaluator
    does not model, and a name outside the design is not judged at all."""
    if token[:1] in ('"', "/") or '"' in token:
        return f"quoted and /regex names are not allowed ({token})"
    if token not in known:
        return f"name {token} is not one of the design's ({', '.join(sorted(known))})"
    return None


def parse_hba(where: str, text: str, roles: HbaRoles) -> tuple[list[HbaRule], list[str]]:
    """The rules of a pg_hba file in order; anything the evaluator cannot
    judge exactly is a problem, never silently skipped. The set of names is
    closed: the design's logins and databases only."""
    known_users = frozenset({"all", "postgres", roles.replicator, roles.monitor, *roles.operators})
    known_databases = frozenset({"all", "replication", roles.database})
    rules: list[HbaRule] = []
    problems: list[str] = []
    for number, line in enumerate(text.splitlines(), 1):
        fields = line.split("#", 1)[0].split()
        if not fields:
            continue
        here = f"{where}:{number}"
        if fields[0] not in ("local", "host") or len(fields) != (4 if fields[0] == "local" else 5):
            problems.append(f"{here}: only `local db user method` and `host db user cidr method` lines are allowed")
            continue
        databases, users = tuple(fields[1].split(",")), tuple(fields[2].split(","))
        if any(token in HBA_FORBIDDEN_TOKENS or token[:1] in "+@" for token in (*databases, *users)):
            problems.append(f"{here}: samerole, samegroup, sameuser, +group and @file names are not allowed")
        else:
            problems += [f"{here}: {problem}" for known, tokens in ((known_databases, databases), (known_users, users))
                         for token in tokens if (problem := hba_name_problem(token, known)) is not None]
        if fields[-1] not in HBA_METHODS:
            problems.append(f"{here}: method {fields[-1]} is not allowed")
        network = None
        if fields[0] == "host":
            try:
                network = ipaddress.ip_network(fields[3], strict=False)
            except ValueError:
                problems.append(f"{here}: address {fields[3]} is not a CIDR")
                continue
            if network.version != 4:
                problems.append(f"{here}: IPv6 address {fields[3]} is not part of the design")
                continue
        rules.append(HbaRule(fields[0], databases, users, network, fields[-1]))
    if sum("replication" in rule.databases for rule in rules) > 1:
        problems.append(f"{where}: more than one replication line")
    return rules, problems


def hba_verdict(rules: list[HbaRule], kind: str, database: str, user: str,
                source: IPv4Address | IPv6Address | None) -> str:
    """First match wins; `all` never covers replication connections."""
    for rule in rules:
        if rule.kind != kind or rule.network is not None and (source is None or source not in rule.network):
            continue
        if not ("all" in rule.databases and database != "replication" or database in rule.databases):
            continue
        if "all" in rule.users or user in rule.users:
            return rule.method
    return "no-match"
