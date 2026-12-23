#!/usr/bin/env python3
"""CI step infra-policy (4-09; findings Q-24, S-5, S-9, S-16; D-9).

Input: the plan JSON of each environment that infra/check.sh leaves in
build/infra/plans/<env>.json (S1 showed `tofu plan -refresh=false` works with
placeholder credentials, so the plan is the source, not only `validate`), and
the files no plan covers (the AX42's Robot firewall rules). Rules arrive with
the slice that introduces what they check; each has a negative case in
scripts/ci/tests/infra_policy_test.py.

S3 rules (Cloud):
  provider-backups-off   every server plans `backups = false`, the drill VM included;
  no-snapshots           no snapshot, image upload or backup resource exists;
  named-images           servers boot named OS images, never a snapshot id;
  firewall-coverage      every server carries a metrilark-fw label a firewall applies to;
  firewall-inbound       only 80/443 open to all; SSH only from the operator; WireGuard
                         and Tang only from node addresses; no other port at all;
  drill-vm               the drill VM is planned (check.sh plans it), CCX33, has a
                         delete-by deadline, its data volume is unformatted and not mounted;
  production-protection  production nodes other than the drill VM have delete and rebuild protection;
  robot-firewall         the AX42 rules: the same ports, symbolic sources, discard last.

S4 rules (Object Storage, ADR-0008 п. 7; finding S-5; decisions.md 4-06 S20):
  buckets                exactly the five buckets of the table, one each;
  bucket-projects        each bucket is managed with the key of its own project, and a
                         project's key manages only its buckets (exports apart from copies);
  bucket-lock            Object Lock and versioning as in the table: COMPLIANCE with its
                         days on pg, ch, evidence, repo2; exports without versions or lock;
  bucket-lifecycle       the lifecycle rules of the table exactly, exports only Expiration 7;
  no-replication         no bucket replicates anywhere;
  exports-not-copied     (manifest) the copies' keys never reach the applications and the
                         exports key never reaches pgBackRest or clickhouse-backup.

S5 rules (DNS, D-4; ADR-0009 «Reverse proxy и TLS»):
  dns-zone               one primary zone, managed only with the DNS project's token (hcloud.dns);
  dns-ingest             ingest. has two A and two AAAA records on different nodes, TTL <= 300;
  dns-app                app. points at the main node only (one A, one AAAA);
  dns-caa                only Let's Encrypt issues, no wildcard certificates, no wildcard records.

    python3 -I scripts/ci/infra_policy.py [--plans DIR]
"""

from __future__ import annotations

import argparse
import ipaddress
import json
import re
import sys
import tomllib
from collections.abc import Callable, Iterator
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PLANS = ROOT / "build/infra/plans"
ENVIRONMENTS = ("staging", "production")
ROBOT_FIREWALL = ROOT / "infra/envs/production/robot-firewall.json"
MANIFEST = ROOT / "deploy/secrets/manifest.toml"

WORLD = frozenset({"0.0.0.0/0", "::/0"})
WEB_PORTS = frozenset({"80", "443"})
SSH_PORT = "22"
WIREGUARD_PORT = "51820"
TANG_PORT = "7500"
FORBIDDEN_TYPES = re.compile(r"snapshot|uploaded_image|backup")
NAMED_IMAGE = re.compile(r"[a-z][a-z0-9.-]+")
DELETE_BY = re.compile(r"[0-9]{8}t[0-9]{4}z")
DRILL_SERVER_TYPE = "ccx33"
# The operator's addresses may be a small range, never more.
MIN_OPERATOR_PREFIX = {4: 24, 6: 48}
# A node address: one IPv4, or one IPv6 address or its /64.
MIN_NODE_PREFIX = {4: 32, 6: 64}


@dataclass(frozen=True)
class Resource:
    address: str
    type: str
    after: dict
    unknown: dict


@dataclass(frozen=True)
class Plan:
    environment: str
    resources: tuple[Resource, ...]
    # Resource address without instance keys -> provider configuration key (aws.exports).
    providers: dict[str, str]

    def of_type(self, kind: str) -> Iterator[Resource]:
        return (resource for resource in self.resources if resource.type == kind)


