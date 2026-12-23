"""Tests of the host side of 4-09 S13: the render's host files (node aliases,
secret owners, data directories) and the host rules of infra-policy, a
negative case each.

Live, METRILARK_HOST_CHECK=1 (Docker, PyYAML for the render): `nft -c` and
`systemd-analyze verify` of every rendered node in the Debian 12 base of the
journal image, with nftables and systemd installed from Debian's archive and
stand-in files for the actor binaries.
"""
from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
CHECK_TIMEOUT_S = 600


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RULES = load("infra_host_rules_under_test", "scripts/ci/infra_host_rules.py")
RENDER = load("infra_render_for_host", "infra/render.py")
WG = "10.78.0.1"
ACCOUNTS = {"a": "metrilark-journal-a", "b": "metrilark-journal-b"}
TEMPLATES = ROOT / "infra/templates/common/host/etc/systemd/system"
NAMES = {"METRILARK_JOURNAL_SLOT_A_ACCOUNT": "metrilark-journal-a",
         "METRILARK_JOURNAL_SLOT_B_ACCOUNT": "metrilark-journal-b", "METRILARK_JOURNAL_ROOT": "/srv/journal"}


def unit_files() -> dict[str, str]:
    return {f"{RULES.UNIT_DIR}/{path.name.removesuffix('.tmpl')}": RENDER.render_template(path, NAMES)
            for path in TEMPLATES.glob("metrilark-*-[ab]*.tmpl")}


def compose(services: dict, secrets: dict | None = None) -> str:
    return json.dumps({"services": services, "secrets": secrets or {}})


class RenderHostTests(unittest.TestCase):
    def test_node_aliases(self) -> None:
        values = {"nodes.main.wireguard_address": "10.0.0.1", "nodes.secondary.wireguard_address": "10.0.0.2"}
        names = RENDER.node_variables(RENDER.variables(values), values, "secondary")
        self.assertEqual(names["METRILARK_SELF_WIREGUARD_ADDRESS"], "10.0.0.2")
        self.assertEqual(names["METRILARK_PEER_WIREGUARD_ADDRESS"], "10.0.0.1")

    def test_secret_owner_is_its_reader(self) -> None:
        text = compose({"caddy": {"user": "2200:2200", "secrets": ["dns-acme-token"]},
                        "clickhouse": {"user": "101:101",
                                       "volumes": ["/etc/metrilark/secrets/hashes.xml:/x:ro"]}},
                       {"dns-acme-token": {"file": "/etc/metrilark/secrets/dns-acme-token"}})
        self.assertEqual(RENDER.secret_owners(text, "main"), "dns-acme-token 2200 2200\nhashes.xml 101 101\n")

    def test_two_readers_of_one_secret_fail(self) -> None:
        text = compose({"a": {"user": "1:1", "secrets": ["s"]}, "b": {"user": "2:2", "secrets": ["s"]}},
                       {"s": {"file": "/etc/metrilark/secrets/s"}})
        with self.assertRaisesRegex(RENDER.RenderError, "one file, one reader"):
            RENDER.secret_owners(text, "main")

    def test_data_dirs(self) -> None:
        text = compose({"loki": {"user": "10001:10001", "volumes": ["/srv/loki:/loki", "./loki.yml:/etc/loki.yml:ro"]},
                        "guard": {"user": "2101:2101", "volumes": ["/srv/journal/slot_a/pgdata:/p:ro"]},
                        "node": {"user": "65534:65534", "volumes": ["/var/lib/metrilark/textfile:/t:ro"]}})
        self.assertEqual(RENDER.data_dirs(text, "main"),
                         "/srv/loki 10001 10001 0700\n/var/lib/metrilark/textfile 0 0 0755\n")

    def test_guard_metrics_directory_is_its_writers_and_world_readable(self) -> None:
        text = compose({"guard-a": {"user": "2101:2101", "volumes": ["/var/lib/metrilark/textfile/journal_guard_a:/run/textfile"]},
                        "guard-b": {"user": "2102:2102", "volumes": ["/var/lib/metrilark/textfile/journal_guard_b:/run/textfile"]},
                        "node": {"user": "65534:65534", "volumes": ["/var/lib/metrilark/textfile:/t:ro"]}})
        self.assertEqual(RENDER.data_dirs(text, "main"),
                         "/var/lib/metrilark/textfile 0 0 0755\n"
                         "/var/lib/metrilark/textfile/journal_guard_a 2101 2101 0755\n"
                         "/var/lib/metrilark/textfile/journal_guard_b 2102 2102 0755\n")

    def test_other_writable_data_directories_stay_private(self) -> None:
        text = compose({"loki": {"user": "10001:10001", "volumes": ["/srv/loki:/loki"]}})
        self.assertEqual(RENDER.data_dirs(text, "main"), "/srv/loki 10001 10001 0700\n")


