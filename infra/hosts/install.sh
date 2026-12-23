#!/usr/bin/env bash
# Installs a node from Hetzner's rescue system (4-09 S13b, ADR-0009): RAID1
# on the AX42, LUKS over everything but /boot, LVM with the journal's own
# 40 GiB XFS LV (ADR-0001 §2) and the root. Erases the node's disks.
#
#   bash host/install.sh        (as root in the rescue system, from the node directory)
#
# The LUKS passphrase (K-3) is asked here and exists only in the rescue
# system's memory: installimage.conf in git carries a placeholder. Next on
# the installed node: host/unlock.sh, then host/apply.sh.
set -euo pipefail

HOST="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONFIG="$HOST/installimage.conf"
PLACEHOLDER="ASKED-BY-INSTALL-SH"
INSTALLIMAGE="${INSTALLIMAGE:-/root/.oldroot/nfs/install/installimage}"
MIN_PASSPHRASE_LENGTH=20

die() { echo "host/install.sh: $*" >&2; exit 1; }

checks() {
  [[ $EUID -eq 0 ]] || die "run as root in Hetzner's rescue system"
  [[ -x "$INSTALLIMAGE" ]] || die "no installimage at $INSTALLIMAGE: not Hetzner's rescue system"
  [[ -f "$CONFIG" ]] || die "no rendered installimage.conf next to this script"
  if grep -q PENDING "$CONFIG"; then
    die "installimage.conf has PENDING values: record them in values.toml and render again"
  fi
  grep -qx "CRYPTPASSWORD $PLACEHOLDER" "$CONFIG" || die "installimage.conf must carry the passphrase placeholder, never a passphrase"
}

ask_passphrase() {
  local first second
  read -rsp "LUKS passphrase (K-3): " first && echo >&2
  read -rsp "LUKS passphrase again: " second && echo >&2
  [[ "$first" == "$second" ]] || die "the passphrases differ"
  ((${#first} >= MIN_PASSPHRASE_LENGTH)) || die "at least $MIN_PASSPHRASE_LENGTH characters"
  # installimage reads the value as one word.
  [[ "$first" =~ ^[[:graph:]]+$ ]] || die "no spaces or control characters"
  printf '%s' "$first"
}

main() {
  checks
  local passphrase work
  passphrase="$(ask_passphrase)"
  work="$(mktemp -d /dev/shm/metrilark-install.XXXXXX)"
  trap 'rm -rf "$work"' EXIT
  (
    umask 077
    while IFS= read -r line; do
      if [[ "$line" == "CRYPTPASSWORD $PLACEHOLDER" ]]; then
        printf 'CRYPTPASSWORD %s\n' "$passphrase"
      else
        printf '%s\n' "$line"
      fi
    done <"$CONFIG" >"$work/installimage.conf"
  )
  unset passphrase
  "$INSTALLIMAGE" -a -c "$work/installimage.conf"
  echo "host/install.sh: installed; reboot, then run host/unlock.sh on the node"
}

main "$@"
