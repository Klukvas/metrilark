#!/usr/bin/env bash
# Release of one environment from the operator's machine (4-09 S14,
# operations «Выкат, откат и совместимость версий»):
#
#   scripts/release.sh <staging|production> [--restart-control-plane] [--dry-run]   the checked-out commit
#   scripts/release.sh <staging|production> --rollback <sha> [--dry-run]           back to an earlier release
#
# Rollout: preparation (images under the commit's sha, control-pg and Caddy
# under their content tag, the node directories rendered for it, the evidence
# of what is released under sops/, secrets, the node directory with host/apply.sh, which
# installs the pinned Docker, then the images, data services with --no-deps),
# then the order of operations: migrate (expand only, with the logins'
# passwords) -> migrate-clickhouse -> worker -> api and ingest one instance at a
# time -> Next.js -> Caddy one node at a time -> the /js/script.js alias.
# Rollback restores an earlier release kept on the nodes and walks the same
# services in reverse; the schema is never rolled back, control-pg stays as it is.
#
# control-pg and Caddy are recreated only when their image, the configuration
# they mount (infra/render.py CONTENT_TAGGED, CONFIG_HASH_LABEL) or another
# field of their service changes: what Compose's own hash tells. A release that
# would recreate control-pg is refused unless --restart-control-plane accepts
# the stop of the control plane (scripts/release_control_plane_guard.py); one
# that would recreate ClickHouse is refused.
#
# --dry-run prints one `step <name>: <what>` line per step and runs nothing
# that leaves this machine: no ssh, docker, sops or build (CI step
# release-order compares the lines with operations and stubs those tools).
#
# Plaintext secrets exist only in pipes: sops on this machine -> ssh. The
# migration identities never reach a node's disk; their passwords go to the
# one-shot container's stdin.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
NODES=(main secondary)
APP_SERVICES='^(api|ingest|worker|salt-rotator|web)$'
GUARDS='^journal-guard-[ab]$'
# Caddy has its own step after the applications (5): its upstreams are then on the release.
EDGE='^caddy$'
PROJECT=metrilark
CONFIG_HASH_LABEL=org.metrilark.config-hash
# `<image>|<image id>|<config hash>` of a running container, for the control-pg guard.
RUNNING_IDENTITY="{{.Config.Image}}|{{.Image}}|{{index .Config.Labels \"$CONFIG_HASH_LABEL\"}}"
# Compose's own hash of a service, on the containers it creates: what it
# compares to decide a recreate (every field of the service, the image and
# the labels among them; not the contents of mounted files, hence
# CONFIG_HASH_LABEL).
COMPOSE_HASH_LABEL=com.docker.compose.config-hash
COMPOSE_HASH='^[0-9a-f]{64}$'
# The services whose recreate the data step decides by comparing that hash
# with their label. Only a service without depends_on is safe: `up --no-deps`
# leaves depends_on out of the label it writes, and Compose 2.21 printed a
# dependency's hash for a dependent service (infra-policy release-data-step
# holds both lists to it).
COMPOSE_HASH_GUARDED='control-pg clickhouse'
# A stateless exporter without depends_on, healthcheck, files of the node
# directory or env files: the data step recreates it from the new directory
# and its fresh label must equal `config --hash`, which proves the method on
# this Compose version (infra-policy release-data-step holds it to that).
COMPOSE_HASH_SENTINEL='node-exporter'
# Whether a pgBackRest copy runs on main: its timer's unit, and the wrapper
# started by hand (the bracket keeps pgrep from matching this command line).
BACKUP_STATE="systemctl is-active metrilark-backup-pg.service || true; pgrep -fc '[b]ackup/pg_backup[.]sh' || true"
# The HTTPS gate after each Caddy: tries, seconds between them.
EDGE_GATE_TRIES=30
EDGE_GATE_INTERVAL_S=2
# A node without a certificate for the ingest host waits for its DNS-01 order:
# Caddy waits up to 2 min for the TXT record to propagate and retries a failed
# order after about 1 and 2 min, so 300 tries (10 min and more) cover the first
# order and two retries (Caddy's defaults as documented; not measured).
EDGE_GATE_ISSUE_TRIES=300
# The ingest gate (5): ingest has no healthcheck (distroless, nothing to run
# one with), so `up --wait` returns once it started. Before the next node the
# step waits for /readyz 200 on the address both Caddies health-check it at:
# the node's WireGuard address and the ops port deploy/*.yml publish there
# (infra-policy release-ingest-gate holds them equal).
INGEST_OPS_PORT=9102
# Up to 45 tries 2 s apart (90 s, plus up to 5 s per try): a start is a few
# seconds of pool connections, a cold control-plane read and the journal and
# salt probes; 90 s leaves room for a slow database (not measured).
INGEST_READY_TRIES=45
INGEST_READY_INTERVAL_S=2
# Before the first restart both nodes are asked, 3 tries each (4 s), so a node
# that is not ready goes first; a ready one answers at once.
INGEST_STATE_TRIES=3
# After /readyz 200 both Caddies must take it back before the other node's
# ingest stops: the active check runs every 5 s with a 3 s timeout (8 s), and
# passive failures from the restart expire 10 s after the last one, which
# came no later than the 200 (Caddyfile fail_duration). 10 s + 2 s margin.
INGEST_ROUTE_SETTLE_S=12
# The api and web gates (5): neither service has a healthcheck, so `up --wait`
# returns once the process started. api answers /readyz on its ops port, which
# deploy/main.yml publishes on main's WireGuard address (infra-policy
# release-api-gate holds it equal to the listener and to Caddy's health-check
# port). web publishes no port: it listens on 3000 inside its container (the
# web image's PORT, deploy/main.yml METRILARK_WEB_UPSTREAM), so the probe runs
# `node` there through `docker exec` and asks the page below, which Caddy
# routes to Next; any answer under 500 proves Next serves (the page's own
# status is not established), a refused connection or a 5xx does not.
API_OPS_PORT=9101
WEB_PORT=3000
WEB_PROBE_PATH=/login
# Up to 45 tries 2 s apart for api (90 s, plus up to 5 s per try): a start is
# the control-plane and ClickHouse pools, like ingest's. Up to 30 tries for web
# (60 s, plus up to 4 s per try): Next standalone binds within seconds. Neither
# time is measured on a node.
API_READY_TRIES=45
API_READY_INTERVAL_S=2
WEB_READY_TRIES=30
WEB_READY_INTERVAL_S=2
# Caddy's running container, for the routed check: empty before the first Caddy step.
EDGE_RUNNING="docker ps -q --no-trunc --filter 'name=^${PROJECT}-caddy-1\$' --filter status=running"
# Caddy's container ID: the Caddy step compares it around `up` to see whether Compose recreated it.
EDGE_ID="docker ps -aq --no-trunc --filter 'name=^${PROJECT}-caddy-1\$'"
# The databases as deploy/*.yml name them.
CONTROL_DATABASE=metrilark
CLICKHOUSE_DATABASE=metrilark
RELEASES=/var/lib/metrilark/releases
RELEASE_LOG=/var/lib/metrilark/release.log
TRACKER_ALIAS_RECORD=/var/lib/metrilark/tracker-alias
KEEP_RELEASES=3
TRACKER_DIST="$ROOT/sdk/browser/dist/js"
HOST_BIN="$ROOT/build/images/host-bin"
ACTOR_BIN=/usr/local/lib/metrilark/bin