class FirewallTests(unittest.TestCase):
    NFT = "set peer_ports {\n type inet_service\n elements = { 5432, 9102 }\n}\n"

    def services(self, *ports: str) -> dict:
        return {"x": {"ports": [f"{WG}:{port}:{port}" for port in ports] + ["443:443"]}}

    def test_matching_ports_pass(self) -> None:
        self.assertEqual(RULES.check_firewall("x", self.NFT, self.services("5432", "9102"), WG), [])

    def test_unpublished_admitted_port_is_refused(self) -> None:
        self.assertEqual(RULES.check_firewall("x", self.NFT, self.services("5432"), WG),
                         ["x: nftables admits 9102 over WireGuard, which nothing publishes"])

    def test_published_port_nobody_reaches_is_refused(self) -> None:
        self.assertEqual(RULES.check_firewall("x", self.NFT, self.services("5432", "9102", "3000"), WG),
                         ["x: 3000 is published on WireGuard but neither the peer's nor a local port"])

    def test_local_port_passes_and_may_not_be_the_peers(self) -> None:
        services = self.services("5432", "9102", "3000")
        self.assertEqual(RULES.check_firewall("x", self.NFT, services, WG, "3000"), [])
        self.assertEqual(RULES.check_firewall("x", self.NFT, services, WG, "3000, 9102"),
                         ["x: local port 9102 is admitted from the peer too"])


class WorkerTests(unittest.TestCase):
    def worker(self, user: str = "65532:65532", *volumes: str) -> dict:
        return {"worker": {"user": user, "volumes": ["/run/metrilark/actors:/run/metrilark/actors:ro", *volumes]}}

    def test_isolated_worker_passes(self) -> None:
        self.assertEqual(RULES.check_worker("x", self.worker(), ["2101", "2102"], "/srv/journal"), [])

    def test_slot_uid_is_refused(self) -> None:
        self.assertEqual(RULES.check_worker("x", self.worker("2101:2101"), ["2101", "2102"], "/srv/journal"),
                         ["x worker: runs as 2101, a journal slot's uid"])

    def test_journal_mounts_are_refused(self) -> None:
        for source in ("/srv/journal", "/srv/journal/slot_a/pgdata", "/srv/journal/slot_b/run"):
            with self.subTest(source=source):
                found = RULES.check_worker("x", self.worker("65532:65532", f"{source}:/j:ro"), ["2101"], "/srv/journal")
                self.assertEqual(found, [f"x worker: mounts {source}, under the journal root /srv/journal"])

    def test_missing_actor_sockets_are_refused(self) -> None:
        found = RULES.check_worker("x", {"worker": {"user": "65532:65532"}}, ["2101"], "/srv/journal")
        self.assertIn("lacks /run/metrilark/actors", found[0])


