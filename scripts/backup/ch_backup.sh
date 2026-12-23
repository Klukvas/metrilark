#!/bin/sh
# shellcheck shell=busybox
# One ClickHouse backup (4-07 S1, S8; ADR-0008 п. 6, ADR-0006 §10), run inside
# the clickhouse-backup sidecar (deploy/local-staging/clickhouse-backup) as
# the clickhouse uid with the data volume mounted read-write: `create`
# hardlinks shadow/ into backup/ on the same volume.
#
#   ch_backup.sh <backup_id>     the copy; prints `details <json>` last
#   ch_backup.sh version         the clickhouse-backup version
#
# Called by ch_backup_run.sh, which writes the manifests through
# `metrilark backup manifest` around it and rotates the copies (S8, D-8).
#
# Leftovers of shadow/ and backup/ from an earlier run are removed before
# FREEZE. clickhouse_backup_shadow_bytes (disk bytes of shadow/) goes to
# /run/textfile/clickhouse_backup.prom when that directory is mounted: the
# leftover found at the start, then 0 once `delete local` has run.
#
# FREEZE of metrilark.* as the `backup` user, without --rbac/--configs
# (users and config live in git) → tar → age to the operator's public key →
# streamed PUT to <garage>/backups/ch/<id>.tar.age → `delete local`. The
# details carry freeze_at, the ClickHouse migration version and schema
# fingerprint restore checks, the newest ingest_checkpoint row, mapping_v
# and metrics_v (ADR-0008 п. 10).
#
# /run/backup holds the only inputs: clickhouse-password (`backup`),
# s3-key-id and s3-secret (a key that may write but not read), age-recipient.
# No value reaches an argv or the environment of another process than
# clickhouse-backup itself.
set -eu
set -o pipefail
umask 077

if [ "${1:-}" = version ]; then
  clickhouse-backup --version 2>/dev/null | awk '/^Version:/ { print $2 }'
  exit 0
fi

backup_id="${1:-}"
case "$backup_id" in
  '' | *[!a-z0-9-]*) echo "ch_backup: backup id must be [a-z0-9-]+" >&2; exit 2 ;;
esac

HERE="$(dirname "$0")"
SECRETS="${CH_SECRETS:-/run/backup}"
DATA="${CH_DATA:-/var/lib/clickhouse}"
TEXTFILE="${CH_TEXTFILE_DIR:-/run/textfile}"
DATABASE=metrilark
CH_HOST="${CH_HOST:-clickhouse}"
# Where the copy goes: the stand's Garage bucket `backups` unless the node
# names its bucket URL and region (4-09 S15c: bucket ch of the backup project).
BUCKET_URL="${CH_S3_BUCKET_URL:-${GARAGE_URL:-http://garage:3900}/backups}"
S3_REGION="${CH_S3_REGION:-garage}"
MIN_FREE_KB="${MIN_FREE_KB:-1048576}"
DELETE_TIMEOUT=120
OBJECT="ch/$backup_id.tar.age"

fail() { echo "ch_backup: $*" >&2; exit 1; }

password="$(cat "$SECRETS/clickhouse-password")"
export CLICKHOUSE_HOST="$CH_HOST" CLICKHOUSE_PORT=9000 CLICKHOUSE_USERNAME=backup CLICKHOUSE_PASSWORD="$password"
printf 'header = "X-ClickHouse-User: backup"\nheader = "X-ClickHouse-Key: %s"\n' "$password" > /tmp/clickhouse.curl
printf 'user = "%s:%s"\n' "$(cat "$SECRETS/s3-key-id")" "$(cat "$SECRETS/s3-secret")" > /tmp/s3.curl
unset password

ch_query() {
  curl -fsS --max-time 60 -K /tmp/clickhouse.curl --data-binary @- \
    "http://$CH_HOST:8123/?param_db=$DATABASE"
}

s3_put() {
  curl -fsS --max-time 3600 -o /dev/null -K /tmp/s3.curl --aws-sigv4 "aws:amz:$S3_REGION:s3" \
    -T "$2" "$BUCKET_URL/$1"
}

ledger_version() {
  echo "SELECT max(version) FROM $DATABASE._metrilark_ch_migrations FINAL WHERE success = 1" | ch_query
}

fingerprint() { ch_query < "$HERE/ch_schema_fingerprint.sql"; }