def configured_providers(module: dict, prefix: str = "") -> Iterator[tuple[str, str]]:
    for resource in module.get("resources", []):
        yield prefix + resource["address"], resource.get("provider_config_key", "")
    for name, call in module.get("module_calls", {}).items():
        yield from configured_providers(call.get("module", {}), f"{prefix}module.{name}.")


def without_instance_keys(address: str) -> str:
    return re.sub(r"\[[^\]]*\]", "", address)


def load_plan(environment: str, data: dict) -> Plan:
    resources = tuple(
        Resource(change["address"], change["type"], change["change"].get("after") or {},
                 change["change"].get("after_unknown") or {})
        for change in data.get("resource_changes", [])
        if change.get("mode", "managed") == "managed" and "delete" not in change["change"]["actions"])
    root_module = data.get("configuration", {}).get("root_module", {})
    return Plan(environment, resources, dict(configured_providers(root_module)))


def network(cidr: str) -> ipaddress.IPv4Network | ipaddress.IPv6Network | None:
    try:
        return ipaddress.ip_network(cidr, strict=False)
    except ValueError:
        return None


def check_provider_backups(plan: Plan) -> list[str]:
    return [f"{server.address}: provider backups must be off (backups = false)"
            for server in plan.of_type("hcloud_server") if server.after.get("backups") is not False]


def check_no_snapshots(plan: Plan) -> list[str]:
    return [f"{resource.address}: {resource.type} is forbidden (no provider snapshots or images of a node)"
            for resource in plan.resources if FORBIDDEN_TYPES.search(resource.type)]


def check_named_images(plan: Plan) -> list[str]:
    return [f"{server.address}: image {server.after.get('image')!r} is not a named OS image"
            for server in plan.of_type("hcloud_server")
            if not NAMED_IMAGE.fullmatch(str(server.after.get("image")))]


def check_firewall_coverage(plan: Plan) -> list[str]:
    selectors = {target.get("label_selector")
                 for firewall in plan.of_type("hcloud_firewall")
                 for target in firewall.after.get("apply_to") or []}
    problems = []
    for server in plan.of_type("hcloud_server"):
        label = (server.after.get("labels") or {}).get("metrilark-fw")
        if label is None or f"metrilark-fw={label}" not in selectors:
            problems.append(f"{server.address}: no firewall applies to it (metrilark-fw={label})")
    return problems


def source_problems(where: str, rule: dict, sources_unknown: bool) -> list[str]:
    protocol, port = rule.get("protocol"), rule.get("port")
    sources = rule.get("source_ips") or []
    if protocol == "tcp" and port in WEB_PORTS:
        return []
    if protocol == "tcp" and port == SSH_PORT:
        if sources_unknown or not sources:
            return [f"{where}: SSH sources must be known operator addresses"]
        problems = []
        for source in sources:
            parsed = network(source)
            if source in WORLD or parsed is None or parsed.prefixlen < MIN_OPERATOR_PREFIX[parsed.version]:
                problems.append(f"{where}: SSH open to {source}, wider than the operator's addresses")
        return problems
    peer_port = (protocol == "udp" and port == WIREGUARD_PORT) or (protocol == "tcp" and port == TANG_PORT)
    if not peer_port:
        return [f"{where}: {protocol}/{port} must not be open (databases, metrics and logs stay inside WireGuard)"]
    if sources_unknown:
        # Unknown at plan time means taken from a node's own primary IP; a literal
        # range such as 0.0.0.0/0 is always known and checked below.
        return []
    problems = []
    for source in sources:
        parsed = network(source)
        if source in WORLD or parsed is None or parsed.prefixlen < MIN_NODE_PREFIX[parsed.version]:
            problems.append(f"{where}: {protocol}/{port} open to {source}, not a node address")
        elif port == TANG_PORT and parsed.version != 4:
            problems.append(f"{where}: Tang only from the main node's public IPv4, not {source}")
    if port == TANG_PORT and len(sources) != 1:
        problems.append(f"{where}: Tang only from the main node's public IPv4 (one address)")
    return problems


