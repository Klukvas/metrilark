# shellcheck shell=bash
# host-deploy.sh, journal.sh — sourced by scripts/deploy/host-deploy.sh only.
# Step migrate (schema, passwords, the journal origin, actor configs, slot B) and migrate-clickhouse.

# --- step: migrate -----------------------------------------------------------

one_shot() {
  # $1 network, $2 the secret on stdin, rest: docker run arguments and the command.
  local network="$1" secret="$2"
  shift 2
  secret_value "$secret" | docker run --rm --interactive --network "$network" --read-only \
    --cap-drop ALL --security-opt no-new-privileges --user "$APP_UID:$APP_UID" "$@"
}

schema_migrations() {
  local app
  app="$(service_image worker)"
  one_shot "${PROJECT}_data" control-pg-admin \
    -e METRILARK__MIGRATION_DB__HOST=control-pg -e METRILARK__MIGRATION_DB__PORT=5432 \
    -e METRILARK__MIGRATION_DB__USER=postgres -e "METRILARK__MIGRATION_DB__DATABASE=$CONTROL_DATABASE" \
    -e METRILARK__MIGRATION_DB__PASSWORD_FILE=/dev/stdin "$app" metrilark migrate
  one_shot "${PROJECT}_data" journal-admin \
    -e METRILARK__JOURNAL_MIGRATION_DB__HOST=journal-pg -e METRILARK__JOURNAL_MIGRATION_DB__PORT=5432 \
    -e METRILARK__JOURNAL_MIGRATION_DB__USER=postgres -e "METRILARK__JOURNAL_MIGRATION_DB__DATABASE=$(journal_database)" \
    -e METRILARK__JOURNAL_MIGRATION_DB__PASSWORD_FILE=/dev/stdin "$app" metrilark migrate-journal
}

role_passwords() {
  # SCRAM verifiers only. psql's own errors would echo the statement, so they
  # are dropped; the failure names the cluster.
  secrets_env | python3 -I "$RELEASE_DIR/scripts/release_secrets.py" role-sql --cluster control \
    | control_sql >/dev/null 2>&1 || die "setting the control-plane login passwords failed (psql output withheld: it holds verifiers)"
  secrets_env | python3 -I "$RELEASE_DIR/scripts/release_secrets.py" role-sql --cluster journal \
    | journal_sql >/dev/null 2>&1 || die "setting the journal login passwords failed (psql output withheld: it holds verifiers)"
}

journal_active() {
  local count
  count="$(count_of journal "SELECT count(*) FROM journal.journal_meta WHERE phase = 'active'")"
  ((count == 1))
}

journal_init() {
  # bootstrap_dataset() over slot A's socket and its host record (dev compose
  # journal-init); done when the active origin exists and the record is written.
  if journal_active && journal_recorded; then
    return 0
  fi
  local uid
  uid="$(service_uid journal-pg-a)"
  docker run --rm --network none --read-only --cap-drop ALL --security-opt no-new-privileges --user "$uid:$uid" \
    --volume "$JOURNAL_ROOT/slot_a:$JOURNAL_ROOT/slot_a" --volume "$JOURNAL_ROOT/slot_a/run:/var/run/postgresql" \
    -e METRILARK_JOURNAL_INIT_SOCKET=/var/run/postgresql -e METRILARK_JOURNAL_INIT_USER=postgres \
    -e "METRILARK_JOURNAL_INIT_DATABASE=$(journal_database)" -e "METRILARK_JOURNAL_INIT_SLOT=$JOURNAL_ROOT/slot_a" \
    --entrypoint /usr/local/bin/metrilark-journal-init "$(service_image worker)" >&2
  journal_active || die "journal-init ran but the journal has no active origin"
}

