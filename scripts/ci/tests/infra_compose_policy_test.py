"""Offline tests of the compose rules of infra-policy (4-09 S8) on a
synthetic rendered node, a negative case each. The repository case needs
PyYAML and runs in the step (CI venv); here it is skipped without it.
"""
from __future__ import annotations

import copy
import importlib.util
import json
import re
import string
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType
from unittest import mock

ROOT = Path(__file__).resolve().parents[3]


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


POLICY = load("infra_compose_policy_under_test", "scripts/ci/infra_compose_policy.py")
HAS_YAML = importlib.util.find_spec("yaml") is not None
WG = "10.78.0.1"
CONSTANTS = {"PGDATA_SLOT_A": "/srv/journal/slot_a/pgdata", "PGDATA_SLOT_B": "/srv/journal/slot_b/pgdata",
             "SERVICE_SLOT_A": "metrilark-journal-a", "SERVICE_SLOT_B": "metrilark-journal-b"}
VALUES = {"nodes.main.wireguard_address": WG,
          "journal.slot_a_account": "metrilark-journal-a", "journal.slot_a_uid": "2101",
          "journal.slot_b_account": "metrilark-journal-b", "journal.slot_b_uid": "2102",
          "hsts.max_age": "63072000", "app.caddy_address": "172.30.0.10", "journal.root": "/srv/journal",
          "data.textfile_dir": "/var/lib/metrilark/textfile", "host.journal_lv_size": "40G", "host.tang_port": "7500",
          "host.worker_gid": "65532",
          "nodes.main.public_ipv4": "203.0.113.10", "nodes.secondary.public_ipv4": "198.51.100.20",
          # pgBackRest as S15b renders it; rule pg-archive is tested in infra_backup_test.py.
          "pgbackrest.stanza": "metrilark", "pgbackrest.repo1_host": "fsn1.example", "pgbackrest.repo1_region": "fsn1",
          "pgbackrest.repo2_host": "nbg1.example", "pgbackrest.repo2_region": "nbg1",
          "pgbackrest.backup_standby": "n", "buckets.pg": "m-pg", "buckets.repo2": "m-repo2",
          "buckets.exports": "m-exports", "buckets.evidence": "m-evidence", "environment.name": "production",
          "images.control_pg": "metrilark-control-pg:abc", "data.pgbackrest_spool_dir": "/srv/pgbackrest-spool",
          # The copies' timers and sidecar as S15c renders them; rule
          # backup-schedule is tested in backup_timers_test.py.
          "buckets.ch": "m-ch", "s3.backup_endpoint": "https://fsn1.example",
          "images.ch_backup": "metrilark-ch-backup:abc",
          # The addresses pg-hba evaluates (documentation-style fixtures).
          "nodes.secondary.wireguard_address": "10.78.0.2", "network.wireguard_cidr": "10.78.0.0/24",
          "network.operator_wireguard_address": "10.78.0.10", "data.compose_cidr": "172.30.0.0/24",
          "journal.database": "metrilark_journal", "host.deploy_dir": "/opt/metrilark"}
HBA_VARIABLES = {"METRILARK_PEER_WIREGUARD_ADDRESS": "10.78.0.2",
                 "METRILARK_NETWORK_OPERATOR_WIREGUARD_ADDRESS": "10.78.0.10",
                 "METRILARK_DATA_COMPOSE_CIDR": "172.30.0.0/24", "METRILARK_NETWORK_WIREGUARD_CIDR": "10.78.0.0/24",
                 "METRILARK_JOURNAL_DATABASE": "metrilark_journal"}


def rendered_hba(name: str) -> str:
    text = (ROOT / f"infra/templates/common/postgresql/{name}-hba.conf.tmpl").read_text()
    return re.sub(r"\$\{(METRILARK_[A-Z_]+)\}", lambda match: HBA_VARIABLES[match.group(1)], text)
BACKUP_ENV = ('PG_BUCKET="m-pg"\nCH_BUCKET="m-ch"\nBACKUP_ENDPOINT="https://fsn1.example"\n'
              'EVIDENCE_BUCKET="m-evidence"\n')
PGBACKREST_CONF = re.sub(r"\$\{METRILARK_([A-Z0-9_]+)\}",
                         lambda match: next(value for key, value in VALUES.items()
                                            if key.replace(".", "_").upper() == match.group(1)),
                         (ROOT / "infra/templates/common/pgbackrest/pgbackrest.conf.tmpl").read_text())
ARCHIVE = "archive_mode = on\narchive_command = 'pgbackrest --stanza=metrilark archive-push %p'\narchive_timeout = 60s\n"
# The disks and main's Clevis as S13b renders them; their rules are tested in infra_disk_test.py.
INSTALLIMAGE = ("DRIVE1 /dev/nvme0n1\nDRIVE2 /dev/nvme1n1\nSWRAID 1\nSWRAIDLEVEL 1\n"
                "CRYPTPASSWORD ASKED-BY-INSTALL-SH\nPART /boot ext4 1G\nPART lvm vg0 all crypt\n"
                "LV vg0 journal /srv/journal xfs 40G\nLV vg0 root / ext4 all\n")
USERS_XML = ("<clickhouse><users><default/><metrilark><password from_env='X'/></metrilark>"
             "<worker><password from_env='Y'/></worker></users></clickhouse>")
DEPLOYED = ("<clickhouse><users>"
            "<metrilark><password remove='remove'/><password_sha256_hex incl='m'/>"
            "<networks replace='replace'><ip>127.0.0.1</ip><ip>::1</ip></networks></metrilark>"
            "<worker><password remove='remove'/><password_sha256_hex incl='w'/>"
            "<networks replace='replace'><ip>172.30.0.0/24</ip></networks></worker>"
            "</users></clickhouse>")
LOGGING_CONF = "\n".join(f"{key} = {value}" for key, value in POLICY.LOGGING.items()) + "\n"
INCLUDE = "listen_addresses = '*'\ninclude = '/etc/postgresql/logging.conf'\n"


def hardened(user: str, **extra: object) -> dict:
    return {"read_only": True, "cap_drop": ["ALL"], "security_opt": ["no-new-privileges:true"],
            "ulimits": {"core": 0}, "user": user, "mem_limit": "1g", **extra}


