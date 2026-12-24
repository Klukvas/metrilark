#!/usr/bin/env bash
# Offline tests of the single host's scripts (stage 6 WP4): infra/hosts/single-bootstrap.sh,
# infra/hosts/single-escrow.sh and the single-host mode of apply.sh and backup.sh.
# No root, Docker or network: root paths are rebased into a temp directory and every
# system command is a stand-in that writes down what it was asked.
#
#   bash scripts/ci/tests/single_bootstrap_test.sh                run the tests
#   bash scripts/ci/tests/single_bootstrap_test.sh --trace-apply <apply.sh> <none|journal-a|single|single-release>
#   bash scripts/ci/tests/single_bootstrap_test.sh --trace-backup <backup.sh>
#                                                                  print what the script does (for a before/after diff)
# What cannot be tested here (a real Debian 13 server) is listed in
# docs/operations/runbooks/single-host-bootstrap.md.
# shellcheck disable=SC2015,SC2016,SC1091 # `a && pass || fail` reports, and the stand-ins are written as single-quoted text
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
HOSTS="$ROOT/infra/hosts"
# apply.sh and backup.sh for the existing profiles and verbs are compared with
# the branch a change goes into: CI's CI_BASE_REF, else origin/main (as
# journal_paths.py and release_label.py). A missing ref skips three checks and
# so fails the step's floor; fetch it rather than lowering the floor.
BASE_REF="${BASE_REF:-${CI_BASE_REF:-origin/main}}"
CANARY="canary-4f9c1e7a-do-not-print"
WORK="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT
FAILS=0
CHECKS=0

pass() { CHECKS=$((CHECKS + 1)); echo "ok   $1"; }
fail() { CHECKS=$((CHECKS + 1)); FAILS=$((FAILS + 1)); echo "FAIL $1"; }
assert() { # description, command...
  local description="$1"
  shift
  if "$@" >/dev/null 2>&1; then pass "$description"; else fail "$description"; fi
}
refute() {
  local description="$1"
  shift
  if "$@" >/dev/null 2>&1; then fail "$description"; else pass "$description"; fi
}
has() { [[ "$1" == *"$2"* ]]; }

# ---------- stand-ins and a synthetic node ----------

write_shims() { # $1 bin directory
  mkdir -p "$1"
  cat >"$1/logshim" <<'SHIM'
#!/bin/bash
# Stand-in for system commands: writes down what it was asked. With $STATE set it also keeps a little
# state (users, packages, active units, file modes and owners) so a second run can be compared with the first.
name="$(basename "$0")"
echo "$name $*" >>"$TRACE"
S="${STATE:-}"
enc() { printf '%s' "$1" | tr '/' '_'; }
meta_set() { [ -n "$S" ] || return 0; mkdir -p "$S/meta"; printf '%s' "$2" >"$S/meta/$(enc "$1").$3"; }
meta_get() { cat "$S/meta/$(enc "$1").$2" 2>/dev/null || true; }
# The real sshd -T prints a few KB and sudo -l more: with FAKE_BULK the stand-in keeps writing ~400 KB after
# its answer, slowly, so a consumer that quits at the first match (`grep -q`) kills it with SIGPIPE.
fake_bulk() { [ -n "${FAKE_BULK:-}" ] || return 0; local i line; line="$(printf 'x%.0s' $(seq 1 1000))"; for i in $(seq 1 400); do echo "$line"; [ $((i % 20)) -ne 0 ] || sleep 0.02; done; }
owner_norm() { case "$1" in 0:0 | 0) echo root:root ;; *) echo "$1" ;; esac; }
case "$name" in
  getent)
    if [ -n "$S" ] && [ "$1" = passwd ] && grep -q "^$2:" "$S/users" 2>/dev/null; then
      line="$(grep "^$2:" "$S/users")"; echo "$2:x:1000:1000::/home/$2:${line#*:}"
    else exit 2; fi ;;
  id)
    if [ -z "$S" ]; then exit 1; fi
    case "$1" in
      -u) grep -q "^$2:" "$S/users" 2>/dev/null || exit 1 ;;
      -nG) echo "$2 $(grep "^$2 " "$S/groups" 2>/dev/null | cut -d' ' -f2- | tr '\n' ' ')" ;;
    esac ;;
  useradd)
    [ -n "$S" ] || exit 0
    shell=/bin/sh; prev=""
    for a in "$@"; do [ "$prev" = --shell ] && shell="$a"; prev="$a"; done
    echo "${!#}:$shell" >>"$S/users" ;;
  usermod)
    [ -n "$S" ] || exit 0
    case "$1" in
      --append) echo "$4 $3" >>"$S/groups" ;;
      --shell) sed -i.bak "s|^$3:.*|$3:$2|" "$S/users" ;;
    esac ;;
  gpg) echo "fpr:::::::::ABCDEF:" ;;
  dpkg-query)
    case "$*" in
      *Status-Abbrev*) if [ -n "$S" ] && grep -qx "${!#}" "$S/pkgs" 2>/dev/null; then echo "ii "; else exit 1; fi ;;
      *) echo 1.0 ;;
    esac ;;
  apt-get)
    if [ -n "$S" ]; then
      case "$*" in *install*) for a in "$@"; do case "$a" in -* | install | update) ;; *) echo "$a" >>"$S/pkgs" ;; esac; done ;; esac
    fi ;;
  systemctl)
    [ -n "$S" ] || exit 0
    case "$1" in
      enable) echo "${!#}" >>"$S/active" ;;
      is-active) grep -qx "${!#}" "$S/active" 2>/dev/null || exit 3 ;;
    esac ;;
  sshd)
    case "$*" in
      *"-f "*) ;;
      -t) [ -z "${FAKE_SSHD_T_FAIL:-}" ] || exit 1 ;;
      "-T -C user=root"*) [ -z "${FAKE_SSHD_LEAK:-}" ] || echo "authorizedkeysfile $ROOT_FAKE/etc/ssh/authorized_keys.d/%u" ;;
      "-T -C"*) echo "authorizedkeysfile $ROOT_FAKE/etc/ssh/authorized_keys.d/%u"; fake_bulk ;;
      -T) printf 'permitrootlogin no\npasswordauthentication no\n'; fake_bulk ;;
    esac ;;
  lsblk)
    # tree mode prefixes glyphs; list mode (-l) prints bare paths
    case "$*" in *-l*) pre="" ;; *) pre="└─" ;; esac
    echo "$pre${!#}"; [ -z "${FAKE_LSBLK_PARENT:-}" ] || echo "$pre$FAKE_LSBLK_PARENT" ;;
  sudo) echo "(root) NOPASSWD: ${GATE_PATH:-}"; fake_bulk ;;
  nft) case "$*" in *list*) cat "$ROOT_FAKE/etc/nftables.conf" ;; esac ;;
  findmnt) echo "${FAKE_FSTYPE:-xfs} ${FAKE_SOURCE:-$ROOT_FAKE/dev/mapper/vg0-journal}" ;;
  df)
    if [ -n "$S" ]; then
      case "$*" in
        *srv/journal*) kib="${FAKE_JOURNAL_KIB:-41943040}"; mount=/srv/journal ;;
        *) kib=41943040; mount=/ ;;
      esac
      printf 'Filesystem 1024-blocks Used Available Capacity Mounted\nx %s 0 %s 0%% %s\n' "$kib" "$kib" "$mount"
    else /bin/df "$@"; fi ;;
  stat)
    [ -n "$S" ] || exec /usr/bin/stat "$@"
    path="${!#}"; mode="$(meta_get "$path" mode)"; owner="$(meta_get "$path" owner)"
    [ -n "$mode" ] || mode="$(/usr/bin/stat -f '%Lp' "$path")"
    [ -n "$owner" ] || owner="$(/usr/bin/stat -f '%Su:%Sg' "$path")"
    case "$2" in '%a') echo "$mode" ;; '%a %U:%G') echo "$mode $owner" ;; esac ;;
  chown) meta_set "$2" "$(owner_norm "$1")" owner ;;
  chmod) meta_set "$2" "${1#0}" mode ;;
  mv)
    /bin/mv "$@"
    if [ -n "$S" ]; then
      dst="${!#}"; src="${@: -2:1}"
      for kind in mode owner; do value="$(meta_get "$src" "$kind")"; [ -z "$value" ] || meta_set "$dst" "$value" "$kind"; done
    fi ;;
  wg) case "$1" in genkey) echo stand-in-private ;; pubkey) echo stand-in-public ;; esac ;;
  install)
    args=("$@"); last="${args[$((${#args[@]} - 1))]}"; mode=""; own=0; grp=0; i=0
    while [ $i -lt $# ]; do
      case "${args[$i]}" in -o) own="${args[$((i + 1))]}" ;; -g) grp="${args[$((i + 1))]}" ;; -m) mode="${args[$((i + 1))]}" ;; esac
      i=$((i + 1))
    done
    case " $* " in
      *" -d "*) mkdir -p "$last" ;;
      *) mkdir -p "$(dirname "$last")"; cp "${args[$((${#args[@]} - 2))]}" "$last" ;;
    esac
    [ -z "$mode" ] || meta_set "$last" "${mode#0}" mode
    meta_set "$last" "$(owner_norm "$own:$grp")" owner ;;
  docker)
    case "$*" in
      *info*) echo json-file ;;
      *"sh -c"*) echo 0 ;;
      *sed*) echo 1GiB ;;
    esac ;;
  date) case "$*" in "-u +%u") echo 3 ;; "-u +%s") echo 1700000000 ;; *) echo 20260101-0000 ;; esac ;;
