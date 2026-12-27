#!/usr/bin/env bash
# First install of the single host, rehearsed on a throwaway CI runner with the
# release's own bundle and images (job release-build, after "release: Bundle"):
#
#   sudo --preserve-env=GITHUB_ACTIONS bash scripts/ci/first_install_rehearsal.sh <bundle.tar.zst>
#
# The functions of the bundle's host-deploy.sh and host/apply.sh are sourced
# and called, never copied: directories, secret files, then the steps from data
# to record, twice. It starts from what the first real deploy left behind:
# control-pg initialised and never started, the journal slots empty (initdb could
# not look up uid 2101, which the image does not know). Step data detaches repo2,
# makes the stanza and checks it against repo1 on a throwaway Garage, with a WAL
# segment already queued. The applications start as rollout.sh starts them and
# pass its own gates within its own limits. Step backup makes a real copy before
# the second pass, as it does before every later deploy.
#
# No public name or CA exists here, so the render is changed in four places:
# pgBackRest does not check the throwaway S3's certificate, the backup CLI trusts
# its CA, Caddy signs with a CA of its own instead of ordering by DNS-01 (the
# release's own configuration is loaded once before that), and Caddy publishes on
# 127.0.0.1 only. Every S3 name of the render is answered on the runner: nothing
# asks a real provider.
#
# Not rehearsed: the escrow (it needs a real S3), a certificate order, packages,
# sshd, the firewall and units. Every secret is generated here or a fixed word. It
# writes under /srv, /etc/metrilark, /var/lib/metrilark and /opt/metrilark, so it
# refuses any machine but a runner that has none of them.
set -euo pipefail

SELF=first-install-rehearsal
HOST_PATHS=(/etc/metrilark /var/lib/metrilark /opt/metrilark /srv/control-pg /srv/journal /srv/clickhouse /srv/caddy /srv/tracker)
LOG_LINES=40
SETTLE_S=5
S3_TRIES=60
SOURCE="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"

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
# What step record writes down; no directory of a release has this name, so it prunes none.
SHA=rehearsal
S3_TLS=rehearsal-s3-tls
S3_CA="$RELEASE/s3-ca.crt"
CA_IN_IMAGE=/etc/ssl/certs/ca-certificates.crt
# The throwaway keys of every bucket, in the shape Garage imports.
S3_KEY_ID="GK$(openssl rand -hex 12)"
S3_SECRET="$(openssl rand -hex 32)"

repository_setting() { sed -n "s/^$1=//p" "$NODE_DIR/pgbackrest/pgbackrest.conf"; }

backup_setting() { sed -n "s/^$1=\"\(.*\)\"\$/\1/p" "$NODE_DIR/host/backup.env"; }

within() {
  # $1 what is awaited, rest: the probe, tried once a second.
  local what="$1" try
  shift
  for ((try = 1; try <= S3_TRIES; try++)); do
    ! "$@" >/dev/null 2>&1 || return 0
    sleep 1
  done
  fail "$what did not answer within $S3_TRIES tries"
}

tls_answers() {
  # Any HTTP status line: Garage refuses the unsigned request, through the proxy,
  # and wget fails on that refusal.
  local answer
  answer="$(docker exec "$S3_TLS" sh -c "wget -S -O /dev/null https://$1/ 2>&1 || true")" || return 1
  grep -q 'HTTP/1.1 ' <<<"$answer"
}

garage() {
  # $1 container, rest: a command of its CLI.
  local container="$1"
  shift
  docker exec -e RUST_LOG=warn "$container" /garage "$@"
}

serve_bucket() {
  # $1 region, $2 bucket: a Garage of that region on the data network, rehearsal-s3-<region>.
  local name="rehearsal-s3-$1" image node
  image="$(sed -n 's/^IMAGE = "\(.*\)"$/\1/p' "$SOURCE/scripts/ci/garage_fixture.py")"
  [[ -n "$1" && -n "$2" && -n "$image" ]] || fail "a bucket of the render cannot be served here"
  sed "s/^s3_region = .*/s3_region = \"$1\"/" "$SOURCE/config/garage/garage.toml" >"$RELEASE/garage-$1.toml"
  docker run --detach --name "$name" --network "${PROJECT}_data" \
    --env GARAGE_RPC_SECRET="$(openssl rand -hex 32)" --volume "$RELEASE/garage-$1.toml:/etc/garage.toml:ro" "$image" >/dev/null
  within "Garage of $1" garage "$name" status
  node="$(garage "$name" node id -q)"
  garage "$name" layout assign -z dev -c 1G "${node%%@*}" >/dev/null
  garage "$name" layout apply --version 1 >/dev/null
  garage "$name" key import --yes -n rehearsal "$S3_KEY_ID" "$S3_SECRET" >/dev/null
  garage "$name" bucket create "$2" >/dev/null
  garage "$name" bucket allow --read --write --owner "$2" --key "$S3_KEY_ID" >/dev/null
}

