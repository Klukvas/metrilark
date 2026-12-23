"""Gated, reproducible boot artifacts; no global installs or existing data volumes."""
from __future__ import annotations

import hashlib
import json
import shutil
import subprocess
import urllib.request
from pathlib import Path

from harness import ROOT
from vm.control import Blocked, Resources, owned_path
from vm.disk import BOOTSTRAP_HEADROOM, require_space, monitored_writer, guarded_operation
from vm.lifecycle import stop_safe_cleanup

QEMU = Path("/Applications/Docker.app/Contents/MacOS/qemu-system-aarch64")
QEMU_IMG = QEMU.with_name("qemu-img")
BASE = "https://cloud-images.ubuntu.com/noble/20261017/"
ARTIFACTS = {
    "noble-server-cloudimg-arm64.img":
        "50e24e1fb79e89116e939d90aa7738f7af48c442fa1bc2510131e0b39c50348e",
    "unpacked/noble-server-cloudimg-arm64-vmlinuz-generic":
        "353bab8eeaad9caf931dd85fd7a7bf8800d2669d759c0369ffaba7abc03a7aff",
    "unpacked/noble-server-cloudimg-arm64-initrd-generic":
        "86e1b682fc0655e7b6d455c44f8ea2d7f0d35a8ff097e292da6ee46a206041fd",
}
IMAGE = ("clickhouse/clickhouse-server:26.8@sha256:"
         "d426d2f612e1e189c90f9a3f8dcd85a03c6851273833817a296bb327e63aa7a7")


def execute(argv: list[str], *, timeout: float = 120) -> str:
    result = subprocess.run(argv, capture_output=True, text=True, timeout=timeout, check=False)
    if result.returncode:
        raise Blocked(f"{Path(argv[0]).name} failed ({result.returncode}): {result.stderr[-1200:]}")
    return result.stdout


def file_hash(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def fetch_artifacts(directory: Path) -> dict:
    """Called only after the parent gate. Pinned hashes also match official SHA256SUMS."""
    require_space(BOOTSTRAP_HEADROOM, phase="bootstrap download reserve")
    directory.mkdir(parents=True, exist_ok=True)
    evidence = {}
    for relative, expected in ARTIFACTS.items():
        target = owned_path(directory / Path(relative).name, directory)
        sums_url = BASE + ("unpacked/" if "/" in relative else "") + "SHA256SUMS"
        with urllib.request.urlopen(sums_url, timeout=30) as response:
            checksums = response.read().decode()
        entry = f"{expected} *{target.name}"
        if entry not in checksums.splitlines():
            raise Blocked(f"official checksum manifest no longer matches pinned {target.name}")
        if not target.exists():
            print(f"WIP | role=developer | phase=verify | action=fetch {relative}", flush=True)
            partial = target.with_suffix(target.suffix + ".partial")
            require_space(1024**3, phase=f"before download {target.name}")
            guarded_operation({"kind": "download", "artifact": relative, "sha256": expected,
                               "target": str(target), "partial": str(partial), "timeout": 300}, directory.parent)
        if file_hash(target) != expected:
            raise Blocked(f"cached artifact checksum mismatch: {target.name}")
        evidence[relative] = {"url": BASE + relative, "sha256": expected,
                              "checksum_manifest_url": sums_url, "bytes": target.stat().st_size}
    return evidence


def extract_clickhouse(directory: Path, run_id: str) -> dict:
    require_space(2 * 1024**3, phase="before local image binary extraction")
    if run_id != directory.name:
        raise Blocked("extraction operation requires its exclusive UUID runtime directory")
    return guarded_operation({"kind": "extract", "image": IMAGE,
                              "allocation": 2 * 1024**3, "timeout": 120}, directory)


def make_seed(directory: Path, run_id: str) -> Path:
    require_space(32 * 1024**2, phase="before private seed allocation")
    for name in ("controller_key", "guest_host_key"):
        monitored_writer(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "synthetic-spike-300",
                          "-f", str(directory / name)], allocation=1024**2, timeout=30, directory=directory,
                         cleanup_paths=(directory / name, directory / f"{name}.pub"))
        (directory / name).chmod(0o600)
    public = (directory / "controller_key.pub").read_text().strip()
    host_public = (directory / "guest_host_key.pub").read_text().strip()
    seed = directory / "seed"
    seed.mkdir()
    # JSON is a YAML subset; keys stay in ignored, private runtime files only.
    configuration = {
        "users": [{"name": "spike", "lock_passwd": True, "shell": "/bin/bash",
                   "sudo": "ALL=(ALL) NOPASSWD:ALL", "ssh_authorized_keys": [public]}],
        "ssh_pwauth": False,
        "ssh_keys": {"ed25519_private": (directory / "guest_host_key").read_text(),
                     "ed25519_public": host_public},
        "growpart": {"mode": "auto", "devices": ["/"], "ignore_growroot_disabled": False},
        "resize_rootfs": True,
    }
    userdata = seed / "user-data"
    userdata.write_text("#cloud-config\n" + json.dumps(configuration) + "\n")
    userdata.chmod(0o600)
    (seed / "meta-data").write_text(json.dumps({"instance-id": run_id, "local-hostname": "spike300"}))
    iso = directory / "seed.iso"
    if iso.exists():
        raise Blocked("refusing to overwrite an existing private seed image")
    try:
        monitored_writer(["hdiutil", "makehybrid", "-iso", "-joliet", "-default-volume-name", "cidata",
                          "-o", str(iso), str(seed)], allocation=32 * 1024**2, timeout=120,
                         directory=directory, cleanup_paths=(iso,))
    except BaseException:
        with stop_safe_cleanup():
            if iso.exists():
                iso.unlink()
        raise
    iso.chmod(0o600)
    return iso


def prepare(directory: Path, run_id: str, resources: Resources = Resources()) -> dict:
    starting_free = require_space(BOOTSTRAP_HEADROOM, phase="bootstrap admission")
    for path in (QEMU, QEMU_IMG):
        if not path.is_file():
            raise Blocked(f"bundled VM tool unavailable: {path}")
    for tool in ("ssh", "scp", "ssh-keygen", "hdiutil", "docker"):
        if not shutil.which(tool):
            raise Blocked(f"VM bootstrap tool unavailable: {tool}")
    artifacts = fetch_artifacts(directory / "artifacts")
    binary = extract_clickhouse(directory, run_id)
    make_seed(directory, run_id)
    source = directory / "artifacts" / "noble-server-cloudimg-arm64.img"
    disk = directory / "guest.qcow2"
    if disk.exists():
        raise Blocked("refusing to overwrite an existing VM disk")
    transaction = guarded_operation({"kind": "disk-image", "source": str(source),
                                     "disk_gib": resources.disk_gib, "timeout": 300}, directory)
    return {"artifacts": artifacts, "clickhouse": binary,
            "qemu_version": execute([str(QEMU), "--version"]),
            "disk": str((directory / "guest.qcow2").relative_to(ROOT)),
            "disk_creation": "full conversion; no backing image, snapshot, or rollback",
            "disk_transaction": transaction,
            "resources": {"cpus": resources.cpus, "memory_mib": resources.memory_mib,
                          "disk_virtual_gib": resources.disk_gib,
                          "clickhouse_memory_mib": resources.clickhouse_memory_mib},
            "disk_budget": {"starting_free_bytes": starting_free, "bootstrap_reserved_bytes": BOOTSTRAP_HEADROOM,
                            "floor_bytes": 10 * 1024**3, "writers_monitored": True},
            "bootstrap_trust": "HTTPS official SHA256SUMS plus pinned hashes; GPG signature not independently verified"}