class ActorSocketTests(unittest.TestCase):
    """4-08 S19a: the apps run as 65532 too, so only the worker mounts the
    actor sockets the actors bind by that uid."""

    SOCKETS = "/run/metrilark/actors:/run/metrilark/actors:ro"

    def test_only_the_worker_mount_passes(self) -> None:
        services = {"worker": {"volumes": [self.SOCKETS]}, "api": {"volumes": ["/opt/x:/x:ro"]}}
        self.assertEqual(RULES.check_actor_sockets("x", services, "65532"), [])

    def test_a_host_root_mount_passes_only_for_a_service_that_cannot_open_them(self) -> None:
        exporter = {"user": "65534:65534", "volumes": ["/:/host/root:ro"]}
        self.assertEqual(RULES.check_actor_sockets("x", {"node-exporter": exporter}, "65532"), [])
        for changed in ({"user": "65532:65532"}, {"user": "65534:65532"}, {"user": "0:0"}, {"user": ""},
                        {"group_add": ["65532"]}):
            with self.subTest(changed=changed):
                found = RULES.check_actor_sockets("x", {"node-exporter": {**exporter, **changed}}, "65532")
                self.assertEqual(len(found), 1, found)

    def test_an_app_with_the_sockets_is_refused(self) -> None:
        for name in ("api", "ingest", "salt-rotator"):
            for volume in (self.SOCKETS, "/run/metrilark/actors/journal-readback-a.sock:/s",
                           "/run/metrilark:/run/m:ro", {"type": "bind", "source": "/run/metrilark/actors",
                                                       "target": "/sockets"},
                           "/tmp/elsewhere:/run/metrilark/actors"):
                with self.subTest(name=name, volume=volume):
                    services = {"worker": {"volumes": [self.SOCKETS]}, name: {"volumes": [volume]}}
                    found = RULES.check_actor_sockets("x", services, "65532")
                    self.assertEqual(len(found), 1, found)
                    self.assertIn(f"x {name}: mounts", found[0])


    def services_with(self, name: str, **service: object) -> dict:
        return {"worker": {"user": "65532:65532", "volumes": [self.SOCKETS]},
                name: {"user": "65532:65532", **service}}

    def test_var_run_and_unnormalised_paths_are_refused(self) -> None:
        for volume in ("/var/run:/r:ro", "/var/run/metrilark/actors:/s", "//run/metrilark/actors:/s",
                       "/run/./metrilark/actors:/s", "/run/metrilark/other/../actors:/s", "/var/run/:/r",
                       {"type": "bind", "source": "/var/run/metrilark", "target": "/m"}):
            with self.subTest(volume=volume):
                found = RULES.check_actor_sockets("x", self.services_with("api", volumes=[volume]), "65532")
                self.assertEqual(len(found), 1, found)
                self.assertIn("x api: mounts /run", found[0])

    def test_volumes_from_is_refused(self) -> None:
        found = RULES.check_actor_sockets("x", self.services_with("api", volumes_from=["worker"]), "65532")
        self.assertEqual(len(found), 1, found)
        self.assertIn("volumes_from", found[0])

    def test_another_containers_pid_or_ipc_namespace_is_refused(self) -> None:
        for key, value in (("pid", "service:worker"), ("pid", "container:metrilark-worker-1"),
                           ("ipc", "service:worker"), ("ipc", "container:abc")):
            with self.subTest(key=key, value=value):
                found = RULES.check_actor_sockets("x", self.services_with("api", **{key: value}), "65532")
                self.assertEqual(len(found), 1, found)
                self.assertIn(f"{key} {value}", found[0])

    def test_a_named_volume_bound_to_the_sockets_is_refused(self) -> None:
        for device in ("/run/metrilark/actors", "/var/run", "/run/./metrilark"):
            volumes = {"sockets": {"driver": "local", "driver_opts": {"type": "none", "o": "bind", "device": device}}}
            for volume in ("sockets:/s:ro", {"type": "volume", "source": "sockets", "target": "/s"}):
                with self.subTest(device=device, volume=volume):
                    found = RULES.check_actor_sockets("x", self.services_with("api", volumes=[volume]), "65532",
                                                      volumes)
                    self.assertEqual(len(found), 1, found)

    def test_plain_named_volumes_and_other_binds_pass(self) -> None:
        volumes = {"data": {}, "cache": {"driver_opts": {"type": "tmpfs", "device": "tmpfs"}}}
        services = self.services_with("api", volumes=["data:/data", "cache:/cache", "/var/lib/x:/x",
                                                      "/run/other:/o"], pid="host-not", ipc="private")
        self.assertEqual(RULES.check_actor_sockets("x", services, "65532", volumes), [])

    def test_host_proc_passes_only_for_a_service_that_cannot_open_them(self) -> None:
        exporter = {"user": "65534:65534", "volumes": ["/proc:/host/proc:ro"]}
        self.assertEqual(RULES.check_actor_sockets("x", {"node-exporter": exporter}, "65532"), [])
        found = RULES.check_actor_sockets("x", {"node-exporter": {**exporter, "user": "65532:65532"}}, "65532")
        self.assertEqual(len(found), 1, found)

    def test_the_root_group_by_name_counts_as_root(self) -> None:
        exporter = {"user": "65534:65534", "volumes": ["/:/host/root:ro"]}
        for changed in ({"user": "65534:root"}, {"group_add": ["root"]}, {"group_add": ["0"]}):
            with self.subTest(changed=changed):
                self.assertTrue(RULES.can_connect({**exporter, **changed}, "65532"))
                found = RULES.check_actor_sockets("x", {"node-exporter": {**exporter, **changed}}, "65532")
                self.assertEqual(len(found), 1, found)