s3_proxy() {
  # $1 repo1's endpoint, $2 its region, $3 the evidence endpoint, $4 its region: Caddy's configuration.
  # Garage has no ListObjectVersions, which the backup CLI asks before it writes a
  # new manifest: the proxy answers for it, as S3 does for a key never written.
  cat <<CADDYFILE
{
	local_certs
}
https://$1 {
	reverse_proxy http://rehearsal-s3-$2:3900
}
https://$3 {
	@versions query versions=*
	handle @versions {
		header Content-Type application/xml
		respond "<ListVersionsResult><Prefix>{http.request.uri.query.prefix}</Prefix><IsTruncated>false</IsTruncated></ListVersionsResult>"
	}
	handle {
		reverse_proxy http://rehearsal-s3-$4:3900
	}
}
CADDYFILE
}

local_repository() {
  # The S3 of the render, served on this runner under the endpoints' own names:
  # repo1 and the evidence bucket, each a Garage behind Caddy's TLS. Made once.
  [[ -z "$(docker ps -aq --filter "name=^$S3_TLS\$")" ]] || return 0
  local repo evidence repo_region evidence_region
  repo="$(repository_setting repo1-s3-endpoint)"
  repo_region="$(repository_setting repo1-s3-region)"
  evidence="$(backup_setting EVIDENCE_ENDPOINT)"
  evidence="${evidence#https://}"
  evidence_region="$(backup_setting EVIDENCE_REGION)"
  [[ -n "$repo" && -n "$evidence" && "$repo" != "$evidence" && "$repo_region" != "$evidence_region" ]] \
    || fail "the render names no two S3 endpoints: serve_bucket serves one bucket a region"
  serve_bucket "$repo_region" "$(repository_setting repo1-s3-bucket)"
  serve_bucket "$evidence_region" "$(backup_setting EVIDENCE_BUCKET)"
  s3_proxy "$repo" "$repo_region" "$evidence" "$evidence_region" >"$RELEASE/s3.Caddyfile"
  docker run --detach --name "$S3_TLS" --user 0:0 --network "${PROJECT}_data" --network-alias "$repo" --network-alias "$evidence" \
    --volume "$RELEASE/s3.Caddyfile:/etc/caddy/Caddyfile:ro" "$(service_image caddy)" \
    caddy run --adapter caddyfile --config /etc/caddy/Caddyfile >/dev/null
  within "the TLS proxy of $repo" tls_answers "$repo"
  within "the TLS proxy of $evidence" tls_answers "$evidence"
  docker exec "$S3_TLS" cat /data/caddy/pki/authorities/local/root.crt >"$S3_CA"
}

# The release's own single_repository, after the repository it needs exists and
# with a segment queued before the stanza, as a first install can leave one.
eval "release_$(declare -f single_repository)"
single_repository() {
  local_repository
  control_sql -c 'SELECT pg_switch_wal()' >/dev/null
  release_single_repository
}

show_logs() {
  local status=$? name
  ((status != 0)) || return 0
  echo "--- listeners on 80 and 443" >&2
  ss -Hltnup "( sport = :80 or sport = :443 )" >&2 || true
  while read -r name; do
    echo "--- $name" >&2
    docker logs --tail "$LOG_LINES" "$name" >&2 || true
  done < <(docker ps -a --filter "name=^$PROJECT-" --filter "name=^rehearsal-s3-" --format '{{.Names}}')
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
  # The Cloudflare module of Caddy checks the token's shape: 35 to 50 word characters.
  sed -i -e "s/^\(s3-[a-z]*-access-key-id\)=.*/\1=$S3_KEY_ID/" -e "s/^\(s3-[a-z]*-secret-key\)=.*/\1=$S3_SECRET/" \
    -e "s/^dns-acme-token=.*/dns-acme-token=$(openssl rand -hex 20)/" "$STORE/issued.env"
  install_secret_files
}