def postgres(pgdata: str, user: str, extra_volumes: list[str]) -> dict:
    return hardened(user, entrypoint=["postgres", "-D", pgdata, "-c", "config_file=/etc/postgresql/postgresql.conf"],
                    volumes=[*extra_volumes, "./postgresql/logging.conf:/etc/postgresql/logging.conf:ro"],
                    ports=[f"{WG}:5433:5432"])


def services() -> dict:
    control = postgres("/var/lib/postgresql/data", "999:999", [
        "/srv/control-pg:/var/lib/postgresql/data", "/etc/metrilark/pgbackrest:/etc/pgbackrest:ro",
        "/etc/metrilark/secrets/pgbackrest-secrets.conf:/etc/pgbackrest/conf.d/secrets.conf:ro",
        "/srv/pgbackrest-spool:/var/spool/pgbackrest"])
    found = {"control-pg": {**control, "image": VALUES["images.control_pg"]},
             "clickhouse": hardened("101:101", ports=[f"{WG}:8123:8123"],
                                    volumes=["/etc/metrilark/secrets/clickhouse-password-hashes.xml:/x:ro"]),
             "clickhouse-backup": hardened("101:101", image=VALUES["images.ch_backup"], profiles=["backup"],
                                           environment={"CH_S3_BUCKET_URL": "https://fsn1.example/m-ch"})}
    for slot, uid in (("a", "2101"), ("b", "2102")):
        root = f"/srv/journal/slot_{slot}"
        found[f"journal-pg-{slot}"] = postgres(f"{root}/pgdata", f"{uid}:{uid}", [f"{root}:{root}"])
        found[f"journal-guard-{slot}"] = hardened(
            f"{uid}:{uid}", entrypoint=["/bin/bash"], network_mode="none",
            volumes=[f"{root}/pgdata:{root}/pgdata:ro", f"{root}/run:/var/run/postgresql",
                     f"{VALUES['data.textfile_dir']}/journal_guard_{slot}:/run/textfile"],
            environment={"METRILARK__JOURNAL_GUARD__PGDATA_PATH": f"{root}/pgdata",
                         "METRILARK__JOURNAL_GUARD__METRICS_TEXTFILE": f"/run/textfile/journal_guard_{slot}.prom",
                         "METRILARK__JOURNAL_GUARD__METRICS_SLOT": slot})
    # Caddy as S11 deploys it; its own rules are tested in infra_caddy_test.py.
    found["caddy"] = hardened("2200:2200", ports=["80:80", "443:443", "443:443/udp"], secrets=["dns-acme-token"],
                              environment={"METRILARK_ENV": "production"},
                              networks={"data": {"ipv4_address": "172.30.0.10"}})
    # The main node's observability agents as S12 deploys them; their rules
    # are tested in infra_observability_test.py.
    pinned = POLICY.OBSERVABILITY.pins((ROOT / "scripts/ci/versions.sh").read_text())
    # mem_limit as ops/observability/prod/observability.override.yml has it
    # (observability-prod runs whenever PyYAML is there to read the override).
    for name, pin, memory in (("alloy", "ALLOY_IMAGE", "160m"), ("node-exporter", "NODE_EXPORTER_IMAGE", "32m"),
                              ("cadvisor", "CADVISOR_IMAGE", "128m")):
        found[name] = {**hardened("65534:65534", image=pinned[pin]), "mem_limit": memory}
    found["node-exporter"].update(
        command=["--collector.textfile.directory=/var/lib/node_exporter/textfile",
                 "--collector.textfile.directory=/var/lib/node_exporter/textfile/journal_guard_a",
                 "--collector.textfile.directory=/var/lib/node_exporter/textfile/journal_guard_b"],
        volumes=["/var/lib/metrilark/textfile:/var/lib/node_exporter/textfile:ro"])
    # The PostgreSQL exporters of 4-08 R3; their rule is tested in infra_observability_test.py.
    queries = POLICY.OBSERVABILITY.EXPORTER_QUERIES
    disabled = [f"--no-collector.{name}" for name in sorted(POLICY.OBSERVABILITY.COLLECTORS_DEFAULT_ON
                                                            - POLICY.OBSERVABILITY.COLLECTORS_KEPT)]
    for name, port, login, secret, uri in (
            ("postgres-exporter-control", 9187, "cp_monitor", "control-pg-monitor",
             "control-pg:5432/metrilark?sslmode=disable"),
            ("postgres-exporter-journal", 9188, "monitor", "journal-monitor",
             "journal-pg:5432/metrilark_journal?sslmode=disable")):
        found[name] = {**hardened("65534:65534", image=pinned["POSTGRES_EXPORTER_IMAGE"]), "mem_limit": "32m",
                       "command": [f"--web.listen-address=:{port}", "--disable-default-metrics",
                                   f"--extend.query-path={queries}", *disabled],
                       "environment": {"DATA_SOURCE_URI": uri, "DATA_SOURCE_USER": login,
                                       "DATA_SOURCE_PASS_FILE": f"/run/secrets/{secret}"},
                       "secrets": [secret], "volumes": [f"./queries.yml:{queries}:ro"]}
    return found