ENVIRONMENT=""
DRY_RUN=0
ROLLBACK=""
SHA=""
RESTART_CONTROL_PLANE=0
# What the control-pg guard found: first-install, unchanged or restart.
CONTROL_PLANE=""

die() { echo "release.sh: $*" >&2; exit 1; }
note() { echo "release.sh: $*" >&2; }

value() {
  # A dotted key of the environment's values.toml.
  python3 -I -c 'import sys, tomllib
table = tomllib.load(open(sys.argv[1], "rb"))
for part in sys.argv[2].split("."):
    table = table[part]
print(table)' "$ROOT/infra/envs/$ENVIRONMENT/values.toml" "$1"
}

render_dir() { echo "$ROOT/build/release/$ENVIRONMENT"; }
deploy_dir() { value host.deploy_dir; }
target() { echo "root@$(value "nodes.$1.public_ipv4")"; }

on() {
  # $1 node, $2 a command line for the node's root shell
  ssh -o BatchMode=yes -o ConnectTimeout=15 "$(target "$1")" "$2"
}

compose_on() {
  # $1 node, rest: Compose arguments, quoted for the remote shell
  local node="$1"
  shift
  on "$node" "$(deploy_dir)/host/compose.sh $(printf '%q ' "$@")"
}

decrypted() {
  sops decrypt --input-type dotenv --output-type dotenv "$ROOT/deploy/secrets/$ENVIRONMENT.enc.env"
}

secret_value() { decrypted | python3 -I "$ROOT/scripts/release_secrets.py" value "$1"; }

image() {
  # The released images.$1: the commit's sha, or its content tag (one source: infra/render.py released()).
  python3 -I "$ROOT/infra/render.py" "$ENVIRONMENT" --release "$SHA" --image "$1"
}

content_tagged() { [[ "$1" == *:content-* ]]; }

wanted_identity() {
  # $1 node/service: `<image> <config hash> <PostgreSQL major or ->` of this release's render.
  python3 -I "$ROOT/infra/render.py" "$ENVIRONMENT" --release "$SHA" --identity "$1"
}

step() {
  # $1 name, $2 what it does, $3 the function that does it
  echo "step $1: $2"
  if ((DRY_RUN == 0)); then
    "$3"
  fi
}

# --- preparation -----------------------------------------------------------

preflight() {
  [[ -z "$(git -C "$ROOT" status --porcelain)" ]] || die "the working tree is not clean"
  local tool
  for tool in docker ssh sops zstd pnpm; do
    command -v "$tool" >/dev/null || die "$tool is missing"
  done
  local node
  for node in "${NODES[@]}"; do
    on "$node" true || die "$node does not answer over SSH"
  done
  clickhouse_image_guard
  control_plane_guard preflight
}

compose_hash() {
  # $1 node, $2 one service: Compose's hash of it in the node directory. The
  # only line printed must name it: Compose 2.21 printed another service's
  # line (live check 2026-12-21).
  local output
  output="$(on "$1" "$(deploy_dir)/host/compose.sh config --hash $2")" || return 1
  [[ "$output" != *$'\n'* && "${output%% *}" == "$2" ]] || return 1
  echo "${output#* }"
}

compose_hash_self_test() {
  # Before the guards trust `config --hash`: the sentinel, recreated now from
  # the new directory the way the data step brings services up, must carry
  # the hash `config --hash` prints for it. A mismatch is a Compose version
  # whose hash cannot be compared: refused, not guessed.
  local wanted running version
  note "main: $COMPOSE_HASH_SENTINEL is restarted to check Compose's config --hash on this version"
  compose_on main up --detach --no-deps --force-recreate --wait "$COMPOSE_HASH_SENTINEL"
  wanted="$(compose_hash main "$COMPOSE_HASH_SENTINEL")" || wanted="?"
  running="$(running_compose_hash main "$COMPOSE_HASH_SENTINEL")" || die "cannot ask main for its $COMPOSE_HASH_SENTINEL container"
  running="${running#*|}"
  [[ "$wanted" =~ $COMPOSE_HASH && "$wanted" == "$running" ]] && return 0
  version="$(on main 'docker compose version --short')" || version="?"
  die "Compose $version on main prints the hash '${wanted:0:12}' for $COMPOSE_HASH_SENTINEL, its fresh container" \
    "carries '${running:0:12}': this Compose cannot tell the data step what it recreates; refusing. The nodes have" \
    "the new directory and the old containers but $COMPOSE_HASH_SENTINEL: nothing to roll back"
}

