# shellcheck shell=bash
# host-deploy.sh, prepare.sh — sourced by scripts/deploy/host-deploy.sh only.
# Steps pull, secrets, install, backup and data.

# --- step: pull --------------------------------------------------------------

pull_locked_image() {
  # $1 images.<key>, $2 <ns>/metrilark-X:<tag>@sha256:<digest>
  local key="$1" ref="$2" tag digest_ref pulled held
  [[ "$key" =~ ^images\.[a-z_]+$ && "$ref" =~ ^[a-z0-9._/-]+/metrilark-[a-z-]+:[A-Za-z0-9._-]+@sha256:[0-9a-f]{64}$ ]] \
    || die "images.lock: '$key $ref' is not a pinned Metrilark image"
  tag="${ref%@*}"
  digest_ref="${tag%:*}@${ref#*@}"
  grep -qF "\"$tag\"" "$NODE_DIR/compose.json" || die "images.lock pins $tag, which compose.json does not run"
  docker pull --quiet "$digest_ref" >/dev/null
  pulled="$(docker image inspect --format '{{.Id}}' "$digest_ref")"
  held="$(docker image ls --quiet --no-trunc "$tag")"
  if [[ -n "$held" && "$held" != "$pulled" && "$tag" == *:content-* ]]; then
    die "the host holds $tag as $held, the lock pins $pulled: a content tag never changes its image"
  fi
  docker tag "$digest_ref" "$tag"
  [[ "$(docker image inspect --format '{{.Id}}' "$tag")" == "$pulled" ]] || die "$tag is not the pinned image after tagging"
}

pull() {
  local key ref
  while read -r key ref; do
    [[ -n "$key" ]] || continue
    pull_locked_image "$key" "$ref"
  done <"$RELEASE_DIR/images.lock"
  # The other images are pinned by digest in the render (postgres, ClickHouse).
  bash "$NODE_DIR/host/compose.sh" config --images | grep '@sha256:' | sort -u | xargs -r -n1 docker pull --quiet >/dev/null
  control_plane_guard preflight
}

# --- step: secrets -----------------------------------------------------------

secrets() {
  # Generated values first (never changed once made), then the escrow, which
  # fails closed before any data exists; then the files of the containers.
  python3 -I "$RELEASE_DIR/scripts/deploy/host_secrets.py" generate --store "$STORE"
  local status=0
  (cd "$NODE_DIR" && bash host/single-escrow.sh "$STORE/generated.env") || status=$?
  ((status == 0)) || refuse "the escrow of generated.env failed (host/single-escrow.sh exit $status): nothing more is done"
  install -d -o 0 -g 0 -m 0700 "$SECRETS"
  install_secret_files
}

install_secret_files() {
  # Unpacked beside the files, then each moved in by rename. Files the
  # manifest no longer names are reported by name and kept: deleting a secret
  # is a person's decision.
  local incoming name wanted stale=""
  incoming="$(mktemp -d "$SECRETS/.incoming.XXXXXX")"
  secrets_env | python3 -I "$RELEASE_DIR/scripts/release_secrets.py" tar --node single --render "$RELEASE_DIR" \
    | tar -x -C "$incoming"
  wanted="$(file_names "$incoming")"
  while read -r name; do
    [[ -z "$name" ]] || mv -f "$incoming/$name" "$SECRETS/$name"
  done <<<"$wanted"
  rmdir "$incoming"
  stale="$(stale_names "$SECRETS" "$wanted")"
  [[ -z "$stale" ]] || note "secrets: files no longer in the manifest, kept (remove by hand when sure): $stale"
}

file_names() { find "$1" -mindepth 1 -maxdepth 1 -type f ! -name '.*' -exec basename {} \; | LC_ALL=C sort; }

stale_names() {
  # $1 directory, $2 the wanted names (one a line): the other file names, on one line.
  file_names "$1" | grep -vxF -e "${2:-/}" | tr '\n' ' ' | sed 's/ $//' || true
}

# --- step: install (restore reuses activate) ---------------------------------

point_deploy_dir() {
  # $1 the release's node directory: /opt/metrilark becomes a link to it, by rename.
  if [[ -d "$DEPLOY_DIR" && ! -L "$DEPLOY_DIR" ]]; then
    note "$DEPLOY_DIR is a directory, not a release link: kept as $DEPLOY_DIR.replaced"
    rm -rf "$DEPLOY_DIR.replaced"
    mv "$DEPLOY_DIR" "$DEPLOY_DIR.replaced"
  fi
  ln -sfn "$1" "$DEPLOY_DIR.new"
  mv -T "$DEPLOY_DIR.new" "$DEPLOY_DIR"
}