def files(compose: dict) -> dict[str, str]:
    return {"compose.json": json.dumps({"services": compose}),
            "clickhouse/users.xml": USERS_XML, "clickhouse/users.d/deployed.xml": DEPLOYED,
            "postgresql/logging.conf": LOGGING_CONF,
            "postgresql/control.conf": INCLUDE + ARCHIVE, "postgresql/journal.conf": INCLUDE + "archive_mode = off\n",
            "pgbackrest/pgbackrest.conf": PGBACKREST_CONF,
            "postgresql/control-hba.conf": rendered_hba("control"),
            "postgresql/journal-hba.conf": rendered_hba("journal"),
            "caddy/Caddyfile": (ROOT / "infra/templates/common/caddy/Caddyfile.tmpl").read_text().replace(
                "${METRILARK_DOMAINS_ACME_DNS_PROVIDER}", "hetzner"),
            "caddy/Caddyfile.common": (ROOT / "config/caddy/Caddyfile").read_text(),
            # The host as S13 renders it; its own rules are tested in infra_host_test.py.
            "host/etc/nftables.conf": "set peer_ports {\n type inet_service\n elements = { 5433, 8123 }\n}\n",
            "host/docker": (ROOT / "infra/templates/common/host/docker.tmpl").read_text().replace(
                "${METRILARK_DOCKER_REPOSITORY}", "https://download.docker.com/linux/debian").replace(
                "${METRILARK_DOCKER_SUITE}", "trixie").replace(
                "${METRILARK_DOCKER_KEY_FINGERPRINT}", "9DC858229FC7DD38854AE2D88D81803C0EBFCD88").replace(
                "${METRILARK_DOCKER_ENGINE}", "5:29.10.2-1~debian.13~trixie").replace(
                "${METRILARK_DOCKER_CONTAINERD}", "2.4.3-1~debian.13~trixie").replace(
                "${METRILARK_DOCKER_COMPOSE}", "5.7.0-1~debian.13~trixie"),
            "host/installimage.conf": INSTALLIMAGE, "host/tang": 'TANG_URL="http://198.51.100.20:7500"\n',
            "host/backup.env": BACKUP_ENV, **actor_units(), **backup_units(), **operator_key_files()}


def operator_key_files() -> dict[str, str]:
    """The operator's node key file and sshd's drop-in as the render writes them (4-09 H1)."""
    ssh = ROOT / "infra/templates/common/host/etc/ssh"
    names = {"METRILARK_HOST_OPERATOR_SSH_FROM": "198.51.100.10/32", "METRILARK_HOST_NODE_STEP_PUBLIC_KEY": "PENDING-6-01"}
    return {"host/etc/ssh/metrilark/authorized_keys.root":
            string.Template((ssh / "metrilark/authorized_keys.root.tmpl").read_text()).substitute(names),
            "host/etc/ssh/sshd_config.d/10-metrilark.conf": (ssh / "sshd_config.d/10-metrilark.conf.tmpl").read_text()}


def backup_units() -> dict[str, str]:
    units = ROOT / "infra/templates/main/host/etc/systemd/system"
    return {f"host/etc/systemd/system/{path.name.removesuffix('.tmpl')}":
            path.read_text().replace("${METRILARK_HOST_DEPLOY_DIR}", "/opt/metrilark")
            for path in units.glob("metrilark-backup-*.tmpl")}


def actor_units() -> dict[str, str]:
    names = {"METRILARK_JOURNAL_SLOT_A_ACCOUNT": "metrilark-journal-a",
             "METRILARK_JOURNAL_SLOT_B_ACCOUNT": "metrilark-journal-b", "METRILARK_JOURNAL_ROOT": "/srv/journal"}
    units = ROOT / "infra/templates/common/host/etc/systemd/system"
    return {f"host/etc/systemd/system/{path.name.removesuffix('.tmpl')}":
            string.Template(path.read_text()).substitute(names)
            for path in units.glob("metrilark-*-[ab]*.tmpl")}