running_compose_hash() {
  # $1 node, $2 service: `<container>|<its Compose hash>`, empty without a container.
  on "$1" "docker ps -a --filter 'name=^${PROJECT}-$2-1\$' --format '{{.Names}}|{{.Label \"$COMPOSE_HASH_LABEL\"}}'"
}

control_plane_guard() {
  # $1 preflight or data. The data step recreates control-pg on main when
  # Compose's hash of its service or the image behind its tag changes, which
  # stops the control plane under running services (5): refused unless
  # --restart-control-plane accepts it, and then still refused while a
  # pgBackRest copy runs. Compose's hash exists only once ship-node put the new
  # directory on main: the preflight compares the image and the configuration
  # label, stage data everything. Secondary's control-pg waits for S9 (profile
  # awaits-s9) and is never started by a release.
  local stage="$1" identity wanted_image wanted_hash wanted_major state running="?" wanted_id="?" pgdata="?"
  local container=absent backup="" unit="" processes="" wanted_compose="" running_compose=""
  local -a flag=()
  identity="$(wanted_identity main/control-pg)" || die "cannot render the release's control-pg"
  read -r wanted_image wanted_hash wanted_major <<<"$identity"
  state="$(on main "docker ps -a --filter 'name=^${PROJECT}-control-pg-1\$' --format '{{.Names}}'")" \
    || die "cannot ask main for its control-pg container"
  if [[ -n "$state" ]]; then
    container=present
    running="$(on main "docker inspect --format '$RUNNING_IDENTITY' ${PROJECT}-control-pg-1")" || running="?"
    wanted_id="$(on main "docker image ls --quiet --no-trunc $(printf '%q' "$wanted_image")")" || wanted_id="?"
    pgdata="$(on main "cat $(value data.control_pg_dir)/PG_VERSION")" || pgdata="?"
    # Two lines: the unit's state, the number of wrapper processes.
    backup="$(on main "$BACKUP_STATE")" || backup="?"
    unit="${backup%%$'\n'*}"
    processes="${backup#*$'\n'}"
    if [[ "$stage" == data ]]; then
      wanted_compose="$(compose_hash main control-pg)" || wanted_compose="?"
      running_compose="$(running_compose_hash main control-pg)" || running_compose="?"
      running_compose="${running_compose#*|}"
    fi
  fi
  ((RESTART_CONTROL_PLANE == 0)) || flag=(--restart-control-plane)
  CONTROL_PLANE="$(python3 -I "$ROOT/scripts/release_control_plane_guard.py" --stage "$stage" \
    --wanted-compose-hash "$wanted_compose" --running-compose-hash "$running_compose" --wanted-image "$wanted_image" \
    --wanted-hash "$wanted_hash" --wanted-major "$wanted_major" --container "$container" --running "$running" \
    --wanted-id "$wanted_id" --pgdata-major "$pgdata" --backup-unit "$unit" --backup-processes "$processes" \
    ${flag[@]+"${flag[@]}"})" || refused_in "$stage"
}

refused_in() {
  # $1 the stage a guard refused in. After ship-node the nodes run the old
  # containers from the new directory; a new run of the release continues from there.
  [[ "$1" != data ]] || note "the nodes have the new directory and the old containers: nothing to roll back;" \
    "run the release again (with --restart-control-plane if the restart is intended)"
  exit 1
}

clickhouse_image_guard() {
  # The data step recreates ClickHouse on a changed image under running
  # workers, and --rollback has no data step (4-11): refuse before building.
  local state wanted running="" running_id="" wanted_id="?" container=absent
  wanted="$(value images.clickhouse)"
  state="$(on main "docker ps -a --filter 'name=^${PROJECT}-clickhouse-1\$' --format '{{.Names}}'")" \
    || die "cannot ask main for its ClickHouse container"
  if [[ -n "$state" ]]; then
    container=present
    read -r running running_id < <(on main "docker inspect --format '{{.Config.Image}} {{.Image}}' ${PROJECT}-clickhouse-1" || echo "? ?") || running="?"
    # Another spelling of the same image is told by the image ID.
    wanted_id="$(on main "docker image inspect --format '{{.Id}}' $(printf '%q' "$wanted")")" || wanted_id="?"
  fi
  python3 -I "$ROOT/scripts/release_clickhouse_guard.py" --wanted "$wanted" --container "$container" \
    --running "$running" --running-id "$running_id" --wanted-id "$wanted_id" || exit 1
}

clickhouse_compose_guard() {
  # The image guard sees the image only; Compose recreates ClickHouse on any
  # change of its service (memory, ports, environment, volumes), under running
  # writers. With the new directory on main (after ship-node) Compose's hash
  # tells: any difference is refused, there is no flag for it (5).
  local running wanted
  running="$(running_compose_hash main clickhouse)" || die "cannot ask main for its ClickHouse container"
  [[ -n "$running" ]] || return 0
  running="${running#*|}"
  wanted="$(compose_hash main clickhouse)" || wanted="?"
  [[ "$wanted" =~ $COMPOSE_HASH && "$running" =~ $COMPOSE_HASH ]] \
    || die "Compose's hash of ClickHouse cannot be read on main (node directory: ${wanted:-?}, container: ${running:-?}); refusing"
  [[ "$wanted" == "$running" ]] || die "the data step would recreate ClickHouse on main under running writers:" \
    "its Compose service changed (${running:0:12} -> ${wanted:0:12}: memory, ports, environment, volumes or image)." \
    "A change of ClickHouse stops its writers first (docs/operations/runbooks/clickhouse-lts.md," \
    "docs/backlog/stage-5.md «Режим обновления ClickHouse»); refusing. The nodes have the new directory and" \
    "the old containers: nothing to roll back"
}