def check_firewall_inbound(plan: Plan) -> list[str]:
    problems = []
    for firewall in plan.of_type("hcloud_firewall"):
        rules = firewall.after.get("rule") or []
        unknown = firewall.unknown.get("rule") or [{}] * len(rules)
        for index, (rule, rule_unknown) in enumerate(zip(rules, unknown)):
            if rule.get("direction") != "in":
                continue
            where = f"{firewall.address} rule {index} ({rule.get('description', '')})"
            problems += source_problems(where, rule, rule_unknown.get("source_ips") is True)
    return problems


def is_drill(resource: Resource) -> bool:
    return (resource.after.get("labels") or {}).get("role") == "drill"


def check_drill_vm(plan: Plan) -> list[str]:
    servers = [server for server in plan.of_type("hcloud_server") if is_drill(server)]
    if not servers:
        return [f"{plan.environment}: the plan has no drill VM; infra/check.sh plans with drill_vm_enabled = true"]
    problems = []
    for server in servers:
        if server.after.get("server_type") != DRILL_SERVER_TYPE:
            problems.append(f"{server.address}: the drill VM is {DRILL_SERVER_TYPE}")
        if not DELETE_BY.fullmatch(str((server.after.get("labels") or {}).get("delete-by"))):
            problems.append(f"{server.address}: the drill VM needs a delete-by deadline label")
    for volume in plan.of_type("hcloud_volume"):
        if is_drill(volume) and (volume.after.get("format") is not None or volume.after.get("automount")):
            problems.append(f"{volume.address}: the drill data volume stays unformatted and unmounted (LUKS by the host)")
    for attachment in plan.of_type("hcloud_volume_attachment"):
        if attachment.after.get("automount"):
            problems.append(f"{attachment.address}: the drill data volume is never automounted")
    return problems


def check_production_protection(plan: Plan) -> list[str]:
    if plan.environment != "production":
        return []
    return [f"{server.address}: production nodes need delete and rebuild protection"
            for server in plan.of_type("hcloud_server")
            if not is_drill(server) and not (server.after.get("delete_protection")
                                             and server.after.get("rebuild_protection"))]


@dataclass(frozen=True)
class BucketSpec:
    project: str
    lock_days: int | None
    # (prefix, expiration days, noncurrent days, expired delete marker)
    lifecycle: frozenset[tuple[str, int | None, int | None, bool]]


# ADR-0008 п. 7, by the bucket name's suffix.
BUCKETS = {
    "pg": BucketSpec("backup", 14, frozenset({("", None, 1, False), ("", None, None, True)})),
    "ch": BucketSpec("backup", 8, frozenset({("", 22, 1, False), ("", None, None, True)})),
    "exports": BucketSpec("exports", None, frozenset({("", 7, None, False)})),
    "evidence": BucketSpec("evidence", 400, frozenset({("manifests/", 400, None, False),
                                                       ("sops/", 400, None, False)})),
    "repo2": BucketSpec("repo2", 14, frozenset({("", None, 1, False), ("", None, None, True)})),
}
BUCKET_TYPES = ("aws_s3_bucket", "aws_s3_bucket_versioning", "aws_s3_bucket_object_lock_configuration",
                "aws_s3_bucket_lifecycle_configuration")


def bucket_purpose(name: object) -> str | None:
    matches = [suffix for suffix in BUCKETS if str(name).endswith(f"-{suffix}")]
    return matches[0] if len(matches) == 1 else None


def buckets_by_purpose(plan: Plan) -> dict[str, list[Resource]]:
    found: dict[str, list[Resource]] = {}
    for bucket in plan.of_type("aws_s3_bucket"):
        found.setdefault(bucket_purpose(bucket.after.get("bucket")) or "?", []).append(bucket)
    return found


