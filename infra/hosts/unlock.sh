#!/usr/bin/env bash
# The initramfs unlock path of a node (4-09 S13b, ADR-0009), once as root on
# the installed node, from its rendered directory:
#
#   sudo bash /opt/metrilark/host/unlock.sh
#
# Both nodes: dropbear in the initramfs with the separate key (K-3), which
# can only run cryptroot-unlock, and the kernel's ip= so the initramfs has
# the network. Main also binds its LUKS volume to Tang on the secondary with
# Clevis (cryptsetup asks for the passphrase once); the secondary is unlocked
# only through dropbear. WireGuard is not in the initramfs: its key would
# lie in the unencrypted /boot.
set -euo pipefail

HOST="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DROPBEAR_DIR=/etc/dropbear/initramfs
GRUB_DROPIN=/etc/default/grub.d/90-metrilark-initramfs-ip.cfg

die() { echo "host/unlock.sh: $*" >&2; exit 1; }
note() { echo "host/unlock.sh: $*"; }

luks_device() {
  local devices
  mapfile -t devices < <(blkid -t TYPE=crypto_LUKS -o device)
  ((${#devices[@]} == 1)) || die "expected one LUKS volume, found ${#devices[@]}: ${devices[*]}"
  printf '%s' "${devices[0]}"
}

installer_leftovers() {
  # installimage may leave its config and log on the new root; with the
  # passphrase in them.
  local file
  for file in /installimage.conf /installimage.debug; do
    if [[ -f "$file" ]]; then
      shred --remove "$file"
      note "removed $file"
    fi
  done
}

configure_dropbear() {
  apt-get install -y --no-install-recommends dropbear-initramfs cryptsetup-initramfs >/dev/null
  install -d -m 0700 "$DROPBEAR_DIR"
  (
    umask 077
    printf 'no-port-forwarding,no-agent-forwarding,no-X11-forwarding,command="/bin/cryptroot-unlock" %s\n' \
      "$DROPBEAR_PUBLIC_KEY" >"$DROPBEAR_DIR/authorized_keys"
  )
  # No passwords, no forwarding, idle connections closed; only cryptroot-unlock.
  printf 'DROPBEAR_OPTIONS="-I 300 -j -k -s -c /bin/cryptroot-unlock"\n' >"$DROPBEAR_DIR/dropbear.conf"
  install -d -m 0755 "$(dirname "$GRUB_DROPIN")"
  # shellcheck disable=SC2016 # expanded by grub-mkconfig, not here
  printf 'GRUB_CMDLINE_LINUX="$GRUB_CMDLINE_LINUX ip=%s"\n' "$INITRAMFS_IP" >"$GRUB_DROPIN"
}

bind_tang() {
  local device="$1"
  apt-get install -y --no-install-recommends clevis clevis-luks clevis-initramfs >/dev/null
  if clevis luks list -d "$device" | grep -qF "\"url\":\"$TANG_URL\""; then
    note "$device is bound to $TANG_URL already"
    return
  fi
  clevis luks bind -d "$device" tang "{\"url\":\"$TANG_URL\",\"thp\":\"$TANG_THUMBPRINT\"}"
}

main() {
  [[ $EUID -eq 0 ]] || die "run as root on the node"
  [[ -f "$HOST/unlock" ]] || die "not a rendered node directory: $HOST/.."
  # INITRAMFS_IP, DROPBEAR_PUBLIC_KEY; on main also TANG_URL, TANG_THUMBPRINT.
  # shellcheck source=/dev/null
  source "$HOST/unlock"
  if [[ -f "$HOST/tang" ]]; then
    # shellcheck source=/dev/null
    source "$HOST/tang"
  fi
  if grep -q PENDING "$HOST/unlock" "$HOST/tang" 2>/dev/null; then
    die "PENDING values (initramfs_ip, dropbear_public_key, tang_thumbprint): record them in values.toml first"
  fi
  local device
  device="$(luks_device)"
  installer_leftovers
  configure_dropbear
  if [[ -n "${TANG_URL:-}" ]]; then
    bind_tang "$device"
  fi
  update-initramfs -u -k all
  update-grub
  note "done for $device; test a reboot with the operator at hand (dropbear) before trusting it"
}

main "$@"
