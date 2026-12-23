#!/bin/sh
# shellcheck shell=busybox
# The data step of a ClickHouse restore (4-07 S1; ADR-0006 §10 step 2), run
# by ch_restore_load.sh inside the clickhouse-backup sidecar image with the
# target's data volume, after the target was migrated to the copy's version
# and its schema fingerprint matched. Attaches parts only: never DDL from the
# copy, whose stored DDL query_masking_rules has masked.
#
#   ch_restore_attach.sh <backup_id> <object key> <size> <sha256>
#
# /run/restore holds clickhouse-password (`metrilark`), s3-key-id and
# s3-secret (a key that may read backups/), age-identity (the operator's key).
set -eu
set -o pipefail
umask 077

backup_id="$1" object="$2" size="$3" sha256="$4"
SECRETS=/run/restore
DATA=/var/lib/clickhouse
CH_HOST="${CH_HOST:-clickhouse}"
GARAGE_URL="${GARAGE_URL:-http://garage:3900}"
DELETE_TIMEOUT=120
# Restore keeps the runner's own ledger and never touches the builder's scratch database.
SKIP_TABLES="system.*,INFORMATION_SCHEMA.*,information_schema.*,_temporary_and_external_tables.*,metrilark._metrilark_ch_migrations,build_tmp.*"

export CLICKHOUSE_HOST="$CH_HOST" CLICKHOUSE_PORT=9000 CLICKHOUSE_USERNAME=metrilark
CLICKHOUSE_PASSWORD="$(cat "$SECRETS/clickhouse-password")"
export CLICKHOUSE_PASSWORD CLICKHOUSE_SKIP_TABLES="$SKIP_TABLES"
printf 'user = "%s:%s"\n' "$(cat "$SECRETS/s3-key-id")" "$(cat "$SECRETS/s3-secret")" > /tmp/s3.curl

ciphertext="$DATA/backup/$backup_id.tar.age"
cleanup() {
  rm -f "$ciphertext"
  timeout "$DELETE_TIMEOUT" clickhouse-backup delete local "$backup_id" >/dev/null 2>&1 || true
}
trap cleanup EXIT

mkdir -p "$DATA/backup"
curl -fsS --max-time 3600 -K /tmp/s3.curl --aws-sigv4 "aws:amz:garage:s3" -o "$ciphertext" "$GARAGE_URL/$object"
actual_size="$(wc -c < "$ciphertext" | tr -d ' ')"
actual_sha256="$(sha256sum "$ciphertext" | cut -d' ' -f1)"
if [ "$actual_size" != "$size" ] || [ "$actual_sha256" != "$sha256" ]; then
  echo "ch_restore_attach: $object differs from .done.json; nothing attached" >&2
  exit 4
fi
age -d -i "$SECRETS/age-identity" "$ciphertext" | tar -C "$DATA/backup" -xf -
rm -f "$ciphertext"
clickhouse-backup restore --data --tables "metrilark.*" "$backup_id" >/dev/null
echo "ch_restore_attach: data of $backup_id attached"