def settings_of(plan: Plan, kind: str, name: str) -> list[Resource]:
    return [resource for resource in plan.of_type(kind) if resource.after.get("bucket") == name]


def check_buckets(plan: Plan) -> list[str]:
    found = buckets_by_purpose(plan)
    problems = [f"{bucket.address}: bucket {bucket.after.get('bucket')!r} is not one of the table"
                for bucket in found.get("?", [])]
    for purpose in BUCKETS:
        count = len(found.get(purpose, []))
        if count != 1:
            problems.append(f"{plan.environment}: {count} buckets named *-{purpose}, the table has one")
    return problems


def check_bucket_projects(plan: Plan) -> list[str]:
    problems = []
    for resource in (resource for kind in BUCKET_TYPES for resource in plan.of_type(kind)):
        purpose = bucket_purpose(resource.after.get("bucket"))
        if purpose is None:
            continue
        expected = f"aws.{BUCKETS[purpose].project}"
        actual = plan.providers.get(without_instance_keys(resource.address), "")
        if actual != expected:
            problems.append(f"{resource.address}: managed with {actual or 'no provider'}, "
                            f"the {purpose} bucket belongs to project {expected}")
    return problems


def check_bucket_lock(plan: Plan) -> list[str]:
    problems = []
    for purpose, buckets in buckets_by_purpose(plan).items():
        spec = BUCKETS.get(purpose)
        if spec is None:
            continue
        for bucket in buckets:
            name = bucket.after.get("bucket")
            locked = spec.lock_days is not None
            if bool(bucket.after.get("object_lock_enabled")) != locked:
                problems.append(f"{name}: Object Lock must be {'on' if locked else 'off'}")
            versions = [resource.after.get("versioning_configuration", [{}])[0].get("status")
                        for resource in settings_of(plan, "aws_s3_bucket_versioning", name)]
            if locked and versions != ["Enabled"]:
                problems.append(f"{name}: versioning must be Enabled (Object Lock)")
            if not locked and "Enabled" in versions:
                problems.append(f"{name}: versioning must stay off (no versions of exports)")
            retention = [rule.get("default_retention", [{}])[0]
                         for resource in settings_of(plan, "aws_s3_bucket_object_lock_configuration", name)
                         for rule in resource.after.get("rule") or []]
            expected = [{"mode": "COMPLIANCE", "days": spec.lock_days}] if locked else []
            actual = [{"mode": item.get("mode"), "days": item.get("days")} for item in retention]
            if actual != expected:
                problems.append(f"{name}: default retention {actual}, the table has {expected}")
    return problems


def lifecycle_of(resource: Resource) -> frozenset[tuple[str, int | None, int | None, bool]]:
    rules = set()
    for rule in resource.after.get("rule") or []:
        if rule.get("status") != "Enabled":
            continue
        prefix = ((rule.get("filter") or [{}])[0] or {}).get("prefix") or ""
        expiration = (rule.get("expiration") or [{}])[0]
        noncurrent = (rule.get("noncurrent_version_expiration") or [{}])[0]
        rules.add((prefix, expiration.get("days") or None, noncurrent.get("noncurrent_days") or None,
                   bool(expiration.get("expired_object_delete_marker"))))
    return frozenset(rules)


def check_bucket_lifecycle(plan: Plan) -> list[str]:
    problems = []
    for purpose, buckets in buckets_by_purpose(plan).items():
        spec = BUCKETS.get(purpose)
        if spec is None:
            continue
        for bucket in buckets:
            name = bucket.after.get("bucket")
            configurations = settings_of(plan, "aws_s3_bucket_lifecycle_configuration", name)
            actual = frozenset().union(*(lifecycle_of(resource) for resource in configurations))
            if len(configurations) != 1 or actual != spec.lifecycle:
                problems.append(f"{name}: lifecycle {sorted(actual, key=str)}, "
                                f"the table has {sorted(spec.lifecycle, key=str)}")
    return problems


def check_no_replication(plan: Plan) -> list[str]:
    return [f"{resource.address}: bucket replication is forbidden (copies are made by their tools)"
            for resource in plan.resources if "replication" in resource.type]