activate() {
  # The release's directory behind /opt/metrilark, its actor binaries, then
  # host/apply.sh through the link (the copy timers need that path).
  # repo-idle first (release.sh activate): a running repo-detach holds the pgBackRest lock.
  bash "$NODE_DIR/host/backup.sh" repo-idle
  point_deploy_dir "$NODE_DIR"
  install -d -m 0755 "$ACTOR_BIN"
  install -o 0 -g 0 -m 0755 "$RELEASE_DIR"/host-bin/* "$ACTOR_BIN/"
  bash "$DEPLOY_DIR/host/apply.sh"
}

install_release() { activate; }

# --- step: backup ------------------------------------------------------------

stanza_state() {
  # present, missing (pgBackRest's own "missing stanza path", code 1 of `info`)
  # or a failure: an answer that is neither is never read as "no stanza".
  # repo1 only: repo2's keys stay placeholders on the single host.
  local answer
  answer="$(docker exec -u "$CONTROL_PG_UID" "$PROJECT-control-pg-1" pgbackrest --stanza="$(stanza)" \
    --repo=1 --output=json info)" || return 1
  python3 -I -c 'import json, sys
stanzas = json.loads(sys.stdin.read())
codes = {s.get("status", {}).get("code") for s in stanzas}
if len(stanzas) != 1 or len(codes) != 1:
    sys.exit(1)
print("missing" if codes == {1} else "present")' <<<"$answer"
}

schema_migrated() {
  # yes once any migration of control-pg's database has succeeded, else no;
  # a question that gets no answer is a failure, never "no".
  local tables applied
  tables="$(count_of control "SELECT count(*) FROM pg_catalog.pg_tables WHERE schemaname = 'public' AND tablename = '_sqlx_migrations'")" || return 1
  ((tables > 0)) || { echo no; return 0; }
  applied="$(count_of control "SELECT count(*) FROM public._sqlx_migrations WHERE success")" || return 1
  if ((applied > 0)); then echo yes; else echo no; fi
}

backup_needed() {
  # From the system, never from the release log: no backup only while there is
  # nothing to copy (control-pg never initialised, or no migration ever
  # succeeded: pg_backup.sh cannot record such a copy, so asking for one would
  # stop every later deploy) or nowhere yet to copy it to (no stanza: the data
  # step creates it). Anything else copies. The data step writes the repo2
  # marker before stanza-create, so no marker means no stanza yet: a first run
  # that stopped between initdb and stanza-create reruns.
  local state migrated
  control_pg_initialised || { note "control-pg has no PG_VERSION: no data to copy yet"; return 1; }
  if [[ ! -f "$(at "$REPO2_MARKER")" ]]; then
    note "control-pg has data but repo2 is not detached yet, so no stanza exists: step data creates it; no backup is possible before"
    return 1
  fi
  state="$(stanza_state)" || die "cannot read the pgBackRest stanza of control-pg: refusing to migrate without a backup"
  if [[ "$state" == missing ]]; then
    note "control-pg has data but no pgBackRest stanza yet: step data creates it; no backup is possible before"
    return 1
  fi
  migrated="$(schema_migrated)" || die "cannot read the migrations of control-pg: refusing to migrate without a backup"
  [[ "$migrated" == no ]] || return 0
  note "no migration of control-pg has ever succeeded (a first install that stopped): there is no schema to back up yet"
  return 1
}

backup() {
  backup_needed || return 0
  bash "$DEPLOY_DIR/host/backup.sh" pg
}

# --- step: data --------------------------------------------------------------

# initdb resolves its effective uid through the passwd database and stops when
# it has no entry; the postgres server and pg_isready -U do not. A journal
# slot's uid (2101, 2102) has an account on the host but none in the image, so,
# as the image's own docker-entrypoint.sh does, a one-line passwd in tmpfs is
# given to initdb alone through libnss_wrapper (shipped by the Debian postgres
# image). The uid, PGDATA's owner and its 0700 stay those of the service.
# Expanded in the container.
# shellcheck disable=SC2016
INITDB_SCRIPT='if ! getent passwd "$(id -u)" >/dev/null; then
  wrapper=""
  for candidate in /usr/lib/*/libnss_wrapper.so /usr/lib/libnss_wrapper.so; do
    if [ -s "$candidate" ]; then wrapper="$candidate"; break; fi
  done
  [ -n "$wrapper" ] || { echo "initdb: uid $(id -u) has no passwd entry and the image has no libnss_wrapper.so" >&2; exit 1; }
  printf "postgres:x:%s:%s:PostgreSQL:/nonexistent:/usr/sbin/nologin\n" "$(id -u)" "$(id -g)" > /tmp/passwd
  printf "postgres:x:%s:\n" "$(id -g)" > /tmp/group
  export LD_PRELOAD="$wrapper" NSS_WRAPPER_PASSWD=/tmp/passwd NSS_WRAPPER_GROUP=/tmp/group
fi
exec initdb "$@"'

initdb_once() {
  # $1 service, $2 host PGDATA, $3 PGDATA in the container, $4 the superuser's secret.
  local service="$1" host_dir="$2" inner="$3" secret="$4" uid image
  [[ ! -s "$host_dir/PG_VERSION" ]] || return 0
  [[ -z "$(ls -A "$host_dir")" ]] || die "$host_dir has files but no PG_VERSION: look before anything is removed"
  uid="$(service_uid "$service")"
  image="$(service_image "$service")"
  note "$service: initdb in $host_dir (uid $uid)"
  secret_value "$secret" | docker run --rm --interactive --network none --read-only --tmpfs /tmp \
    --cap-drop ALL --security-opt no-new-privileges --user "$uid:$uid" --volume "$host_dir:$inner" \
    --entrypoint /bin/bash "$image" -euo pipefail -c "$INITDB_SCRIPT" initdb --pgdata="$inner" \
    --username=postgres --pwfile=/dev/stdin --encoding="$INITDB_ENCODING" --locale="$INITDB_LOCALE" \
    --auth-local=trust --auth-host=reject >/dev/null
}

create_database() {
  # $1 control or journal, $2 the database: made once. initdb leaves only the
  # system databases, and the image's entrypoint (POSTGRES_DB) is not used here.
  printf '%s\n' "SELECT format('CREATE DATABASE %I', :'name') WHERE NOT EXISTS
    (SELECT FROM pg_catalog.pg_database WHERE datname = :'name') \\gexec" \
    | "$1_sql" -d postgres -v name="$2" -f - >/dev/null || die "creating the database $2 on the $1 cluster failed"
}

data_service_names() {
  # Every service but the applications, the guards, Caddy; slot B only once it
  # holds a basebackup (step migrate makes it).
  local services
  services="$(bash "$DEPLOY_DIR/host/compose.sh" config --services | grep -vE "$APP_SERVICES|$GUARDS|$EDGE|$STANDBY" || true)"
  standby_initialised && services+=$'\n'journal-pg-b
  echo "$services"
}

stanza_create() {
  # A running archive-push holds the stanza's lock: a segment queued before the
  # first stanza, or ordinary archiving on a later deploy. It lets go when it
  # ends, so that refusal, and only that one, is tried again.
  local try status
  for ((try = 1; try <= STANZA_TRIES; try++)); do
    status=0
    docker exec -u "$CONTROL_PG_UID" "$PROJECT-control-pg-1" pgbackrest --stanza="$(stanza)" stanza-create || status=$?
    ((status == PGBACKREST_LOCKED)) || return "$status"
    ((try == STANZA_TRIES)) || sleep "$READY_INTERVAL_S"
  done
  die "pgBackRest's lock is still held after $STANZA_TRIES tries of stanza-create"
}

repository_check() {
  # An archive-push hands the stanza's lock to a worker of its own. When
  # stanza-create takes the lock in between, the worker gives up, the push waits
  # out archive-timeout with nobody pushing, and this check with it. PostgreSQL
  # then pushes the segment again: that timeout, and only that one, is checked
  # once more. A repository that takes no segment fails the second check too.
  local status=0
  bash "$DEPLOY_DIR/host/backup.sh" check || status=$?
  ((status == PGBACKREST_ARCHIVE_TIMEOUT)) || return "$status"
  note "a WAL segment did not reach the archive in time: checking the repository once more"
  bash "$DEPLOY_DIR/host/backup.sh" check
}

single_repository() {
  # repo2 is detached before stanza-create: create and check run on every
  # repository of the config, and repo2's keys are placeholders (M5).
  if [[ ! -f "$REPO2_MARKER" ]]; then
    bash "$DEPLOY_DIR/host/backup.sh" repo-detach 2 "$REPO2_REASON"
  fi
  grep -qx 'repo=2' "$REPO2_MARKER" || die "$REPO2_MARKER does not say repo=2: look at it before deploying"
  stanza_create
  repository_check
}

data_services() {
  compose_hash_self_test
  control_plane_guard data
  clickhouse_compose_guard
  initdb_once control-pg "$CONTROL_PG_DIR" "$CONTROL_PG_PGDATA" control-pg-admin
  initdb_once journal-pg-a "$JOURNAL_ROOT/slot_a/pgdata" "$JOURNAL_ROOT/slot_a/pgdata" journal-admin
  local -a services
  mapfile -t services < <(data_service_names)
  bash "$DEPLOY_DIR/host/compose.sh" up --detach --wait --no-deps "${services[@]}"
  create_database control "$CONTROL_DATABASE"
  create_database journal "$(journal_database)"
  single_repository
}
