"""Tests of 4-09 S13b: the installimage render, the host-disks and tang rules
of infra-policy, a negative case each.

Live, METRILARK_DISK_CHECK=1 (Docker, a privileged container):
linkat_supported_on_described_fs (D-8, handed over by 2-33): XFS on LUKS2 on
a loop file, and the actor's create-once publication on it as the slot uid.
"""
from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
import unittest
from pathlib import Path
from types import ModuleType

ROOT = Path(__file__).resolve().parents[3]
CHECK_TIMEOUT_S = 600
SLOT_UID = "2101"


def load(name: str, path: str) -> ModuleType:
    sys.dont_write_bytecode = True
    spec = importlib.util.spec_from_file_location(name, ROOT / path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


RULES = load("infra_disk_rules_under_test", "scripts/ci/infra_disk_rules.py")
RENDER = load("infra_render_for_disks", "infra/render.py")
VALUES = {"journal.root": "/srv/journal", "host.journal_lv_size": "40G", "host.installimage_image": "/root/images/x.tar.gz",
          "nodes.main.disks": "/dev/nvme0n1, /dev/nvme1n1", "nodes.secondary.disks": "/dev/sda",
          "nodes.main.public_ipv4": "203.0.113.10", "nodes.secondary.public_ipv4": "198.51.100.20",
          "host.tang_port": "7500"}
TANG_FILES = {
    "secondary": {RULES.TANG_DROPIN: "[Socket]\nListenStream=\nListenStream=198.51.100.20:7500\nFreeBind=yes\n",
                  RULES.TANG_NFT: "# comment\ntcp dport 7500 ip saddr 203.0.113.10 accept\n"},
    "main": {RULES.TANG_SETTINGS: 'TANG_URL="http://198.51.100.20:7500"\nTANG_THUMBPRINT="x"\n'},
}


def disks(node: str = "main", **changes: str) -> list[str]:
    text = RENDER.installimage_config({**VALUES, **changes}, node)
    return RULES.check_disks("x", text, "/srv/journal", "40G")


class InstallimageTests(unittest.TestCase):
    def test_both_layouts_pass(self) -> None:
        self.assertEqual(disks("main"), [])
        self.assertEqual(disks("secondary"), [])

    def test_two_disks_are_mirrored(self) -> None:
        text = RENDER.installimage_config(VALUES, "main")
        self.assertIn("DRIVE2 /dev/nvme1n1\nSWRAID 1\nSWRAIDLEVEL 1\n", text)
        self.assertIn("SWRAID 0\n", RENDER.installimage_config(VALUES, "secondary"))

    def test_three_disks_fail_the_render(self) -> None:
        with self.assertRaisesRegex(RENDER.RenderError, "one disk or two"):
            RENDER.installimage_config({**VALUES, "nodes.main.disks": "/dev/a, /dev/b, /dev/c"}, "main")


class DiskRuleTests(unittest.TestCase):
    def check(self, old: str, new: str) -> list[str]:
        text = RENDER.installimage_config(VALUES, "main").replace(old, new)
        return RULES.check_disks("x", text, "/srv/journal", "40G")

    def test_a_passphrase_in_the_file_is_refused(self) -> None:
        self.assertIn("CRYPTPASSWORD", self.check("ASKED-BY-INSTALL-SH", "correct-horse-battery")[0])

    def test_an_unencrypted_volume_is_refused(self) -> None:
        self.assertIn("partitions", self.check("PART lvm vg0 all crypt", "PART lvm vg0 all")[0])

    def test_a_plain_data_partition_is_refused(self) -> None:
        self.assertIn("partitions", self.check("PART /boot ext4 1G\n", "PART /boot ext4 1G\nPART /srv ext4 100G\n")[0])

    def test_a_journal_lv_of_another_kind_is_refused(self) -> None:
        for old, new in (("xfs 40G", "ext4 40G"), ("xfs 40G", "xfs 20G"), ("/srv/journal", "/srv/j")):
            with self.subTest(new=new):
                self.assertIn("journal", self.check(old, new)[0])

    def test_free_extents_are_refused(self) -> None:
        self.assertIn("snapshots", self.check("LV vg0 root / ext4 all", "LV vg0 root / ext4 200G")[0])

    def test_two_disks_without_raid_are_refused(self) -> None:
        self.assertIn("mirrored", self.check("SWRAID 1", "SWRAID 0")[0])


class TangRuleTests(unittest.TestCase):
    def check(self, node: str, files: dict[str, str]) -> list[str]:
        return RULES.check_tang("x", node, files, VALUES)

    def test_the_described_setup_passes(self) -> None:
        for node, files in TANG_FILES.items():
            with self.subTest(node=node):
                self.assertEqual(self.check(node, files), [])

    def test_tang_on_another_address_is_refused(self) -> None:
        files = {**TANG_FILES["secondary"], RULES.TANG_DROPIN: "ListenStream=\nListenStream=0.0.0.0:7500\n"}
        self.assertIn("listen only", self.check("secondary", files)[0])

    def test_debians_port_80_left_in_place_is_refused(self) -> None:
        files = {**TANG_FILES["secondary"], RULES.TANG_DROPIN: "ListenStream=198.51.100.20:7500\n"}
        self.assertIn("listen only", self.check("secondary", files)[0])

    def test_tang_open_to_others_is_refused(self) -> None:
        files = {**TANG_FILES["secondary"], RULES.TANG_NFT: "tcp dport 7500 accept\n"}
        self.assertIn("admit only", self.check("secondary", files)[0])

    def test_tang_on_main_is_refused(self) -> None:
        files = {**TANG_FILES["main"], RULES.TANG_NFT: "tcp dport 7500 ip saddr 203.0.113.10 accept\n"}
        self.assertIn("only the secondary", self.check("main", files)[0])

    def test_clevis_to_another_server_is_refused(self) -> None:
        files = {RULES.TANG_SETTINGS: 'TANG_URL="http://192.0.2.1:7500"\n'}
        self.assertIn("Clevis", self.check("main", files)[0])
        self.assertIn("Clevis", self.check("main", {})[0])


@unittest.skipUnless(os.environ.get("METRILARK_DISK_CHECK") == "1", "set METRILARK_DISK_CHECK=1 (needs Docker, --privileged)")
class LiveDiskTests(unittest.TestCase):
    def test_linkat_supported_on_described_fs(self) -> None:
        versions = (ROOT / "scripts/ci/versions.sh").read_text()
        image = next(line.split('"')[1] for line in versions.splitlines() if line.startswith("JOURNAL_RUNTIME_IMAGE="))
        tests = ROOT / "scripts/ci/tests"
        result = subprocess.run(
            ["docker", "run", "--rm", "--privileged", "--tmpfs", "/work:size=450m",
             "-v", f"{tests / 'disk_check.sh'}:/disk_check.sh:ro", "-v", f"{tests / 'linkat_probe.py'}:/linkat_probe.py:ro",
             "--entrypoint", "bash", image, "/disk_check.sh", SLOT_UID],
            capture_output=True, text=True, timeout=CHECK_TIMEOUT_S, check=False)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("create-once publication works", result.stdout)


if __name__ == "__main__":
    unittest.main()