class ActorTests(unittest.TestCase):
    def test_rendered_units_pass(self) -> None:
        self.assertEqual(RULES.check_actors("x", unit_files(), ACCOUNTS, "/srv/journal"), [])

    def test_other_account_is_refused(self) -> None:
        files = unit_files()
        key = f"{RULES.UNIT_DIR}/metrilark-journal-readback-a@.service"
        files[key] = files[key].replace("User=metrilark-journal-a", "User=root")
        self.assertEqual(len(RULES.check_actors("x", files, ACCOUNTS, "/srv/journal")), 1)

    def test_other_slots_directory_is_refused(self) -> None:
        files = unit_files()
        key = f"{RULES.UNIT_DIR}/metrilark-seed-sink-b@.service"
        files[key] = files[key].replace("ReadWritePaths=/srv/journal/slot_b", "ReadWritePaths=/srv/journal")
        self.assertIn("ReadWritePaths", RULES.check_actors("x", files, ACCOUNTS, "/srv/journal")[0])

    def test_caller_chosen_or_other_slots_config_is_refused(self) -> None:
        key = f"{RULES.UNIT_DIR}/metrilark-journal-readback-b@.service"
        for replacement in ("--config /etc/metrilark/slot_a/journal-readback.conf",
                            "--config /etc/metrilark/slot_%i/journal-readback.conf", ""):
            with self.subTest(replacement=replacement):
                files = unit_files()
                files[key] = files[key].replace("--config /etc/metrilark/slot_b/journal-readback.conf", replacement)
                self.assertIn("ExecStart", RULES.check_actors("x", files, ACCOUNTS, "/srv/journal")[0])

    def test_socket_open_to_everyone_is_refused(self) -> None:
        files = unit_files()
        key = f"{RULES.UNIT_DIR}/metrilark-seed-sink-a.socket"
        files[key] = files[key].replace("SocketMode=0660", "SocketMode=0666")
        self.assertIn("SocketMode", RULES.check_actors("x", files, ACCOUNTS, "/srv/journal")[0])

    def test_seed_sink_outlives_its_idle_window_and_readback_keeps_its_timeout(self) -> None:
        for actor, old, new in (("seed-sink", "TimeoutStartSec=90min", "TimeoutStartSec=300"),
                                ("journal-readback", "TimeoutStartSec=300", "TimeoutStartSec=90min")):
            with self.subTest(actor=actor):
                files = unit_files()
                key = f"{RULES.UNIT_DIR}/metrilark-{actor}-a@.service"
                files[key] = files[key].replace(old, new)
                found = RULES.check_actors("x", files, ACCOUNTS, "/srv/journal")
                self.assertEqual(len(found), 1, found)
                self.assertIn("TimeoutStartSec", found[0])

    def test_missing_unit_is_refused(self) -> None:
        files = unit_files()
        del files[f"{RULES.UNIT_DIR}/metrilark-journal-readback-b.socket"]
        self.assertEqual(len(RULES.check_actors("x", files, ACCOUNTS, "/srv/journal")), 1)


DOCKER = ('DOCKER_REPOSITORY="https://download.docker.com/linux/debian"\nDOCKER_SUITE="trixie"\n'
          'DOCKER_KEY_FINGERPRINT="9DC858229FC7DD38854AE2D88D81803C0EBFCD88"\n'
          'DOCKER_ENGINE_VERSION="5:29.10.2-1~debian.13~trixie"\nDOCKER_CONTAINERD_VERSION="2.4.3-1~debian.13~trixie"\n'
          'DOCKER_COMPOSE_VERSION="5.7.0-1~debian.13~trixie"\n')
ADR = (ROOT / "docs/adr/0009-tech-stack-hosting.md").read_text()


class DockerPinTests(unittest.TestCase):
    def check(self, old: str = "", new: str = "") -> list[str]:
        return RULES.check_docker("x", DOCKER.replace(old, new) if old else DOCKER, ADR)

    def test_adr_names_the_compose_version(self) -> None:
        self.assertEqual(RULES.adr_compose_version(ADR), "5.7.0")

    def test_the_pinned_versions_pass(self) -> None:
        self.assertEqual(self.check(), [])

    def test_compose_other_than_the_adr_is_refused(self) -> None:
        self.assertIn("ADR-0009 pins 5.7.0", self.check("5.7.0-1", "5.8.1-1")[0])

    def test_a_loose_version_is_refused(self) -> None:
        for old, new in (("2.4.3-1~debian.13~trixie", "2.4.*"), ("5:29.10.2-1~debian.13~trixie", ""),
                         ("2.4.3-1~debian.13~trixie", "2.4.3-1~debian.12~bookworm")):
            with self.subTest(new=new):
                self.assertIn("not an exact version", self.check(old, new)[0])

    def test_another_key_or_repository_is_refused(self) -> None:
        self.assertIn("apt key", self.check("9DC858229FC7DD38854AE2D88D81803C0EBFCD88", "0" * 40)[0])
        self.assertIn("only from", self.check("https://download.docker.com/linux/debian", "https://mirror.example")[0])