DNS_PROVIDER = "hcloud.dns"
INGEST_MAX_TTL = 300
CAA_RECORDS = frozenset({'0 issue "letsencrypt.org"', '0 issuewild ";"'})


def rrsets(plan: Plan, name: str, kind: str) -> list[Resource]:
    return [resource for resource in plan.of_type("hcloud_zone_rrset")
            if resource.after.get("name") == name and resource.after.get("type") == kind]


def record_values(rrset: Resource) -> tuple[list[str], int]:
    """Known values, and how many are unknown until apply (a node's address)."""
    records = rrset.after.get("records") or []
    unknown = rrset.unknown.get("records") or [{}] * len(records)
    known = [record["value"] for record, flags in zip(records, unknown)
             if "value" in record and flags.get("value") is not True]
    return known, len(records) - len(known)


def check_dns_zone(plan: Plan) -> list[str]:
    zones = list(plan.of_type("hcloud_zone"))
    problems = [] if len(zones) == 1 else [f"{plan.environment}: {len(zones)} DNS zones, one expected"]
    problems += [f"{zone.address}: mode {zone.after.get('mode')!r}, the zone is primary"
                 for zone in zones if zone.after.get("mode") != "primary"]
    for resource in (*zones, *plan.of_type("hcloud_zone_rrset"), *plan.of_type("hcloud_zone_record")):
        actual = plan.providers.get(without_instance_keys(resource.address), "")
        if actual != DNS_PROVIDER:
            problems.append(f"{resource.address}: managed with {actual or 'no provider'}, "
                            f"DNS only with the zone project's token ({DNS_PROVIDER})")
    return problems


def check_dns_ingest(plan: Plan) -> list[str]:
    problems = []
    for kind in ("A", "AAAA"):
        found = rrsets(plan, "ingest", kind)
        if len(found) != 1:
            problems.append(f"{plan.environment}: {len(found)} ingest {kind} record sets, one expected")
            continue
        known, unknown = record_values(found[0])
        if len(known) + unknown != 2 or len(set(known)) != len(known):
            problems.append(f"{found[0].address}: ingest. needs one {kind} record on each of the two nodes")
        if (found[0].after.get("ttl") or 0) > INGEST_MAX_TTL:
            problems.append(f"{found[0].address}: TTL {found[0].after.get('ttl')} > {INGEST_MAX_TTL}")
    return problems


def check_dns_app(plan: Plan) -> list[str]:
    problems = []
    for kind in ("A", "AAAA"):
        found = rrsets(plan, "app", kind)
        counts = [len(known) + unknown for known, unknown in map(record_values, found)]
        if counts != [1]:
            problems.append(f"{plan.environment}: app. {kind} must be one record on the main node, found {counts}")
    return problems


def check_dns_caa(plan: Plan) -> list[str]:
    problems = []
    found = rrsets(plan, "@", "CAA")
    values = {value for rrset in found for value in record_values(rrset)[0]}
    if len(found) != 1 or values != CAA_RECORDS:
        problems.append(f"{plan.environment}: CAA {sorted(values)}, expected {sorted(CAA_RECORDS)}")
    problems += [f"{rrset.address}: wildcard records are forbidden"
                 for rrset in plan.of_type("hcloud_zone_rrset") if str(rrset.after.get("name")).startswith("*")]
    return problems


PLAN_RULES: tuple[tuple[str, Callable[[Plan], list[str]]], ...] = (
    ("provider-backups-off", check_provider_backups),
    ("no-snapshots", check_no_snapshots),
    ("named-images", check_named_images),
    ("firewall-coverage", check_firewall_coverage),
    ("firewall-inbound", check_firewall_inbound),
    ("drill-vm", check_drill_vm),
    ("production-protection", check_production_protection),
    ("buckets", check_buckets),
    ("bucket-projects", check_bucket_projects),
    ("bucket-lock", check_bucket_lock),
    ("bucket-lifecycle", check_bucket_lifecycle),
    ("no-replication", check_no_replication),
    ("dns-zone", check_dns_zone),
    ("dns-ingest", check_dns_ingest),
    ("dns-app", check_dns_app),
    ("dns-caa", check_dns_caa),
)