build() {
  local set tag
  for set in rust web ch-backup; do
    "$ROOT/deploy/images/build.sh" "$set" "$SHA"
  done
  for set in caddy control-pg; do
    # A content tag names one content: an image already built under it is kept,
    # so its ID stays the one the nodes run.
    # Its checks run again: a tag that fails them is removed and built anew.
    tag="$(python3 -I "$ROOT/infra/render.py" content-tag "$set")"
    if docker image inspect "metrilark-$set:$tag" >/dev/null 2>&1; then
      if python3 -I "$ROOT/scripts/ci/image_checks.py" image "$set" "metrilark-$set:$tag"; then
        note "metrilark-$set:$tag is built already, kept"
        continue
      fi
      note "metrilark-$set:$tag fails its checks: removed, built again"
      docker image rm "metrilark-$set:$tag" >/dev/null
    fi
    "$ROOT/deploy/images/build.sh" "$set" "$tag"
  done
  (cd "$ROOT/sdk/browser" && pnpm install --frozen-lockfile && pnpm run build)
}

render() {
  python3 -I "$ROOT/infra/render.py" "$ENVIRONMENT" --release "$SHA" --out "$(render_dir)"
  if grep -l PENDING "$(render_dir)"/*/compose.json; then
    die "a compose file still has PENDING values"
  fi
  local node version
  version="$(tracker_version)"
  for node in "${NODES[@]}"; do
    # Kept with the release on the node, for a rollback.
    mkdir -p "$(render_dir)/$node/host-bin"
    cp "$HOST_BIN"/* "$(render_dir)/$node/host-bin/"
    echo "$version" >"$(render_dir)/$node/tracker-version"
  done
}

ship_images() {
  local node names name ref held local_id remote_id
  for node in "${NODES[@]}"; do
    names=()
    for name in app journal web caddy control_pg ch_backup; do
      ref="$(image "$name")"
      grep -q "\"$ref\"" "$(render_dir)/$node/compose.json" || continue
      # A content-tagged image the node has is never loaded over: another build
      # of the same content has another ID, and Compose would recreate the container.
      if content_tagged "$ref"; then
        held="$(on "$node" "docker image ls --quiet --no-trunc $(printf '%q' "$ref")")" \
          || die "$node: cannot list its images"
        if [[ -n "$held" ]]; then
          note "$node has $ref already, kept"
          continue
        fi
      fi
      names+=("$ref")
    done
    ((${#names[@]} > 0)) || continue
    docker save "${names[@]}" | zstd --quiet -T0 -3 | on "$node" 'zstd --quiet -d | docker load --quiet >/dev/null'
    for name in "${names[@]}"; do
      local_id="$(docker image inspect --format '{{.Id}}' "$name")"
      remote_id="$(on "$node" "docker image inspect --format '{{.Id}}' $(printf '%q' "$name")")"
      [[ "$local_id" == "$remote_id" ]] || die "$node: $name is $remote_id, built $local_id"
    done
  done
}

evidence() {
  # The bundle, the IaC at this commit and the encrypted state, under the
  # Compliance lock of the evidence bucket (ADR-0008 п. 7).
  local state
  state="$("$ROOT/infra/state.sh" "$ENVIRONMENT" path)"
  [[ -f "$state" ]] || die "no encrypted OpenTofu state at $state (infra/state.sh keeps it)"
  decrypted | python3 -I "$ROOT/scripts/release_evidence.py" release --environment "$ENVIRONMENT" --sha "$SHA" --state "$state"
}

ship_secrets() {
  local node
  for node in "${NODES[@]}"; do
    decrypted | python3 -I "$ROOT/scripts/release_secrets.py" tar --node "$node" --render "$(render_dir)" \
      | on "$node" 'install -d -o 0 -g 0 -m 0700 /etc/metrilark/secrets && tar -x -C /etc/metrilark/secrets'
  done
}

ship_node() {
  # The rendered directory goes to the node's release archive, then
  # replaces deploy_dir; host/apply.sh hands the secrets to their readers.
  local node archive="$RELEASES/$SHA"
  for node in "${NODES[@]}"; do
    tar -C "$(render_dir)/$node" -c . | on "$node" "set -e
      rm -rf $archive.new && mkdir -p $archive.new && tar -x -C $archive.new
      rm -rf $archive && mv $archive.new $archive"
    activate "$node" "$SHA"
    compose_pinned "$node"
    on "$node" "$(deploy_dir)/host/compose.sh config --images | grep '@sha256:' | sort -u | xargs -r -n1 docker pull --quiet >/dev/null"
  done
}

compose_pinned() {
  # host/apply.sh installed Docker; Compose must be the version values pin.
  local want have
  want="$(value docker.compose)"
  want="${want%%-*}"
  have="$(on "$1" 'docker compose version --short')"
  [[ "$have" == "$want" ]] || die "$1 runs Compose $have, values pin $want"
}

activate() {
  # $1 node, $2 sha: that release's directory becomes deploy_dir, its actor
  # binaries the host's, and host/apply.sh runs.
  local node="$1" sha="$2" dir
  dir="$(deploy_dir)"
  # repo-idle first: a running repo-attach holds the pgBackRest lock through its
  # check, and host/apply.sh would then fail after the swap (5-03).
  on "$node" "set -e
    test -d $RELEASES/$sha || { echo 'no release $sha on this node' >&2; exit 1; }
    if [ -f $RELEASES/$sha/host/backup.sh ]; then bash $RELEASES/$sha/host/backup.sh repo-idle; fi
    rm -rf $dir.new && cp -a $RELEASES/$sha $dir.new
    if [ -d $dir ]; then mv $dir $dir.old; fi
    mv $dir.new $dir && rm -rf $dir.old
    install -d -m 0755 $ACTOR_BIN
    install -o 0 -g 0 -m 0755 $dir/host-bin/* $ACTOR_BIN/
    bash $dir/host/apply.sh"
}

data_services() {
  # --no-deps: Compose would otherwise also recreate every dependency whose
  # configuration changed, the applications included, before migrate (5).
  # The guards are asked again, now with Compose's own hashes of the new
  # directory; and a copy may have started since the preflight.
  local node
  compose_hash_self_test
  control_plane_guard data
  clickhouse_compose_guard
  for node in "${NODES[@]}"; do
    if [[ "$node" == main && "$CONTROL_PLANE" == restart ]]; then
      note "main: control-pg is recreated now; about 30 s without the control plane"
    fi
    on "$node" "set -e
      services=\$($(deploy_dir)/host/compose.sh config --services | grep -vE '$APP_SERVICES|$GUARDS|$EDGE' || true)
      $(deploy_dir)/host/compose.sh up --detach --wait --no-deps \$services"
  done
  # archive-push fails until the stanza exists in both repositories (S15c);
  # stanza-create keeps a valid one, check proves that WAL reaches them.
  local backrest
  backrest="docker exec -u 999 $PROJECT-control-pg-1 pgbackrest --stanza=$(value pgbackrest.stanza)"
  on main "$backrest stanza-create && $backrest check"
}

# --- rollout -----------------------------------------------------------------

one_shot() {
  # $1 network, $2 the secret on stdin, rest: environment and CLI arguments
  local network="$1" secret="$2"
  shift 2
  secret_value "$secret" | on main "docker run --rm --interactive --network $network --read-only \
    --cap-drop ALL --security-opt no-new-privileges --user 65532:65532 $(printf '%q ' "$@")"
}

migrate() {
  local app
  app="$(image app)"
  one_shot "${PROJECT}_data" control-pg-admin \
    -e METRILARK__MIGRATION_DB__HOST=control-pg -e METRILARK__MIGRATION_DB__PORT=5432 \
    -e METRILARK__MIGRATION_DB__USER=postgres -e "METRILARK__MIGRATION_DB__DATABASE=$CONTROL_DATABASE" \
    -e METRILARK__MIGRATION_DB__PASSWORD_FILE=/dev/stdin "$app" metrilark migrate
  one_shot "${PROJECT}_data" journal-admin \
    -e METRILARK__JOURNAL_MIGRATION_DB__HOST=journal-pg -e METRILARK__JOURNAL_MIGRATION_DB__PORT=5432 \
    -e METRILARK__JOURNAL_MIGRATION_DB__USER=postgres -e "METRILARK__JOURNAL_MIGRATION_DB__DATABASE=$(value journal.database)" \
    -e METRILARK__JOURNAL_MIGRATION_DB__PASSWORD_FILE=/dev/stdin "$app" metrilark migrate-journal
  role_passwords
  local node
  for node in "${NODES[@]}"; do
    on "$node" "set -e
      guards=\$($(deploy_dir)/host/compose.sh config --services | grep -E '$GUARDS')
      $(deploy_dir)/host/compose.sh up --detach --wait \$guards"
  done
}

role_passwords() {
  # Verifiers only; psql over the server's own socket as postgres (peer).
  decrypted | python3 -I "$ROOT/scripts/release_secrets.py" role-sql --cluster control \
    | on main "docker exec -i ${PROJECT}-control-pg-1 psql -X -q -U postgres -d $CONTROL_DATABASE -v ON_ERROR_STOP=1"
  decrypted | python3 -I "$ROOT/scripts/release_secrets.py" role-sql --cluster journal \
    | on main "set -e
      container=\$(docker ps -q --filter 'name=^${PROJECT}-journal-pg-[ab]-1\$')
      test \$(echo \"\$container\" | wc -w) -eq 1
      docker exec -i \$container psql -X -q -U postgres -d $(value journal.database) -v ON_ERROR_STOP=1"
}

migrate_clickhouse() {
  # metrilark answers only on ClickHouse's loopback (D-6): the one-shot
  # container shares the server's network namespace.
  one_shot "container:${PROJECT}-clickhouse-1" clickhouse-metrilark \
    -e METRILARK__CLICKHOUSE__URL=http://127.0.0.1:8123 -e METRILARK__CLICKHOUSE__USER=metrilark \
    -e "METRILARK__CLICKHOUSE__DATABASE=$CLICKHOUSE_DATABASE" \
    -e METRILARK__CLICKHOUSE__PASSWORD_FILE=/dev/stdin "$(image app)" metrilark migrate-clickhouse
}

restart() {
  # $1 node, rest: services, recreated on this release's directory one by one
  local node="$1" service
  shift
  for service in "$@"; do
    compose_on "$node" up --detach --no-deps --wait "$service"
  done
}

worker() { restart main worker salt-rotator; restart secondary worker; }
worker_back() { restart secondary worker; restart main salt-rotator worker; }
api() {
  restart main api
  api_gate
}
web() {
  restart main web
  web_gate
}
ingest() { ingest_walk main secondary; }
ingest_back() { ingest_walk secondary main; }

ingest_walk() {
  # $1, $2: this direction's order. An ingest that is not ready serves
  # nothing, so it goes first: a ready ingest is never restarted while the
  # other one is not (a rollback after a node that never got ready, say).
  local first="$1" second="$2" first_state second_state
  first_state="$(ingest_ready "$first" "$INGEST_STATE_TRIES")" || true
  second_state="$(ingest_ready "$second" "$INGEST_STATE_TRIES")" || true
  if [[ "$first_state" == 200 && "$second_state" != 200 ]]; then
    note "$second: ingest is not ready (/readyz '$second_state') and serves nothing: it goes first, $first after it"
    ingest_on "$second" "$first" "$first_state"
    ingest_on "$first" "$second" 200
    return 0
  fi
  if [[ "$first_state" != 200 ]]; then
    [[ "$second_state" == 200 ]] || note "NEITHER ingest is ready (/readyz $first '$first_state', $second" \
      "'$second_state'): /v1/events is down already (or this is the first install); $first, then $second"
  fi
  ingest_on "$first" "$second" "$second_state"
  ingest_on "$second" "$first" 200
}

ingest_ready() {
  # $1 node, $2 tries: its /readyz where both Caddies check it, 2 s apart
  # until exactly 200 (no redirects, no proxy); prints the last answer.
  local node="$1" tries="$2" probe try status=""
  probe="curl --noproxy '*' --silent --output /dev/null --write-out '%{http_code}' --max-time 5"
  probe+=" http://$(value "nodes.$node.wireguard_address"):$INGEST_OPS_PORT/readyz"
  for ((try = 1; try <= tries; try++)); do
    status="$(on "$node" "$probe")" || true
    if [[ "$status" == 200 ]]; then
      echo 200
      return 0
    fi
    ((try == tries)) || sleep "$INGEST_READY_INTERVAL_S"
  done
  echo "${status:-none}"
  return 1
}

ingest_on() {
  # $1 node, $2 the other node, $3 its last /readyz answer: $1's ingest
  # recreated on this release's directory, then the gate.
  restart "$1" ingest
  ingest_gate "$@"
}

ingest_gate() {
  # $1 node, $2 the other node, $3 its last /readyz answer: $1's ingest
  # answers /readyz 200; after one health tick every node whose Caddy runs
  # with a certificate routes POST /v1/events to an ingest. A failure stops
  # the step before the other node is touched.
  local node="$1" other="$2" other_state="$3" status other_text edge_node running certificate
  if ! status="$(ingest_ready "$node" "$INGEST_READY_TRIES")"; then
    other_text="was not ready either (/readyz '$other_state' when last asked): /v1/events is likely down"
    [[ "$other_state" != 200 ]] || other_text="answered /readyz 200 when last asked and was not touched"
    die "$node: ingest did not become ready: /readyz answered '$status' after $INGEST_READY_TRIES tries; the" \
      "other node's ingest ($other) $other_text. See \`docker logs ${PROJECT}-ingest-1\` on $node; run the" \
      "release again once it is fixed (it restarts a node that is not ready first)"
  fi
  note "$node: ingest is ready; $INGEST_ROUTE_SETTLE_S s for both Caddies to take it back"
  sleep "$INGEST_ROUTE_SETTLE_S"
  for edge_node in "${NODES[@]}"; do
    running="$(on "$edge_node" "$EDGE_RUNNING")" || die "$edge_node: cannot ask for its Caddy container"
    certificate="$(certificate_on "$edge_node")" || die "$edge_node: cannot look for Caddy's certificate"
    if [[ -n "$running" && -n "$certificate" ]]; then
      edge_gate "$edge_node" "$EDGE_GATE_TRIES"
    else
      note "$edge_node: no Caddy with a certificate runs yet (first install): the routed check is skipped"
    fi
  done
}

certificate_on() {
  # $1 node: the path of Caddy's certificate for the ingest host, empty without one.
  on "$1" "find $(value data.caddy_dir)/caddy/certificates -name $(value domains.ingest).crt -print -quit 2>/dev/null || true"
}

poll_until() {
  # $1 node, $2 tries, $3 seconds between tries, $4 the probe's command line
  # for the node's shell, $5 the pattern an answer must match: the last answer
  # on stdout. A probe that fails over ssh is not an answer that matches.
  local node="$1" tries="$2" interval="$3" probe="$4" pattern="$5" try status=""
  for ((try = 1; try <= tries; try++)); do
    if status="$(on "$node" "$probe")" && [[ "$status" =~ $pattern ]]; then
      echo "$status"
      return 0
    fi
    ((try == tries)) || sleep "$interval"
  done
  echo "${status:-none}"
  return 1
}

api_gate() {
  # api's /readyz answers 200 where deploy/main.yml publishes its ops port. A
  # failure stops the release here: the steps after api do not run, and
  # nothing is rolled back by itself (--rollback is the operator's call).
  local address probe status
  address="$(value nodes.main.wireguard_address)"
  probe="curl --noproxy '*' --silent --output /dev/null --write-out '%{http_code}' --max-time 5"
  probe+=" http://$address:$API_OPS_PORT/readyz"
  if ! status="$(poll_until main "$API_READY_TRIES" "$API_READY_INTERVAL_S" "$probe" '^200$')"; then
    die "main: api did not become ready: /readyz at http://$address:$API_OPS_PORT answered '$status' after" \
      "$API_READY_TRIES tries ($API_READY_INTERVAL_S s apart, asked from main over ssh). The steps after api did" \
      "not run and nothing was rolled back. See \`docker logs ${PROJECT}-api-1\` on main; run the release again" \
      "once it is fixed, or go back with --rollback <sha>"
  fi
  note "main: api is ready (/readyz 200)"
}

web_gate() {
  # Next answers inside its container (the image has node, no shell tools);
  # same stop as api_gate.
  local script probe status
  script="fetch('http://127.0.0.1:$WEB_PORT$WEB_PROBE_PATH',{redirect:'manual',signal:AbortSignal.timeout(4000)})"
  script+=".then(r=>process.stdout.write(String(r.status)),()=>process.exit(1))"
  probe="docker exec ${PROJECT}-web-1 node -e $(printf '%q' "$script")"
  if ! status="$(poll_until main "$WEB_READY_TRIES" "$WEB_READY_INTERVAL_S" "$probe" '^[1-4][0-9][0-9]$')"; then
    die "main: web did not answer: GET http://127.0.0.1:$WEB_PORT$WEB_PROBE_PATH inside ${PROJECT}-web-1 gave" \
      "'$status' after $WEB_READY_TRIES tries ('none' is no answer at all; $WEB_READY_INTERVAL_S s apart, asked" \
      "from main over ssh; a 5xx does not count). The steps after web did not run and nothing was rolled back. See" \
      "\`docker logs ${PROJECT}-web-1\` on main; run the release again once it is fixed, or go back with" \
      "--rollback <sha>"
  fi
  note "main: web answers ($status)"
}

edge() { edge_on main; edge_on secondary; }
edge_back() { edge_on secondary; edge_on main; }

edge_on() {
  # $1 node: Caddy on the node's directory, always `up --no-deps` so Compose
  # computes its label the same way each time and decides itself: Caddy has
  # depends_on, and `config --hash caddy` is no measure for it (Compose 2.21
  # printed a dependency's hash). Recreated = its container ID changed. Then an
  # HTTPS request through it must reach an ingest before the next node.
  local node="$1" before after blip="" host certificate tries="$EDGE_GATE_TRIES"
  host="$(value domains.ingest)"
  certificate="$(certificate_on "$node")" || die "$node: cannot look for Caddy's certificate"
  before="$(on "$node" "$EDGE_ID")" || die "$node: cannot ask for its Caddy container"
  compose_on "$node" up --detach --no-deps --wait caddy \
    || die "$node: Caddy did not come up healthy (Compose's up --wait failed, its healthcheck in deploy/*.yml):" \
      "see \`host/compose.sh ps caddy\` and \`docker logs ${PROJECT}-caddy-1\` on $node; the other node's Caddy is untouched"
  after="$(on "$node" "$EDGE_ID")" || die "$node: cannot ask for its Caddy container"
  if [[ "$after" != "$before" ]]; then
    [[ "$node" != main ]] || blip=", and the dashboard did not answer"
    note "$node: Compose recreated Caddy (${before:0:12} -> ${after:0:12}): for a few seconds this node's" \
      "address refused HTTPS, ingest clients went to the other node's address$blip"
  fi
  # Without a certificate the long window holds whether or not Caddy was
  # recreated now: a run again after a window that ran out finds it unchanged.
  if [[ -z "$certificate" ]]; then
    tries="$EDGE_GATE_ISSUE_TRIES"
    note "$node: no certificate for $host yet: Caddy orders it over DNS-01 first, the HTTPS check waits up to" \
      "$tries tries. If that runs out, run the release again: every step keeps what is done, Caddy keeps the order"
  fi
  edge_gate "$node" "$tries"
}

edge_gate() {
  # $1 node, $2 tries: POST /v1/events without a body, through this node's
  # Caddy over HTTPS (its certificate checked), must get an ingest's 4xx.
  # Caddy itself answers 502/503/504 when no ingest passes its /readyz check.
  local node="$1" tries="$2" host probe try status=""
  host="$(value domains.ingest)"
  probe="curl --silent --output /dev/null --write-out '%{http_code}' --max-time 10"
  probe+=" --resolve $host:443:127.0.0.1 --request POST https://$host/v1/events"
  for ((try = 1; try <= tries; try++)); do
    status="$(on "$node" "$probe")" || true
    if [[ "$status" =~ ^4[0-9][0-9]$ && ! "$status" =~ ^(404|408|413)$ ]]; then
      return 0
    fi
    sleep "$EDGE_GATE_INTERVAL_S"
  done
  die "$node: Caddy does not reach an ingest over HTTPS after $tries tries (last status '${status:-none}');" \
    "the nodes after it are left as they were"
}

tracker_version() { python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["version"])' "$ROOT/sdk/browser/package.json"; }

tracker_publish() {
  # /js/vX.Y.Z/script.js is published once and never changes (operations
  # «Версии SDK»): an existing different file stops the release.
  local version node
  version="$(tracker_version)"
  for node in "${NODES[@]}"; do
    on "$node" "set -e
      dir=$(value data.tracker_dir)/js/v$version
      if [ -f \$dir/script.js ]; then cat > /tmp/metrilark-tracker.$$; cmp -s /tmp/metrilark-tracker.$$ \$dir/script.js \
        || { rm -f /tmp/metrilark-tracker.$$; echo 'v$version/script.js differs from the published file' >&2; exit 1; }
        rm -f /tmp/metrilark-tracker.$$
      else install -d -m 0755 \$dir && cat > \$dir/.script.js.new && chmod 0644 \$dir/.script.js.new && mv \$dir/.script.js.new \$dir/script.js; fi" \
      <"$TRACKER_DIST/v$version/script.js"
  done
  tracker_alias "$version"
}

tracker_alias() {
  # $1 version: /js/script.js becomes a copy of it, by rename.
  local version="$1" node
  for node in "${NODES[@]}"; do
    on "$node" "set -e
      js=$(value data.tracker_dir)/js
      test -f \$js/v$version/script.js
      cp \$js/v$version/script.js \$js/.script.js.new && mv \$js/.script.js.new \$js/script.js
      echo $version > $TRACKER_ALIAS_RECORD"
  done
}

tracker_back() {
  local node version
  for node in "${NODES[@]}"; do
    version="$(on "$node" "cat $RELEASES/$SHA/tracker-version")"
    [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "$node: release $SHA has no tracker version"
  done
  tracker_alias "$version"
}

record() {
  # The release log and the archive: the last KEEP_RELEASES releases stay
  # (directories and images), so a rollback has somewhere to go. A
  # content-tagged image is shared by releases: it goes only when no kept
  # release's compose.json names it, and docker keeps one a container uses.
  local node
  for node in "${NODES[@]}"; do
    on "$node" "set -e
      echo $SHA >> $RELEASE_LOG
      keep=\$(tac $RELEASE_LOG | awk '!seen[\$0]++' | head -n $KEEP_RELEASES)
      for dir in $RELEASES/*; do
        sha=\$(basename \$dir)
        echo \"\$keep\" | grep -qx \$sha && continue
        rm -rf \$dir
        docker image ls --format '{{.Repository}}:{{.Tag}}' | grep \":\$sha\\\$\" | xargs -r docker image rm >/dev/null
      done
      for ref in \$(docker image ls --format '{{.Repository}}:{{.Tag}}' | grep -E '^metrilark-(caddy|control-pg):content-' || true); do
        cat $RELEASES/*/compose.json | grep -qF \"\\\"\$ref\\\"\" && continue
        docker image rm \$ref >/dev/null || echo \"release.sh: $node keeps \$ref: a container uses it\" >&2
      done"
  done
}