class SnapshotTests(unittest.TestCase):
    def scan(self, text: str) -> list[str]:
        with tempfile.TemporaryDirectory() as scratch:
            (Path(scratch) / "infra").mkdir()
            (Path(scratch) / "infra/disk.sh").write_text(text)
            return RULES.check_no_snapshots(Path(scratch))

    def test_repository_has_none(self) -> None:
        self.assertEqual(RULES.check_no_snapshots(ROOT), [])

    def test_lvm_snapshot_is_refused(self) -> None:
        for line in ("lvcreate --snapshot -L 1G -n s vg/journal", "lvcreate -s -n s vg/journal",
                     "lvcreate -L1G -sn s vg/journal"):
            with self.subTest(line=line):
                self.assertEqual(self.scan(line + "\n"), ["infra/disk.sh: creates a snapshot"])

    def test_plain_lv_and_comments_pass(self) -> None:
        self.assertEqual(self.scan("lvcreate -L 40G -n journal vg\n# never lvcreate --snapshot\n"), [])

    def test_provider_snapshot_is_refused(self) -> None:
        self.assertEqual(len(self.scan('resource "hcloud_snapshot" "x" {}\n')), 1)


FORCED = "/usr/local/lib/metrilark/bin/metrilark-host --ssh"
# Not a key of anyone: the right shape and length of an ed25519 public key, all zero bits after the type.
FAKE_BLOB = "AAAAC3NzaC1lZDI1NTE5" + "A" * 48
FAKE_KEY = f"ssh-ed25519 {FAKE_BLOB}"
KEY_FILE_TEMPLATE = ROOT / "infra/templates/common/host/etc/ssh/metrilark/authorized_keys.root.tmpl"
DROPIN_TEMPLATE = ROOT / "infra/templates/common/host/etc/ssh/sshd_config.d/10-metrilark.conf.tmpl"
KEY_NAMES = {"METRILARK_HOST_OPERATOR_SSH_FROM": "198.51.100.10/32", "METRILARK_HOST_NODE_STEP_PUBLIC_KEY": "PENDING-6-01"}


def key_line(sources: str = "198.51.100.10/32", key: str = FAKE_KEY, command: str = FORCED, options: str = "restrict") -> str:
    return f'{options},command="{command}",from="{sources}" {key}\n'