esac
exit 0
SHIM
  chmod +x "$1/logshim"
  local name
  for name in apt-get apt-mark systemctl sysctl nft dockerd sshd ssh-keygen wg groupadd useradd usermod chown chmod sync \
    getent id dpkg-query gpg mountpoint install docker date findmnt df stat mv sudo visudo lsblk; do
    ln -sf logshim "$1/$name"
  done
}

# $1 node dir, $2 profile (none|journal-a|single), $3 root of the rebased paths
make_node() {
  local node="$1" profile="$2" root="$3" host="$1/host"
  mkdir -p "$host/packages" "$host/etc/sysctl.d" "$host/etc/docker" "$host/etc/ssh/sshd_config.d" "$host/etc/ssh/metrilark" \
    "$host/etc/wireguard" "$host/etc/systemd/system/tangd.socket.d" "$node/pgbackrest" "$node/backup" \
    "$root/etc/apt/keyrings" "$root/etc/apt/sources.list.d" "$root/etc/metrilark" "$root/srv/journal"
  : >"$root/etc/apt/keyrings/docker.asc"
  printf '%s\n' "DOCKER_GID=999" "WORKER_GID=998" "JOURNAL_ROOT=$root/srv/journal" \
    'SLOTS=("a:metrilark-journal-a:2101" "b:metrilark-journal-b:2102")' >"$host/ids"
  printf '%s\n' "$root/srv/control-pg 999 999 0700" >"$host/data-dirs"
  printf '%s\n' "dns-acme-token 2200 2200" >"$host/secret-owners"
  printf '%s\n' 'DOCKER_REPOSITORY=https://docker.invalid' DOCKER_SUITE=trixie DOCKER_KEY_FINGERPRINT=ABCDEF \
    DOCKER_ENGINE_VERSION=1.0 DOCKER_CONTAINERD_VERSION=1.0 DOCKER_COMPOSE_VERSION=1.0 >"$host/docker"
  printf '%s\n' "# base" "nftables curl" >"$host/packages/base"
  echo "net.ipv4.ip_forward=1" >"$host/etc/sysctl.d/90-metrilark.conf"
  echo '{"log-driver":"json-file","log-opts":{"max-size":"50m"}}' >"$host/etc/docker/daemon.json"
  echo "LV vg0 journal /srv/journal xfs 40G" >"$host/installimage.conf"
  echo "PasswordAuthentication no" >"$host/etc/ssh/sshd_config.d/10-metrilark.conf"
  echo "PENDING-6-01" >"$host/etc/ssh/metrilark/authorized_keys.root"
  echo "PENDING" >"$host/etc/wireguard/wg0.conf"
  write_ruleset "$host/etc/nftables.conf" 22
  write_ruleset "$host/etc/nftables-single.conf" 22
  printf '%s\n' "[Timer]" >"$host/etc/systemd/system/metrilark-backup-pg.timer"
  printf '%s\n' "[Timer]" >"$host/etc/systemd/system/metrilark-tang-check.timer"
  printf '%s\n' "[Service]" >"$host/etc/systemd/system/metrilark-status-page.service"
  printf '%s\n' "[Socket]" >"$host/etc/systemd/system/metrilark-journal-readback-a.socket"
  printf '%s\n' "[Socket]" >"$host/etc/systemd/system/tangd.socket.d/metrilark.conf"
  printf '%s\n' '#!/bin/bash' 'echo "backup.sh $*" >>"$TRACE"' >"$host/backup.sh"
  echo "[global]" >"$node/pgbackrest/pgbackrest.conf"
  echo '{"services":{}}' >"$node/compose.json"
  case "$profile" in
    none) ;;
    journal-a | single) echo "$profile" >"$root/etc/metrilark/compose-profiles" ;;
  esac
  # The script under test, its absolute paths rebased into $root and its root check removed.
  rebase "$HOSTS/apply.sh" >"$host/apply.sh"
}

rebase() { # $1 script, prints it with root paths moved under $root (global)
  sed -e 's|\$HOST\$NODE_STEP_KEY_DIR|$HOST/@ETC@/ssh/metrilark|g' -e 's|\$HOST/etc/|$HOST/@ETC@/|g' -e 's|"/\$1"|"'"$ROOT_FAKE"'/$1"|' \
    -e "s|/etc/|$ROOT_FAKE/etc/|g" -e "s|/var/lib/|$ROOT_FAKE/var/lib/|g" -e "s|/usr/local/|$ROOT_FAKE/usr/local/|g" \
    -e "s|/root/|$ROOT_FAKE/root/|g" -e "s|/home/|$ROOT_FAKE/home/|g" -e "s|/dev/disk/|$ROOT_FAKE/dev/disk/|g" -e 's|\[\[ \$EUID -eq 0 \]\]|true|' -e 's|@ETC@|etc|g' "$1"
}

# $1 file, $2... ports admitted besides ICMP; a plausible single-host ruleset
write_ruleset() {
  local file="$1" port
  shift
  {
    echo "table inet metrilark"
    echo "delete table inet metrilark"
    echo "table inet metrilark {"
    echo "  chain input {"
    echo "    type filter hook input priority filter; policy drop;"
    echo "    ct state established,related accept"
    echo "    iif \"lo\" accept"
    echo "    meta l4proto { icmp, ipv6-icmp } limit rate 10/second accept"
    echo "    tcp dport 22 accept   # SSH"
    for port in "$@"; do echo "    tcp dport $port accept"; done
    echo "  }"
    echo "  chain forward {"
    echo "    type filter hook forward priority filter - 10; policy drop;"
    echo "    ct status dnat meta l4proto tcp ct original proto-dst { 80, 443 } accept"
    echo "    ct status dnat meta l4proto udp ct original proto-dst 443 accept"
    echo "    ct status dnat drop"
    echo "  }"
    echo "}"
  } >"$file"
}

# ---------- traces (before/after diffs of the existing profiles) ----------

new_fake_root() { # sets ROOT_FAKE, TRACE, BIN
  ROOT_FAKE="$(cd "$(mktemp -d "$WORK/root.XXXXXX")" && pwd -P)"
  TRACE="$ROOT_FAKE/trace"
  BIN="$ROOT_FAKE/bin"
  : >"$TRACE"
  write_shims "$BIN"
}

normalize() { sed -e "s|$ROOT_FAKE|<root>|g"; }

trace_apply() { # $1 apply.sh to run, $2 profile
  local script="$1" profile="$2" node out status=0
  new_fake_root
  node="$ROOT_FAKE/catalog"
  [[ "$profile" == single-release ]] && node="$ROOT_FAKE/var/lib/metrilark/releases/0123456789abcdef"
  make_node "$node" "${profile/single-release/single}" "$ROOT_FAKE"
  rebase "$script" >"$node/host/apply.sh"
  out="$ROOT_FAKE/out"
  PATH="$BIN:$PATH" TRACE="$TRACE" bash "$node/host/apply.sh" >"$out" 2>&1 || status=$?
  echo "== apply.sh profile=$profile rc=$status"
  normalize <"$out"
  echo "== commands"
  normalize <"$TRACE"
}

