"""Offline tests of the infra-policy step (4-09 S3): a negative case per rule on synthetic plan JSON."""
from __future__ import annotations

import copy
import importlib.util
import json
import sys
import tomllib
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]


def load_module() -> ModuleType:
    name = "infra_policy_under_test"
    spec = importlib.util.spec_from_file_location(name, ROOT / "scripts/ci/infra_policy.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


POLICY = load_module()
ROBOT = json.loads((ROOT / "infra/envs/production/robot-firewall.json").read_text())
MANIFEST = tomllib.loads((ROOT / "deploy/secrets/manifest.toml").read_text())


def change(address: str, kind: str, after: dict, unknown: dict | None = None) -> dict:
    return {"address": address, "type": kind, "mode": "managed",
            "change": {"actions": ["create"], "after": after, "after_unknown": unknown or {}}}


def server(name: str, role: str, server_type: str = "cx43", protected: bool = True, **extra: object) -> dict:
    labels = {"environment": "production", "role": role, "metrilark-fw": role}
    if role == "drill":
        labels["delete-by"] = "20270101t1200z"
    after = {"name": name, "server_type": server_type, "image": "debian-13", "backups": False,
             "labels": labels, "delete_protection": protected, "rebuild_protection": protected, **extra}
    return change(f"module.{name}.hcloud_server.node", "hcloud_server", after)


def rule(port: str, sources: list[str] | None, protocol: str = "tcp") -> tuple[dict, dict]:
    after = {"direction": "in", "protocol": protocol, "port": port, "description": port}
    if sources is None:
        return after, {"source_ips": True}
    return {**after, "source_ips": sources}, {"source_ips": [False] * len(sources)}


def firewall(selector: str, rules: list[tuple[dict, dict]]) -> dict:
    return change(f"module.{selector}_firewall.hcloud_firewall.node", "hcloud_firewall",
                  {"name": selector, "rule": [after for after, _ in rules],
                   "apply_to": [{"label_selector": f"metrilark-fw={selector}"}]},
                  {"rule": [unknown for _, unknown in rules]})


BUCKET_TABLE = {
    # purpose: (project, lock days, lifecycle rules as (prefix, days, noncurrent, delete marker))
    "pg": ("backup", 14, [("", None, 1, False), ("", None, None, True)]),
    "ch": ("backup", 8, [("", 22, 1, False), ("", None, None, True)]),
    "exports": ("exports", None, [("", 7, None, False)]),
    "evidence": ("evidence", 400, [("manifests/", 400, None, False), ("sops/", 400, None, False)]),
    "repo2": ("repo2", 14, [("", None, 1, False), ("", None, None, True)]),
}


def lifecycle_rule(prefix: str, days: int | None, noncurrent: int | None, marker: bool) -> dict:
    return {"status": "Enabled", "filter": [{"prefix": prefix}],
            "expiration": [{"days": days or 0, "expired_object_delete_marker": marker}] if days or marker else [],
            "noncurrent_version_expiration": [{"noncurrent_days": noncurrent}] if noncurrent else []}


def bucket_changes(purpose: str) -> list[dict]:
    project, lock_days, rules = BUCKET_TABLE[purpose]
    name = f"metrilark-production-{purpose}"
    base = f"module.object_storage.module.{purpose}"
    changes = [
        change(f"{base}.aws_s3_bucket.bucket", "aws_s3_bucket",
               {"bucket": name, "object_lock_enabled": lock_days is not None}),
        change(f"{base}.aws_s3_bucket_lifecycle_configuration.bucket", "aws_s3_bucket_lifecycle_configuration",
               {"bucket": name, "rule": [lifecycle_rule(*rule) for rule in rules]}),
    ]
    if lock_days is not None:
        changes += [
            change(f"{base}.aws_s3_bucket_versioning.bucket[0]", "aws_s3_bucket_versioning",
                   {"bucket": name, "versioning_configuration": [{"status": "Enabled"}]}),
            change(f"{base}.aws_s3_bucket_object_lock_configuration.bucket[0]",
                   "aws_s3_bucket_object_lock_configuration",
                   {"bucket": name, "rule": [{"default_retention": [{"mode": "COMPLIANCE", "days": lock_days}]}]}),
        ]
    for item in changes:
        item["provider"] = f"aws.{project}"
    return changes


def rrset(name: str, kind: str, values: list[str | None], ttl: int = 3600) -> dict:
    """None stands for an address unknown until apply."""
    records = [{"comment": None} if value is None else {"comment": None, "value": value} for value in values]
    unknown = [{"value": True} if value is None else {} for value in values]
    item = change(f"module.dns.hcloud_zone_rrset.{name.strip('@') or 'apex'}_{kind.lower()}", "hcloud_zone_rrset",
                  {"name": name, "type": kind, "ttl": ttl, "records": records}, {"records": unknown})
    item["provider"] = "hcloud.dns"
    return item


def dns_changes() -> list[dict]:
    zone = change("module.dns.hcloud_zone.zone", "hcloud_zone", {"name": "metrilark.invalid", "mode": "primary"})
    zone["provider"] = "hcloud.dns"
    return [zone,
            rrset("ingest", "A", ["203.0.113.10", None], ttl=60),
            rrset("ingest", "AAAA", ["2001:db8:a42::1", None], ttl=60),
            rrset("app", "A", ["203.0.113.10"]),
            rrset("app", "AAAA", ["2001:db8:a42::1"]),
            rrset("@", "CAA", ['0 issue "letsencrypt.org"', '0 issuewild ";"'])]


def with_configuration(plan: dict) -> dict:
    resources = [{"address": POLICY.without_instance_keys(item["address"]),
                  "provider_config_key": item.pop("provider", "")} for item in plan["resource_changes"]]
    return {**plan, "configuration": {"root_module": {"resources": resources}}}


def good_plan() -> dict:
    operator = ["192.0.2.10/32"]
    buckets = [item for purpose in BUCKET_TABLE for item in bucket_changes(purpose)]
    return with_configuration({"resource_changes": buckets + dns_changes() + [
        server("secondary", "secondary"),
        server("drill", "drill", server_type="ccx33", protected=False),
        firewall("secondary", [rule("80", ["0.0.0.0/0", "::/0"]), rule("443", ["0.0.0.0/0", "::/0"]),
                               rule("22", operator), rule("51820", ["203.0.113.10/32", "2001:db8:a42::/64"], "udp"),
                               rule("7500", ["203.0.113.10/32"])]),
        firewall("drill", [rule("22", operator)]),
        change("module.drill.hcloud_volume.data", "hcloud_volume",
               {"format": None, "automount": False, "labels": {"role": "drill"}}),
        change("module.drill.hcloud_volume_attachment.data", "hcloud_volume_attachment", {"automount": False}),
    ]})


def find(plan: dict, address_part: str) -> dict:
    return next(item for item in plan["resource_changes"] if address_part in item["address"])


def problems(plan: dict, environment: str = "production", robot: dict | None = None) -> list[str]:
    return POLICY.run({environment: plan}, robot if robot is not None else ROBOT, MANIFEST)


def provider_of(plan: dict, address_part: str) -> dict:
    return next(item for item in plan["configuration"]["root_module"]["resources"]
                if address_part in item["address"])


class PlanRuleTests(unittest.TestCase):
    def setUp(self) -> None:
        self.plan = good_plan()

    def assert_only(self, rule: str, fragment: str, environment: str = "production") -> None:
        found = problems(self.plan, environment)
        self.assertEqual(len(found), 1, found)
        self.assertIn(f"{environment} {rule}:", found[0])
        self.assertIn(fragment, found[0])

    def test_good_plan_passes(self) -> None:
        self.assertEqual(problems(self.plan), [])
        self.assertEqual(problems(self.plan, "staging"), [])

    def test_provider_backups_on_is_refused(self) -> None:
        find(self.plan, "secondary.hcloud_server")["change"]["after"]["backups"] = True
        self.assert_only("provider-backups-off", "backups = false")

    def test_drill_vm_backups_are_checked_too(self) -> None:
        del find(self.plan, "drill.hcloud_server")["change"]["after"]["backups"]
        self.assert_only("provider-backups-off", "drill")

    def test_snapshot_resource_is_refused(self) -> None:
        self.plan["resource_changes"].append(change("hcloud_snapshot.node", "hcloud_snapshot", {}))
        self.assert_only("no-snapshots", "hcloud_snapshot")

    def test_snapshot_image_id_is_refused(self) -> None:
        find(self.plan, "secondary.hcloud_server")["change"]["after"]["image"] = "123456789"
        self.assert_only("named-images", "123456789")

    def test_server_without_firewall_is_refused(self) -> None:
        find(self.plan, "secondary.hcloud_server")["change"]["after"]["labels"]["metrilark-fw"] = "other"
        self.assert_only("firewall-coverage", "metrilark-fw=other")

    def test_database_port_is_refused(self) -> None:
        find(self.plan, "secondary_firewall")["change"]["after"]["rule"].append(
            {"direction": "in", "protocol": "tcp", "port": "5432", "source_ips": ["203.0.113.10/32"]})
        find(self.plan, "secondary_firewall")["change"]["after_unknown"]["rule"].append({"source_ips": [False]})
        self.assert_only("firewall-inbound", "tcp/5432 must not be open")

    def test_ssh_from_everyone_is_refused(self) -> None:
        find(self.plan, "drill_firewall")["change"]["after"]["rule"][0]["source_ips"] = ["0.0.0.0/0"]
        self.assert_only("firewall-inbound", "SSH open to 0.0.0.0/0")

    def test_ssh_from_a_wide_range_is_refused(self) -> None:
        find(self.plan, "drill_firewall")["change"]["after"]["rule"][0]["source_ips"] = ["10.0.0.0/8"]
        self.assert_only("firewall-inbound", "wider than the operator's addresses")

    def test_wireguard_from_a_range_is_refused(self) -> None:
        find(self.plan, "secondary_firewall")["change"]["after"]["rule"][3]["source_ips"] = ["203.0.113.0/24",
                                                                                         "2001:db8:a42::/64"]
        self.assert_only("firewall-inbound", "udp/51820 open to 203.0.113.0/24")

    def test_tang_from_two_addresses_is_refused(self) -> None:
        rules = find(self.plan, "secondary_firewall")["change"]
        rules["after"]["rule"][4]["source_ips"] = ["203.0.113.10/32", "203.0.113.11/32"]
        rules["after_unknown"]["rule"][4]["source_ips"] = [False, False]
        self.assert_only("firewall-inbound", "one address")

    def test_peer_sources_unknown_at_plan_time_pass(self) -> None:
        rules = find(self.plan, "secondary_firewall")["change"]
        del rules["after"]["rule"][3]["source_ips"]
        rules["after_unknown"]["rule"][3]["source_ips"] = True
        self.assertEqual(problems(self.plan), [])

    def test_ssh_sources_unknown_at_plan_time_are_refused(self) -> None:
        rules = find(self.plan, "drill_firewall")["change"]
        del rules["after"]["rule"][0]["source_ips"]
        rules["after_unknown"]["rule"][0]["source_ips"] = True
        self.assert_only("firewall-inbound", "SSH sources must be known")

    def test_plan_without_drill_vm_is_refused(self) -> None:
        self.plan["resource_changes"] = [item for item in self.plan["resource_changes"]
                                         if "drill." not in item["address"]]
        self.assert_only("drill-vm", "has no drill VM")

    def test_drill_vm_without_deadline_is_refused(self) -> None:
        del find(self.plan, "drill.hcloud_server")["change"]["after"]["labels"]["delete-by"]
        self.assert_only("drill-vm", "delete-by")

    def test_drill_vm_of_another_type_is_refused(self) -> None:
        find(self.plan, "drill.hcloud_server")["change"]["after"]["server_type"] = "ccx63"
        self.assert_only("drill-vm", "ccx33")

    def test_formatted_drill_volume_is_refused(self) -> None:
        find(self.plan, "hcloud_volume.data")["change"]["after"]["format"] = "ext4"
        self.assert_only("drill-vm", "unformatted")

    def test_automounted_drill_volume_is_refused(self) -> None:
        find(self.plan, "hcloud_volume_attachment")["change"]["after"]["automount"] = True
        self.assert_only("drill-vm", "never automounted")

    def test_unprotected_production_node_is_refused(self) -> None:
        find(self.plan, "secondary.hcloud_server")["change"]["after"]["rebuild_protection"] = False
        self.assert_only("production-protection", "rebuild protection")

    def test_staging_nodes_need_no_protection(self) -> None:
        find(self.plan, "secondary.hcloud_server")["change"]["after"]["rebuild_protection"] = False
        self.assertEqual(problems(self.plan, "staging"), [])


class BucketRuleTests(unittest.TestCase):
    def setUp(self) -> None:
        self.plan = good_plan()

    def assert_only(self, rule: str, fragment: str) -> None:
        found = problems(self.plan)
        self.assertEqual(len(found), 1, found)
        self.assertIn(f"production {rule}:", found[0])
        self.assertIn(fragment, found[0])

    def test_missing_bucket_is_refused(self) -> None:
        self.plan["resource_changes"] = [item for item in self.plan["resource_changes"]
                                         if ".module.repo2." not in item["address"]]
        self.assert_only("buckets", "0 buckets named *-repo2")

    def test_unknown_bucket_is_refused(self) -> None:
        self.plan["resource_changes"].append(change("aws_s3_bucket.extra", "aws_s3_bucket",
                                                    {"bucket": "metrilark-production-scratch"}))
        self.assert_only("buckets", "not one of the table")

    def test_exports_bucket_under_the_backup_key_is_refused(self) -> None:
        provider_of(self.plan, "module.exports.aws_s3_bucket.bucket")["provider_config_key"] = "aws.backup"
        self.assert_only("bucket-projects", "project aws.exports")

    def test_copy_settings_under_the_exports_key_are_refused(self) -> None:
        provider_of(self.plan, "module.ch.aws_s3_bucket_lifecycle")["provider_config_key"] = "aws.exports"
        self.assert_only("bucket-projects", "the ch bucket belongs to project aws.backup")

    def test_versioned_exports_is_refused(self) -> None:
        self.plan["resource_changes"].append(change(
            "module.object_storage.module.exports.aws_s3_bucket_versioning.bucket[0]", "aws_s3_bucket_versioning",
            {"bucket": "metrilark-production-exports", "versioning_configuration": [{"status": "Enabled"}]}))
        self.plan["configuration"]["root_module"]["resources"].append(
            {"address": "module.object_storage.module.exports.aws_s3_bucket_versioning.bucket",
             "provider_config_key": "aws.exports"})
        self.assert_only("bucket-lock", "versioning must stay off")

    def test_locked_exports_is_refused(self) -> None:
        find(self.plan, "module.exports.aws_s3_bucket.bucket")["change"]["after"]["object_lock_enabled"] = True
        self.assert_only("bucket-lock", "Object Lock must be off")

    def test_governance_lock_is_refused(self) -> None:
        retention = find(self.plan, "module.pg.aws_s3_bucket_object_lock")["change"]["after"]["rule"][0]
        retention["default_retention"][0]["mode"] = "GOVERNANCE"
        self.assert_only("bucket-lock", "COMPLIANCE")

    def test_shorter_lock_is_refused(self) -> None:
        retention = find(self.plan, "module.ch.aws_s3_bucket_object_lock")["change"]["after"]["rule"][0]
        retention["default_retention"][0]["days"] = 7
        self.assert_only("bucket-lock", "'days': 7")

    def test_unversioned_locked_bucket_is_refused(self) -> None:
        self.plan["resource_changes"].remove(find(self.plan, "module.repo2.aws_s3_bucket_versioning"))
        self.assert_only("bucket-lock", "versioning must be Enabled")

    def test_exports_kept_longer_is_refused(self) -> None:
        rules = find(self.plan, "module.exports.aws_s3_bucket_lifecycle")["change"]["after"]["rule"]
        rules[0]["expiration"][0]["days"] = 30
        self.assert_only("bucket-lifecycle", "metrilark-production-exports")

    def test_missing_noncurrent_expiration_is_refused(self) -> None:
        rules = find(self.plan, "module.pg.aws_s3_bucket_lifecycle")["change"]["after"]["rule"]
        rules[0]["noncurrent_version_expiration"] = []
        self.assert_only("bucket-lifecycle", "metrilark-production-pg")

    def test_disabled_lifecycle_rule_does_not_count(self) -> None:
        rules = find(self.plan, "module.ch.aws_s3_bucket_lifecycle")["change"]["after"]["rule"]
        rules[0]["status"] = "Disabled"
        self.assert_only("bucket-lifecycle", "metrilark-production-ch")

    def test_replication_is_refused(self) -> None:
        self.plan["resource_changes"].append(change("aws_s3_bucket_replication_configuration.x",
                                                    "aws_s3_bucket_replication_configuration", {}))
        self.assert_only("no-replication", "replication is forbidden")


class DnsRuleTests(unittest.TestCase):
    def setUp(self) -> None:
        self.plan = good_plan()

    def assert_only(self, rule: str, fragment: str) -> None:
        found = problems(self.plan)
        self.assertEqual(len(found), 1, found)
        self.assertIn(f"production {rule}:", found[0])
        self.assertIn(fragment, found[0])

    def records(self, address_part: str) -> dict:
        return find(self.plan, address_part)["change"]

    def test_zone_under_the_cloud_token_is_refused(self) -> None:
        provider_of(self.plan, "hcloud_zone.zone")["provider_config_key"] = "hcloud"
        self.assert_only("dns-zone", "hcloud.dns")

    def test_secondary_zone_is_refused(self) -> None:
        find(self.plan, "hcloud_zone.zone")["change"]["after"]["mode"] = "secondary"
        self.assert_only("dns-zone", "the zone is primary")

    def test_second_zone_is_refused(self) -> None:
        extra = change("module.dns.hcloud_zone.other", "hcloud_zone", {"name": "other.invalid", "mode": "primary"})
        self.plan["resource_changes"].append(extra)
        self.plan["configuration"]["root_module"]["resources"].append(
            {"address": "module.dns.hcloud_zone.other", "provider_config_key": "hcloud.dns"})
        self.assert_only("dns-zone", "2 DNS zones")

    def test_ingest_on_one_node_is_refused(self) -> None:
        records = self.records("ingest_a")
        records["after"]["records"].pop()
        records["after_unknown"]["records"].pop()
        self.assert_only("dns-ingest", "one A record on each of the two nodes")

    def test_ingest_twice_on_the_same_address_is_refused(self) -> None:
        records = self.records("ingest_aaaa")
        records["after"]["records"][1]["value"] = "2001:db8:a42::1"
        records["after_unknown"]["records"][1] = {}
        self.assert_only("dns-ingest", "AAAA record on each")

    def test_long_ingest_ttl_is_refused(self) -> None:
        self.records("ingest_a")["after"]["ttl"] = 3600
        self.assert_only("dns-ingest", "TTL 3600 > 300")

    def test_app_on_both_nodes_is_refused(self) -> None:
        records = self.records("app_a")
        records["after"]["records"].append({"comment": None})
        records["after_unknown"]["records"].append({"value": True})
        self.assert_only("dns-app", "app. A must be one record")

    def test_caa_allowing_other_issuers_is_refused(self) -> None:
        self.records("apex_caa")["after"]["records"][0]["value"] = '0 issue "pki.goog"'
        self.assert_only("dns-caa", "pki.goog")

    def test_missing_caa_is_refused(self) -> None:
        self.plan["resource_changes"].remove(find(self.plan, "apex_caa"))
        self.assert_only("dns-caa", "CAA []")

    def test_wildcard_record_is_refused(self) -> None:
        wildcard = rrset("*", "A", ["203.0.113.10"])
        wildcard.pop("provider")
        self.plan["resource_changes"].append(wildcard)
        self.plan["configuration"]["root_module"]["resources"].append(
            {"address": wildcard["address"], "provider_config_key": "hcloud.dns"})
        self.assert_only("dns-caa", "wildcard records are forbidden")


class ManifestRuleTests(unittest.TestCase):
    def test_repository_manifest_passes(self) -> None:
        self.assertEqual(POLICY.check_exports_not_copied(MANIFEST), [])

    def test_exports_key_in_a_copy_tool_is_refused(self) -> None:
        manifest = copy.deepcopy(MANIFEST)
        entry = next(item for item in manifest["secret"] if item["name"] == "s3-exports-secret-key")
        entry["services"].append("pgbackrest")
        self.assertEqual(POLICY.check_exports_not_copied(manifest),
                         ["exports-not-copied: s3-exports-secret-key reaches ['pgbackrest']"])

    def test_backup_key_in_an_application_is_refused(self) -> None:
        manifest = copy.deepcopy(MANIFEST)
        entry = next(item for item in manifest["secret"] if item["name"] == "s3-backup-access-key-id")
        entry["services"].append("worker")
        self.assertEqual(POLICY.check_exports_not_copied(manifest),
                         ["exports-not-copied: s3-backup-access-key-id reaches ['worker']"])


class RobotFirewallTests(unittest.TestCase):
    def setUp(self) -> None:
        self.rules = copy.deepcopy(ROBOT)

    def robot_problems(self) -> list[str]:
        return POLICY.check_robot_firewall(self.rules)

    def test_repository_rules_pass(self) -> None:
        self.assertEqual(self.robot_problems(), [])

    def test_missing_final_discard_is_refused(self) -> None:
        self.rules["input"].pop()
        self.assertIn("discard everything else", self.robot_problems()[0])

    def test_database_port_is_refused(self) -> None:
        self.rules["input"].insert(0, {"name": "pg", "protocol": "tcp", "dst_port": "5432", "src": "secondary",
                                       "action": "accept"})
        self.assertEqual(self.robot_problems(), ["robot-firewall pg: tcp/5432 must not be open on the main node"])

    def test_ssh_from_anywhere_is_refused(self) -> None:
        self.rules["input"][2]["src"] = "any"
        self.assertIn("only from ['operator']", self.robot_problems()[0])

    def test_ephemeral_ports_without_ack_are_refused(self) -> None:
        del self.rules["input"][5]["tcp_flags"]
        self.assertIn("only ACK", self.robot_problems()[0])


class InputTests(unittest.TestCase):
    def test_deleted_and_data_resources_are_ignored(self) -> None:
        plan = good_plan()
        gone = change("hcloud_snapshot.old", "hcloud_snapshot", {})
        gone["change"]["actions"] = ["delete"]
        data = change("data.hcloud_locations.all", "hcloud_locations", {})
        data["mode"] = "data"
        plan["resource_changes"] += [gone, data]
        self.assertEqual(problems(plan), [])


if __name__ == "__main__":
    unittest.main()