class NodeStepKeyTests(unittest.TestCase):
    DROPIN = DROPIN_TEMPLATE.read_text()

    def check(self, key_file: str | None = None, dropin: str | None = None, admin: tuple[str, ...] = ()) -> list[str]:
        return RULES.check_node_step_key("x", key_line() if key_file is None else key_file,
                                         self.DROPIN if dropin is None else dropin, FORCED, admin)

    def test_the_templates_render_and_pass_with_the_placeholder_and_with_a_key(self) -> None:
        for key in ("PENDING-6-01", FAKE_KEY):
            with self.subTest(key=key):
                rendered = RENDER.render_template(KEY_FILE_TEMPLATE, {**KEY_NAMES, "METRILARK_HOST_NODE_STEP_PUBLIC_KEY": key})
                self.assertEqual(rendered, key_line(key=key))
                self.assertEqual(self.check(rendered), [])

    def test_a_missing_key_or_source_value_fails_the_render(self) -> None:
        for missing in KEY_NAMES:
            with self.subTest(missing=missing):
                names = {name: value for name, value in KEY_NAMES.items() if name != missing}
                with self.assertRaisesRegex(RENDER.RenderError, f"no value for {missing}"):
                    RENDER.render_template(KEY_FILE_TEMPLATE, names)

    def test_both_environments_set_the_values_and_pass(self) -> None:
        for environment in ("staging", "production"):
            values = RENDER.load_values(environment)
            names = RENDER.node_variables(RENDER.variables(values), values, "main")
            files = {RULES.NODE_STEP_KEY_FILE: RENDER.render_template(KEY_FILE_TEMPLATE, names),
                     RULES.SSHD_DROPIN: RENDER.render_template(DROPIN_TEMPLATE, names)}
            with self.subTest(environment=environment):
                self.assertEqual(RULES.install_problems(ROOT, environment, files, values), [])
                self.assertIn("PENDING-6-01", files[RULES.NODE_STEP_KEY_FILE])

    def test_the_forced_command_is_the_rust_constant(self) -> None:
        text = (ROOT / "crates/ops/src/fencing/node_step.rs").read_text()
        self.assertEqual(RULES.forced_command_of(text), FORCED)

    def test_other_options_command_or_order_are_refused(self) -> None:
        for line in (key_line(options="restrict,no-pty"), key_line(options="no-pty"), key_line(options="no-port-forwarding"),
                     key_line(command="/bin/bash"), key_line(command=FORCED + " --x"),
                     f'command="{FORCED}",restrict,from="198.51.100.10/32" {FAKE_KEY}\n',
                     f'restrict,command="{FORCED}" {FAKE_KEY}\n',
                     f'restrict,command="{FORCED}",from="198.51.100.10/32",environment="A=b" {FAKE_KEY}\n'):
            with self.subTest(line=line):
                self.assertNotEqual(self.check(line), [])

    def test_from_must_be_explicit_cidrs(self) -> None:
        for sources in ("", "0.0.0.0/0", "::/0", "*", "?.?.?.?", "198.51.100.10", "198.51.100.10/32,", "10.0.0.0/8,*",
                        "!198.51.100.10/32", "operator.example", "198.51.100.10/24"):
            with self.subTest(sources=sources):
                self.assertNotEqual(self.check(key_line(sources=sources)), [])
        self.assertEqual(self.check(key_line(sources="198.51.100.10/32,2001:db8::1/128")), [])

    def test_from_may_not_be_wider_than_a_small_range(self) -> None:
        for sources in ("0.0.0.0/1,128.0.0.0/1", "::/1,8000::/1", "198.51.100.0/23", "2001:db8::/47", "10.0.0.0/8",
                        "198.51.100.10/32,0.0.0.0/1"):
            with self.subTest(sources=sources):
                self.assertNotEqual(self.check(key_line(sources=sources)), [])
        for sources in ("198.51.100.10/32", "2001:db8::1/128", "198.51.100.0/24", "2001:db8::/48"):
            with self.subTest(sources=sources):
                self.assertEqual(self.check(key_line(sources=sources)), [])

    def test_the_key_is_an_ed25519_key_without_comment_or_the_placeholder(self) -> None:
        for key in ("ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC", f"{FAKE_KEY} operator", "ssh-ed25519 placeholder-replaced-at-6-01",
                    "PENDING", "", FAKE_BLOB, "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTY"):
            with self.subTest(key=key):
                self.assertNotEqual(self.check(key_line(key=key)), [])

    def test_the_admin_key_is_refused_as_the_node_key(self) -> None:
        self.assertEqual(self.check(admin=("AAAAC3NzaC1lZDI1NTE5" + "B" * 48,)), [])
        self.assertIn("admin key", self.check(admin=(FAKE_BLOB,))[0])
        inputs = 'variable "k" {\n  default     = "ssh-ed25519 placeholder-replaced-at-6-01 operator"\n}\n'
        self.assertEqual(RULES.admin_key_blobs(inputs), {"placeholder-replaced-at-6-01"})

    def test_more_than_one_line_or_none_is_refused(self) -> None:
        for text in (key_line() * 2, key_line() + "\n", "", key_line().rstrip("\n"), "# only a comment\n"):
            with self.subTest(text=text):
                self.assertNotEqual(self.check(text), [])
        self.assertIn("not rendered", RULES.check_node_step_key("x", None, self.DROPIN, FORCED)[0])

    def test_the_dropin_must_read_the_file_and_keep_key_only_login(self) -> None:
        directive = RULES.AUTHORIZED_KEYS_DIRECTIVE
        for changed in (self.DROPIN.replace(directive, "# " + directive),
                        self.DROPIN.replace(directive, "AuthorizedKeysFile .ssh/authorized_keys /etc/ssh/metrilark/authorized_keys.%u"),
                        self.DROPIN + "AuthorizedKeysFile /tmp/keys\n",
                        self.DROPIN + "AuthorizedKeysCommand /bin/true\n",
                        self.DROPIN.replace("PasswordAuthentication no", "PasswordAuthentication yes"),
                        self.DROPIN.replace("PermitRootLogin prohibit-password", ""),
                        self.DROPIN.replace("KbdInteractiveAuthentication no", "")):
            with self.subTest(changed=changed):
                self.assertNotEqual(self.check(dropin=changed), [])
        self.assertIn("not rendered", RULES.check_node_step_key("x", key_line(), None, FORCED)[0])


