#!/usr/bin/env bash
# linkat_supported_on_described_fs (4-09 S13b, D-8; handed over by 2-33), in a
# privileged Debian 12 container (infra_disk_test.py, METRILARK_DISK_CHECK=1):
# the journal's file system as the nodes describe it, XFS on LUKS2, on a loop
# file in memory; then, as the slot's uid, the actor's create-once receipt
# publication (linkat_probe.py). Device-mapper and loop devices belong to the
# Docker VM's kernel, so the cleanup detaches only what this run attached.
set -euo pipefail

SLOT_UID="${1:?slot uid}"
MAPPER="metrilark-linkat-$(hostname)"
MOUNT=/mnt/journal
loop=""

cleanup() {
  umount "$MOUNT" 2>/dev/null || true
  cryptsetup close "$MAPPER" 2>/dev/null || true
  if [[ -n "$loop" ]]; then losetup -d "$loop" || true; fi
}
trap cleanup EXIT

apt-get update -qq >/dev/null
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends cryptsetup-bin xfsprogs python3-minimal >/dev/null 2>&1
truncate -s 400M /work/journal.img
loop="$(losetup --find --show /work/journal.img)"
head -c 64 /dev/urandom >/work/key
# A fast key derivation: the test checks the layers, not the passphrase.
cryptsetup luksFormat --batch-mode --type luks2 --pbkdf pbkdf2 --pbkdf-force-iterations 1000 --key-file /work/key "$loop"
cryptsetup open --key-file /work/key "$loop" "$MAPPER"
mkfs.xfs -q "/dev/mapper/$MAPPER"
mkdir -p "$MOUNT"
mount -t xfs "/dev/mapper/$MAPPER" "$MOUNT"
[[ "$(findmnt --noheadings --output FSTYPE "$MOUNT")" == xfs ]]
[[ "$(cryptsetup status "$MAPPER" | awk '$1 == "type:" {print $2}')" == LUKS2 ]]
install -d -o "$SLOT_UID" -g "$SLOT_UID" -m 0700 "$MOUNT/slot_a" "$MOUNT/slot_a/receipts"
setpriv --reuid "$SLOT_UID" --regid "$SLOT_UID" --clear-groups python3 -I /linkat_probe.py "$MOUNT/slot_a/receipts"
echo "linkat on XFS over LUKS2: create-once publication works"