# Disk bytes of shadow/ for node_exporter's textfile collector, written whole.
publish_shadow() {
  # No directory: no collector is configured. A directory that exists but
  # cannot be written is a mistake worth a line, never a failed backup.
  [ -d "$TEXTFILE" ] || return 0
  if [ ! -w "$TEXTFILE" ]; then
    echo "ch_backup: $TEXTFILE not writable, clickhouse_backup_shadow_bytes not published" >&2
    return 0
  fi
  # Bytes of the files inside shadow/<freeze>/ only. `du` would count the
  # directory inodes and ClickHouse's own shadow/increment.txt (its FREEZE
  # counter) in whole blocks (8192 on an emptied shadow/), so the value could
  # never reach 0 and `clickhouse_backup_shadow_nonempty` would fire for good.
  # A node that never froze anything has no shadow/: that is 0, not a failure.
  bytes=0
  if [ -d "$DATA/shadow" ]; then
    bytes="$({ find "$DATA/shadow" -mindepth 2 -type f -exec wc -c {} + 2>/dev/null || true; } \
      | awk '$2 != "total" { sum += $1 } END { print sum + 0 }')"
  fi
  printf '# HELP clickhouse_backup_shadow_bytes Bytes of frozen parts left under the ClickHouse shadow/ directory.\n# TYPE clickhouse_backup_shadow_bytes gauge\nclickhouse_backup_shadow_bytes %s\n' \
    "${bytes:-0}" > "$TEXTFILE/clickhouse_backup.prom.partial"
  # Production reads root's 0644 copy (infra/hosts/backup.sh); the mode matters
  # where a collector reads this directory directly, as on the local stand.
  chmod 0644 "$TEXTFILE/clickhouse_backup.prom.partial"
  mv -f "$TEXTFILE/clickhouse_backup.prom.partial" "$TEXTFILE/clickhouse_backup.prom"
}

# Leftovers of an earlier run would go into this copy or fill the volume.
clear_local() {
  # Non-fatal, but said: a leftover that cannot be removed is what keeps
  # clickhouse_backup_shadow_bytes above 0.
  if [ -d "$DATA/shadow" ]; then
    find "$DATA/shadow" -mindepth 1 -maxdepth 1 -type d -exec rm -rf {} + 2>/dev/null \
      || echo "ch_backup: could not remove the leftovers of $DATA/shadow" >&2
  fi
  if [ -d "$DATA/backup" ]; then
    find "$DATA/backup" -mindepth 1 -maxdepth 1 -exec rm -rf {} + 2>/dev/null \
      || echo "ch_backup: could not remove the leftovers of $DATA/backup" >&2
  fi
}

delete_local() {
  timeout "$DELETE_TIMEOUT" clickhouse-backup delete local "$backup_id" >/dev/null 2>&1 \
    || echo "ch_backup: delete local did not finish within ${DELETE_TIMEOUT}s" >&2
  clear_local
  publish_shadow
}

now() { date -u +%Y-%m-%dT%H:%M:%SZ; }

one_value() { tr -d '\n'; }

publish_shadow
clear_local
free_kb="$(df -Pk "$DATA" | awk 'NR == 2 { print $4 }')"
[ "$free_kb" -ge "$MIN_FREE_KB" ] || fail "only ${free_kb} KiB free on the data volume, need ${MIN_FREE_KB}"

trap delete_local EXIT
version_before="$(ledger_version)"
fingerprint_before="$(fingerprint)"
checkpoint="$(echo "SELECT toString(dataset_id) AS dataset_id, toString(activation_id) AS activation_id, journal_epoch, journal_txid, journal_seq, toString(processed_until) AS processed_until FROM $DATABASE.ingest_checkpoint ORDER BY written_at DESC LIMIT 1 SETTINGS output_format_json_quote_64bit_integers = 0 FORMAT JSONEachRow" | ch_query | one_value)"
mapping_v="$(echo "SELECT greatest(coalesce((SELECT max(mapping_v) FROM $DATABASE.events_raw), 0), coalesce((SELECT max(mapping_v) FROM $DATABASE.events_raw_staging), 0), coalesce((SELECT max(mapping_v) FROM $DATABASE.quarantine), 0))" | ch_query | one_value)"
metrics_v="$(echo "SELECT coalesce(max(metrics_v), 0) FROM $DATABASE.agg_day" | ch_query | one_value)"
freeze_at="$(now)"
clickhouse-backup create --tables "$DATABASE.*" "$backup_id" >/dev/null
version_after="$(ledger_version)"
fingerprint_after="$(fingerprint)"
case "$version_before" in '' | *[!0-9]*) fail "no ClickHouse migration version in the ledger" ;; esac
case "$mapping_v$metrics_v" in '' | *[!0-9]*) fail "mapping_v or metrics_v not readable" ;; esac
[ "$version_before" = "$version_after" ] || fail "migrations ran during FREEZE ($version_before -> $version_after)"
[ "$fingerprint_before" = "$fingerprint_after" ] || fail "the schema changed during FREEZE"

tar -C "$DATA/backup" -cf - "$backup_id" | age -R "$SECRETS/age-recipient" | s3_put "$OBJECT" -

# The size and sha256 of what was stored go into .done.json from the bucket
# itself (metrilark backup manifest done), not from this stream.
printf 'details {"freeze_at":"%s","clickhouse_migration_version":%s,"schema_fingerprint":"%s","ingest_checkpoint":%s,"mapping_v":%s,"metrics_v":%s}\n' \
  "$freeze_at" "$version_before" "$fingerprint_before" "${checkpoint:-null}" "$mapping_v" "$metrics_v"