class ComposeRuleTests(unittest.TestCase):
    def setUp(self) -> None:
        self.services = services()
        self.volumes: dict[str, object] = {}
        self.files = files(self.services)

    def problems(self) -> list[str]:
        self.files["compose.json"] = json.dumps({"services": self.services, **({"volumes": self.volumes}
                                                                              if self.volumes else {})})
        node = POLICY.Node("production", "main", VALUES, self.files)
        return POLICY.run_nodes([node], CONSTANTS)

    def assert_only(self, rule: str, fragment: str) -> None:
        found = self.problems()
        self.assertEqual(len(found), 1, found)
        self.assertTrue(found[0].startswith(f"{rule}: production/main"), found[0])
        self.assertIn(fragment, found[0])

    def test_good_node_passes(self) -> None:
        self.assertEqual(self.problems(), [])

    def test_actor_sockets_outside_the_worker_are_refused(self) -> None:
        self.services["clickhouse"]["volumes"].append("/run/metrilark/actors:/run/metrilark/actors:ro")
        self.assert_only("actor-sockets", "clickhouse: mounts /run/metrilark/actors")

    def test_a_bind_named_volume_of_the_sockets_is_refused(self) -> None:
        self.volumes["sockets"] = {"driver_opts": {"type": "none", "o": "bind", "device": "/var/run/metrilark/actors"}}
        self.services["clickhouse"]["volumes"].append("sockets:/s:ro")
        self.assert_only("actor-sockets", "clickhouse: mounts /run/metrilark/actors")

    def test_writable_root_is_refused(self) -> None:
        self.services["clickhouse"]["read_only"] = False
        self.assert_only("hardening", "read_only")

    def test_kept_capabilities_are_refused(self) -> None:
        self.services["control-pg"]["cap_drop"] = ["NET_RAW"]
        self.assert_only("hardening", "cap_drop")

    def test_added_capability_is_refused(self) -> None:
        self.services["clickhouse"]["cap_add"] = ["IPC_LOCK"]
        self.assert_only("hardening", "cap_add")

    def test_missing_no_new_privileges_is_refused(self) -> None:
        self.services["journal-guard-a"]["security_opt"] = []
        self.assert_only("hardening", "no-new-privileges")

    def test_core_dumps_are_refused(self) -> None:
        self.services["journal-pg-b"]["ulimits"] = {"core": -1}
        self.assert_only("hardening", "ulimits.core")

    def test_root_and_named_users_are_refused(self) -> None:
        for user in ("0:0", "postgres", ""):
            with self.subTest(user=user):
                self.services = services()
                self.services["control-pg"]["user"] = user
                self.assert_only("hardening", "numeric uid")

    def test_missing_mem_limit_is_refused(self) -> None:
        del self.services["clickhouse"]["mem_limit"]
        self.assert_only("hardening", "mem_limit")

    def test_host_network_is_refused(self) -> None:
        self.services["clickhouse"]["network_mode"] = "host"
        self.assert_only("hardening", "network_mode: host")

    def test_journal_on_every_address_is_refused(self) -> None:
        self.services["journal-pg-a"]["ports"] = ["5433:5432"]
        self.assert_only("data-ports", "every address")

    def test_clickhouse_on_the_public_address_is_refused(self) -> None:
        self.services["clickhouse"]["ports"] = ["203.0.113.10:8123:8123"]
        found = self.problems()
        # Since S13 the firewall's peer ports no longer match what WireGuard publishes, too.
        self.assertEqual([problem.split(":", 1)[0] for problem in found], ["data-ports", "host-firewall"], found)
        self.assertIn("203.0.113.10", found[0])

    def test_any_service_but_caddy_on_every_address_is_refused(self) -> None:
        self.services["web"] = hardened("1000:1000", ports=["3000:3000"])
        self.assert_only("data-ports", "web: publishes on every address")

    def test_long_port_syntax_is_read(self) -> None:
        self.services["control-pg"]["ports"] = [{"host_ip": "0.0.0.0", "published": "5432", "target": 5432}]
        self.assert_only("data-ports", "0.0.0.0")

    def test_unpublished_journal_is_refused(self) -> None:
        self.services["journal-pg-b"]["ports"] = []
        self.assert_only("data-ports", "must be published")

    def assert_both(self, service: str, key: str) -> None:
        """A password value breaks clickhouse-auth and, since S10, app-secrets too."""
        found = self.problems()
        self.assertEqual(sorted(problem.split(":", 1)[0] for problem in found), ["app-secrets", "clickhouse-auth"], found)
        self.assertTrue(all(f"production/main {service}" in problem and key in problem for problem in found), found)

    def test_clickhouse_password_in_an_environment_is_refused(self) -> None:
        self.services["clickhouse"]["environment"] = {"CLICKHOUSE_PASSWORD": "x"}
        self.assert_both("clickhouse", "CLICKHOUSE_PASSWORD")

    def test_dev_password_variable_is_refused(self) -> None:
        self.services["journal-guard-a"]["environment"]["METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD"] = "x"
        self.assert_both("journal-guard-a", "METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD")

    def test_password_file_is_not_a_password(self) -> None:
        self.services["clickhouse"]["environment"] = {"METRILARK__CLICKHOUSE__PASSWORD_FILE": "/run/secrets/clickhouse-worker"}
        self.services["clickhouse"]["secrets"] = ["clickhouse-worker"]
        found = self.problems()
        self.assertEqual([problem.split(":", 1)[0] for problem in found], ["app-secrets"], found)
        self.assertIn("not a manifest secret of clickhouse", found[0])

    def test_operator_clickhouse_login_is_refused(self) -> None:
        self.services["control-pg"]["secrets"] = ["clickhouse-metrilark"]
        found = self.problems()
        self.assertIn("clickhouse-auth: production/main control-pg: gets the operator's ClickHouse login "
                      "clickhouse-metrilark", found)

    def test_hashes_mounted_elsewhere_are_refused(self) -> None:
        self.services["control-pg"]["volumes"].append("/etc/metrilark/secrets/clickhouse-password-hashes.xml:/h:ro")
        self.assert_only("clickhouse-auth", "control-pg: mounts the ClickHouse password hashes")

    def test_user_keeping_from_env_is_refused(self) -> None:
        self.files["clickhouse/users.d/deployed.xml"] = DEPLOYED.replace("<password remove='remove'/>", "", 1)
        self.assert_only("clickhouse-auth", "metrilark must drop its password")

    def test_whole_world_network_is_refused(self) -> None:
        self.files["clickhouse/users.d/deployed.xml"] = DEPLOYED.replace("172.30.0.0/24", "::/0")
        self.assert_only("clickhouse-auth", "worker keeps a whole-world network")

    def test_metrilark_off_the_loopback_is_refused(self) -> None:
        self.files["clickhouse/users.d/deployed.xml"] = DEPLOYED.replace("<ip>::1</ip>", "<ip>10.78.0.0/24</ip>")
        self.assert_only("clickhouse-auth", "metrilark answers on")

    def test_other_pgdata_is_refused(self) -> None:
        self.services["journal-pg-a"]["entrypoint"][2] = "/srv/journal/a/pgdata"
        self.assert_only("journal-slots", "must start with -D /srv/journal/slot_a/pgdata")

    def test_slot_mounted_elsewhere_is_refused(self) -> None:
        self.services["journal-pg-b"]["volumes"][0] = "/srv/journal/slot_b:/data"
        self.assert_only("journal-slots", "mount /srv/journal/slot_b at the same path")

    def test_guard_on_the_other_slot_is_refused(self) -> None:
        self.services["journal-guard-b"]["environment"]["METRILARK__JOURNAL_GUARD__PGDATA_PATH"] = \
            "/srv/journal/slot_a/pgdata"
        self.assert_only("journal-slots", "journal-guard-b must read")

    def test_slot_under_another_uid_is_refused(self) -> None:
        self.services["journal-guard-a"]["user"] = "2102:2102"
        self.assert_only("journal-slots", "uid of metrilark-journal-a")

    def test_other_account_name_is_refused(self) -> None:
        node = POLICY.Node("production", "main", {**VALUES, "journal.slot_b_account": "journal-b"}, self.files)
        found = POLICY.check_journal_slots(node, CONSTANTS)
        self.assertEqual(found, ["production/main slot b: values.toml account is not 'metrilark-journal-b' "
                                 f"of {POLICY.PROMOTE_ACTOR}"])

    def test_missing_slot_service_is_refused(self) -> None:
        del self.services["journal-guard-b"]
        self.assert_only("journal-slots", "journal-guard-b are required")

    def test_guard_on_a_network_is_refused(self) -> None:
        for change in ({"network_mode": "bridge"}, {"network_mode": None}, {"ports": ["127.0.0.1:9184:9184"]},
                       {"networks": ["data"]}):
            with self.subTest(change=change):
                self.services = services()
                self.services["journal-guard-a"].update(change)
                found = self.problems()
                self.assertTrue(any(p.startswith("journal-guards: production/main journal-guard-a") for p in found),
                                found)

    def test_guard_with_another_writable_mount_is_refused(self) -> None:
        for extra in ("/srv/clickhouse:/c", "/var/lib/metrilark/textfile:/run/textfile"):
            with self.subTest(extra=extra):
                self.services = services()
                self.services["journal-guard-a"]["volumes"].append(extra)
                self.assert_only("journal-guards", "volumes must be exactly")

    def test_guard_writable_pgdata_or_shared_textfile_directory_is_refused(self) -> None:
        self.services["journal-guard-a"]["volumes"][0] = self.services["journal-guard-a"]["volumes"][0][:-3]
        self.assert_only("journal-guards", "volumes must be exactly")
        self.services = services()
        self.services["journal-guard-b"]["volumes"][2] = "/var/lib/metrilark/textfile/journal_guard_a:/run/textfile"
        self.assert_only("journal-guards", "volumes must be exactly")

    def test_guard_without_its_metrics_environment_is_refused(self) -> None:
        self.services["journal-guard-a"]["environment"]["METRILARK__JOURNAL_GUARD__METRICS_SLOT"] = "b"
        self.assert_only("journal-guards", "METRICS_SLOT must be a")
        self.services = services()
        del self.services["journal-guard-b"]["environment"]["METRILARK__JOURNAL_GUARD__METRICS_TEXTFILE"]
        self.assert_only("journal-guards", "METRICS_TEXTFILE must be /run/textfile/journal_guard_b.prom")

    def test_exporter_not_reading_a_guard_directory_or_writable_is_refused(self) -> None:
        self.services["node-exporter"]["command"].pop()
        self.assert_only("journal-guards", "must read /var/lib/node_exporter/textfile/journal_guard_b")
        self.services = services()
        self.services["node-exporter"]["volumes"] = ["/var/lib/metrilark/textfile:/var/lib/node_exporter/textfile"]
        self.assert_only("journal-guards", "must be mounted read-only")

    def test_parameter_logging_is_refused(self) -> None:
        self.files["postgresql/logging.conf"] = LOGGING_CONF.replace("log_parameter_max_length = 0",
                                                                    "log_parameter_max_length = -1")
        self.assert_only("pg-logging", "logging.conf")

    def test_config_without_the_logging_include_is_refused(self) -> None:
        self.files["postgresql/journal.conf"] = "listen_addresses = '*'\n"
        self.assert_only("pg-logging", "journal.conf: must include")

    def test_config_overriding_logging_is_refused(self) -> None:
        self.files["postgresql/control.conf"] = INCLUDE + ARCHIVE + "log_statement = 'all'\n"
        self.assert_only("pg-logging", "overrides ['log_statement']")

    def test_postgres_without_the_logging_mount_is_refused(self) -> None:
        self.services["journal-pg-a"]["volumes"].pop()
        self.assert_only("pg-logging", "journal-pg-a: does not mount")

    def test_exporter_password_in_the_environment_is_refused(self) -> None:
        self.services["postgres-exporter-journal"]["environment"]["DATA_SOURCE_PASS"] = "x"
        found = self.problems()
        self.assertTrue(any(p.startswith("postgres-exporter: production/main postgres-exporter-journal") for p in found),
                        found)

    def assert_hba(self, fragment: str) -> None:
        """Every problem is the pg-hba rule's and one of them names the fragment
        (a line that is wrong by itself also changes the evaluated table)."""
        found = self.problems()
        self.assertTrue(found and all(problem.startswith("pg-hba: ") for problem in found), found)
        self.assertTrue(any(fragment in problem for problem in found), found)

    def edit_hba(self, name: str, old: str, new: str) -> None:
        path = f"postgresql/{name}-hba.conf"
        self.assertIn(old, self.files[path])
        self.files[path] = self.files[path].replace(old, new)

    def test_rendered_hba_templates_pass(self) -> None:
        self.assertEqual(self.problems(), [])

    def test_tcp_trust_is_refused(self) -> None:
        self.files["postgresql/journal-hba.conf"] += "host all all 172.30.0.0/24 trust\n"
        self.assert_hba("trust over TCP")

    def test_whole_world_hba_is_refused(self) -> None:
        for address in ("0.0.0.0/0", "::/0", "all"):
            with self.subTest(address=address):
                self.files = files(self.services)
                self.files["postgresql/control-hba.conf"] += f"host metrilark all {address} scram-sha-256\n"
                self.assert_hba("whole-world address")

    def test_second_replication_line_is_refused(self) -> None:
        for name, role in (("control", "cp_replicator"), ("journal", "replicator")):
            with self.subTest(file=name):
                self.files = files(self.services)
                self.files[f"postgresql/{name}-hba.conf"] += f"host replication {role} 10.78.0.3/32 scram-sha-256\n"
                self.assert_only("pg-hba", "more than one replication line")

    def test_names_and_methods_the_evaluator_cannot_judge_are_refused(self) -> None:
        for line in ("host samerole all 172.30.0.0/24 scram-sha-256", "host all +staff 172.30.0.0/24 scram-sha-256",
                     "host all @users.txt 172.30.0.0/24 scram-sha-256", "host all all 172.30.0.0/24 md5",
                     "host all all 172.30.0.0/24 ident", "host all all 172.30.0.0/24 cert",
                     "host all all 172.30.0.0/24 password", "hostssl all all 172.30.0.0/24 scram-sha-256",
                     "host all all 172.30.0.0 255.255.255.0 scram-sha-256",
                     'host metrilark_journal "failover" 172.30.0.0/24 scram-sha-256',
                     "host metrilark_journal /^failover$ 172.30.0.0/24 scram-sha-256",
                     'host "metrilark_journal" all 172.30.0.0/24 scram-sha-256',
                     "host /^metrilark all 172.30.0.0/24 scram-sha-256",
                     'host metrilark_journal fail"over 172.30.0.0/24 scram-sha-256'):
            with self.subTest(line=line):
                self.files = files(self.services)
                self.files["postgresql/journal-hba.conf"] += line + "\n"
                self.assert_only("pg-hba", "journal-hba.conf:")

    def test_names_outside_the_design_are_refused(self) -> None:
        for line in ("host metrilark_journal someone 203.0.113.0/24 scram-sha-256",
                     "host template1 all 172.30.0.0/24 scram-sha-256",
                     "host metrilark_journal,template1 all 172.30.0.0/24 scram-sha-256",
                     "local template1 all trust"):
            with self.subTest(line=line):
                self.files = files(self.services)
                self.files["postgresql/journal-hba.conf"] += line + "\n"
                self.assert_only("pg-hba", "journal-hba.conf:")

    def test_ipv6_lines_are_refused(self) -> None:
        for network in ("::1/128", "fd00::/8"):
            with self.subTest(network=network):
                self.files = files(self.services)
                self.files["postgresql/control-hba.conf"] += f"host metrilark all {network} scram-sha-256\n"
                self.assert_only("pg-hba", "IPv6 address")

    def test_replication_from_more_than_the_peer_is_refused(self) -> None:
        for name, role in (("journal", "replicator"), ("control", "cp_replicator")):
            with self.subTest(file=name):
                self.files = files(self.services)
                self.files[f"postgresql/{name}-hba.conf"] = re.sub(
                    r"(host\s+replication\s+\S+\s+)10\.78\.0\.2/32", r"\g<1>10.78.0.0/24",
                    self.files[f"postgresql/{name}-hba.conf"])
                self.assert_only("pg-hba", f"{name}-hba.conf: first match differs")

    def test_replication_from_another_address_is_refused(self) -> None:
        for name in ("control", "journal"):
            with self.subTest(file=name):
                self.files = files(self.services)
                self.edit_hba(name, "10.78.0.2/32", "10.78.0.3/32")
                self.assert_only("pg-hba", f"{name}-hba.conf: first match differs")

    def test_operator_logins_beyond_the_operator_address_are_refused(self) -> None:
        for name in ("control", "journal"):
            with self.subTest(file=name):
                self.files = files(self.services)
                self.edit_hba(name, "10.78.0.10/32", "10.78.0.0/24")
                self.assert_only("pg-hba", f"{name}-hba.conf: first match differs")

    def test_missing_reject_of_operator_logins_is_refused(self) -> None:
        for name, role in (("control", "cp_operator_cli"), ("journal", "journal_operator")):
            for cidr in ("172.30.0.0/24", "10.78.0.0/24"):
                with self.subTest(file=name, cidr=cidr):
                    self.files = files(self.services)
                    self.files[f"postgresql/{name}-hba.conf"] = "".join(
                        line for line in self.files[f"postgresql/{name}-hba.conf"].splitlines(keepends=True)
                        if not (line.startswith("host") and " all " in line and "reject" in line and cidr in line
                                and role in line))
                    self.assert_only("pg-hba", f"{name}-hba.conf: first match differs")

    def test_reject_after_the_admitting_line_is_refused(self) -> None:
        for name in ("control", "journal"):
            with self.subTest(file=name):
                self.files = files(self.services)
                lines = self.files[f"postgresql/{name}-hba.conf"].splitlines(keepends=True)
                rejects = [line for line in lines if line.startswith("host") and "reject" in line]
                others = [line for line in lines if line not in rejects]
                self.files[f"postgresql/{name}-hba.conf"] = "".join(others + rejects)
                self.assert_only("pg-hba", f"{name}-hba.conf: first match differs")

    def test_monitor_from_wireguard_is_refused(self) -> None:
        for name, role in (("control", "cp_monitor"), ("journal", "monitor")):
            with self.subTest(file=name):
                self.files = files(self.services)
                self.files[f"postgresql/{name}-hba.conf"] = "".join(
                    line for line in self.files[f"postgresql/{name}-hba.conf"].splitlines(keepends=True)
                    if not (f" {role} " in line and "10.78.0.0/24" in line and "reject" in line))
                self.assert_only("pg-hba", f"{name}-hba.conf: first match differs")

    def test_operator_login_over_the_socket_is_refused(self) -> None:
        self.files["postgresql/journal-hba.conf"] = "".join(
            line for line in self.files["postgresql/journal-hba.conf"].splitlines(keepends=True)
            if not (line.startswith("local") and "failover" in line))
        self.assert_only("pg-hba", "over the socket admitted")

    def test_unlisted_source_is_refused(self) -> None:
        self.files["postgresql/control-hba.conf"] += "host metrilark all 203.0.113.0/24 scram-sha-256\n"
        self.assert_only("pg-hba", "control-hba.conf: first match differs")