class HostBinaryPathTests(unittest.TestCase):
    VALUES = RENDER.load_values("production")

    def sources(self) -> dict[str, str]:
        host = ROOT / "crates/ops/src/host"
        return {"node_step": (ROOT / "crates/ops/src/fencing/node_step.rs").read_text(),
                "services": (host / "services.rs").read_text(), "node": (host / "node.rs").read_text(),
                "writer_sessions": (host / "writer_sessions.rs").read_text()}

    APPLY = (ROOT / "infra/hosts/apply.sh").read_text()

    def test_the_repository_agrees(self) -> None:
        self.assertEqual(RULES.check_host_binary("x", self.VALUES, self.sources(), self.APPLY), [])

    def test_each_path_the_binary_compiles_in_is_pinned(self) -> None:
        for source, old, new in (("node_step", "/usr/local/lib/metrilark/bin/metrilark-host\";", "/usr/local/bin/metrilark-host\";"),
                                 ("node_step", "metrilark-host --ssh", "metrilark-host --shell"),
                                 ("services", "/opt/metrilark/host/compose.sh", "/opt/other/compose.sh"),
                                 ("node", "slot_a: 2101", "slot_a: 2201"), ("node", "slot_b: 2102", "slot_b: 0"),
                                 ("node", '"/srv/journal"', '"/srv/other"'),
                                 ("node", '"/etc/metrilark/compose-profiles"', '"/etc/compose-profiles"'),
                                 ("writer_sessions", "metrilark_journal", "other")):
            sources = self.sources()
            self.assertIn(old, sources[source], (source, old))
            sources[source] = sources[source].replace(old, new)
            with self.subTest(source=source, new=new):
                self.assertNotEqual(RULES.check_host_binary("x", self.VALUES, sources, self.APPLY), [])

    def test_apply_closes_the_channel_before_it_validates_a_new_key(self) -> None:
        body = self.APPLY.split("node_step_key() {\n", 1)[1].split("\n}\n", 1)[0]
        pending = body.index("if grep -q PENDING")
        closed = body.index('rm -f "$target"', body.index("return", pending))
        for check in ("mapfile", "=~ $shape", "ssh-keygen -l -f", "$HOST_BINARY", "key_fingerprints", "die "):
            with self.subTest(check=check):
                self.assertLess(closed, body.index(check, closed))
        self.assertIn("ssh-ed25519 (AAAAC3NzaC1lZDI1NTE5[A-Za-z0-9+/]{48})$'", body)
        self.assertLess(body.index("die ", closed), body.index("install -o 0 -g 0 -m 0644"))

    def test_apply_must_create_the_state_directories_root_only(self) -> None:
        for line in ("HOST_BINARY=/usr/local/lib/metrilark/bin/metrilark-host", "ensure_dir /var/lib/metrilark-host 0 0 0700", 'ensure_dir "/var/lib/metrilark-host/slot_$slot" 0 0 0700',
                     "ensure_dir /etc/metrilark 0 0 0755"):
            with self.subTest(line=line):
                self.assertIn(line, self.APPLY)
                found = RULES.check_host_binary("x", self.VALUES, self.sources(), self.APPLY.replace(line, ""))
                self.assertNotEqual(found, [])

    def test_a_longer_path_or_trailing_text_is_not_the_pinned_line(self) -> None:
        for line, longer in (("HOST_BINARY=/usr/local/lib/metrilark/bin/metrilark-host",
                              "HOST_BINARY=/usr/local/lib/metrilark/bin/metrilark-host-old"),
                             ("ensure_dir /etc/metrilark 0 0 0755", "ensure_dir /etc/metrilark 0 0 07555"),
                             ("HOST_BINARY=/usr/local/lib/metrilark/bin/metrilark-host",
                              "HOST_BINARY=/usr/local/lib/metrilark/bin/metrilark-host # x")):
            with self.subTest(longer=longer):
                found = RULES.check_host_binary("x", self.VALUES, self.sources(), self.APPLY.replace(line, longer, 1))
                self.assertEqual(len(found), 1, found)