# --- rollback ----------------------------------------------------------------

rollback_preflight() {
  git -C "$ROOT" cat-file -e "$SHA^{commit}" 2>/dev/null || die "$SHA is not a commit here"
  local node
  for node in "${NODES[@]}"; do
    on "$node" "test -d $RELEASES/$SHA" || die "$node keeps no release $SHA"
  done
}

restore_nodes() {
  local node
  for node in "${NODES[@]}"; do
    activate "$node" "$SHA"
  done
}

# --- plans -------------------------------------------------------------------

release_plan() {
  local accepted="refused"
  ((RESTART_CONTROL_PLANE == 0)) || accepted="accepted by --restart-control-plane, refused while a pgBackRest copy runs"
  step preflight "clean tree at $SHA; docker, ssh, sops, zstd, pnpm here; both nodes answer over SSH; ClickHouse guard: the running ClickHouse image equals the release's (a changed one goes through docs/operations/runbooks/clickhouse-lts.md); control-pg guard: a release that recreates control-pg on main (new content tag or configuration hash; the rest of its service is compared in step data) is $accepted, a PostgreSQL major change is refused" preflight
  step build "images metrilark-{app,journal,web,ch-backup}:$SHA, metrilark-{caddy,control-pg} under their content tag unless built already and passing the image checks again, the slot actors' host binaries, the tracker bundle" build
  step render "infra/render.py $ENVIRONMENT --release $SHA into build/release/$ENVIRONMENT" render
  step evidence "SOPS bundle, IaC at $SHA and the encrypted OpenTofu state -> sops/$ENVIRONMENT/releases/ of the evidence bucket" evidence
  step secrets "sops decrypt -> /etc/metrilark/secrets of each node as deploy/secrets/manifest.toml lists, ClickHouse hashes where mounted" ship_secrets
  step ship-node "node directory -> $RELEASES/$SHA -> deploy_dir; actor binaries; host/apply.sh; Compose as pinned; pinned images pulled" ship_node
  step ship-images "docker save | zstd | ssh docker load per node, image ids compared; a content-tagged image the node has is kept" ship_images
  step data "$COMPOSE_HASH_SENTINEL recreated on main, its label must equal Compose's config --hash (the method check); control-pg guard again, now on Compose's own hash of its service on main; any change of ClickHouse's Compose service refused; Compose up --wait --no-deps of the data services (every service but the applications, the guards and Caddy); pgBackRest stanza-create and check" data_services
  step migrate "metrilark migrate, metrilark migrate-journal (expand only), login passwords, journal-guard" migrate
  step migrate-clickhouse "metrilark migrate-clickhouse in ClickHouse's network namespace" migrate_clickhouse
  step worker "worker and salt-rotator on main, then the standby worker on the secondary" worker
  step api "api on main, then the api gate: /readyz 200 on main's WireGuard address and port $API_OPS_PORT, up to $API_READY_TRIES tries $API_READY_INTERVAL_S s apart; otherwise the release stops here" api
  step ingest "ingest on main, then on the secondary (a node whose /readyz is not 200 first), one instance at a time; before the next node the ingest gate: /readyz 200 on the node's WireGuard address, $INGEST_ROUTE_SETTLE_S s for Caddy, then the HTTPS POST /v1/events through each running Caddy" ingest
  step web "Next.js on main, then the web gate: a page answer under 500 from inside its container (port $WEB_PORT), up to $WEB_READY_TRIES tries $WEB_READY_INTERVAL_S s apart; otherwise the release stops here" web
  step caddy "Caddy on main, then on the secondary, up --no-deps: Compose recreates it only when its service changed (told by its container ID), each followed by an HTTPS POST /v1/events that must reach an ingest (a recreate refuses HTTPS on that node for seconds; on main the dashboard too; a node without a certificate waits up to $EDGE_GATE_ISSUE_TRIES tries for it)" edge
  step tracker-alias "/js/v$(tracker_version)/script.js published on both nodes, then /js/script.js" tracker_publish
  step record "release log; releases beyond the last $KEEP_RELEASES removed with their images, content-tagged images when no kept release names them" record
}