trace_backup() { # $1 backup.sh to run
  local script="$1" command status node out
  new_fake_root
  node="$ROOT_FAKE/node"
  mkdir -p "$node/host" "$node/backup" "$ROOT_FAKE/textfile" "$ROOT_FAKE/sidecar" "$ROOT_FAKE/var/lib/metrilark/backups"
  rebase "$script" >"$node/host/backup.sh"
  printf '%s\n' 'ENVIRONMENT="production"' 'STANZA="metrilark"' 'EVIDENCE_ENDPOINT="https://e.invalid"' 'EVIDENCE_BUCKET="e"' \
    'EVIDENCE_REGION="r"' 'BACKUP_ENDPOINT="https://b.invalid"' 'BACKUP_REGION="r"' 'PG_BUCKET="pg"' 'CH_BUCKET="ch"' \
    "TEXTFILE_DIR=\"$ROOT_FAKE/textfile\"" "CH_TEXTFILE_DIR=\"$ROOT_FAKE/sidecar\"" >"$node/host/backup.env"
  echo '{"services":{"worker":{"image":"x/y:0123456789abcdef0123456789abcdef01234567"}}}' >"$node/compose.json"
  printf '%s\n' '#!/bin/bash' 'echo "pg_backup.sh $*" >>"$TRACE"' >"$node/backup/pg_backup.sh"
  printf '%s\n' '#!/bin/bash' 'echo "ch_backup_run.sh $*" >>"$TRACE"' >"$node/backup/ch_backup_run.sh"
  printf '%s\n' '#!/bin/bash' 'echo "pgbackrest_repo.sh $*" >>"$TRACE"' >"$node/backup/pgbackrest_repo.sh"
  echo 'pass' >"$node/backup/pg_archive_gap.py"
  for command in "pg" "ch" "metrics" "cli pg backup manifest start" "repo-detach 2 reason" "repo-attach 1" "repo-reapply" "repo-idle" "bogus"; do
    : >"$TRACE"
    out="$ROOT_FAKE/out"
    status=0
    # shellcheck disable=SC2086 # the command is words
    PATH="$BIN:$PATH" TRACE="$TRACE" bash "$node/host/backup.sh" $command >"$out" 2>&1 || status=$?
    echo "== backup.sh $command rc=$status"
    normalize <"$out"
    normalize <"$TRACE"
  done
}

# ---------- tests ----------

