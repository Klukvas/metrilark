#!/usr/bin/env bash
# Loads one ClickHouse copy into a clean ClickHouse (4-07 S1; ADR-0006 §10
# step 2, ADR-0008 п. 6), as the admin `metrilark`:
#
#   ch_restore_load.sh --backup-id ID --target CONTAINER --target-port PORT
#     --network NETWORK --image IMAGE --bin METRILARK --secrets DIR
#
# 1. reads manifests/ch/<id>.done.json from the evidence bucket (written by
#    `metrilark backup manifest done`: version and fingerprint in `details`);
# 2. `metrilark migrate-clickhouse --to N` (N from the manifest; a copy newer
#    than the binary stops here);
# 3. the target's schema fingerprint must equal the manifest's, else STOP
#    (exit 3) before anything is attached;
# 4. ch_restore_attach.sh: download, size + sha256 against the manifest
#    (exit 4), age -d, `clickhouse-backup restore --data`;
# 5. `metrilark migrate-clickhouse` to this binary's head.
#
# DIR holds clickhouse-password (admin), s3-key-id and s3-secret (read
# access to backups/ and evidence/) and age-identity. The target's data
# volume is mounted into the sidecar image with --volumes-from; on NETWORK
# the target answers by its container name, Garage as `garage`.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
DATABASE=metrilark
FINGERPRINT_MISMATCH=3

die() { echo "ch_restore_load: $*" >&2; exit 1; }

backup_id="" target="" port="" network="" image="" bin="" secrets=""
while (($#)); do
  case "$1" in
    --backup-id) backup_id="$2" ;;
    --target) target="$2" ;;
    --target-port) port="$2" ;;
    --network) network="$2" ;;
    --image) image="$2" ;;
    --bin) bin="$2" ;;
    --secrets) secrets="$2" ;;
    *) die "unknown argument $1" ;;
  esac
  shift 2
done
[[ "$backup_id" =~ ^[a-z0-9-]+$ ]] || die "--backup-id must be [a-z0-9-]+"
[[ "$port" =~ ^[1-9][0-9]{0,4}$ ]] || die "--target-port must be a port"
[[ -n "$target" && -n "$network" && -n "$image" && -x "$bin" && -d "$secrets" ]] || die "missing arguments"

# The sidecar image, hardened as the backup service: no root, no capabilities,
# read-only root, only the network to the target and Garage.
sidecar() {
  docker run --rm --network "$network" --user 101:101 --read-only --tmpfs /tmp \
    --cap-drop ALL --security-opt no-new-privileges:true \
    -v "$secrets:/run/restore:ro" "$@"
}

# shellcheck disable=SC2016 # expanded by the sidecar's sh, not here
manifest="$(sidecar --entrypoint sh "$image" -c '
  printf "user = \"%s:%s\"\n" "$(cat /run/restore/s3-key-id)" "$(cat /run/restore/s3-secret)" > /tmp/s3.curl
  curl -fsS --max-time 60 -K /tmp/s3.curl --aws-sigv4 "aws:amz:garage:s3" "http://garage:3900/evidence/manifests/ch/$0.done.json"
' "$backup_id")" || die "no .done.json for $backup_id: the copy is unusable"

read -r version fingerprint object size sha256 < <(python3 -I -c '
import json, re, sys
manifest = json.loads(sys.argv[1])
objects, details = manifest["objects"], manifest["details"]
version, fingerprint = details["clickhouse_migration_version"], details["schema_fingerprint"]
if manifest["backup_id"] != sys.argv[2] or manifest["store"] != "ch" or len(objects) != 1:
    sys.exit("manifest names another copy")
item = objects[0]
if not (type(version) is int and version > 0 and re.fullmatch(r"[0-9a-f]{64}", fingerprint)
        and re.fullmatch(r"ch/[a-z0-9-]+\.tar\.age", item["key"])
        and type(item["size"]) is int and item["size"] > 0 and re.fullmatch(r"[0-9a-f]{64}", item["sha256"])):
    sys.exit("manifest fields are malformed")
# The manifest names the key inside the backup bucket (S8, backup manifest done).
print(version, fingerprint, "backups/" + item["key"], item["size"], item["sha256"])
' "$manifest" "$backup_id") || die "the manifest of $backup_id is malformed"

clickhouse_cli() (
  for name in $(compgen -e); do
    case "$name" in METRILARK__*) unset "$name" ;; esac
  done
  export METRILARK__CLICKHOUSE__URL="http://127.0.0.1:$port" METRILARK__CLICKHOUSE__USER=metrilark \
    METRILARK__CLICKHOUSE__DATABASE="$DATABASE" METRILARK__CLICKHOUSE__PASSWORD_FILE="$secrets/clickhouse-password"
  "$bin" migrate-clickhouse "$@" >/dev/null
)

clickhouse_cli --to "$version" || die "migrate-clickhouse --to $version refused; STOP"

headers="$(mktemp)"
trap 'rm -f "$headers"' EXIT
printf 'header = "X-ClickHouse-User: metrilark"\nheader = "X-ClickHouse-Key: %s"\n' "$(cat "$secrets/clickhouse-password")" > "$headers"
actual="$(curl -fsS --max-time 60 -K "$headers" --data-binary @"$HERE/ch_schema_fingerprint.sql" \
  "http://127.0.0.1:$port/?param_db=$DATABASE")"
if [[ "$actual" != "$fingerprint" ]]; then
  echo "ch_restore_load: the schema at version $version differs from the copy's fingerprint; STOP before attach" >&2
  exit "$FINGERPRINT_MISMATCH"
fi

sidecar --volumes-from "$target" -v "$HERE:/opt/metrilark-backup:ro" -e CH_HOST="$target" \
  --entrypoint /bin/sh "$image" /opt/metrilark-backup/ch_restore_attach.sh "$backup_id" "$object" "$size" "$sha256"
clickhouse_cli || die "forward migrate-clickhouse failed after the data was attached"
echo "ch_restore_load: $backup_id restored at version $version, migrated to head"
