#!/usr/bin/env bash
# Applies a node's rendered host configuration (4-09 S13), as root on the node,
# from the node directory the release put there (values host.deploy_dir):
#
#   sudo bash /opt/metrilark/host/apply.sh
#
# Refuses first of all, on every node it ever runs on, when one of the test
# gate files of metrilark-host exists (test_gate_absent below): deployed nodes
# never run the recovery steps. Idempotent; each step checks before it
# changes. In order: accounts and
# groups with the fixed ids the containers and the slot actors use; data
# directories (host/data-dirs); secret files owned by their one reader, 0400
# (host/secret-owners); sysctl, Docker daemon settings, nftables (checked with
# `nft -c` before it replaces the ruleset); WireGuard (its key is generated
# here and never leaves the node); the systemd units of the slot actors and
# the timers. The rendered pgbackrest.conf goes to /etc/metrilark/pgbackrest,
# where a repository detached on main stays detached (pgbackrest_config). Disks, LUKS, Tang and dropbear are the installer's (S13b).
#
# Single host (stage 6, docs/plans/stage-6/single-host.md п. 8): when
# /etc/metrilark/compose-profiles says `single`, the node has no WireGuard, no
# Tang, no status page and no root node key. The firewall is the single-host
# ruleset (checked: only 22, 80, 443), sshd is host/single-bootstrap.sh's, and
# the copy timers wait until a release is deployed. Every other path is the
# two-node design, unchanged.
set -euo pipefail

NODE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HOST="$NODE_DIR/host"
SECRETS=/etc/metrilark/secrets
PGBACKREST_DIR=/etc/metrilark/pgbackrest
HOST_BINARY=/usr/local/lib/metrilark/bin/metrilark-host
NODE_STEP_KEY_DIR=/etc/ssh/metrilark
ROOT_AUTHORIZED_KEYS=/root/.ssh/authorized_keys
COMPOSE_PROFILES=/etc/metrilark/compose-profiles
DEPLOYED_RELEASES=/var/lib/metrilark/releases
# The only ports a single host admits from outside: SSH, HTTP, HTTPS (443 over UDP too, for HTTP/3).
SINGLE_PORTS=" 22 80 443 "
# Units of the two-node design that a single host does not run.
SINGLE_SKIPPED_UNITS='^etc/systemd/system/(metrilark-status-page|metrilark-tang-check)\.|/tangd\.socket\.d/'

die() { echo "host/apply.sh: $*" >&2; exit 1; }
note() { echo "host/apply.sh: $*"; }

test_gate_absent() {
  # metrilark-host runs its recovery steps only where root's own gate file says
  # `test` (crates/ops host/node.rs, host/recovery*.rs). No deployed node may
  # have the gate file or a recovery registration: refuse, even for a link.
  local path
  for path in /etc/metrilark/node-environment /etc/metrilark/recovery.json /etc/metrilark/recovery-compare.json; do
    if [[ -e "$path" || -L "$path" ]]; then
      die "$path exists: a deployed node never runs the recovery steps; remove it (it belongs to test machines only)"
    fi
  done
}

is_single() {
  [[ "$(cat "$COMPOSE_PROFILES" 2>/dev/null || true)" == single ]]
}