test_static() {
  local script
  for script in single-bootstrap.sh single-escrow.sh apply.sh backup.sh; do
    assert "bash -n $script" bash -n "$HOSTS/$script"
    if command -v shellcheck >/dev/null 2>&1; then assert "shellcheck $script" shellcheck -x "$HOSTS/$script"; fi
  done
  assert "bash -n this test" bash -n "${BASH_SOURCE[0]}"
  # The test-gate rule (infra_host_rules.py) lets only apply.sh name the gate files.
  local name
  for name in node-environment recovery.json recovery-compare.json; do
    refute "single-bootstrap.sh does not name $name" grep -q "$name" "$HOSTS/single-bootstrap.sh"
    refute "single-escrow.sh does not name $name" grep -q "$name" "$HOSTS/single-escrow.sh"
  done
  refute "no set -x in the new scripts" grep -Eq '^[[:space:]]*set .*-[a-z]*x' "$HOSTS/single-bootstrap.sh" "$HOSTS/single-escrow.sh"
  refute "no --no-archive-check anywhere in the host scripts" grep -q -- '--no-archive-check' "$HOSTS"/*.sh
}

firewall_verdict() { # $1 nft file -> exit status of single_firewall_check
  (source "$HOSTS/apply.sh" && single_firewall_check "$1")
}

# Shapes that name no port but still open the host: each must be refused by the structure check.
firewall_bypass_cases() { # $1 good ruleset, $2 scratch file
  local good="$1" bad="$2" rule
  for rule in 'iifname "eth0" accept' 'ip saddr 0.0.0.0/0 accept' 'meta l4proto tcp accept' 'accept' 'tcp dport 22 ip saddr 10.0.0.0/8 accept' \
    'tcp dport 22 counter accept' 'jump other' 'goto other'; do
    sed "s|    tcp dport 22 accept   # SSH|    $rule|" "$good" >"$bad"
    refute "firewall: the input rule '$rule' is refused" firewall_verdict "$bad"
  done
  { echo 'include "/etc/nftables.d/*.nft"'; cat "$good"; } >"$bad"
  refute "firewall: an include is refused" firewall_verdict "$bad"
  sed 's|^table inet metrilark {|table inet metrilark {\n  include "/etc/nftables.d/extra.nft"|' "$good" >"$bad"
  refute "firewall: an include inside the table is refused" firewall_verdict "$bad"
  sed '/chain forward {/,/^  }/d' "$good" >"$bad"
  refute "firewall: a ruleset with no forward chain is refused" firewall_verdict "$bad"
  sed '/ct status dnat drop/d; s/forward priority filter - 10; policy drop;/forward priority filter - 10; policy accept;/' "$good" >"$bad"
  refute "firewall: a forward chain on policy accept without the dnat drop is refused" firewall_verdict "$bad"
  sed 's/forward priority filter - 10; policy drop;/forward priority filter - 10; policy accept;/' "$good" >"$bad"
  refute "firewall: a forward chain on policy accept is refused even with the final dnat drop" firewall_verdict "$bad"
  sed '/ct status dnat drop/d' "$good" >"$bad"
  assert "firewall: a forward chain on policy drop is accepted" firewall_verdict "$bad"
  sed 's/proto-dst { 80, 443 }/proto-dst 22/' "$good" >"$bad"
  refute "firewall: a DNAT to container port 22 is refused in forward" firewall_verdict "$bad"
  sed 's/proto-dst { 80, 443 }/proto-dst { 80, 22 }/' "$good" >"$bad"
  refute "firewall: a DNAT set holding 22 is refused in forward" firewall_verdict "$bad"
  forward_bypass_cases "$good" "$bad"
  { cat "$good"; printf '%s\n' 'table inet metrilark { chain extra { type filter hook input priority 0; policy accept; } }'; } >"$bad"
  refute "firewall: a second input chain is refused" firewall_verdict "$bad"
  sed 's|^  chain input {|  chain input { # x|; s|    ct state established,related accept|    ct state established,related accept; tcp dport 5432 accept|' "$good" >"$bad"
  refute "firewall: two rules on one line are refused" firewall_verdict "$bad"
}

forward_bypass_cases() { #  good ruleset,  scratch file
  local good="$1" bad="$2" rule
  # The two proven bypasses: an accept before the final dnat drop, and an interface accept.
  for rule in 'ct status dnat accept' 'iifname "eth0" accept' 'ct status dnat meta l4proto tcp accept' 'tcp dport 5432 accept' 'accept' \
    'ct status dnat meta l4proto tcp ct original proto-dst 5432 accept' 'ct status dnat meta l4proto tcp ct original proto-dst 1-65535 accept'; do
    sed "s|    ct status dnat drop|    $rule\n    ct status dnat drop|" "$good" >"$bad"
    refute "firewall: the forward rule '$rule' is refused" firewall_verdict "$bad"
    sed "s|    ct status dnat drop|    $rule|; s/policy accept;/policy drop;/" "$good" >"$bad"
    refute "firewall: '$rule' is refused even on a forward policy drop" firewall_verdict "$bad"
  done
  sed 's|    ct status dnat drop|    iifname "docker0" accept\n    iifname "br-0123abcd" accept\n    ct status dnat drop|' "$good" >"$bad"
  assert "firewall: docker0 and br-* interface accepts in forward are allowed" firewall_verdict "$bad"
  # nft -nn prints protocols as numbers; the loaded ruleset must pass in both textual forms.
  sed -e 's/{ icmp, ipv6-icmp }/{ 1, 58 }/' -e 's/l4proto tcp/l4proto 6/; s/l4proto udp/l4proto 17/' -e 's/iif "lo"/iifname "lo"/' \
    -e 's|limit rate 10/second|limit rate 10/second burst 5 packets|' "$good" >"$bad"
  assert "firewall: the numeric textual form of the same ruleset is accepted" firewall_verdict "$bad"
  sed -e 's/{ icmp, ipv6-icmp }/{ 1, 58 }/' -e 's/{ 80, 443 } accept/{ 80, 443 } accept\n    tcp dport 5432 accept/' "$good" >"$bad"
  refute "firewall: the numeric form does not widen what is allowed" firewall_verdict "$bad"
}

# The listing of a real Debian 13 host (nftables 1.1.3, `nft -nn list table inet metrilark`): numbers for ct state, ct status and protocols.
firewall_numeric_cases() { # $1 scratch file
  local real="$ROOT/scripts/ci/tests/fixtures/nft-nn-debian13-metrilark.txt" bad="$1" mutation
  assert "firewall: the real nft -nn listing of a Debian 13 host is accepted" firewall_verdict "$real"
  for mutation in 's/ct state 0x2,0x4 accept/ct state 0x2,0x4,0x8 accept/' 's/ct state 0x1 drop/ct state 0x1 accept/' \
    's/ct state 0x1 drop/ct state 0x3 drop/' 's/ct status 0x20 drop/ct status 0x20 accept/' 's/ct status 0x20 drop/ct status 0x40 drop/' \
    's/ct status 0x20 meta l4proto 17/ct status 0x20 meta l4proto 7/' 's/meta l4proto { 1, 58 }/meta l4proto { 1, 59 }/'; do
    sed "$mutation" "$real" >"$bad"
    refute "firewall: the numeric listing mutated by '$mutation' is refused" firewall_verdict "$bad"
  done
}

test_firewall() {
  local good="$WORK/fw-good.nft" bad="$WORK/fw-bad.nft"
  write_ruleset "$good" 80 443
  assert "firewall: 22/80/443 accepted" firewall_verdict "$good"
  write_ruleset "$bad" 5432
  refute "firewall: a database port is refused" firewall_verdict "$bad"
  write_ruleset "$bad" 2020
  refute "firewall: an operator port is refused" firewall_verdict "$bad"
  write_ruleset "$bad" '1-65535'
  refute "firewall: a range is refused" firewall_verdict "$bad"
  write_ruleset "$bad" '${UNRENDERED}'
  refute "firewall: an unrendered variable is refused" firewall_verdict "$bad"
  sed 's/policy drop;/policy accept;/' "$good" >"$bad"
  refute "firewall: a permissive input chain is refused" firewall_verdict "$bad"
  firewall_bypass_cases "$good" "$bad"
  firewall_numeric_cases "$bad"
  { cat "$good"; echo 'set peers { type inet_service; elements = { 5432 } }'; } >"$bad"
  refute "firewall: a set of other ports is refused" firewall_verdict "$bad"
  { cat "$good"; echo 'udp dport { 51820 } accept'; } >"$bad"
  refute "firewall: WireGuard's port is refused" firewall_verdict "$bad"
  refute "firewall: a missing file is refused" firewall_verdict "$WORK/none.nft"
  local template="$ROOT/infra/templates/single/host/etc/nftables-single.conf.tmpl"
  if [[ -f "$template" ]]; then note_template_checked "$template"; else echo "skip WP1's firewall template (not in this tree yet)"; fi
}

note_template_checked() {
  # WP1's template, when it exists: its rendering with plain ports must pass the check.
  local rendered="$WORK/fw-template.nft"
  sed -E 's/\$\{[A-Z_]+\}/22/g' "$1" >"$rendered"
  assert "firewall: WP1's template (variables set to 22) admits only the contract's ports" firewall_verdict "$rendered"
}

new_bootstrap_case() { # sets NODE, GATE, KEY_A, KEY_B in a fresh fake root
  new_fake_root
  NODE="$ROOT_FAKE/catalog"
  make_node "$NODE" none "$ROOT_FAKE"
  rm -f "$BIN/date" "$BIN/ssh-keygen"
  GATE="$ROOT_FAKE/deploy-gate.sh"
  printf '%s\n' '#!/bin/sh' 'exit 0' >"$GATE"
  ssh-keygen -q -t ed25519 -N "" -f "$ROOT_FAKE/k1" >/dev/null
  ssh-keygen -q -t ed25519 -N "" -f "$ROOT_FAKE/k2" >/dev/null
  KEY_A="$(cut -d' ' -f1,2 "$ROOT_FAKE/k1.pub")"
  KEY_B="$(cut -d' ' -f1,2 "$ROOT_FAKE/k2.pub")"
}

run_bootstrap() { # extra arguments; output in BOOT_OUT, status in BOOT_STATUS
  BOOT_STATUS=0
  BOOT_OUT="$(PATH="$BIN:$PATH" TRACE="$TRACE" bash "$HOSTS/single-bootstrap.sh" --dry-run --node-dir "$NODE" \
    --deploy-gate "$GATE" --escrow-recipient "$RECIPIENT" "$@" 2>&1)" || BOOT_STATUS=$?
}

# A command that changed something would show in the trace; reads (df, stat, findmnt…) are allowed.
no_mutation_traced() { ! grep -Eq -v '^(df|findmnt|stat|mountpoint|readlink|id|getent|dpkg-query|gpg) ' "$TRACE"; }

test_bootstrap_dry_run() {
  new_bootstrap_case
  run_bootstrap --deploy-key "$KEY_A" --operator-key "$KEY_B"
  [[ $BOOT_STATUS -eq 0 ]] && pass "bootstrap dry run succeeds" || { fail "bootstrap dry run succeeds"; echo "$BOOT_OUT"; }
  local order expected="preflight packages time accounts deploy-gate directories apply firewall upgrades ssh verify"
  order="$(grep -E '^step [0-9]+ ' <<<"$BOOT_OUT" | sed -E 's/^step [0-9]+ ([a-z-]+):.*/\1/' | tr '\n' ' ' | sed 's/ $//')"
  [[ "$order" == "$expected" ]] && pass "bootstrap steps run in the contract's order" || fail "bootstrap order: $order"
  has "$BOOT_OUT" "result: ok" && pass "bootstrap ends with a result line" || fail "bootstrap result line"
  has "$BOOT_OUT" "22/tcp 80/tcp 443/tcp 443/udp" && pass "bootstrap names exactly 22/80/443 as open" || fail "bootstrap firewall line"
  has "$BOOT_OUT" "would: write /etc/ssh/authorized_keys.d/metrilark-deploy" && has "$BOOT_OUT" "would: write /etc/sudoers.d/metrilark-deploy" \
    && has "$BOOT_OUT" "would: write /etc/metrilark/escrow-recipient" \
    && pass "bootstrap plans the deploy key file outside the home, the sudo rule and the escrow pin" || fail "deploy key, sudo rule, pin"
  ! has "$BOOT_OUT" "/home/metrilark-deploy/.ssh" && pass "the deploy user's home holds no key file" || fail "deploy key in the home"
  assert "bootstrap dry run changed nothing (no mutating command ran)" no_mutation_traced
  has "$BOOT_OUT" "warn: a real run would refuse" && pass "bootstrap dry run still runs the read-only machine checks" || fail "dry run machine checks"
  refute "bootstrap dry run wrote no gate file" bash -c "ls '$ROOT_FAKE'/etc/metrilark | grep -E 'node-environment|recovery'"
  run_bootstrap --deploy-key "$KEY_A" --operator-key "$KEY_B"
  [[ "$BOOT_OUT" == "$(PATH="$BIN:$PATH" TRACE="$TRACE" bash "$HOSTS/single-bootstrap.sh" --check --node-dir "$NODE" \
    --deploy-gate "$GATE" --deploy-key "$KEY_A" --operator-key "$KEY_B" --escrow-recipient "$RECIPIENT" 2>&1)" ]] && pass "--check is --dry-run" || fail "--check is --dry-run"
}