COPY_SERVICES = frozenset({"pgbackrest", "clickhouse-backup"})
APPLICATION_SERVICES = frozenset({"api", "ingest", "worker", "salt-rotator"})


def check_exports_not_copied(manifest: dict) -> list[str]:
    """Keys decide reach: a copy tool without the exports key cannot copy the
    exports bucket, and an application without a backup key cannot touch copies."""
    problems = []
    for entry in manifest.get("secret", []):
        name, services = entry.get("name", "?"), set(entry.get("services", []))
        if name.startswith("s3-exports-") and services & COPY_SERVICES:
            problems.append(f"exports-not-copied: {name} reaches {sorted(services & COPY_SERVICES)}")
        if name.startswith(("s3-backup-", "s3-repo2-")) and services & APPLICATION_SERVICES:
            problems.append(f"exports-not-copied: {name} reaches {sorted(services & APPLICATION_SERVICES)}")
    return problems

ROBOT_SOURCES = {
    ("tcp", "80"): {"any"}, ("tcp", "443"): {"any"}, ("tcp", SSH_PORT): {"operator"},
    ("udp", WIREGUARD_PORT): {"secondary"}, ("icmp", None): {"any"},
    ("tcp", "32768-65535"): {"any"},
}


def check_robot_firewall(rules: dict) -> list[str]:
    """The AX42's Robot firewall (D-3): stateless, so return traffic needs an
    ACK rule on ephemeral ports; sources are symbolic and resolved by the
    operator at 6-01."""
    entries = rules.get("input") or []
    if not entries or entries[-1] != {"name": "discard the rest", "action": "discard"}:
        return ["robot-firewall: the last input rule must discard everything else"]
    problems = []
    for entry in entries[:-1]:
        name = entry.get("name", "?")
        if entry.get("action") != "accept":
            problems.append(f"robot-firewall {name}: only accept rules before the final discard")
            continue
        key = (entry.get("protocol"), entry.get("dst_port"))
        allowed = ROBOT_SOURCES.get(key)
        if allowed is None:
            problems.append(f"robot-firewall {name}: {key[0]}/{key[1]} must not be open on the main node")
        elif entry.get("src") not in allowed:
            problems.append(f"robot-firewall {name}: {key[0]}/{key[1]} only from {sorted(allowed)}, not {entry.get('src')}")
        if key == ("tcp", "32768-65535") and entry.get("tcp_flags") != "ack":
            problems.append(f"robot-firewall {name}: the ephemeral-port rule admits only ACK (return traffic)")
    return problems


def run(plans: dict[str, dict], robot_rules: dict, manifest: dict) -> list[str]:
    problems = []
    for environment, data in plans.items():
        plan = load_plan(environment, data)
        for name, rule in PLAN_RULES:
            problems += [f"{environment} {name}: {problem}" for problem in rule(plan)]
    problems += check_robot_firewall(robot_rules)
    problems += check_exports_not_copied(manifest)
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--plans", type=Path, default=PLANS)
    arguments = parser.parse_args()
    plans = {}
    for environment in ENVIRONMENTS:
        path = arguments.plans / f"{environment}.json"
        if not path.is_file():
            print(f"infra-policy: {path} is missing; run infra/check.sh first", file=sys.stderr)
            return 1
        plans[environment] = json.loads(path.read_text())
    problems = run(plans, json.loads(ROBOT_FIREWALL.read_text()), tomllib.loads(MANIFEST.read_text()))
    for problem in problems:
        print(f"infra-policy: {problem}", file=sys.stderr)
    if problems:
        return 1
    print(f"infra-policy: {len(PLAN_RULES)} plan rules on {', '.join(ENVIRONMENTS)}, the Robot firewall "
          "and the manifest passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