class HostInstallWiringTests(unittest.TestCase):
    """4-09 H1 wired into the policy step: the rules of infra_host_rules.py are
    reported by the step itself, not only by infra_host_test.py."""

    KEY = "host/etc/ssh/metrilark/authorized_keys.root"

    def setUp(self) -> None:
        self.files = files(services())

    def problems(self) -> list[str]:
        return POLICY.run_nodes([POLICY.Node("production", "main", VALUES, self.files)], CONSTANTS)

    def assert_only(self, rule: str, fragment: str) -> None:
        found = self.problems()
        self.assertEqual(len(found), 1, found)
        self.assertTrue(found[0].startswith(f"{rule}: production/main"), found[0])
        self.assertIn(fragment, found[0])

    def policy_problems(self) -> list[str]:
        node = POLICY.Node("production", "main", VALUES, self.files)
        return POLICY.policy_problems([node], CONSTANTS)

    def test_the_good_node_passes_the_whole_policy(self) -> None:
        self.assertEqual(self.policy_problems(), [])

    def test_a_key_line_without_restrict_is_refused_by_node_step_key(self) -> None:
        self.files[self.KEY] = self.files[self.KEY].replace("restrict,", "")
        self.assertNotIn("restrict", self.files[self.KEY])
        self.assert_only("node-step-key", "not `restrict,command=")

    def test_a_missing_key_file_is_refused_by_node_step_key(self) -> None:
        del self.files[self.KEY]
        self.assert_only("node-step-key", "is not rendered")

    def test_a_gate_file_among_the_rendered_files_is_refused_by_test_gate_off(self) -> None:
        for name in ("node-environment", "recovery.json", "recovery-compare.json"):
            with self.subTest(name=name):
                self.files[f"host/etc/metrilark/{name}"] = "test\n"
                found = self.policy_problems()
                self.assertEqual(len(found), 1, found)
                self.assertTrue(found[0].startswith("test-gate-off: production/main: renders"), found[0])
                del self.files[f"host/etc/metrilark/{name}"]

    def test_the_gate_rule_is_part_of_the_policy_not_of_the_per_node_run(self) -> None:
        self.files["host/etc/metrilark/node-environment"] = "test\n"
        self.assertEqual(self.problems(), [])
        self.assertEqual(len(self.policy_problems()), 1)

    def test_another_host_binary_line_in_apply_is_refused_by_host_binary_paths(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            tree = Path(scratch)
            for relative in ("crates/ops/src/fencing/node_step.rs", "crates/ops/src/host/services.rs",
                             "crates/ops/src/host/node.rs", "crates/ops/src/host/writer_sessions.rs",
                             "infra/envs/staging/inputs.tf", "infra/envs/production/inputs.tf"):
                (tree / relative).parent.mkdir(parents=True, exist_ok=True)
                (tree / relative).write_text((ROOT / relative).read_text())
            (tree / "infra/hosts").mkdir(parents=True)
            apply_text = (ROOT / "infra/hosts/apply.sh").read_text()
            with mock.patch.object(POLICY, "ROOT", tree):
                (tree / "infra/hosts/apply.sh").write_text(apply_text)
                self.assertEqual(self.problems(), [])
                (tree / "infra/hosts/apply.sh").write_text(apply_text.replace(
                    "HOST_BINARY=/usr/local/lib/metrilark/bin/metrilark-host", "HOST_BINARY=/usr/local/bin/metrilark-host"))
                self.assert_only("host-binary-paths", "lacks the line `HOST_BINARY=/usr/local/lib/metrilark/bin/metrilark-host`")


RELEASE_DATA = """APP_SERVICES='^(api|ingest|web)$'
GUARDS='^journal-guard$'
EDGE='^caddy$'
data_services() {
  services=$(compose.sh config --services | grep -vE '$APP_SERVICES|$GUARDS|$EDGE')
  $(deploy_dir)/host/compose.sh up --detach --wait --no-deps \\$services
}
"""


class ReleaseDataStepTests(unittest.TestCase):
    """release-data-step: a data-step service that depends on an application needs --no-deps (5)."""

    def node(self, depends: list[str]) -> object:
        return POLICY.Node("production", "main", VALUES, {"compose.json": json.dumps({"services": {
            "api": {}, "caddy": {"depends_on": ["api", "ingest"]}, "clickhouse": {},
            "metrics": {"depends_on": depends}}})})

    def test_the_repository_release_script_passes(self) -> None:
        self.assertEqual(POLICY.check_data_step(self.node(["api"]), POLICY.RELEASE_SCRIPT.read_text()), [])

    def test_no_deps_lets_a_dependency_on_an_application_pass(self) -> None:
        self.assertEqual(POLICY.check_data_step(self.node(["api"]), RELEASE_DATA), [])

    def test_without_no_deps_a_data_service_on_an_application_is_refused(self) -> None:
        problems = POLICY.check_data_step(self.node(["clickhouse", "ingest"]), RELEASE_DATA.replace(" --no-deps", ""))
        self.assertEqual(len(problems), 1)
        self.assertIn("metrics: the data step brings it up without --no-deps and it depends on ['ingest']",
                      problems[0])

    def test_without_no_deps_a_left_out_service_and_data_dependencies_pass(self) -> None:
        self.assertEqual(POLICY.check_data_step(self.node(["clickhouse"]), RELEASE_DATA.replace(" --no-deps", "")), [])

    def test_an_unreadable_release_script_is_refused(self) -> None:
        for text in ("", RELEASE_DATA.replace("grep -vE", "grep -v"), RELEASE_DATA.replace("EDGE='^caddy$'\n", "")):
            with self.subTest(text=text[:20]):
                problems = POLICY.check_data_step(self.node([]), text)
                self.assertEqual(len(problems), 1)
                self.assertIn("scripts/release.sh", problems[0])


GATE_PORT = "INGEST_OPS_PORT=9102\n"


class IngestGateTests(unittest.TestCase):
    """release-ingest-gate: the gate's /readyz port is ingest's ops port on WireGuard and Caddy's check port."""

    def node(self, ingest: dict | None = None, caddy_port: str = "9102") -> object:
        services = {"ingest": ingest if ingest is not None else {
                        "environment": {"METRILARK__INGEST__OPS_LISTEN_ADDR": "0.0.0.0:9102"},
                        "ports": [f"{WG}:8081:8081", f"{WG}:9102:9102"]},
                    "caddy": {"environment": {"METRILARK_INGEST_OPS_PORT": caddy_port}}}
        return POLICY.Node("production", "main", VALUES, {"compose.json": json.dumps({"services": services})})

    def test_a_conforming_node_passes(self) -> None:
        self.assertEqual(POLICY.check_ingest_gate(self.node(), GATE_PORT), [])
        self.assertEqual(POLICY.check_ingest_gate(self.node(), POLICY.RELEASE_SCRIPT.read_text()), [])

    def test_a_port_published_elsewhere_or_moved_is_refused(self) -> None:
        cases = {"0.0.0.0:9102": ["8081:8081", "127.0.0.1:9102:9102"],
                 "0.0.0.0:9200": [f"{WG}:9200:9200"]}
        for listen, ports in cases.items():
            with self.subTest(listen=listen):
                ingest = {"environment": {"METRILARK__INGEST__OPS_LISTEN_ADDR": listen}, "ports": ports}
                problems = POLICY.check_ingest_gate(self.node(ingest), GATE_PORT)
                self.assertTrue(problems)
                self.assertTrue(all("ingest gate" in problem for problem in problems), problems)

    def test_caddy_checking_another_port_is_refused(self) -> None:
        problems = POLICY.check_ingest_gate(self.node(caddy_port="9181"), GATE_PORT)
        self.assertEqual(len(problems), 1)
        self.assertIn("caddy: health-checks ingest on port '9181'", problems[0])

    def test_a_release_without_the_port_is_refused(self) -> None:
        self.assertEqual(len(POLICY.check_ingest_gate(self.node(), "")), 1)


API_GATE_PORT = "API_OPS_PORT=9101\n"


class ApiGateTests(unittest.TestCase):
    """release-api-gate: the gate's /readyz port is api's ops port on WireGuard and Caddy's check port."""

    def node(self, api: dict | None = None, caddy_port: str = "9101") -> object:
        services = {"api": api if api is not None else {
                        "environment": {"METRILARK__API__OPS_LISTEN_ADDR": "0.0.0.0:9101"},
                        "ports": [f"{WG}:9101:9101"]},
                    "caddy": {"environment": {"METRILARK_API_OPS_PORT": caddy_port}}}
        return POLICY.Node("production", "main", VALUES, {"compose.json": json.dumps({"services": services})})

    def test_a_conforming_node_passes(self) -> None:
        self.assertEqual(POLICY.check_api_gate(self.node(), API_GATE_PORT), [])
        self.assertEqual(POLICY.check_api_gate(self.node(), POLICY.RELEASE_SCRIPT.read_text()), [])

    def test_a_port_published_elsewhere_or_moved_is_refused(self) -> None:
        cases = {"0.0.0.0:9101": ["127.0.0.1:9101:9101"], "0.0.0.0:9200": [f"{WG}:9200:9200"]}
        for listen, ports in cases.items():
            with self.subTest(listen=listen):
                api = {"environment": {"METRILARK__API__OPS_LISTEN_ADDR": listen}, "ports": ports}
                problems = POLICY.check_api_gate(self.node(api), API_GATE_PORT)
                self.assertTrue(problems)
                self.assertTrue(all("api gate" in problem for problem in problems), problems)

    def test_caddy_checking_another_port_or_a_release_without_the_port_is_refused(self) -> None:
        problems = POLICY.check_api_gate(self.node(caddy_port="9180"), API_GATE_PORT)
        self.assertEqual(len(problems), 1)
        self.assertIn("caddy: health-checks api on port '9180'", problems[0])
        self.assertEqual(len(POLICY.check_api_gate(self.node(), "")), 1)

    def test_a_node_with_api_but_no_caddy_is_refused_not_skipped(self) -> None:
        compose = {"services": {"api": {"environment": {"METRILARK__API__OPS_LISTEN_ADDR": "0.0.0.0:9101"},
                                        "ports": [f"{WG}:9101:9101"]}}}
        node = POLICY.Node("production", "main", VALUES, {"compose.json": json.dumps(compose)})
        problems = POLICY.check_api_gate(node, API_GATE_PORT)
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("caddy: service not found", problems[0])

    def test_the_rule_is_wired_into_the_policy_run(self) -> None:
        # Through the real entry: a broken api port must be reported by run_nodes itself, under the rule's name.
        broken = {"environment": {"METRILARK__API__OPS_LISTEN_ADDR": "0.0.0.0:9200"}, "ports": [f"{WG}:9200:9200"]}
        node = self.node(broken)
        found = POLICY.run_nodes([node], CONSTANTS, release_text=API_GATE_PORT)
        self.assertTrue(any(line.startswith("release-api-gate: ") for line in found), found)
        good = POLICY.run_nodes([self.node()], CONSTANTS, release_text=API_GATE_PORT)
        self.assertFalse(any(line.startswith("release-api-gate: ") for line in good), good)


HASHED = "COMPOSE_HASH_GUARDED='control-pg clickhouse'\nCOMPOSE_HASH_SENTINEL='node-exporter'\n"


class HashServiceTests(unittest.TestCase):
    """release-data-step: services judged by Compose's hash, and the self-test's sentinels, have no depends_on."""

    def node(self, **changes: dict) -> object:
        services = {"control-pg": {"volumes": ["./postgresql/control.conf:/etc/x:ro"]}, "clickhouse": {},
                    "node-exporter": {"volumes": ["/proc:/host/proc:ro"]}, "cadvisor": {}}
        services.update(changes)
        return POLICY.Node("production", "main", VALUES, {"compose.json": json.dumps({"services": services})})

    def test_the_repository_lists_pass_on_a_conforming_node(self) -> None:
        self.assertEqual(POLICY.check_hash_services(self.node(), POLICY.RELEASE_SCRIPT.read_text()), [])

    def test_a_guarded_service_with_depends_on_is_refused(self) -> None:
        problems = POLICY.check_hash_services(self.node(clickhouse={"depends_on": ["api"]}), HASHED)
        self.assertEqual(len(problems), 1)
        self.assertIn("clickhouse: release.sh compares Compose's hash with its label, so it must have no depends_on",
                      problems[0])

    def test_a_sentinel_with_a_healthcheck_node_file_or_env_file_is_refused(self) -> None:
        for sentinel in ({"volumes": ["./x.yml:/x:ro"]}, {"env_file": ["./x.env"]},
                         {"healthcheck": {"test": ["CMD", "true"]}}):
            with self.subTest(sentinel=sentinel):
                problems = POLICY.check_hash_services(self.node(**{"node-exporter": sentinel}), HASHED)
                self.assertEqual(len(problems), 1)
                self.assertIn("the self-test sentinel must have no healthcheck, mount no file", problems[0])

    def test_a_listed_service_main_does_not_run_is_refused(self) -> None:
        problems = POLICY.check_hash_services(self.node(), HASHED.replace("'node-exporter'", "'alloy'"))
        self.assertEqual(len(problems), 1)
        self.assertIn("release.sh compares Compose's hash of alloy, which main does not run", problems[0])

    def test_missing_lists_are_refused(self) -> None:
        self.assertEqual(len(POLICY.check_hash_services(self.node(), "")), 1)


class ConstantTests(unittest.TestCase):
    def test_promote_actor_constants_are_read(self) -> None:
        self.assertEqual(POLICY.promote_actor_constants(), CONSTANTS)


@unittest.skipUnless(HAS_YAML, "the repository render needs PyYAML: the infra-policy step runs this in the CI venv")
class RepositoryTests(unittest.TestCase):
    def test_repository_passes(self) -> None:
        self.assertEqual(POLICY.main(), 0)


if __name__ == "__main__":
    unittest.main()