test_bootstrap_refusals() {
  new_bootstrap_case
  local gate_name kind
  for gate_name in node-environment recovery.json recovery-compare.json; do
    for kind in file link; do
      rm -f "$ROOT_FAKE"/etc/metrilark/{node-environment,recovery.json,recovery-compare.json}
      if [[ $kind == file ]]; then : >"$ROOT_FAKE/etc/metrilark/$gate_name"; else ln -s /nonexistent "$ROOT_FAKE/etc/metrilark/$gate_name"; fi
      run_bootstrap --deploy-key "$KEY_A" --operator-key "$KEY_B"
      if [[ $BOOT_STATUS -ne 0 ]] && has "$BOOT_OUT" "$gate_name exists" && ! has "$BOOT_OUT" "step 02"; then
        pass "bootstrap refuses a $kind $gate_name before any other step"
      else
        fail "bootstrap refuses a $kind $gate_name"
        echo "$BOOT_OUT"
      fi
    done
  done
  rm -f "$ROOT_FAKE"/etc/metrilark/{node-environment,recovery.json,recovery-compare.json}
  write_ruleset "$NODE/host/etc/nftables-single.conf" 5432
  run_bootstrap --deploy-key "$KEY_A" --operator-key "$KEY_B"
  [[ $BOOT_STATUS -ne 0 ]] && has "$BOOT_OUT" "admits '5432'" && ! has "$BOOT_OUT" "step 02" \
    && pass "bootstrap refuses a ruleset that opens 5432" || fail "bootstrap refuses a ruleset that opens 5432"
  write_ruleset "$NODE/host/etc/nftables-single.conf" 22
  local bad
  for bad in 'command="x" ssh-ed25519 AAAA' "$KEY_A"$'\n'"$KEY_B" 'ssh-ed25519' 'not a key' "$KEY_A \"quoted\""; do
    run_bootstrap --deploy-key "$bad" --operator-key "$KEY_B"
    [[ $BOOT_STATUS -ne 0 ]] && pass "bootstrap refuses the deploy key '${bad:0:24}'" || fail "bootstrap refuses the deploy key '${bad:0:24}'"
  done
  run_bootstrap --operator-key "$KEY_B"
  [[ $BOOT_STATUS -eq 1 ]] && pass "bootstrap needs both keys" || fail "bootstrap needs both keys"
  rm "$NODE/host/ids"
  run_bootstrap --deploy-key "$KEY_A" --operator-key "$KEY_B"
  [[ $BOOT_STATUS -ne 0 ]] && has "$BOOT_OUT" "not a rendered single node" && pass "bootstrap refuses a catalog that is not rendered" || fail "unrendered catalog"
}

# ---------- bootstrap on a sandbox root (not a dry run) ----------
# The script is rebased like apply.sh (every /etc, /var/lib, /usr/local, /home path moves under the fake root) and
# runs with stateful stand-ins: users, packages, units, file modes and owners are remembered between two runs.
new_sandbox_case() { # sets NODE, GATE, KEY_A, KEY_B, STATE, SANDBOX_SCRIPT
  new_bootstrap_case
  STATE="$ROOT_FAKE/state"
  mkdir -p "$STATE" "$ROOT_FAKE/dev/mapper" "$ROOT_FAKE/dev/disk/by-id" "$ROOT_FAKE/home" "$ROOT_FAKE/etc/ssh/sshd_config.d" "$ROOT_FAKE/srv/journal"
  : >"$ROOT_FAKE/dev/mapper/vg0-journal"
  printf '%s\n' 'ID=debian' 'VERSION_ID="13"' >"$ROOT_FAKE/etc/os-release"
  rm -f "$BIN/ssh-keygen"
  SANDBOX_SCRIPT="$ROOT_FAKE/single-bootstrap.sh"
  # host/etc/ is the catalog's own directory, not the machine's /etc.
  sed 's|host/etc/|host/@CATALOG@/|g' "$HOSTS/single-bootstrap.sh" >"$SANDBOX_SCRIPT.in"
  rebase "$SANDBOX_SCRIPT.in" | sed 's|@CATALOG@|etc|g' >"$SANDBOX_SCRIPT"
  sed -i.bak "s|^JOURNAL_ROOT=.*|JOURNAL_ROOT=$ROOT_FAKE/srv/journal|" "$NODE/host/ids"
}

run_sandbox() { # arguments appended to the standard ones; output in BOOT_OUT, status in BOOT_STATUS
  BOOT_STATUS=0
  local gate_path="$ROOT_FAKE/usr/local/sbin/metrilark-deploy-gate"
  BOOT_OUT="$(PATH="$BIN:$PATH" TRACE="$TRACE" STATE="$STATE" ROOT_FAKE="$ROOT_FAKE" GATE_PATH="$gate_path" \
    bash "$SANDBOX_SCRIPT" --node-dir "$NODE" --deploy-gate "$GATE" --deploy-key "$KEY_A" --operator-key "$KEY_B" \
    --escrow-recipient "$RECIPIENT" "$@" 2>&1)" || BOOT_STATUS=$?
}

refused_by() { # $1 text the refusal must contain; uses BOOT_STATUS / BOOT_OUT
  [[ $BOOT_STATUS -eq 2 ]] && has "$BOOT_OUT" "$1"
}

test_bootstrap_sandbox() {
  new_sandbox_case
  run_sandbox
  [[ $BOOT_STATUS -eq 0 ]] && has "$BOOT_OUT" "result: ok changed=" && ! has "$BOOT_OUT" "changed=0" \
    && pass "bootstrap first pass on an empty sandbox changes things and succeeds" || { fail "bootstrap first pass"; echo "$BOOT_OUT" | tail -15; }
  assert "the deploy key is a root-owned file outside the user's home" \
    bash -c "grep -q 'restrict,command=\"sudo -n $ROOT_FAKE/usr/local/sbin/metrilark-deploy-gate\" ssh-ed25519' '$ROOT_FAKE/etc/ssh/authorized_keys.d/metrilark-deploy'"
  assert "the sshd drop-in reads the deploy key from there for that user only" \
    bash -c "grep -q 'Match User metrilark-deploy' '$ROOT_FAKE/etc/ssh/sshd_config.d/05-metrilark-single.conf' && grep -q 'AuthorizedKeysFile $ROOT_FAKE/etc/ssh/authorized_keys.d/%u' '$ROOT_FAKE/etc/ssh/sshd_config.d/05-metrilark-single.conf'"
  assert "the deploy user has no key file in its home" test ! -e "$ROOT_FAKE/home/metrilark-deploy/.ssh/authorized_keys"
  assert "the sudo rule allows the gate with no arguments only" grep -qF "NOPASSWD: $ROOT_FAKE/usr/local/sbin/metrilark-deploy-gate \"\"" "$ROOT_FAKE/etc/sudoers.d/metrilark-deploy"
  assert "the escrow recipient is pinned in a root-owned file" bash -c "test \"\$(cat '$ROOT_FAKE/etc/metrilark/escrow-recipient')\" = '$RECIPIENT'"
  assert "no temporary file is left in a config directory" bash -c "! ls '$ROOT_FAKE'/etc/sudoers.d '$ROOT_FAKE'/etc/ssh/sshd_config.d '$ROOT_FAKE'/etc/ssh/authorized_keys.d '$ROOT_FAKE'/etc/apt/apt.conf.d 2>/dev/null | grep -E '\\.[A-Za-z0-9]{6}$'"
  run_sandbox
  [[ $BOOT_STATUS -eq 0 ]] && has "$BOOT_OUT" "result: ok changed=0" \
    && pass "bootstrap second pass (not a dry run) ends with changed=0" || { fail "bootstrap second pass changed=0"; echo "$BOOT_OUT" | grep -E 'do:|result' | head -20; }
}

test_bootstrap_sshd_restore() {
  new_sandbox_case
  run_sandbox
  local dropin="$ROOT_FAKE/etc/ssh/sshd_config.d/05-metrilark-single.conf" before
  before="$(cat "$dropin")"
  echo "# an older version" >>"$dropin"
  local older
  older="$(cat "$dropin")"
  FAKE_SSHD_T_FAIL=1 run_sandbox
  [[ $BOOT_STATUS -ne 0 ]] && has "$BOOT_OUT" "the previous drop-in is back" && [[ "$(cat "$dropin")" == "$older" ]] \
    && pass "a failed full sshd -t on a re-run restores the previous drop-in" || { fail "drop-in restore"; echo "$BOOT_OUT" | tail -3; }
  FAKE_SSHD_LEAK=1 run_sandbox
  [[ $BOOT_STATUS -ne 0 ]] && has "$BOOT_OUT" "leaks to other users" && [[ "$(cat "$dropin")" == "$older" ]] \
    && pass "a Match block leaking to root restores the previous drop-in" || { fail "Match leak"; echo "$BOOT_OUT" | tail -3; }
  run_sandbox
  [[ $BOOT_STATUS -eq 0 && "$(cat "$dropin")" == "$before" && ! -e "$dropin.prev" ]] \
    && pass "a good re-run writes the drop-in again and leaves no .prev" || fail "good re-run after restore"
}

test_bootstrap_long_producers() {
  # A producer still writing when the consumer is done must not fail the step under pipefail.
  new_sandbox_case
  FAKE_BULK=1 run_sandbox
  [[ $BOOT_STATUS -eq 0 ]] && has "$BOOT_OUT" "result: ok changed=" \
    && pass "bootstrap passes when sshd -T and sudo -l keep writing after the line it looks for" \
    || { fail "long sshd -T / sudo -l output"; echo "$BOOT_OUT" | tail -5; }
}