deployed_release() {
  # True when this script runs from a release directory (host-deploy), false from
  # the catalog the bootstrap was given: only a release has the copy scripts at
  # the deploy directory the timers call.
  [[ "$(readlink -f "$NODE_DIR")" == "$DEPLOYED_RELEASES"/* ]]
}

# What the input chain of a single host may hold, whole rules and nothing else: a rule without a port
# (an interface or an address accept) would open everything, so it is not a shape we know.
# nft prints names or numbers (`nft list` vs `nft -nn list`), so both textual forms are known: protocols (6, 17, 1, 58)
# and the ct bit masks nft -nn prints for the names (established,related = 0x2,0x4; invalid = 0x1; dnat = 0x20).
SINGLE_INPUT_RULES=(
  '^ct state (established,related|0x2,0x4) accept$'
  '^ct state (invalid|0x1) drop$'
  '^iif(name)? "lo" accept$'
  '^meta l4proto \{ (icmp|1), (ipv6-icmp|58) \}( limit rate [0-9]+/second( burst [0-9]+ packets)?)? accept$'
  '^(tcp|udp) dport ([0-9]+|\{ [0-9, ]+ \}) accept$'
)
# The forward chain: published container ports are DNATed and pass here, so only Caddy's ports may be accepted from a DNAT.
SINGLE_FORWARD_RULES=(
  '^ct state (established,related|0x2,0x4) accept$'
  '^iif(name)? "(docker0|br-[a-z0-9*]+)" accept$'
  '^ct status (dnat|0x20) meta l4proto (tcp|udp|6|17) ct original proto-dst (80|443|\{ (80|443)(, (80|443))* \}) accept$'
  '^ct status (dnat|0x20) drop$'
)
SINGLE_HOOK_LINE='^type filter hook (input|forward) priority [^;]*; policy (drop|accept);$'

single_firewall_ports() {
  # $1 file name (for messages), $2 its text without comments. Every number after
  # `dport`, `proto-dst` or `elements =` must be one of SINGLE_PORTS; a word that
  # is not a plain number (an unrendered variable, a range, a service name) is refused.
  local word
  while read -r word; do
    [[ "$SINGLE_PORTS" == *" $word "* ]] || die "$1: admits '$word'; a single host admits only$SINGLE_PORTS"
  done < <(grep -Eo '(dport|proto-dst|elements =)[[:space:]]+(\{[^}]*\}|[^[:space:]]+)' <<<"$2" \
    | sed -E 's/^(dport|proto-dst|elements =)[[:space:]]+//' | tr -d '{},' | tr -s ' ' '\n' | grep -v '^$' || true)
}

single_rule_ok() {
  # $1 a rule, $2 input|forward: is it a whole rule of the allow-list of that chain?
  local rule="$1" shape shapes
  if [[ "$2" == input ]]; then shapes=("${SINGLE_INPUT_RULES[@]}"); else shapes=("${SINGLE_FORWARD_RULES[@]}"); fi
  for shape in "${shapes[@]}"; do
    if [[ "$rule" =~ $shape ]]; then return 0; fi
  done
  return 1
}

single_firewall_structure() {
  # $1 file name, $2 text. One table, an input chain that drops by default and holds only the known
  # rule shapes, and a forward chain that drops what Docker publishes beyond Caddy's ports: published
  # ports are DNATed and pass through forward, never through input. No include, set, map or jump.
  local line chain="" kind="" policy="" forward_policy="" seen_input=0 seen_forward=0
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    case "$line" in
      include\ * | set\ * | map\ * | flowtable\ * | elements* | *\ jump\ * | *\ goto\ *)
        die "$1: '$line' is not allowed: one file, no sets, no jumps" ;;
      "table inet metrilark" | "table inet metrilark {" | "delete table inet metrilark") continue ;;
      "chain "*" {") chain="${line#chain }"; kind=""; continue ;;
      "}") chain=""; continue ;;
    esac
    [[ -n "$chain" ]] || die "$1: '$line' is outside the chains of table inet metrilark"
    if [[ -z "$kind" ]]; then
      [[ "$line" =~ $SINGLE_HOOK_LINE ]] || die "$1: chain $chain must start with a filter hook input or forward line, not '$line'"
      kind="${BASH_REMATCH[1]}" policy="${BASH_REMATCH[2]}"
      if [[ "$kind" == input ]]; then
        [[ "$policy" == drop ]] || die "$1: the input chain must be policy drop"
        seen_input=$((seen_input + 1))
      else
        forward_policy="$policy"
        seen_forward=$((seen_forward + 1))
      fi
    elif [[ "$kind" == input ]]; then
      single_rule_ok "$line" input || die "$1: input rule '$line' is not one of the shapes a single host allows"
    else
      single_rule_ok "$line" forward || die "$1: forward rule '$line' is not one of the shapes a single host allows"
    fi
  done <<<"$2"
  ((seen_input == 1 && seen_forward == 1)) || die "$1: needs exactly one input and one forward chain"
  # Policy drop, not a final dnat drop: traffic routed to a container address without DNAT would pass otherwise.
  [[ "$forward_policy" == drop ]] || die "$1: the forward chain must be policy drop"
}

single_firewall_check() {
  # $1 nft file: the rendered ruleset, or the loaded one as `nft -nn list table` prints it.
  local text
  [[ -f "$1" ]] || die "$1: the single-host ruleset is not rendered"
  text="$(sed -e 's/#.*//' -e 's/[[:space:]][[:space:]]*/ /g' -e 's/^ //' -e 's/ $//' "$1")"
  single_firewall_ports "$1" "$text"
  single_firewall_structure "$1" "$text"
}

ensure_group() {
  # $1 name, $2 gid
  local current
  current="$(getent group "$1" | cut -d: -f3 || true)"
  if [[ -z "$current" ]]; then
    groupadd --system --gid "$2" "$1"
  elif [[ "$current" != "$2" ]]; then
    die "group $1 has gid $current, the containers expect $2: fix it before Docker or the actors run"
  fi
}

ensure_account() {
  # $1 name, $2 uid (its own group has the same id)
  ensure_group "$1" "$2"
  local current
  current="$(id -u "$1" 2>/dev/null || true)"
  if [[ -z "$current" ]]; then
    useradd --system --uid "$2" --gid "$2" --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin "$1"
  elif [[ "$current" != "$2" ]]; then
    die "account $1 has uid $current, promote_actor.rs and the compose files expect $2"
  fi
}

ensure_dir() {
  # $1 path, $2 uid, $3 gid, $4 mode
  install -d -o "$2" -g "$3" -m "$4" "$1"
  chown "$2:$3" "$1"
  chmod "$4" "$1"
}

accounts() {
  ensure_group docker "$DOCKER_GID"
  ensure_group metrilark-worker "$WORKER_GID"
  local slot name uid
  for entry in "${SLOTS[@]}"; do
    IFS=: read -r slot name uid <<<"$entry"
    ensure_account "$name" "$uid"
  done
}

directories() {
  local path uid gid mode slot name
  # The journal lives on its own LV (ADR-0001 §2, S13b); slot directories on
  # the root file system would quietly lose that guarantee.
  mountpoint -q "$JOURNAL_ROOT" || die "$JOURNAL_ROOT is not a mounted file system: set up the journal LV first"
  while read -r path uid gid mode; do
    ensure_dir "$path" "$uid" "$gid" "$mode"
  done <"$HOST/data-dirs"
  # Each slot keeps PGDATA and the server's socket apart, both its own (S8).
  for entry in "${SLOTS[@]}"; do
    IFS=: read -r slot name uid <<<"$entry"
    ensure_dir "$JOURNAL_ROOT/slot_$slot" "$uid" "$uid" 0700
    ensure_dir "$JOURNAL_ROOT/slot_$slot/pgdata" "$uid" "$uid" 0700
    ensure_dir "$JOURNAL_ROOT/slot_$slot/run" "$uid" "$uid" 0700
  done
}

host_state() {
  # What metrilark-host requires of a node (crates/ops host/node.rs): these
  # directories root's, not writable by group or others, or the binary refuses
  # to wipe or rejoin anything. compose-profiles is the installer's (6-01).
  ensure_dir /etc/metrilark 0 0 0755
  ensure_dir /var/lib/metrilark-host 0 0 0700
  local entry slot name uid
  for entry in "${SLOTS[@]}"; do
    IFS=: read -r slot name uid <<<"$entry"
    ensure_dir "/var/lib/metrilark-host/slot_$slot" 0 0 0700
  done
}

actor_configs() {
  # The slot actors' configs (the release writes them, S14): the slot's own
  # account reads them, nobody else (decision for 4-08 S19).
  local slot name uid config missing=()
  for entry in "${SLOTS[@]}"; do
    IFS=: read -r slot name uid <<<"$entry"
    ensure_dir "/etc/metrilark/slot_$slot" "$uid" "$uid" 0700
    for config in journal-readback.conf seed-sink.conf; do
      if [[ -f "/etc/metrilark/slot_$slot/$config" ]]; then
        chown "$uid:$uid" "/etc/metrilark/slot_$slot/$config"
        chmod 0400 "/etc/metrilark/slot_$slot/$config"
      else
        missing+=("slot_$slot/$config")
      fi
    done
  done
  if ((${#missing[@]})); then
    note "actor configs not delivered yet (the release writes them): ${missing[*]}"
  fi
}

secrets() {
  # Compose file secrets are bind mounts that keep owner and mode: each file
  # belongs to the one uid that reads it. The directory stays root's.
  ensure_dir "$SECRETS" 0 0 0700
  local file uid gid missing=()
  while read -r file uid gid; do
    if [[ -f "$SECRETS/$file" ]]; then
      chown "$uid:$gid" "$SECRETS/$file"
      chmod 0400 "$SECRETS/$file"
    else
      missing+=("$file")
    fi
  done <"$HOST/secret-owners"
  if ((${#missing[@]})); then
    note "secrets not delivered yet (the release writes them): ${missing[*]}"
  fi
}

install_file() {
  # $1 path under host/, $2 mode
  install -D -o 0 -g 0 -m "$2" "$HOST/$1" "/$1"
}

unit_files() {
  # Units and drop-ins of the render, as paths under host/.
  if is_single; then
    (cd "$HOST" && find etc/systemd/system -type f | sort) | grep -Ev "$SINGLE_SKIPPED_UNITS" || true
  else
    (cd "$HOST" && find etc/systemd/system -type f | sort)
  fi
}

packages() {
  # Units and drop-ins first: a package's own socket (Tang's :80) must not
  # start before its drop-in moves it.
  local file
  while read -r file; do install_file "$file" 0644; done < <(unit_files)
  systemctl daemon-reload
  # Every word of host/packages/* that is not a comment.
  local names
  names="$(grep -hv '^#' "$HOST"/packages/* | tr -s ' \n' ' ')"
  # shellcheck disable=SC2086 # one word per package
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends $names >/dev/null
}

node_step_key() {
  # The operator's node key (R-21): one restricted line, root-managed, read by
  # sshd through the drop-in's AuthorizedKeysFile. Without the owner's key
  # (PENDING) none is installed and a stale one is removed.
  local source="$HOST$NODE_STEP_KEY_DIR/authorized_keys.root" target="$NODE_STEP_KEY_DIR/authorized_keys.root"
  ensure_dir "$NODE_STEP_KEY_DIR" 0 0 0755
  if grep -q PENDING "$source"; then
    rm -f "$target"
    note "no operator node key yet (values host.node_step_public_key is PENDING): none installed"
    return
  fi
  # A key that fails validation must not leave the previous one in force: the
  # channel is closed first, and opened again only by the install at the end.
  rm -f "$target"
  local lines
  mapfile -t lines <"$source"
  ((${#lines[@]} == 1)) || die "$source must hold exactly one key line"
  # Exactly `restrict,command="…",from="…" ssh-ed25519 <blob>`: no other key
  # type, no comment, nothing after the key. The key is never printed.
  local shape='^restrict,command="[^"]*",from="[^"]*" ssh-ed25519 (AAAAC3NzaC1lZDI1NTE5[A-Za-z0-9+/]{48})$'
  [[ "${lines[0]}" =~ $shape ]] || die "$source: not a restricted line with one ssh-ed25519 key"
  ssh-keygen -l -f "$source" >/dev/null || die "$source: ssh-keygen does not accept the operator node key line"
  [[ -x "$HOST_BINARY" ]] || die "$HOST_BINARY is not installed: the forced command would have nothing to run"
  # The same key in root's own file would match without these restrictions,
  # whatever options or comment it carries there: compare fingerprints.
  if [[ -f "$ROOT_AUTHORIZED_KEYS" ]]; then
    local own root_keys
    own="$(key_fingerprints "$source")" || die "cannot fingerprint $source"
    root_keys="$(key_fingerprints "$ROOT_AUTHORIZED_KEYS")" || die "no parseable key in $ROOT_AUTHORIZED_KEYS: fix or empty the file so the operator key can be compared with it"
    if grep -qxF -- "$own" <<<"$root_keys"; then
      die "the operator node key is also in $ROOT_AUTHORIZED_KEYS, where it would carry no restriction: remove it there"
    fi
  fi
  install -o 0 -g 0 -m 0644 "$source" "$target"
}

key_fingerprints() {
  # The SHA256 fingerprint of every key of an authorized_keys file, options and
  # comments ignored. An empty file has none.
  grep -qvE '^[[:space:]]*(#|$)' "$1" || return 0
  ssh-keygen -l -f "$1" | awk '{ for (i = 1; i <= NF; i++) if ($i ~ /^SHA256:/) print $i }'
}

ssh_settings() {
  sshd -t -f /dev/stdin <<<"Include $HOST/etc/ssh/sshd_config.d/10-metrilark.conf" \
    || die "sshd_config.d/10-metrilark.conf does not load; sshd keeps its settings"
  node_step_key
  install_file etc/ssh/sshd_config.d/10-metrilark.conf 0644
  systemctl reload ssh
}

system_settings() {
  install_file etc/sysctl.d/90-metrilark.conf 0644
  sysctl --system >/dev/null
  # The node's own input rules, included by nftables.conf; stale ones go.
  rm -f /etc/nftables.d/metrilark-*.nft
  local file
  # A single host's ruleset is one file: single_firewall_check refuses `include`.
  for file in "$HOST"/etc/nftables.d/metrilark-*.nft; do
    is_single && continue
    [[ -f "$file" ]] && install_file "etc/nftables.d/$(basename "$file")" 0644
  done
  local ruleset=etc/nftables.conf
  if is_single; then
    ruleset=etc/nftables-single.conf
    single_firewall_check "$HOST/$ruleset"
  fi
  nft -c -f "$HOST/$ruleset" || die "nftables.conf does not load; the old ruleset stays"
  install -D -o 0 -g 0 -m 0644 "$HOST/$ruleset" /etc/nftables.conf
  systemctl enable --now nftables.service
  nft -f /etc/nftables.conf
}

docker_engine() {
  # Docker Engine and the Compose plugin at the exact versions of host/docker
  # (4-09 S14), from Docker's repository behind a key of a pinned fingerprint.
  # After accounts: the docker group exists already with its fixed gid.
  # shellcheck source=/dev/null
  source "$HOST/docker"
  local key=/etc/apt/keyrings/docker.asc fingerprint
  if [[ ! -f "$key" ]]; then
    install -d -m 0755 /etc/apt/keyrings
    curl --fail --silent --show-error --max-time 30 "$DOCKER_REPOSITORY/gpg" -o "$key.new"
    mv "$key.new" "$key"
    chmod 0644 "$key"
  fi
  fingerprint="$(gpg --show-keys --with-colons "$key" | awk -F: '$1 == "fpr" && !seen++ {print $10}')"
  if [[ "$fingerprint" != "$DOCKER_KEY_FINGERPRINT" ]]; then
    rm -f "$key"
    die "Docker's apt key has fingerprint '$fingerprint', values pin $DOCKER_KEY_FINGERPRINT"
  fi
  cat >/etc/apt/sources.list.d/docker.sources <<SOURCES
Types: deb
URIs: $DOCKER_REPOSITORY
Suites: $DOCKER_SUITE
Components: stable
Architectures: amd64
Signed-By: $key
SOURCES
  apt-get update -qq
  local pinned=(docker-ce="$DOCKER_ENGINE_VERSION" docker-ce-cli="$DOCKER_ENGINE_VERSION"
    containerd.io="$DOCKER_CONTAINERD_VERSION" docker-compose-plugin="$DOCKER_COMPOSE_VERSION")
  apt-mark unhold docker-ce docker-ce-cli containerd.io docker-compose-plugin >/dev/null 2>&1 || true
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends --allow-downgrades "${pinned[@]}" >/dev/null
  apt-mark hold docker-ce docker-ce-cli containerd.io docker-compose-plugin >/dev/null
  local package want have
  for entry in "${pinned[@]}"; do
    package="${entry%%=*}" want="${entry#*=}"
    have="$(dpkg-query --showformat '${Version}' --show "$package")"
    [[ "$have" == "$want" ]] || die "$package is $have, values pin $want"
  done
  # daemon.json after the install: the package starts dockerd with defaults.
  dockerd --validate --config-file "$HOST/etc/docker/daemon.json" >/dev/null \
    || die "daemon.json does not validate; dockerd keeps its settings"
  if ! cmp -s "$HOST/etc/docker/daemon.json" /etc/docker/daemon.json; then
    install_file etc/docker/daemon.json 0644
    systemctl restart docker.service
  fi
  systemctl enable --now docker.service
}

wireguard() {
  if [[ ! -f /etc/wireguard/private.key ]]; then
    (umask 077 && mkdir -p /etc/wireguard && wg genkey >/etc/wireguard/private.key)
  fi
  note "this node's WireGuard public key: $(wg pubkey </etc/wireguard/private.key)"
  if grep -q PENDING "$HOST/etc/wireguard/wg0.conf"; then
    note "wg0 stays down: record the public keys in values.toml (nodes.*.wireguard_public_key) first"
    return
  fi
  install -D -o 0 -g 0 -m 0600 "$HOST/etc/wireguard/wg0.conf" /etc/wireguard/wg0.conf
  systemctl enable wg-quick@wg0.service
  systemctl restart wg-quick@wg0.service
}

units() {
  local file
  while read -r file; do install_file "$file" 0644; done < <(unit_files)
  systemctl daemon-reload
  # Our own sockets and timers; a drop-in's unit (tangd.socket) is the package's.
  while read -r file; do
    case "$file" in
      etc/systemd/system/*/*) ;;
      *.timer)
        if is_single && ! deployed_release; then
          note "$(basename "$file") stays off until the first release is deployed (the scripts it runs are the release's)"
        else
          systemctl enable --now "$(basename "$file")"
        fi
        ;;
      *.socket) systemctl enable --now "$(basename "$file")" ;;
    esac
  done < <(unit_files)
  if ! is_single && [[ -f "$HOST/etc/systemd/system/tangd.socket.d/metrilark.conf" ]]; then
    systemctl enable tangd.socket
    systemctl restart tangd.socket
  fi
}

pgbackrest_config() {
  # The effective pgBackRest config lives outside the release directory, and
  # control-pg mounts its directory, not the file (deploy/main.yml): the
  # release swaps the release directory by rename, and a container holding a
  # file bind would keep reading the old, deleted file. A write here (temp,
  # fsync, rename) reaches a running container at once, and archive-push
  # reads the file on every call. conf.d/secrets.conf is only the mount point
  # of the secrets file (/etc/metrilark/secrets, nested bind): it must exist
  # for Docker to mount over it inside a read-only bind.
  local rendered="$NODE_DIR/pgbackrest/pgbackrest.conf"
  [[ -f "$rendered" ]] || return 0
  ensure_dir "$PGBACKREST_DIR" 0 0 0755
  ensure_dir "$PGBACKREST_DIR/conf.d" 0 0 0755
  [[ -e "$PGBACKREST_DIR/conf.d/secrets.conf" ]] || install -o 0 -g 0 -m 0644 /dev/null "$PGBACKREST_DIR/conf.d/secrets.conf"
  if [[ -f "$HOST/backup.sh" ]]; then
    # main: a repository the operator took out (host/backup.sh repo-detach,
    # 5-03) stays out of this release's config, under the detach's lock.
    bash "$HOST/backup.sh" repo-reapply
  else
    local temp
    temp="$(mktemp "$PGBACKREST_DIR/.pgbackrest.conf.XXXXXX")"
    cat "$rendered" >"$temp"
    chmod 0644 "$temp"
    sync "$temp"
    mv -f "$temp" "$PGBACKREST_DIR/pgbackrest.conf"
    sync "$PGBACKREST_DIR"
  fi
}

main() {
  [[ $EUID -eq 0 ]] || die "run as root on the node"
  test_gate_absent
  [[ -f "$HOST/secret-owners" && -f "$HOST/data-dirs" && -f "$HOST/ids" ]] || die "not a rendered node directory: $NODE_DIR"
  # DOCKER_GID, WORKER_GID, JOURNAL_ROOT, SLOTS: rendered from values.toml.
  # shellcheck source=/dev/null
  source "$HOST/ids"
  packages
  # A single host's sshd and its keys are host/single-bootstrap.sh's.
  is_single || ssh_settings
  accounts
  docker_engine
  directories
  host_state
  actor_configs
  secrets
  pgbackrest_config
  system_settings
  is_single || wireguard
  units
  note "applied from $NODE_DIR"
}

# Sourced by the tests (scripts/ci/tests/host_check.sh) to call single steps.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
