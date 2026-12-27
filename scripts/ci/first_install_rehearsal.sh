#!/usr/bin/env bash
# First install of the single host, rehearsed on a throwaway CI runner with the
# release's own bundle and images (job release-build, after "release: Bundle"):
#
#   sudo --preserve-env=GITHUB_ACTIONS bash scripts/ci/first_install_rehearsal.sh <bundle.tar.zst>
#
# The functions of the bundle's host-deploy.sh and host/apply.sh are sourced
# and called, never copied: directories, secret files, then the steps data,
# migrate and migrate-clickhouse, all twice. It starts from what the first real
# deploy left behind: control-pg initialised and never started, the journal
# slots empty (initdb could not look up uid 2101, which the image does not know).
#
# Not rehearsed: the escrow, pgBackRest's stanza and check (both need a real
# S3), packages, sshd, the firewall, units, and the applications. Every secret
# is generated here or a fixed word. It writes under /srv, /etc/metrilark,
# /var/lib/metrilark and /opt/metrilark, so it refuses any machine but a runner
# that has none of them.
set -euo pipefail

SELF=first-install-rehearsal
HOST_PATHS=(/etc/metrilark /var/lib/metrilark /opt/metrilark /srv/control-pg /srv/journal /srv/clickhouse)
LOG_LINES=40
SETTLE_S=5

fail() { echo "$SELF: $*" >&2; exit 1; }

(($# == 1)) && [[ -f "$1" ]] || fail "usage: first_install_rehearsal.sh <bundle.tar.zst>"
[[ "${GITHUB_ACTIONS:-}" == true ]] || fail "refused: only on a throwaway CI runner"
[[ $EUID -eq 0 ]] || fail "run as root, as host-deploy.sh does"
for path in "${HOST_PATHS[@]}"; do
  [[ ! -e "$path" ]] || fail "refused: $path exists"
done

RELEASE=/var/lib/metrilark/releases/rehearsal
install -d -m 0755 /etc/metrilark /var/lib/metrilark /var/lib/metrilark/releases "$RELEASE"
zstd -q -d -c "$1" | tar -x --no-same-owner -C "$RELEASE"
# As the deploy gate leaves an upload (deploy-gate.sh unpack).
chmod -R u+rwX,go+rX,go-w "$RELEASE"
echo single >/etc/metrilark/compose-profiles

# shellcheck source=scripts/deploy/host-deploy.sh
source "$RELEASE/scripts/deploy/host-deploy.sh"
RELEASE_DIR="$BUNDLE"
NODE_DIR="$RELEASE_DIR/single"
exec </dev/null
# The one stand-in: repo-detach, stanza-create and check need a real repository.
single_repository() { note "pgBackRest is not rehearsed: no repository here"; }

show_logs() {
  local status=$? name
  ((status != 0)) || return 0
  while read -r name; do
    echo "--- $name" >&2
    docker logs --tail "$LOG_LINES" "$name" >&2 || true
  done < <(docker ps -a --filter "name=^$PROJECT-" --format '{{.Names}}')
}
trap show_logs EXIT

run() {
  # $1 a function of host-deploy.sh, in a subshell with errexit as step() runs it.
  echo "$SELF: $1"
  (set -e; "$1") >&2
}

images() {
  # As step pull leaves them: every image under the name compose.json runs, the copy sidecar's too.
  local image
  while read -r image; do
    if docker image inspect "$image" >/dev/null 2>&1; then
      continue
    elif [[ "$image" == *@sha256:* ]]; then
      docker pull --quiet "$image" >/dev/null
    else
      docker tag "${image#*/}" "$image"
    fi
  done < <(compose --profile backup config --images | sort -u)
}

secret_files() {
  # Step secrets without the escrow; what a third party issues is a fixed word.
  local tool="$RELEASE_DIR/scripts/deploy/host_secrets.py"
  install -d -m 0700 "$STORE" "$SECRETS"
  python3 -I "$tool" generate --store "$STORE"
  python3 -I "$tool" issued-names | sed 's/$/=rehearsal/' >"$STORE/issued.env"
  install_secret_files
}

host_directories() {
  # The parts of host/apply.sh the containers need. Its journal root must be a mount of its own.
  install -d -m 0755 "$JOURNAL_ROOT" "$STATE_DIR"
  mount --bind "$JOURNAL_ROOT" "$JOURNAL_ROOT"
  # shellcheck disable=SC2016 # expanded by the inner shell
  bash -euo pipefail -c 'source "$1"; source "$HOST/ids"
    for entry in "${SLOTS[@]}"; do IFS=: read -r _ name uid <<<"$entry"; ensure_account "$name" "$uid"; done
    directories; host_state; secrets; pgbackrest_config' apply "$DEPLOY_DIR/host/apply.sh"
}

owned_cluster() {
  # $1 service, $2 its PGDATA on the host: the service's uid, 0700.
  local uid found
  uid="$(service_uid "$1")"
  found="$(stat -c '%u:%g %a' "$2") $(stat -c '%u:%g' "$2/PG_VERSION")"
  [[ "$found" == "$uid:$uid 700 $uid:$uid" ]] || fail "$1: $2 is '$found', the service needs $uid:$uid 0700"
}

cluster_identity() { stat -c '%i %Y' "$CONTROL_PG_DIR/PG_VERSION"; }

all_running() {
  local names name state
  sleep "$SETTLE_S"
  names="$(docker ps -a --filter "name=^$PROJECT-" --format '{{.Names}}')" || fail "the containers cannot be listed"
  [[ -n "$names" ]] || fail "no container of $PROJECT exists: there is nothing to check"
  while read -r name; do
    state="$(docker inspect --format '{{.State.Running}} {{.RestartCount}}' "$name")" || fail "$name cannot be inspected"
    [[ "$state" == "true 0" ]] || fail "$name: running and restarts are '$state', expected 'true 0'"
  done <<<"$names"
}

never_restarted() {
  # PostgreSQL's own restart leaves the container running: only its log tells.
  local log
  log="$(docker logs "$1" 2>&1)" || fail "$1: its log cannot be read"
  ! grep "all server processes terminated" <<<"$log" >&2 || fail "$1 restarted itself during the install"
}

point_deploy_dir "$NODE_DIR"
images
secret_files
host_directories

# The state of the interrupted first deploy.
initdb_once control-pg "$CONTROL_PG_DIR" "$CONTROL_PG_PGDATA" control-pg-admin
before="$(cluster_identity)"
if backup_needed; then fail "step backup would copy a cluster that never started"; fi

for pass in first second; do
  echo "$SELF: $pass pass"
  run data_services
  run migrate
  run migrate_clickhouse
done

[[ "$(cluster_identity)" == "$before" ]] || fail "the initialised control-pg cluster was made again"
owned_cluster control-pg "$CONTROL_PG_DIR"
owned_cluster journal-pg-a "$JOURNAL_ROOT/slot_a/pgdata"
owned_cluster journal-pg-b "$JOURNAL_ROOT/slot_b/pgdata"
all_running
# The archiver has no stanza here, so it fails all along, as in an outage of the bucket.
never_restarted "$PROJECT-control-pg-1"
# The copy timer's sidecar starts at all: its script comes from the render, 0644.
[[ -n "$(compose run --rm --no-deps -T clickhouse-backup version)" ]] || fail "the ClickHouse copy sidecar printed no version"
echo "$SELF: ok"