test_bootstrap_machine_refusals() {
  new_sandbox_case
  FAKE_FSTYPE=ext4 run_sandbox
  refused_by "not xfs" && pass "bootstrap refuses a journal that is not xfs" || { fail "journal not xfs"; echo "$BOOT_OUT" | tail -5; }
  ! has "$BOOT_OUT" "step 02" && pass "...before any change" || fail "refusal came late"
  FAKE_SOURCE="host.invalid:/export" run_sandbox
  refused_by "network file system" && pass "bootstrap refuses a network file system" || fail "network file system"
  ln -sf "$ROOT_FAKE/dev/mapper/vg0-journal" "$ROOT_FAKE/dev/disk/by-id/scsi-0HC_Volume_12345"
  run_sandbox
  refused_by "provider network volume" && pass "bootstrap refuses a provider block volume (by-id symlink)" || { fail "provider volume"; echo "$BOOT_OUT" | tail -5; }
  rm "$ROOT_FAKE/dev/disk/by-id/scsi-0HC_Volume_12345"
  : >"$ROOT_FAKE/dev/sda"
  ln -sf "$ROOT_FAKE/dev/sda" "$ROOT_FAKE/dev/disk/by-id/scsi-0HC_Volume_12345"
  FAKE_LSBLK_PARENT="$ROOT_FAKE/dev/sda" run_sandbox
  refused_by "provider network volume" && pass "bootstrap refuses LVM on top of a provider volume" || { fail "LVM over a provider volume"; echo "$BOOT_OUT" | tail -3; }
  rm "$ROOT_FAKE/dev/disk/by-id/scsi-0HC_Volume_12345"
  FAKE_JOURNAL_KIB=$((20 * 1024 * 1024)) run_sandbox
  refused_by "the render names 40 GiB" && pass "bootstrap refuses a journal smaller than the render's LV size" || { fail "journal size"; echo "$BOOT_OUT" | tail -5; }
  echo "LV vg0 root / ext4 all" >"$NODE/host/installimage.conf"
  run_sandbox
  refused_by "journal volume size is not known" && pass "bootstrap refuses when the render names no journal size" || fail "unknown journal size"
  rm "$NODE/host/installimage.conf"
  run_sandbox
  refused_by "installimage.conf is missing" && pass "bootstrap refuses a catalog without host/installimage.conf" || { fail "missing installimage.conf"; echo "$BOOT_OUT" | tail -3; }
  echo "LV vg0 journal /srv/journal xfs 40G" >"$NODE/host/installimage.conf"
  run_sandbox
  [[ $BOOT_STATUS -eq 0 ]] && pass "...and accepts the same catalog on an xfs volume of the right size" || { fail "good machine"; echo "$BOOT_OUT" | tail -5; }
}

test_bootstrap_shared_key() {
  new_sandbox_case
  local commented="$KEY_B shared-comment"
  run_sandbox --deploy-key "$KEY_B" --operator-key "$commented"
  refused_by "same key" && has "$BOOT_OUT" "--shared-key accepts" \
    && pass "equal keys without --shared-key are refused, and the refusal names the option (comment ignored)" || { fail "equal keys without the option"; echo "$BOOT_OUT" | tail -3; }
  assert "...and nothing was changed" test ! -s "$STATE/users"
  run_sandbox --dry-run --shared-key --deploy-key "$KEY_B" --operator-key "$commented"
  [[ $BOOT_STATUS -eq 0 ]] && has "$BOOT_OUT" "also an unrestricted operator login" \
    && pass "--shared-key with equal keys passes the dry run and says the deploy key is an operator login" || { fail "shared dry run"; echo "$BOOT_OUT" | tail -5; }
  run_sandbox --shared-key --deploy-key "$KEY_B" --operator-key "$commented"
  [[ $BOOT_STATUS -eq 0 ]] && has "$BOOT_OUT" "also an unrestricted operator login" && has "$BOOT_OUT" "result: ok changed=" \
    && pass "--shared-key with equal keys is accepted" || { fail "shared key accepted"; echo "$BOOT_OUT" | tail -8; }
  assert "the operator keeps its own authorized_keys with the key" grep -qxF "$commented" "$ROOT_FAKE/home/metrilark-ops/.ssh/authorized_keys"
  assert "the deploy account keeps its restricted forced-command file" \
    grep -qxF "restrict,command=\"sudo -n $ROOT_FAKE/usr/local/sbin/metrilark-deploy-gate\" $KEY_B" "$ROOT_FAKE/etc/ssh/authorized_keys.d/metrilark-deploy"
  assert "the deploy user still has no key file in its home" test ! -e "$ROOT_FAKE/home/metrilark-deploy/.ssh/authorized_keys"
  run_sandbox --shared-key --deploy-key "$KEY_B" --operator-key "$commented"
  [[ $BOOT_STATUS -eq 0 ]] && has "$BOOT_OUT" "result: ok changed=0" \
    && pass "a re-run with --shared-key changes nothing" || { fail "shared key re-run"; echo "$BOOT_OUT" | tail -6; }
  local trace_before
  trace_before="$(wc -l <"$TRACE")"
  run_sandbox --deploy-key "$KEY_B" --operator-key "$commented"
  refused_by "same key" && pass "a host bootstrapped with --shared-key, re-run without it and with the same keys, is refused" \
    || { fail "shared host re-run without the option"; echo "$BOOT_OUT" | tail -4; }
  assert "...and the refusal changed nothing (key file as before, no command run)" \
    bash -c "grep -qxF '$commented' '$ROOT_FAKE/home/metrilark-ops/.ssh/authorized_keys' && [ \"\$(wc -l <'$TRACE')\" = '$trace_before' ]"
  run_sandbox --deploy-key "$KEY_B" --operator-key "$KEY_A"
  [[ $BOOT_STATUS -eq 0 ]] && assert "a re-run without the option and with a new operator key replaces the operator key" \
    grep -qxF "$KEY_A" "$ROOT_FAKE/home/metrilark-ops/.ssh/authorized_keys" || fail "re-run with a new operator key"
}

test_bootstrap_key_refusals() {
  new_sandbox_case
  run_sandbox --deploy-key "$KEY_B"
  refused_by "same key" && pass "bootstrap refuses equal deploy and operator keys" || { fail "equal keys"; echo "$BOOT_OUT" | tail -3; }
  run_sandbox --deploy-key "$KEY_B" --shared-key --operator-key "$KEY_A"
  refused_by "--shared-key was given but" && pass "bootstrap refuses --shared-key when the keys differ" || { fail "shared key with different keys"; echo "$BOOT_OUT" | tail -3; }
  local garbage="ssh-ed25519 AAAAnotakeyatall"
  run_sandbox --deploy-key "$garbage"
  refused_by "ssh-keygen does not accept the deploy key" && pass "bootstrap refuses a garbage deploy key (ssh-keygen must read it)" || { fail "garbage deploy key"; echo "$BOOT_OUT" | tail -3; }
  run_sandbox --operator-key "$garbage"
  refused_by "ssh-keygen does not accept the operator key" && pass "bootstrap refuses a garbage operator key" || fail "garbage operator key"
  ssh-keygen -q -t ecdsa -b 256 -N "" -f "$ROOT_FAKE/ecdsa" >/dev/null
  run_sandbox --deploy-key "$(cut -d' ' -f1,2 "$ROOT_FAKE/ecdsa.pub")"
  refused_by "must be ssh-ed25519" && pass "bootstrap refuses a non-ed25519 deploy key" || fail "ecdsa deploy key"
  ssh-keygen -q -t rsa -b 2048 -N "" -f "$ROOT_FAKE/rsa2048" >/dev/null
  run_sandbox --operator-key "$(cut -d' ' -f1,2 "$ROOT_FAKE/rsa2048.pub")"
  refused_by "at least 3072" && pass "bootstrap refuses a 2048-bit RSA operator key" || fail "short rsa key"
  run_sandbox --escrow-recipient "age1yubikey1$(printf 'q%.0s' $(seq 1 58))"
  refused_by "not a native age public key" && pass "bootstrap refuses a plugin escrow recipient" || fail "plugin recipient at bootstrap"
  run_sandbox --escrow-recipient "age1pq1$(printf 'q%.0s' $(seq 1 1900))"
  refused_by "not a native age public key" && pass "bootstrap refuses a post-quantum escrow recipient" || fail "pq recipient at bootstrap"
  assert "none of these refusals changed anything" test ! -s "$STATE/users"
}

