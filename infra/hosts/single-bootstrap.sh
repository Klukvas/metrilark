#!/usr/bin/env bash
# Prepares the one server of the single-host launch (stage 6,
# docs/plans/stage-6/single-host.md п. 8), once, as root, on a fresh Debian 13
# installed by `installimage -c host/installimage.conf`:
#
#   bash single-bootstrap.sh --deploy-key '<ed25519 public key>' --operator-key '<public key>' \
#     --escrow-recipient '<age1... public key of the owner>' \
#     [--shared-key] [--node-dir <rendered single/ directory>] [--deploy-gate <deploy-gate.sh>] [--dry-run]
#
# --dry-run (alias --check) prints the ordered actions and changes nothing; it
# also runs every check that needs no root (catalog, firewall ruleset, keys).
# Safe to run again: each step looks at the state first, and a second run on a
# prepared server ends with `result: ok changed=0`. Greppable log: `step NN
# <name>: <what>`, then `result: ok changed=<n>` or `result: failed step=<name>
# exit=<code>`. It handles public keys only; no secret is read or printed here.
#
# What it does, in order: refuses a test machine (apply.sh's own gate check)
# and a ruleset that admits more than 22/80/443; installs packages (Docker is
# apply.sh's, at the pinned versions); time sync; the deploy and operator
# accounts, the deploy gate and its sudo rule; the directories of the contract;
# `compose-profiles` = single; runs host/apply.sh of the catalog (accounts of
# the journal slots, Docker, data directories, secret owners, pgBackRest
# config, nftables, systemd units); unattended security upgrades; and last, sshd
# without root and password login. It never creates a gate file of a test machine.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEPLOY_USER=metrilark-deploy
OPERATOR_USER=metrilark-ops
GATE_TARGET=/usr/local/sbin/metrilark-deploy-gate
PROFILES_FILE=/etc/metrilark/compose-profiles
MIN_FREE_KIB=$((10 * 1024 * 1024))
# The journal file system must show at least this share of the LV size the render names (XFS keeps some for itself).
JOURNAL_SHARE_PERCENT=95
PROVIDER_VOLUMES='/dev/disk/by-id/scsi-0HC_Volume_*'
ESCROW_PIN=/etc/metrilark/escrow-recipient
SSHD_DROPIN=/etc/ssh/sshd_config.d/05-metrilark-single.conf
DEPLOY_KEYS_DIR=/etc/ssh/authorized_keys.d
# Debian packages this script needs besides those of host/packages/* (apply.sh) and Docker (apply.sh).
PACKAGES=(ca-certificates curl gpg sudo openssh-server python3 zstd age chrony nftables unattended-upgrades xfsprogs)
KEY_SHAPE='^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521)) [A-Za-z0-9+/=]+( [^[:cntrl:]"]*)?$'
# Native age recipient (age 1.2, which Debian 13 ships): no plugin, no post-quantum form (age would run age-plugin-* from PATH).
RECIPIENT_SHAPE='^age1[02-9ac-hj-np-z]{58}$'
MIN_RSA_BITS=3072

DRY_RUN=0
ESCROW_RECIPIENT=""
PENDING_TEMP=""
NODE_DIR=""
DEPLOY_GATE=""
DEPLOY_KEY=""
OPERATOR_KEY=""
SHARED_KEY=0
CHANGED=0
STEP_NUMBER=0
CURRENT_STEP=start

die() { echo "single-bootstrap: $*" >&2; exit 2; }
note() { echo "  note: $*"; }

on_exit() {
  local status=$?
  # A half-written file next to a config directory must not stay (apt and sudo read their directories).
  [[ -z "$PENDING_TEMP" ]] || rm -f "$PENDING_TEMP"
  if ((status != 0)); then
    echo "result: failed step=$CURRENT_STEP exit=$status"
  fi
}
trap on_exit EXIT

step() {
  STEP_NUMBER=$((STEP_NUMBER + 1))
  CURRENT_STEP="$1"
  printf 'step %02d %s: %s\n' "$STEP_NUMBER" "$1" "$2"
}