rollback_plan() {
  step preflight "release $SHA kept on both nodes" rollback_preflight
  step restore "$RELEASES/$SHA -> deploy_dir on both nodes; its actor binaries; host/apply.sh; control-pg is not recreated" restore_nodes
  step tracker-alias "/js/script.js back to the version of release $SHA" tracker_back
  step caddy "Caddy on the secondary, then on main, up --no-deps back to release $SHA's service (Compose recreates it if it differs), each followed by the HTTPS check" edge_back
  step web "Next.js on main, then the web gate: a page answer under 500 from inside its container (port $WEB_PORT), up to $WEB_READY_TRIES tries $WEB_READY_INTERVAL_S s apart; otherwise the release stops here" web
  step ingest "ingest on the secondary, then on main (a node whose /readyz is not 200 first), one instance at a time; before the next node the ingest gate: /readyz 200 on the node's WireGuard address, $INGEST_ROUTE_SETTLE_S s for Caddy, then the HTTPS POST /v1/events through each running Caddy" ingest_back
  step api "api on main, then the api gate: /readyz 200 on main's WireGuard address and port $API_OPS_PORT, up to $API_READY_TRIES tries $API_READY_INTERVAL_S s apart; otherwise the release stops here" api
  step worker "the standby worker on the secondary, then salt-rotator and worker on main" worker_back
  step record "release log" record
}

main() {
  [[ $# -ge 1 ]] || die "usage: scripts/release.sh <staging|production> [--rollback <sha>] [--restart-control-plane] [--dry-run]"
  ENVIRONMENT="$1"
  shift
  [[ "$ENVIRONMENT" == staging || "$ENVIRONMENT" == production ]] || die "unknown environment '$ENVIRONMENT'"
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --dry-run) DRY_RUN=1 ;;
      --rollback) ROLLBACK="${2:?--rollback needs a sha}"; shift ;;
      --restart-control-plane) RESTART_CONTROL_PLANE=1 ;;
      *) die "unknown argument '$1'" ;;
    esac
    shift
  done
  if [[ -n "$ROLLBACK" ]]; then
    [[ "$ROLLBACK" =~ ^[0-9a-f]{40}$ ]] || die "--rollback takes a full git sha"
    ((RESTART_CONTROL_PLANE == 0)) || die "--restart-control-plane is for a release: a rollback never recreates control-pg"
    SHA="$ROLLBACK"
    rollback_plan
  else
    SHA="$(git -C "$ROOT" rev-parse HEAD)"
    release_plan
  fi
}

main "$@"