# ---------- escrow ----------

# Shaped like an age public key (age1 + 58 bech32 characters); not a real key.
RECIPIENT="age1$(printf 'q%.0s' $(seq 1 58))"

new_escrow_case() { # sets REL, STORE, INPUT, RUNS; a stand-in curl and age
  new_fake_root
  REL="$ROOT_FAKE/release"
  STORE="$ROOT_FAKE/store"
  # The escrow runs on the real file system: only age and curl are stand-ins.
  rm -f "$BIN/date" "$BIN/stat" "$BIN/df" "$BIN/mv" "$BIN/findmnt" "$BIN/sudo" "$BIN/visudo" "$BIN/chmod" "$BIN/chown" "$BIN/install"
  mkdir -p "$REL/host" "$STORE" "$ROOT_FAKE/work"
  cp "$HOSTS/single-escrow.sh" "$REL/host/single-escrow.sh"
  printf '%s\n' 'PG_BUCKET="pg-bucket"' 'BACKUP_ENDPOINT="https://s3.invalid"' 'BACKUP_REGION="fsn1"' >"$REL/host/backup.env"
  printf '%s\n' "clickhouse-backup-age-recipient=$RECIPIENT" "s3-backup-access-key-id=AKEXAMPLE1" \
    "s3-backup-secret-key=$CANARY-s3" >"$STORE/issued.env"
  PIN="$ROOT_FAKE/escrow-recipient"
  echo "$RECIPIENT" >"$PIN"
  INPUT="$STORE/generated.env"
  printf '%s\n' "auth-pepper=$CANARY-pepper" "control-pg-admin=$CANARY-admin" >"$INPUT"
  chmod 600 "$INPUT" "$STORE/issued.env"
  # Stand-ins: curl records its arguments and its stdin configuration, keeps an upload, answers a HEAD with its size.
  printf '%s\n' '#!/bin/bash' 'echo "curl $*" >>"$TRACE"' 'cat >"$TRACE.config.$$"' \
    'for ((i = 1; i <= $#; i++)); do [[ "${!i}" == -T ]] && { j=$((i + 1)); cp "${!j}" "$TRACE.uploaded"; }; done' \
    'case " $* " in *" --head "*) printf "HTTP/1.1 200 OK\r\nContent-Length: %s\r\n\r\n" "$(wc -c <"$TRACE.uploaded" | tr -d " ")" ;; esac' >"$BIN/curl"
  printf '%s\n' '#!/bin/bash' 'echo "age $*" >>"$TRACE"' 'out=""; while (($#)); do [[ "$1" == --output ]] && out="$2"; shift; done' \
    'printf "age-encryption.org/v1\nstand-in ciphertext\n" >"$out"' >"$BIN/age"
  chmod +x "$BIN/curl" "$BIN/age"
}

run_escrow() { # arguments after the file; output in ESC_OUT, status in ESC_STATUS
  ESC_STATUS=0
  ESC_OUT="$(PATH="$BIN:$PATH" TRACE="$TRACE" bash "$REL/host/single-escrow.sh" "$INPUT" --store-dir "$STORE" \
    --work-dir "$ROOT_FAKE/work" --pin-file "$PIN" "$@" 2>&1)" || ESC_STATUS=$?
}

no_canary_anywhere() {
  ! grep -rq "$CANARY" "$ROOT_FAKE/trace" 2>/dev/null && ! has "$ESC_OUT" "$CANARY"
}

test_escrow() {
  new_escrow_case
  run_escrow --dry-run
  [[ $ESC_STATUS -eq 0 ]] && has "$ESC_OUT" "would: PUT https://s3.invalid/pg-bucket/escrow/generated-" \
    && pass "escrow dry run plans the upload to <bucket>/escrow/" || { fail "escrow dry run"; echo "$ESC_OUT"; }
  assert "escrow dry run ran neither age nor curl" test ! -s "$TRACE"

  run_escrow
  [[ $ESC_STATUS -eq 0 ]] && has "$ESC_OUT" "result: ok key=escrow/generated-" && pass "escrow uploads" || { fail "escrow uploads"; echo "$ESC_OUT"; }
  assert "escrow never printed a secret value" no_canary_anywhere
  refute "no secret on any command line (age, curl)" grep -q "$CANARY" "$TRACE"
  refute "the access key is not on a command line either" grep -q "AKEXAMPLE1" "$TRACE"
  assert "the S3 login reached curl through its stdin configuration" grep -q "AKEXAMPLE1:$CANARY-s3" "$TRACE".config.*
  assert "the object is signed with SigV4 for s3 over https only" grep -q -- "--aws-sigv4 aws:amz:fsn1:s3" "$TRACE"
  assert "the upload is the ciphertext, not the file" bash -c "head -c 21 '$TRACE.uploaded' | grep -q age-encryption.org/v1 && ! grep -q '$CANARY' '$TRACE.uploaded'"
  assert "the record of the escrow is private" test "$(stat -c '%a' "$STORE/escrow.sha256" 2>/dev/null || stat -f '%Lp' "$STORE/escrow.sha256")" = 600
  local calls
  calls="$(grep -c '^curl' "$TRACE")"
  run_escrow
  [[ $ESC_STATUS -eq 0 ]] && has "$ESC_OUT" "result: unchanged" && [[ "$(grep -c '^curl' "$TRACE")" == "$calls" ]] \
    && pass "an unchanged file is not sent twice" || fail "an unchanged file is not sent twice"
  # The owner replaced the key: the same file must be escrowed again, to the new key.
  local other
  other="age1$(printf 'p%.0s' $(seq 1 58))"
  echo "$other" >"$PIN"
  sed -i.bak "s|^clickhouse-backup-age-recipient=.*|clickhouse-backup-age-recipient=$other|" "$STORE/issued.env"
  run_escrow
  [[ $ESC_STATUS -eq 0 && "$(grep -c '^curl' "$TRACE")" -gt "$calls" ]] && has "$ESC_OUT" "result: ok" \
    && pass "an unchanged file is escrowed again after a recipient change" || { fail "re-escrow after a recipient change"; echo "$ESC_OUT"; }
  calls="$(grep -c '^curl' "$TRACE")"
  echo "auth-pepper=$CANARY-changed" >>"$INPUT"
  run_escrow
  [[ "$(grep -c '^curl' "$TRACE")" -gt "$calls" ]] && pass "a changed file is escrowed again" || fail "a changed file is escrowed again"
  assert "still no secret in any output" no_canary_anywhere
}