changed() { CHANGED=$((CHANGED + 1)); }

# Runs a command, or only says what it would run.
act() {
  local description="$1"
  shift
  if ((DRY_RUN)); then
    echo "  would: $description"
  else
    echo "  do: $description"
    "$@"
  fi
  changed
}

usage() {
  echo "usage: single-bootstrap.sh --deploy-key <pub|@file> --operator-key <pub|@file> --escrow-recipient <age1...> [--shared-key] [--node-dir DIR] [--deploy-gate FILE] [--dry-run|--check]" >&2
  exit 1
}

key_argument() {
  # $1 role (deploy|operator), $2 a public key on the command line, or @file with it.
  # ssh-keygen must read it: a line of the right shape that is no key would close root's login for nothing.
  local role="$1" value="$2" listing bits
  if [[ "$value" == @* ]]; then
    [[ -f "${value#@}" ]] || die "no key file ${value#@}"
    value="$(head -n 1 "${value#@}")"
  fi
  [[ "$value" =~ $KEY_SHAPE ]] || die "the $role key is not a single public key line (ssh-ed25519, ecdsa or ssh-rsa, no options, no quotes)"
  listing="$(ssh-keygen -l -f <(printf '%s\n' "$value"))" || die "ssh-keygen does not accept the $role key"
  bits="${listing%% *}"
  [[ "$role" != deploy || "$value" == ssh-ed25519\ * ]] || die "the deploy key must be ssh-ed25519"
  if [[ "$value" == ssh-rsa\ * ]]; then ((bits >= MIN_RSA_BITS)) || die "the $role key is an RSA key of $bits bits; at least $MIN_RSA_BITS"; fi
  echo "$value"
}

key_blob() { local blob; read -r _ blob _ <<<"$1"; echo "$blob"; }

parse_arguments() {
  while (($#)); do
    case "$1" in
      --dry-run | --check) DRY_RUN=1 ;;
      --shared-key) SHARED_KEY=1 ;;
      --deploy-key) (($# >= 2)) || usage; DEPLOY_KEY="$2"; shift ;;
      --operator-key) (($# >= 2)) || usage; OPERATOR_KEY="$2"; shift ;;
      --escrow-recipient) (($# >= 2)) || usage; ESCROW_RECIPIENT="$2"; shift ;;
      --node-dir) (($# >= 2)) || usage; NODE_DIR="$2"; shift ;;
      --deploy-gate) (($# >= 2)) || usage; DEPLOY_GATE="$2"; shift ;;
      *) usage ;;
    esac
    shift
  done
  [[ -n "$DEPLOY_KEY" && -n "$OPERATOR_KEY" && -n "$ESCROW_RECIPIENT" ]] || usage
  [[ "$ESCROW_RECIPIENT" =~ $RECIPIENT_SHAPE ]] || die "--escrow-recipient is not a native age public key (age1 + 58 characters; a plugin or post-quantum key is refused)"
  : "${NODE_DIR:=$(cd "$SCRIPT_DIR/.." && pwd)}"
  NODE_DIR="$(cd "$NODE_DIR" 2>/dev/null && pwd)" || die "no node directory $NODE_DIR"
  if [[ -z "$DEPLOY_GATE" ]]; then
    for candidate in "$SCRIPT_DIR/deploy-gate.sh" "$NODE_DIR/deploy-gate.sh" "$NODE_DIR/deploy/deploy-gate.sh"; do
      [[ -f "$candidate" ]] && DEPLOY_GATE="$candidate" && break
    done
  fi
  [[ -f "$DEPLOY_GATE" ]] || die "no deploy-gate.sh (--deploy-gate FILE)"
  DEPLOY_KEY="$(key_argument deploy "$DEPLOY_KEY")"
  OPERATOR_KEY="$(key_argument operator "$OPERATOR_KEY")"
  # The CI key must not also be a login of the account that has sudo without a password,
  # unless the owner says so with --shared-key (one key for everything on a one-person host).
  # The keys are compared by their key data: comments and surrounding whitespace do not count.
  if [[ "$(key_blob "$DEPLOY_KEY")" == "$(key_blob "$OPERATOR_KEY")" ]]; then
    ((SHARED_KEY)) || die "the deploy key and the operator key are the same key (--shared-key accepts that on purpose: the deploy key is then also an unrestricted operator login)"
    [[ "$OPERATOR_KEY" == ssh-ed25519\ * ]] || die "the shared key must be ssh-ed25519"
  elif ((SHARED_KEY)); then
    die "--shared-key was given but the deploy key and the operator key differ: the option must describe the host"
  fi
}

# Files of the catalog, the gate and the refusals share apply.sh's code: it is the one place that names the gate files.
from_apply() {
  # shellcheck source=/dev/null
  (source "$NODE_DIR/host/apply.sh" && "$@")
}

check_catalog() {
  local file
  for file in host/apply.sh host/ids host/data-dirs host/secret-owners host/docker host/etc/nftables-single.conf host/installimage.conf compose.json; do
    [[ -f "$NODE_DIR/$file" ]] || die "$NODE_DIR is not a rendered single node: $file is missing (python3 infra/render.py single)"
  done
  bash -n "$DEPLOY_GATE" || die "$DEPLOY_GATE does not parse"
}

provider_volume() {
  # $1 a device path: is it a volume of the cloud provider (a network block device that looks local)?
  # The device and every device under it (LVM or a partition on top of a provider volume counts).
  local device link
  # shellcheck disable=SC2086 # the glob is the point
  for link in $PROVIDER_VOLUMES; do
    [[ -e "$link" ]] || continue
    while IFS= read -r device; do
      [[ "$(readlink -f "$device" 2>/dev/null || true)" == "$(readlink -f "$link")" ]] && return 0
    done < <(lsblk -lsno PATH "$1" 2>/dev/null || echo "$1")
  done
  return 1
}

journal_lv_kib() {
  # The size of the journal LV in the rendered installimage.conf (`LV vg0 journal /srv/journal xfs 40G`), in KiB.
  local size
  size="$(awk '$1 == "LV" && $3 == "journal" {print $6; exit}' "$NODE_DIR/host/installimage.conf" 2>/dev/null || true)"
  [[ "$size" =~ ^([0-9]+)G$ ]] || return 1
  echo $((BASH_REMATCH[1] * 1024 * 1024))
}

journal_problems() {
  # The journal needs its own LOCAL XFS file system of the size the render names (ADR-0001 §2): both slots fsync here.
  local root fstype source want_kib have_kib
  # shellcheck source=/dev/null
  root="$(. "$NODE_DIR/host/ids" && echo "${JOURNAL_ROOT:?}")"
  if ! mountpoint -q "$root" 2>/dev/null; then
    echo "$root is not a mount point: make the journal's own local volume first (runbook single-host-bootstrap)"
    return
  fi
  read -r fstype source < <(findmnt -no FSTYPE,SOURCE "$root" 2>/dev/null || true)
  [[ "${fstype:-}" == xfs ]] || echo "$root is '${fstype:-unknown}', not xfs"
  [[ "${source:-}" != *:* ]] || echo "$root is on a network file system ($source)"
  if provider_volume "${source:-/nonexistent}"; then echo "$root is on a provider network volume ($source): the journal needs a local disk"; fi
  if want_kib="$(journal_lv_kib)"; then
    have_kib="$(df -Pk "$root" | awk 'NR == 2 {print $2}')"
    ((have_kib * 100 >= want_kib * JOURNAL_SHARE_PERCENT)) \
      || echo "$root shows $((have_kib / 1048576)) GiB, the render names $((want_kib / 1048576)) GiB (at least $JOURNAL_SHARE_PERCENT% expected)"
  else
    echo "no 'LV vg0 journal … <n>G' line in $NODE_DIR/host/installimage.conf: the journal volume size is not known"
  fi
}

machine_problems() {
  # One line per reason this machine is not ready; read-only.
  [[ $EUID -eq 0 ]] || echo "not running as root"
  if [[ -r /etc/os-release ]]; then
    # shellcheck source=/dev/null
    (. /etc/os-release && [[ "${ID:-}" == debian && "${VERSION_ID:-}" == 13 ]]) || echo "Debian 13 expected"
  else
    echo "no /etc/os-release: Debian 13 expected"
  fi
  journal_problems
  local free_kib
  free_kib="$(df -Pk / | awk 'NR == 2 {print $4}')"
  ((free_kib >= MIN_FREE_KIB)) || echo "less than 10 GiB free on /"
}

check_machine() {
  local problem found=0
  while IFS= read -r problem; do
    [[ -n "$problem" ]] || continue
    found=1
    if ((DRY_RUN)); then echo "  warn: a real run would refuse: $problem"; else die "$problem"; fi
  done < <(machine_problems)
  ((found)) || echo "  ok: root, Debian 13, journal volume, free space"
}

step_preflight() {
  step preflight "refuse a test machine, a wrong catalog, a ruleset beyond 22/80/443, bad keys, a journal that is not a local XFS volume"
  check_catalog
  from_apply test_gate_absent || die "refused: a test machine's gate file exists (see above); a deployed host never has one"
  from_apply single_firewall_check "$NODE_DIR/host/etc/nftables-single.conf" || die "refused: the firewall ruleset"
  echo "  ok: firewall admits only 22/tcp 80/tcp 443/tcp 443/udp (+ICMP, established), forward chain guarded"
  check_machine
  echo "  ok: deploy key $(key_fingerprint "$DEPLOY_KEY")"
  echo "  ok: operator key $(key_fingerprint "$OPERATOR_KEY")"
  if ((SHARED_KEY)); then
    echo "  warn: --shared-key: the deploy key is also an unrestricted operator login on this host (sudo without a password)"
  fi
}

key_fingerprint() {
  local listing
  listing="$(ssh-keygen -l -f <(printf '%s\n' "$1"))" || die "ssh-keygen does not accept a key"
  awk '{print $2}' <<<"$listing"
}

# A file with the given content, owner and mode, written only when it differs.
# $1 path, $2 mode, $3 owner:group, $4 content, rest: a check run on the new file first.
put_file() {
  local path="$1" mode="$2" owner="$3" content="$4" temp
  shift 4
  if ((DRY_RUN)); then
    echo "  would: write $path ($mode $owner)"
    changed
    return
  fi
  if [[ -f "$path" && "$(cat "$path")" == "$content" && "$(stat -c '%a %U:%G' "$path")" == "${mode#0} $owner" ]]; then
    echo "  ok: $path unchanged"
    return
  fi
  install -d -m 0755 "$(dirname "$path")"
  temp="$(mktemp "$path.XXXXXX")"
  PENDING_TEMP="$temp"
  printf '%s\n' "$content" >"$temp"
  chown "$owner" "$temp"
  chmod "$mode" "$temp"
  if (($#)) && ! "$@" "$temp"; then
    die "$path: the new content fails its check; nothing changed"
  fi
  mv -f "$temp" "$path"
  PENDING_TEMP=""
  echo "  do: wrote $path"
  changed
}

ensure_dir() {
  # $1 path, $2 mode (root's)
  if ((DRY_RUN)); then
    echo "  would: directory $1 ($2 root:root)"
    changed
  elif [[ -d "$1" && "$(stat -c '%a %U:%G' "$1")" == "${2#0} root:root" ]]; then
    echo "  ok: $1"
  else
    install -d -o 0 -g 0 -m "$2" "$1"
    echo "  do: directory $1 ($2)"
    changed
  fi
}

step_packages() {
  step packages "Debian packages: ${PACKAGES[*]}"
  local missing=() package
  for package in "${PACKAGES[@]}"; do
    if ((DRY_RUN)) || ! dpkg-query -W -f='${db:Status-Abbrev}' "$package" 2>/dev/null | grep -q '^ii'; then
      missing+=("$package")
    fi
  done
  if ((${#missing[@]} == 0)); then
    echo "  ok: all installed"
    return
  fi
  act "apt-get update; install ${missing[*]}" apt_install "${missing[@]}"
}

apt_install() {
  apt-get update -qq
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$@" >/dev/null
}

step_time() {
  step time "chrony keeps the clock (Debian default pool)"
  if ((DRY_RUN)) || ! systemctl is-active --quiet chrony.service; then
    act "systemctl enable --now chrony" systemctl enable --now chrony.service
  else
    echo "  ok: chrony active"
  fi
}

ensure_user() {
  # $1 name, $2 shell; no password (the account is reached by key only)
  if ((DRY_RUN)) || ! id -u "$1" >/dev/null 2>&1; then
    act "useradd $1 (shell $2, no password)" useradd --create-home --shell "$2" --user-group "$1"
  elif [[ "$(getent passwd "$1" | cut -d: -f7)" != "$2" ]]; then
    act "usermod -s $2 $1" usermod --shell "$2" "$1"
  else
    echo "  ok: account $1"
  fi
}

step_accounts() {
  step accounts "$DEPLOY_USER (forced command only) and $OPERATOR_USER (owner's key, sudo)"
  ensure_user "$DEPLOY_USER" /bin/sh
  ensure_user "$OPERATOR_USER" /bin/bash
  if ((DRY_RUN)) || ! id -nG "$OPERATOR_USER" | tr ' ' '\n' | grep -qx sudo; then
    act "usermod -aG sudo $OPERATOR_USER" usermod --append --groups sudo "$OPERATOR_USER"
  fi
  put_file "/etc/sudoers.d/$OPERATOR_USER" 0440 root:root \
    "$OPERATOR_USER ALL=(ALL:ALL) NOPASSWD: ALL" visudo -cf
  put_file "/home/$OPERATOR_USER/.ssh/authorized_keys" 0600 "$OPERATOR_USER:$OPERATOR_USER" "$OPERATOR_KEY"
  fix_ssh_directory "$OPERATOR_USER" "$OPERATOR_USER:$OPERATOR_USER" 0700
  # The deploy key lives outside the deploy user's home (sshd reads it through `Match User` in step ssh):
  # nothing the user owns can be renamed to plant an unrestricted key.
  ensure_dir "$DEPLOY_KEYS_DIR" 0755
  put_file "$DEPLOY_KEYS_DIR/$DEPLOY_USER" 0644 root:root \
    "restrict,command=\"sudo -n $GATE_TARGET\" $DEPLOY_KEY"
}

fix_ssh_directory() {
  # $1 user, $2 owner:group, $3 mode of ~/.ssh (sshd's StrictModes reads it)
  local directory="/home/$1/.ssh"
  if ((DRY_RUN)); then
    echo "  would: $directory ($3 $2)"
  else
    chown "$2" "$directory"
    chmod "$3" "$directory"
  fi
}

step_deploy_gate() {
  step deploy-gate "install $GATE_TARGET and let $DEPLOY_USER run only it through sudo"
  if ((DRY_RUN)) || ! cmp -s "$DEPLOY_GATE" "$GATE_TARGET"; then
    act "install -m 0755 deploy-gate.sh $GATE_TARGET" install -D -o 0 -g 0 -m 0755 "$DEPLOY_GATE" "$GATE_TARGET"
  else
    echo "  ok: $GATE_TARGET unchanged"
  fi
  # The forced command runs the gate with no arguments (the request is in SSH_ORIGINAL_COMMAND):
  # the trailing "" lets sudo accept that call and no other.
  put_file "/etc/sudoers.d/$DEPLOY_USER" 0440 root:root \
    "Defaults:$DEPLOY_USER env_keep += \"SSH_ORIGINAL_COMMAND\"
$DEPLOY_USER ALL=(root) NOPASSWD: $GATE_TARGET \"\"" visudo -cf
}

step_directories() {
  step directories "/etc/metrilark, /var/lib/metrilark and the actors' bin directory"
  ensure_dir /etc/metrilark 0755
  ensure_dir /etc/metrilark/secrets 0700
  ensure_dir /etc/metrilark/store 0700
  ensure_dir /etc/metrilark/pgbackrest 0755
  ensure_dir /var/lib/metrilark 0755
  ensure_dir /var/lib/metrilark/releases 0755
  ensure_dir /var/lib/metrilark/state 0700
  ensure_dir /var/lib/metrilark/backups 0700
  ensure_dir /var/lib/metrilark/textfile 0755
  ensure_dir /usr/local/lib/metrilark 0755
  ensure_dir /usr/local/lib/metrilark/bin 0755
  if ((! DRY_RUN)) && [[ -s "$PROFILES_FILE" && "$(cat "$PROFILES_FILE")" != single ]]; then
    die "$PROFILES_FILE names '$(cat "$PROFILES_FILE")': this is not a fresh single host"
  fi
  put_file "$PROFILES_FILE" 0644 root:root single
  # The owner's escrow key, pinned here: the deploy channel cannot redirect the escrow to another key
  # (host/single-escrow.sh refuses a recipient that differs). Changing it means running this script again.
  put_file "$ESCROW_PIN" 0644 root:root "$ESCROW_RECIPIENT"
}

step_apply() {
  step apply "host/apply.sh of the catalog: slot accounts, Docker at the pinned version (json-file 50m x 5), data directories, secret owners, pgBackRest config, nftables (single ruleset), systemd units"
  # Not counted in `changed`: apply.sh is idempotent and does not report what it changed.
  if ((DRY_RUN)); then
    echo "  would: bash $NODE_DIR/host/apply.sh"
  else
    echo "  do: bash $NODE_DIR/host/apply.sh"
    bash "$NODE_DIR/host/apply.sh"
  fi
}

step_firewall_check() {
  step firewall "what the kernel holds must be the single-host ruleset: only 22/80/443"
  if ((DRY_RUN)); then
    echo "  would: nft -nn list table inet metrilark, then the same check as step preflight"
    return
  fi
  local listing
  listing="$(mktemp)"
  PENDING_TEMP="$listing"
  nft -nn list table inet metrilark >"$listing"
  from_apply single_firewall_check "$listing" || die "the loaded ruleset admits more than 22/80/443"
  rm -f "$listing"
  PENDING_TEMP=""
  echo "  ok: loaded ruleset admits only 22/80/443"
}

# shellcheck disable=SC2016 # apt's ${distro_codename} is for apt, not for this shell
step_upgrades() {
  step upgrades "unattended upgrades: Debian security only, never reboot by itself"
  put_file /etc/apt/apt.conf.d/20auto-upgrades 0644 root:root \
    'APT::Periodic::Update-Package-Lists "1";
APT::Periodic::Unattended-Upgrade "1";'
  put_file /etc/apt/apt.conf.d/52metrilark-unattended 0644 root:root \
    '#clear Unattended-Upgrade::Origins-Pattern;
Unattended-Upgrade::Origins-Pattern {
        "origin=Debian,codename=${distro_codename}-security,label=Debian-Security";
};
Unattended-Upgrade::Automatic-Reboot "false";
Unattended-Upgrade::Remove-Unused-Dependencies "false";'
}

step_ssh() {
  step ssh "no root login, no passwords; the operator account must already hold the owner's key"
  if ((! DRY_RUN)) && ! grep -q . "/home/$OPERATOR_USER/.ssh/authorized_keys"; then
    die "$OPERATOR_USER has no key: refusing to close root's login"
  fi
  # The previous version stays next to it until the new one passed sshd (a failed re-run must not leave sshd without it).
  if ((DRY_RUN)); then :; elif [[ -f "$SSHD_DROPIN" ]]; then cp -p "$SSHD_DROPIN" "$SSHD_DROPIN.prev"; else rm -f "$SSHD_DROPIN.prev"; fi
  put_file "$SSHD_DROPIN" 0644 root:root \
    'PermitRootLogin no
PasswordAuthentication no
KbdInteractiveAuthentication no
PubkeyAuthentication yes

# The deploy key is a root-owned file outside the home of the user.
Match User '"$DEPLOY_USER"'
    AuthorizedKeysFile '"$DEPLOY_KEYS_DIR"'/%u' sshd_accepts
  if ((DRY_RUN)); then
    echo "  would: sshd -t (the whole configuration), systemctl reload ssh"
    return
  fi
  # No `grep -q` on these pipes: it exits at the first match, the long producer then dies of SIGPIPE
  # and pipefail turns a correct answer into a failure. `>/dev/null` reads the whole output.
  # sshd_accepts only saw the drop-in alone; now the real configuration with it in place.
  sshd -t || restore_dropin "sshd rejects the configuration with the drop-in"
  # What sshd would do for each user: the Match block must reach the deploy user and nobody else.
  sshd -T -C user=$DEPLOY_USER,host=localhost,addr=127.0.0.1 | grep -x "authorizedkeysfile $DEPLOY_KEYS_DIR/%u" >/dev/null \
    || restore_dropin "sshd does not read the deploy key from $DEPLOY_KEYS_DIR for $DEPLOY_USER"
  if sshd -T -C user=root,host=localhost,addr=127.0.0.1 | grep "authorizedkeysfile .*$DEPLOY_KEYS_DIR" >/dev/null; then
    restore_dropin "the Match block of the deploy user leaks to other users"
  fi
  rm -f "$SSHD_DROPIN.prev"
  systemctl reload ssh.service
  sshd -T | grep -x 'permitrootlogin no' >/dev/null || die "sshd still allows root login"
  sshd -T | grep -x 'passwordauthentication no' >/dev/null || die "sshd still allows passwords"
  note "keep this session open and log in as $OPERATOR_USER from a second terminal before you close it"
}

restore_dropin() {
  # $1 why: put the previous drop-in back (or remove ours if there was none) and stop.
  if [[ -f "$SSHD_DROPIN.prev" ]]; then mv -f "$SSHD_DROPIN.prev" "$SSHD_DROPIN"; else rm -f "$SSHD_DROPIN"; fi
  die "$1; the previous drop-in is back"
}

# The check run on a new sshd drop-in before it replaces the old one: sshd must load the
# drop-in ALONE (syntax, known keywords). Its fit with the rest of the configuration is
# checked after the install, by a plain `sshd -t` (step_ssh).
sshd_accepts() {
  local candidate="$1"
  sshd -t -f /dev/stdin <<<"Include $candidate" || return 1
}

step_verify() {
  step verify "Docker's log limits, clock, firewall service, deploy gate"
  if ((DRY_RUN)); then
    echo "  would: check docker info (json-file), chrony, nftables, sudo -l -U $DEPLOY_USER"
    return
  fi
  [[ "$(docker info --format '{{.LoggingDriver}}')" == json-file ]] || die "Docker does not log with json-file"
  grep -q '"max-size"' /etc/docker/daemon.json || die "daemon.json has no max-size"
  systemctl is-active --quiet chrony.service || die "chrony is not active"
  systemctl is-active --quiet nftables.service || die "nftables is not active"
  sudo -l -U "$DEPLOY_USER" | grep "$GATE_TARGET" >/dev/null || die "sudo does not offer $GATE_TARGET to $DEPLOY_USER"
  echo "  ok: verified"
}

main() {
  parse_arguments "$@"
  ((DRY_RUN)) && echo "dry run: nothing is changed"
  step_preflight
  step_packages
  step_time
  step_accounts
  step_deploy_gate
  step_directories
  step_apply
  step_firewall_check
  step_upgrades
  step_ssh
  step_verify
  echo "result: ok changed=$CHANGED$( ((DRY_RUN)) && echo ' (dry run: would change)')"
}

main "$@"