# The journal's e1 receipt while the live journal is still that origin (scripts/dev/staging-up.sh).
JOURNAL_RECEIPT="SELECT r.receipt_id, encode(r.receipt_sha256, 'hex'), r.receipt_body::text
  FROM journal.dataset_bootstrap_receipt r
  JOIN journal.journal_meta m ON m.dataset_id = r.dataset_id
  JOIN journal.journal_cursor c ON c.dataset_id = m.dataset_id AND c.activation_id = m.activation_id AND c.epoch = m.epoch
  WHERE m.phase = 'active' AND m.activation_id::text = r.receipt_body->>'activation_id'
    AND m.epoch::text = r.receipt_body->>'epoch'
    AND r.receipt_sha256 = sha256(convert_to(r.receipt_body::text, 'UTF8'))"

ledger_cursor() {
  # The control plane's first ledger_cursor (migration 202612100003); done when the row exists.
  local rows receipt receipt_id digest body
  rows="$(count_of control 'SELECT count(*) FROM public.ledger_cursor')"
  ((rows == 0)) || return 0
  receipt="$(journal_sql -F $'\t' -c "$JOURNAL_RECEIPT")"
  IFS=$'\t' read -r receipt_id digest body <<<"$receipt"
  [[ -n "$body" && "$receipt" != *$'\n'* ]] || die "the journal has no single bootstrap receipt of its active origin"
  printf '%s\n' "SELECT public.ledger_cursor_bootstrap(:'receipt_id'::uuid, decode(:'digest', 'hex'), :'body'::jsonb);" \
    | control_sql -v receipt_id="$receipt_id" -v digest="$digest" -v body="$body" -f - >/dev/null 2>&1 \
    || die "ledger_cursor_bootstrap failed (psql output withheld: it would print the receipt)"
}

sdk_releases() {
  control_sql -f - <"$RELEASE_DIR/deploy/local-staging/bootstrap/sdk_release.sql" >/dev/null
}

replace_if_changed() {
  # $1 path, $2 owner uid; the content on stdin. 0400, through a rename; unchanged content is left alone.
  local path="$1" uid="$2" temporary
  temporary="$(mktemp "$(dirname "$path")/.$(basename "$path").XXXXXX")"
  cat >"$temporary"
  if cmp -s "$temporary" "$path"; then
    rm -f "$temporary"
    return 0
  fi
  chown "$uid:$uid" "$temporary"
  chmod 0400 "$temporary"
  mv -f "$temporary" "$path"
  note "wrote $path"
}

actor_configs() {
  # /etc/metrilark/slot_<x>/{journal-readback,seed-sink}.conf of both slots (M3):
  # node_incarnation is the active origin's incarnation; receipts and seeds in
  # the slot's own directory (the units' only writable path).
  local incarnation slot uid service tool="$RELEASE_DIR/scripts/deploy/host_secrets.py"
  incarnation="$(journal_sql -c "SELECT incarnation FROM journal.journal_meta WHERE phase = 'active'")"
  for slot in a b; do
    service="journal-pg-$slot"
    uid="$(service_uid "$service")"
    install -d -o "$uid" -g "$uid" -m 0700 "$JOURNAL_ROOT/slot_$slot/receipts" "$JOURNAL_ROOT/slot_$slot/seeds" \
      "$ACTOR_CONFIG_ROOT/slot_$slot"
    python3 -I "$tool" actor-config --kind readback --slot "$slot" --journal-root "$JOURNAL_ROOT" \
      --incarnation "$incarnation" --database "$(journal_database)" \
      | replace_if_changed "$ACTOR_CONFIG_ROOT/slot_$slot/journal-readback.conf" "$uid"
    python3 -I "$tool" actor-config --kind seed-sink --slot "$slot" --journal-root "$JOURNAL_ROOT" \
      --producer-uid "$(service_uid ingest)" | replace_if_changed "$ACTOR_CONFIG_ROOT/slot_$slot/seed-sink.conf" "$uid"
  done
}