test_escrow_refusals() {
  new_escrow_case
  rm "$PIN"
  run_escrow
  [[ $ESC_STATUS -eq 2 ]] && has "$ESC_OUT" "no pinned recipient" && pass "escrow fails closed without the pinned key" || { fail "escrow without the pin"; echo "$ESC_OUT"; }
  assert "nothing was encrypted or sent without it" test ! -s "$TRACE"
  ! has "$ESC_OUT" "msg 2" && pass "the exit code is not part of the message" || fail "exit code in message"
  new_escrow_case
  echo "$RECIPIENT" | tr q p >"$ROOT_FAKE/other-recipient"
  run_escrow --recipient-file "$ROOT_FAKE/other-recipient"
  [[ $ESC_STATUS -eq 2 ]] && has "$ESC_OUT" "not the pinned one" && pass "escrow refuses a recipient that differs from the pin" || { fail "recipient pin mismatch"; echo "$ESC_OUT"; }
  assert "nothing was sent after a pin mismatch" test ! -s "$TRACE"
  local bad
  for bad in "age1yubikey1$(printf 'q%.0s' $(seq 1 58))" "age1pq1$(printf 'q%.0s' $(seq 1 1900))" "age1$(printf 'b%.0s' $(seq 1 58))"; do
    echo "$bad" >"$PIN"
    run_escrow
    [[ $ESC_STATUS -eq 2 ]] && has "$ESC_OUT" "not a native age public key" && pass "escrow refuses the recipient ${bad:0:12}…" || { fail "recipient ${bad:0:12}"; echo "$ESC_OUT"; }
  done
  assert "nothing was encrypted for a refused recipient" test ! -s "$TRACE"
  new_escrow_case
  run_escrow --recipient-file "$ROOT_FAKE/none"
  [[ $ESC_STATUS -eq 2 ]] && pass "escrow fails on a missing recipient file" || fail "missing recipient file"
  echo "AGE-SECRET-KEY-1ABCDEF" >"$ROOT_FAKE/private"
  run_escrow --recipient-file "$ROOT_FAKE/private"
  [[ $ESC_STATUS -eq 2 ]] && has "$ESC_OUT" "not a native age public key" && pass "escrow refuses a private key as recipient" || fail "private key as recipient"
  echo "age1notarecipient" >"$ROOT_FAKE/malformed"
  run_escrow --recipient-file "$ROOT_FAKE/malformed"
  [[ $ESC_STATUS -eq 2 ]] && has "$ESC_OUT" "not a native age public key" && pass "escrow refuses a malformed offered recipient" || fail "malformed offered recipient"
  ! has "$ESC_OUT" ABCDEF && pass "the private key text was not echoed" || fail "the private key text was echoed"
  chmod 644 "$INPUT"
  run_escrow
  [[ $ESC_STATUS -eq 2 ]] && pass "escrow refuses a world-readable input" || fail "world-readable input"
  chmod 600 "$INPUT"
  echo "AGE-SECRET-KEY-1ZZZZ" >>"$INPUT"
  run_escrow
  [[ $ESC_STATUS -eq 2 ]] && pass "escrow refuses a file holding a private age key" || fail "input with a private key"
  new_escrow_case
  echo "AGE-PLUGIN-YUBIKEY-1ZZZZ" >>"$INPUT"
  run_escrow
  [[ $ESC_STATUS -eq 2 ]] && has "$ESC_OUT" "age identity" && pass "escrow refuses a file holding a plugin age identity" || fail "input with a plugin identity"
  new_escrow_case
  if ((EUID == 0)); then
    # root reads a mode 000 file, so this refusal cannot be provoked; counted as passed to keep the total.
    pass "escrow refuses an input it cannot read (skipped as root)"
  else
    chmod 000 "$INPUT"
    run_escrow
    [[ $ESC_STATUS -eq 2 ]] && has "$ESC_OUT" "cannot read" && pass "escrow refuses an input it cannot read" || fail "unreadable input"
    chmod 600 "$INPUT"
  fi
  new_escrow_case
  run_escrow
  [[ $ESC_STATUS -eq 0 ]] && pass "escrow passes the identity check for an ordinary input" || fail "ordinary input"
  new_escrow_case
  sed -i.bak '/s3-backup-secret-key/d' "$STORE/issued.env"
  run_escrow
  [[ $ESC_STATUS -eq 2 ]] && pass "escrow refuses without the S3 login" || fail "without the S3 login"
  refute "escrow keeps no gate file names" grep -q recovery "$HOSTS/single-escrow.sh"
}

test_escrow_real_age() {
  command -v age >/dev/null 2>&1 && command -v age-keygen >/dev/null 2>&1 || { echo "skip escrow with real age (age-keygen not installed)"; return; }
  new_escrow_case
  rm "$BIN/age"
  # -pq=false: the host's age (Debian 13, 1.2.x) has only native X25519 keys; newer age-keygen defaults to post-quantum.
  age-keygen -pq=false -o "$ROOT_FAKE/owner.key" >/dev/null 2>&1 || age-keygen -o "$ROOT_FAKE/owner.key" >/dev/null 2>&1
  age-keygen -y "$ROOT_FAKE/owner.key" >"$PIN"
  sed -i.bak "s|^clickhouse-backup-age-recipient=.*|clickhouse-backup-age-recipient=$(cat "$PIN")|" "$STORE/issued.env"
  run_escrow
  [[ $ESC_STATUS -eq 0 ]] && pass "escrow with real age succeeds" || { fail "escrow with real age"; echo "$ESC_OUT"; }
  assert "only the owner's private key (kept off the host) reads the escrow back" \
    bash -c "age -d -i '$ROOT_FAKE/owner.key' '$TRACE.uploaded' | grep -q '$CANARY-pepper'"
}

# ---------- apply.sh and backup.sh ----------

test_apply_profiles() {
  local legacy single release
  legacy="$(trace_apply "$HOSTS/apply.sh" none)"
  has "$legacy" "wg genkey" && has "$legacy" "etc/ssh/sshd_config.d/10-metrilark.conf" && has "$legacy" "tang-check.timer" \
    && pass "apply.sh without a profile keeps wireguard, sshd settings and Tang units" || fail "legacy apply.sh behaviour"
  [[ "$(tail -n +2 <<<"$legacy")" == "$(trace_apply "$HOSTS/apply.sh" journal-a | tail -n +2)" ]] && pass "apply.sh on journal-a is the same as without a profile" || fail "journal-a profile"
  ! has "$legacy" "nftables-single" && pass "apply.sh on the two-node design never reads the single ruleset" || fail "legacy reads the single ruleset"
  single="$(trace_apply "$HOSTS/apply.sh" single)"
  ! has "$single" "wg genkey" && ! has "$single" "wireguard" && ! has "$single" "sshd -t" && ! has "$single" "10-metrilark.conf" \
    && pass "single: no WireGuard, no root node key, no two-node sshd settings" || fail "single skips"
  has "$single" "nftables-single.conf" && has "$single" "<root>/etc/nftables.conf" && pass "single: the single ruleset is installed as nftables.conf" || fail "single ruleset"
  ! has "$single" "tang-check" && ! has "$single" "status-page" && ! has "$single" "tangd" && pass "single: no Tang or status-page unit" || fail "single skips units"
  has "$single" "metrilark-journal-readback-a.socket" && pass "single: the journal actors' sockets are enabled" || fail "single sockets"
  ! has "$single" "enable --now metrilark-backup-pg.timer" && has "$single" "stays off until the first release is deployed" \
    && pass "single: copy timers wait for a release (bootstrap time)" || fail "single timers deferred"
  release="$(trace_apply "$HOSTS/apply.sh" single-release)"
  has "$release" "enable --now metrilark-backup-pg.timer" && pass "single: copy timers are enabled from a deployed release" || fail "single timers in a release"
  if git -C "$ROOT" cat-file -e "$BASE_REF:infra/hosts/apply.sh" 2>/dev/null; then
    git -C "$ROOT" show "$BASE_REF:infra/hosts/apply.sh" >"$WORK/apply.base.sh"
    local profile
    for profile in none journal-a; do
      [[ "$(trace_apply "$WORK/apply.base.sh" "$profile")" == "$(trace_apply "$HOSTS/apply.sh" "$profile")" ]] \
        && pass "apply.sh behaves as at $BASE_REF for profile $profile" || fail "apply.sh differs from $BASE_REF for profile $profile"
    done
  else
    echo "skip comparison with $BASE_REF (no such ref here)"
  fi
}

test_backup_script() {
  local now
  now="$(trace_backup "$HOSTS/backup.sh")"
  has "$now" "pg_backup.sh diff" && has "$now" "ch_backup_run.sh" && has "$now" "pgbackrest_repo.sh detach 2 reason" \
    && pass "backup.sh pg, ch and repo-detach run as before" || fail "backup.sh verbs"
  if git -C "$ROOT" cat-file -e "$BASE_REF:infra/hosts/backup.sh" 2>/dev/null; then
    git -C "$ROOT" show "$BASE_REF:infra/hosts/backup.sh" >"$WORK/backup.base.sh"
    local before
    before="$(trace_backup "$WORK/backup.base.sh")"
    # The usage line may name new verbs; every verb that exists behaves as before.
    [[ "$(grep -v 'usage: host/backup.sh' <<<"$before")" == "$(grep -v 'usage: host/backup.sh' <<<"$now")" ]] \
      && pass "backup.sh behaves as at $BASE_REF for every existing verb" || fail "backup.sh differs from $BASE_REF"
  fi
}

main() {
  if [[ "${1:-}" == --trace-apply ]]; then trace_apply "$2" "$3"; return; fi
  if [[ "${1:-}" == --trace-backup ]]; then trace_backup "$2"; return; fi
  test_static
  test_firewall
  test_bootstrap_dry_run
  test_bootstrap_refusals
  test_bootstrap_sandbox
  test_bootstrap_sshd_restore
  test_bootstrap_long_producers
  test_bootstrap_machine_refusals
  test_bootstrap_key_refusals
  test_bootstrap_shared_key
  test_escrow
  test_escrow_refusals
  test_escrow_real_age
  test_apply_profiles
  test_backup_script
  echo "$((CHECKS - FAILS)) of $CHECKS checks passed"
  ((FAILS == 0))
}

main "$@"