changed() {
  # $1 a file of the render, $2 a sed script, $3 a text the file must hold after it.
  sed -i "$2" "$1"
  grep -qF -- "$3" "$1" || fail "$1 has no longer the line this rehearsal changes"
}

local_s3_certificates() {
  changed "$NODE_DIR/pgbackrest/pgbackrest.conf" 's/^repo1-storage-verify-tls=y$/repo1-storage-verify-tls=n/' \
    repo1-storage-verify-tls=n
  changed "$NODE_DIR/host/backup.sh" "s#^    --security-opt no-new-privileges:true --read-only #&-v $S3_CA:$CA_IN_IMAGE:ro #" \
    "$S3_CA:$CA_IN_IMAGE:ro"
}

local_edge_certificate() {
  # The release's own configuration loads, Cloudflare module and token file
  # included; only then does Caddy get its own CA instead of DNS-01.
  compose run --rm --no-deps -T caddy caddy validate --adapter caddyfile --config /etc/caddy/Caddyfile >&2 \
    || fail "Caddy does not load the DNS-01 configuration of the release"
  changed "$NODE_DIR/caddy/Caddyfile" 's/^\t\tdns cloudflare .*/\t\tissuer internal/' "issuer internal"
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

local_edge_ports() {
  # Some hosted runners keep a proxy of their own on 127.0.0.2:443
  # (actions/runner-images#15496): with it no container can publish 443 on every
  # address. The gates of rollout.sh ask 127.0.0.1.
  local port
  for port in 80:80 443:443 443:443/udp; do
    changed "$NODE_DIR/compose.json" "s#\"$port\"#\"127.0.0.1:$port\"#" "\"127.0.0.1:$port\""
  done
}

applications() {
  # The rollout of host-deploy.sh after the databases, gate by gate, to its record.
  local step
  for step in worker api ingest web caddy tracker_publish record; do
    run "$step"
  done
  [[ "$(cat "$CURRENT_FILE")" == "$SHA" ]] || fail "step record did not name the release"
}

copied() {
  # Step backup made a real copy: pgBackRest lists one more than before.
  local before after
  before="$(copies)"
  run backup
  after="$(copies)"
  ((after == before + 1)) || fail "step backup ended well with $before copies before and $after after it"
}

copies() {
  docker exec -u "$CONTROL_PG_UID" "$PROJECT-control-pg-1" pgbackrest --stanza="$(stanza)" --repo=1 --output=json info \
    | python3 -I -c 'import json, sys; print(len(json.load(sys.stdin)[0]["backup"]))'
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
local_s3_certificates
host_directories
local_edge_certificate
local_edge_ports
# Caddy's CA of this runner, for the routed checks over HTTPS (curl reads this variable).
export CURL_CA_BUNDLE="$CADDY_DIR/caddy/pki/authorities/local/root.crt"

# The state of the interrupted first deploy.
initdb_once control-pg "$CONTROL_PG_DIR" "$CONTROL_PG_PGDATA" control-pg-admin
before="$(cluster_identity)"
if backup_needed; then fail "step backup would copy a cluster that never started"; fi

for pass in first second; do
  echo "$SELF: $pass pass"
  if [[ "$pass" == second ]]; then
    backup_needed || fail "step backup would skip a migrated database"
    copied
  fi
  run data_services
  # A stanza and no migrated schema: what a first run that stopped at migrate leaves.
  if [[ "$pass" == first ]]; then
    [[ "$(stanza_state)" == present ]] || fail "step data left no pgBackRest stanza"
    if backup_needed; then fail "step backup would copy a database that was never migrated"; fi
  fi
  run migrate
  run migrate_clickhouse
  applications
done

[[ "$(cluster_identity)" == "$before" ]] || fail "the initialised control-pg cluster was made again"
owned_cluster control-pg "$CONTROL_PG_DIR"
owned_cluster journal-pg-a "$JOURNAL_ROOT/slot_a/pgdata"
owned_cluster journal-pg-b "$JOURNAL_ROOT/slot_b/pgdata"
all_running
never_restarted "$PROJECT-control-pg-1"
# The copy timer's sidecar starts at all: its script comes from the render, 0644.
[[ -n "$(compose run --rm --no-deps -T clickhouse-backup version)" ]] || fail "the ClickHouse copy sidecar printed no version"
echo "$SELF: ok"