# Inside the one-shot basebackup container: the replicator's password from
# stdin into a passfile on tmpfs, never on a command line. No
# --write-recovery-conf: it would copy the connection, password included,
# into postgresql.auto.conf; journal-pg-b gets primary_conninfo and
# primary_slot_name on its postgres command line (the render), so only
# standby.signal is needed. Expanded in the container.
# shellcheck disable=SC2016
BASEBACKUP_SCRIPT='umask 077
IFS= read -r password || [ -n "$password" ]
escaped=${password//\\/\\\\}
escaped=${escaped//:/\\:}
printf "journal-pg:5432:replication:replicator:%s\n" "$escaped" > /tmp/pgpass
export PGPASSFILE=/tmp/pgpass
pg_basebackup --host=journal-pg --port=5432 --username=replicator --pgdata="$1" --checkpoint=fast \
  --wal-method=stream --slot=journal_standby
: > "$1/standby.signal"'

slot_query() { journal_sql -c "SELECT $1 FROM pg_replication_slots WHERE slot_name = '$STANDBY_SLOT'"; }

standby_slot() {
  # The physical slot on the primary: without it a standby that falls behind
  # loses WAL for good (archive_mode = off). Prints its wal_status.
  local slots
  slots="$(count_of journal "SELECT count(*) FROM pg_replication_slots WHERE slot_name = '$STANDBY_SLOT'")"
  if ((slots == 0)); then
    journal_sql -c "SELECT pg_create_physical_replication_slot('$STANDBY_SLOT')" >/dev/null
  fi
  slot_query "coalesce(wal_status, '')"
}

standby_pgdata() { echo "$JOURNAL_ROOT/slot_b/pgdata"; }

may_wipe_standby() {
  # Only a standby is ever emptied: journal-pg-a must be the primary and B's
  # PGDATA, when it holds a cluster, must carry standby.signal. A promoted B
  # (no signal) or a primary in recovery means a failover happened: a person decides.
  local pgdata in_recovery
  pgdata="$(standby_pgdata)"
  in_recovery="$(journal_sql -c 'SELECT pg_is_in_recovery()')"
  [[ "$in_recovery" == f ]] || refuse "slot $STANDBY_SLOT is lost but journal-pg-a is in recovery ('$in_recovery'): not wiping slot B"
  if [[ -s "$pgdata/PG_VERSION" && ! -f "$pgdata/standby.signal" ]]; then
    refuse "slot $STANDBY_SLOT is lost but $pgdata has no standby.signal (a promoted journal-pg-b?): not wiping it"
  fi
}

recover_lost_standby() {
  # Slot B lost WAL it needs: B stops, the invalidated slot is dropped and made
  # again (a lost slot cannot serve a basebackup), B's PGDATA is emptied.
  local pgdata
  pgdata="$(standby_pgdata)"
  may_wipe_standby
  note "slot $STANDBY_SLOT is lost: journal-pg-b is stopped, the slot made again and $pgdata emptied for a new basebackup"
  bash "$DEPLOY_DIR/host/compose.sh" stop journal-guard-b journal-pg-b
  journal_sql -c "SELECT pg_drop_replication_slot('$STANDBY_SLOT')" >/dev/null
  journal_sql -c "SELECT pg_create_physical_replication_slot('$STANDBY_SLOT')" >/dev/null
  [[ "$pgdata" == /*/slot_b/pgdata && -d "$pgdata" ]] || die "refusing to empty $pgdata"
  find "$pgdata" -mindepth 1 -delete
}

standby_checked() {
  # After a basebackup: standby.signal present, no password in postgresql.auto.conf.
  local pgdata
  pgdata="$(standby_pgdata)"
  [[ -f "$pgdata/standby.signal" ]] || die "slot B's basebackup left no standby.signal"
  if [[ -f "$pgdata/postgresql.auto.conf" ]] && grep -qi 'password' "$pgdata/postgresql.auto.conf"; then
    die "postgresql.auto.conf of slot B names a password"
  fi
}

basebackup_standby() {
  local uid
  uid="$(service_uid journal-pg-b)"
  note "slot B: pg_basebackup from journal-pg-a with slot $STANDBY_SLOT"
  secret_value journal-replicator | docker run --rm --interactive --network "${PROJECT}_data" --ip "$(standby_address)" \
    --read-only --tmpfs /tmp --cap-drop ALL --security-opt no-new-privileges --user "$uid:$uid" \
    --volume "$JOURNAL_ROOT/slot_b:$JOURNAL_ROOT/slot_b" --entrypoint /bin/bash "$(service_image journal-pg-b)" \
    -euo pipefail -c "$BASEBACKUP_SCRIPT" basebackup "$(standby_pgdata)" >&2
}

standby_replicating() {
  # $1 what is awaited, $2 a condition on its pg_stat_replication row: journal-pg-b meets it.
  local try found
  for ((try = 1; try <= STANDBY_TRIES; try++)); do
    found="$(count_of journal "SELECT count(*) FROM pg_stat_replication WHERE application_name = '$STANDBY_SLOT' AND $2")"
    ((found != 1)) || return 0
    sleep "$READY_INTERVAL_S"
  done
  die "journal-pg-b is not $1 after $STANDBY_TRIES tries (pg_stat_replication on journal-pg-a)"
}

standby_streaming() { standby_replicating "streaming from journal-pg-a" "state = 'streaming'"; }

# A journal no guard has ever switched: initdb left the parameter empty, and a
# guard logs `degraded` before it empties it.
MODE_NEVER_SET="SELECT count(*) WHERE current_setting('synchronous_standby_names') = ''
  AND NOT EXISTS (SELECT FROM journal.durability_log)"

first_synchronous() {
  # The first install turns the synchronous mode on, as the dev and staging stands
  # do. Left to the guard, the empty parameter reads as a lost standby: it logs
  # `degraded` and returns no sooner than 5 minutes later. Until then the worker
  # has no synchronous flush to wait for, and nobody publishes the degraded mode
  # (ingest does, and it starts after the worker): no cycle succeeds and the worker
  # is never ready in time. From here on the parameter is the guard's alone.
  local never_set
  never_set="$(count_of journal "$MODE_NEVER_SET")"
  ((never_set == 1)) || return 0
  note "first install: journal-pg-a commits synchronously to $STANDBY_SLOT from now on"
  journal_sql -c "ALTER SYSTEM SET synchronous_standby_names = '$STANDBY_SLOT'" -c 'SELECT pg_reload_conf()' >/dev/null
  standby_replicating "the synchronous standby of journal-pg-a" "state = 'streaming' AND sync_state = 'sync'"
}

standby() {
  local wal_status
  wal_status="$(standby_slot)"
  [[ "$wal_status" != lost ]] || recover_lost_standby
  if ! standby_initialised; then
    basebackup_standby
    standby_checked
  fi
  bash "$DEPLOY_DIR/host/compose.sh" up --detach --wait --no-deps journal-pg-b
  standby_streaming
  first_synchronous
}

migrate() {
  schema_migrations
  role_passwords
  journal_init
  ledger_cursor
  sdk_releases
  actor_configs
  standby
  bash "$DEPLOY_DIR/host/compose.sh" up --detach --wait --no-deps journal-guard-a journal-guard-b
}

migrate_clickhouse() {
  # metrilark answers only on ClickHouse's loopback: the one-shot shares its network namespace.
  one_shot "container:${PROJECT}-clickhouse-1" clickhouse-metrilark \
    -e METRILARK__CLICKHOUSE__URL=http://127.0.0.1:8123 -e METRILARK__CLICKHOUSE__USER=metrilark \
    -e "METRILARK__CLICKHOUSE__DATABASE=$CLICKHOUSE_DATABASE" \
    -e METRILARK__CLICKHOUSE__PASSWORD_FILE=/dev/stdin "$(service_image worker)" metrilark migrate-clickhouse
}
