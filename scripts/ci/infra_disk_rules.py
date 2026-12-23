"""Disk and unlock rules of infra-policy (4-09 S13b), on the rendered nodes.

  host-disks   installimage.conf encrypts everything but /boot (one LUKS
               volume with LVM), gives the journal its own XFS LV of the
               values' size at journal.root (ADR-0001 §2), leaves no free
               extents for snapshots (the last LV takes the rest), mirrors two
               disks in RAID1, and carries the passphrase placeholder, never
               a passphrase (K-3); the single host (stage 6) has no LUKS and
               keeps the rest: the journal's LV of the values' size, one disk,
               no free extents (check_single_disks);
  tang         only the secondary runs Tang, on its public address and the
               Tang port, and its nftables admits only main's public IPv4
               there; main's Clevis points at exactly that address (ADR-0009).

Loaded by infra_compose_policy.py; the functions take plain data so the tests
need no render.
"""
from __future__ import annotations

import re
from collections.abc import Mapping

PASSPHRASE_PLACEHOLDER = "ASKED-BY-INSTALL-SH"
INSTALLIMAGE = "host/installimage.conf"
TANG_SETTINGS = "host/tang"
TANG_DROPIN = "host/etc/systemd/system/tangd.socket.d/metrilark.conf"
TANG_NFT = "host/etc/nftables.d/metrilark-tang.nft"
TANG_NODE = "secondary"


def directives(text: str) -> list[list[str]]:
    return [line.split() for line in text.splitlines() if line.strip() and not line.lstrip().startswith("#")]


def check_disks(label: str, text: str, journal_root: str, journal_size: str) -> list[str]:
    lines = directives(text)
    by_key: dict[str, list[list[str]]] = {}
    for words in lines:
        by_key.setdefault(words[0], []).append(words[1:])
    problems = []
    if by_key.get("CRYPTPASSWORD") != [[PASSPHRASE_PLACEHOLDER]]:
        problems.append(f"{label}: CRYPTPASSWORD must be the placeholder {PASSPHRASE_PLACEHOLDER}, asked by install.sh")
    parts = by_key.get("PART", [])
    if parts != [["/boot", "ext4", "1G"], ["lvm", "vg0", "all", "crypt"]]:
        problems.append(f"{label}: partitions must be /boot and one LUKS volume with LVM, not {parts}")
    volumes = by_key.get("LV", [])
    if ["vg0", "journal", journal_root, "xfs", journal_size] not in volumes:
        problems.append(f"{label}: no XFS LV of {journal_size} at {journal_root} for the journal")
    if not volumes or volumes[-1][-1] != "all":
        problems.append(f"{label}: the last LV must take the rest of vg0, so no extents are left for snapshots")
    drives = [key for key in by_key if re.fullmatch(r"DRIVE\d+", key)]
    raid = by_key.get("SWRAID") == [["1"]] and by_key.get("SWRAIDLEVEL") == [["1"]]
    if len(drives) == 2 and not raid:
        problems.append(f"{label}: two disks must be mirrored (SWRAID 1, SWRAIDLEVEL 1)")
    if len(drives) not in (1, 2):
        problems.append(f"{label}: one disk or two, not {len(drives)}")
    return problems


def check_single_disks(label: str, text: str, journal_root: str, journal_size: str) -> list[str]:
    """host-disks of the single host (stage 6): no LUKS (no Tang, no dropbear on
    one node), so no passphrase line and no `crypt`; the journal keeps its own
    XFS LV of the values' size (host/single-bootstrap.sh reads it here and
    refuses a smaller mount), and the root takes the rest, so no free extents."""
    by_key: dict[str, list[list[str]]] = {}
    for words in directives(text):
        by_key.setdefault(words[0], []).append(words[1:])
    problems = []
    if "CRYPTPASSWORD" in by_key:
        problems.append(f"{label}: the single host has no LUKS, so no CRYPTPASSWORD line")
    parts = by_key.get("PART", [])
    if parts != [["/boot", "ext4", "1G"], ["lvm", "vg0", "all"]]:
        problems.append(f"{label}: partitions must be /boot and one LVM volume, not {parts}")
    volumes = by_key.get("LV", [])
    journal = [volume for volume in volumes if volume[1:2] == ["journal"]]
    if journal != [["vg0", "journal", journal_root, "xfs", journal_size]]:
        problems.append(f"{label}: exactly one XFS LV of {journal_size} at {journal_root} for the journal, not {journal}")
    if not volumes or volumes[-1][-1] != "all":
        problems.append(f"{label}: the last LV must take the rest of vg0, so no extents are left for snapshots")
    drives = [key for key in by_key if re.fullmatch(r"DRIVE\d+", key)]
    if drives != ["DRIVE1"]:
        problems.append(f"{label}: the single host has one disk, not {drives}")
    return problems


def settings(text: str) -> dict[str, str]:
    return {key: value.strip('"') for key, _, value in
            (line.partition("=") for line in text.splitlines() if "=" in line and not line.startswith("#"))}


def check_tang(label: str, node: str, files: Mapping[str, str], values: Mapping[str, str]) -> list[str]:
    port = values["host.tang_port"]
    tang_address = values[f"nodes.{TANG_NODE}.public_ipv4"]
    client = values["nodes.main.public_ipv4"]
    problems = []
    if node == TANG_NODE:
        listen = [line.partition("=")[2] for line in files.get(TANG_DROPIN, "").splitlines()
                  if line.startswith("ListenStream=")]
        if listen != ["", f"{tang_address}:{port}"]:
            problems.append(f"{label}: tangd.socket must listen only on {tang_address}:{port}, not {listen}")
        rules = [words for words in directives(files.get(TANG_NFT, ""))]
        if rules != [["tcp", "dport", port, "ip", "saddr", client, "accept"]]:
            problems.append(f"{label}: nftables must admit only {client} to Tang's port {port}")
        if TANG_SETTINGS in files:
            problems.append(f"{label}: the Tang node binds no Clevis of its own")
    else:
        own = [path for path in (TANG_DROPIN, TANG_NFT) if path in files]
        if own:
            problems.append(f"{label}: only the {TANG_NODE} runs Tang, not {own}")
    if node == "main":
        url = settings(files.get(TANG_SETTINGS, "")).get("TANG_URL")
        if url != f"http://{tang_address}:{port}":
            problems.append(f"{label}: Clevis must use Tang at http://{tang_address}:{port}, not {url}")
    return problems