class TestGateOffTests(unittest.TestCase):
    APPLY = (ROOT / "infra/hosts/apply.sh").read_text()

    def tree(self, scratch: str) -> Path:
        root = Path(scratch)
        for directory in ("infra/templates/common", "infra/hosts", "deploy", "scripts"):
            (root / directory).mkdir(parents=True)
        (root / "infra/hosts/apply.sh").write_text(self.APPLY)
        (root / "scripts/release.sh").write_text("#!/bin/bash\n")
        (root / "scripts/release_secrets.py").write_text("pass\n")
        return root

    def problems(self, root: Path, rendered: dict | None = None, apply: str | None = None) -> list[str]:
        return RULES.check_test_gate_off(root, rendered or {"x": ["host/etc/nftables.conf"]},
                                         self.APPLY if apply is None else apply)

    def test_the_repository_has_no_gate_file(self) -> None:
        self.assertEqual(RULES.check_test_gate_off(ROOT, {"x": ["host/apply.sh"]}, self.APPLY), [])

    def test_a_rendered_gate_file_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root = self.tree(scratch)
            for name in RULES.GATE_FILES:
                with self.subTest(name=name):
                    found = self.problems(root, {"production main": [f"host/etc/metrilark/{name}"]})
                    self.assertEqual(len(found), 1, found)
                    self.assertIn("production main: renders", found[0])

    def test_a_template_of_a_gate_file_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root = self.tree(scratch)
            (root / "infra/templates/common/node-environment.tmpl").write_text("test\n")
            self.assertEqual(len(self.problems(root)), 1)

    def test_another_file_that_names_a_gate_file_is_refused(self) -> None:
        for relative in ("infra/hosts/install.sh", "deploy/main.yml", "scripts/release.sh", "scripts/release_secrets.py"):
            for name in RULES.GATE_FILES:
                with self.subTest(relative=relative, name=name), tempfile.TemporaryDirectory() as scratch:
                    root = self.tree(scratch)
                    (root / relative).write_text(f"echo test > /etc/metrilark/{name}\n")
                    found = self.problems(root)
                    self.assertEqual(len(found), 1, found)
                    self.assertIn(relative, found[0])

    def test_apply_may_name_each_file_only_once_inside_its_refusal(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root = self.tree(scratch)
            self.assertEqual(self.problems(root), [])
            self.assertNotEqual(self.problems(root, apply=self.APPLY + "# /etc/metrilark/node-environment\n"), [])
            self.assertNotEqual(self.problems(root, apply=self.APPLY.replace("test_gate_absent() {", "test_gate_absent() {\n  :")
                                                          .replace("die \"$path exists", "echo \"$path exists")), [])
            self.assertNotEqual(self.problems(root, apply=self.APPLY.replace("test_gate_absent() {", "refuse() {")), [])

    def test_the_refusal_must_come_right_after_the_root_check(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root = self.tree(scratch)
            for index, changed in enumerate((self.APPLY.replace("  test_gate_absent\n  [[ -f", "  [[ -f"),
                            self.APPLY.replace("  test_gate_absent\n  [[ -f", "  packages\n  test_gate_absent\n  [[ -f"),
                            self.APPLY.replace("  test_gate_absent\n  [[ -f", "  # test_gate_absent\n  [[ -f"),
                            self.APPLY.replace('  [[ $EUID -eq 0 ]] || die "run as root on the node"\n  test_gate_absent\n',
                                               '  test_gate_absent\n  [[ $EUID -eq 0 ]] || die "run as root on the node"\n'))):
                with self.subTest(case=index):
                    self.assertNotEqual(self.problems(root, apply=changed), [])

    def test_the_script_runs_only_when_executed_so_the_harness_can_source_it(self) -> None:
        self.assertTrue(self.APPLY.rstrip().endswith('if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then\n  main "$@"\nfi'))


@unittest.skipUnless(os.environ.get("METRILARK_HOST_CHECK") == "1", "set METRILARK_HOST_CHECK=1 (needs Docker)")
class LiveHostTests(unittest.TestCase):
    def test_nft_and_systemd_accept_the_rendered_nodes(self) -> None:
        versions = (ROOT / "scripts/ci/versions.sh").read_text()
        image = next(line.split('"')[1] for line in versions.splitlines() if line.startswith("JOURNAL_RUNTIME_IMAGE="))
        with tempfile.TemporaryDirectory() as scratch:
            for environment in ("staging", "production"):
                RENDER.write(RENDER.render(RENDER.load_values(environment)), Path(scratch) / environment)
            # host_check.sh's single block reads /r/single/single (stage 6).
            RENDER.write(RENDER.render(RENDER.load_values("single"), profile="single"), Path(scratch) / "single")
            result = subprocess.run(
                ["docker", "run", "--rm", "--cap-add", "NET_ADMIN", "-v", f"{scratch}:/r:ro",
                 "-v", f"{ROOT / 'scripts/ci/tests/host_check.sh'}:/check.sh:ro", "--entrypoint", "bash", image,
                 "/check.sh"], capture_output=True, text=True, timeout=CHECK_TIMEOUT_S, check=False)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
