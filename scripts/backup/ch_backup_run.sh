#!/usr/bin/env bash
# One ClickHouse backup with its manifests and the rotation (4-07 S8;
# ADR-0008 п. 6, п. 10, D-8).
#
#   ch_backup_run.sh <backup_id>
#
# 1. `metrilark backup manifest start --store ch`;
# 2. the copy: ch_backup.sh in the sidecar (SIDECAR), whose last line is
#    `details <json>`;
# 3. `metrilark backup manifest done --store ch`: the sha256 and size of
#    backups/ch/<id>.tar.age as stored, the cursors, the details;
# 4. ch_rotate.py: 7 daily and 2 weekly (Sunday) copies stay.
# A copy without .done.json is not used by restore; a failed copy is not
# rotated in and nothing older is deleted.
#
# Environment:
#   SIDECAR            command that runs ch_backup.sh in the sidecar with its
#                      arguments (stand: `docker compose … run --rm --no-deps
#                      clickhouse-backup`; required)
#   METRILARK          the CLI (default: metrilark), with METRILARK__BACKUP_*,
#                      METRILARK__RESTORE_DB__* and METRILARK__JOURNAL_FAILOVER_DB__*
#   METRILARK_GIT_SHA  the deployed release (required)
#   CH_ROTATE          0 skips the rotation (copies outside the daily series)
#   MANIFEST_DONE      operator: no .done.json here, the record of the copy
#                      goes to PENDING_DIR for scripts/backup_done.sh (R-19)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
backup_id="${1:-}"
METRILARK="${METRILARK:-metrilark}"

fail() { echo "ch_backup_run: $*" >&2; exit 1; }

[[ "$backup_id" =~ ^[a-z0-9-]{1,128}$ ]] || fail "backup id must be [a-z0-9-]+"
[[ -n "${SIDECAR:-}" ]] || fail "SIDECAR must name the command that runs ch_backup.sh"
[[ "${METRILARK_GIT_SHA:-}" =~ ^[0-9a-f]{7,40}$ ]] || fail "METRILARK_GIT_SHA must name the deployed release"
case "${MANIFEST_DONE:-cli}" in
  cli) ;;
  operator) [[ -d "${PENDING_DIR:-}" ]] || fail "MANIFEST_DONE=operator needs PENDING_DIR" ;;
  *) fail "MANIFEST_DONE is cli or operator" ;;
esac

# Until the read-only backup logins exist (R-19), a node cannot write
# .done.json: MANIFEST_DONE=operator leaves what `manifest done` needs in
# PENDING_DIR, and the operator writes it (scripts/backup_done.sh).
pending() {
  # $1 store, $2 objects prefix, $3 details file
  local record="$PENDING_DIR/$1-$backup_id.json"
  python3 -I -c 'import json, sys
print(json.dumps({"store": sys.argv[1], "id": sys.argv[2], "objects_prefix": sys.argv[3],
                  "details": json.load(open(sys.argv[4]))}, sort_keys=True))' "$1" "$backup_id" "$2" "$3" > "$record.partial"
  mv -f "$record.partial" "$record"
}

details="$(mktemp)"
output="$(mktemp)"
trap 'rm -f "$details" "$output"' EXIT

# SIDECAR is a command prefix: word splitting is the point.
# shellcheck disable=SC2086
version="$($SIDECAR version | tail -n 1)"
[[ "$version" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] || fail "clickhouse-backup version not readable"
$METRILARK backup manifest start --store ch --id "$backup_id" --tool clickhouse-backup \
  --tool-version "$version" --git-sha "$METRILARK_GIT_SHA"

# shellcheck disable=SC2086
$SIDECAR "$backup_id" | tee "$output"
line="$(tail -n 1 "$output")"
[[ "$line" == "details {"* ]] || fail "the sidecar printed no details"
printf '%s\n' "${line#details }" > "$details"

if [[ "${MANIFEST_DONE:-}" == operator ]]; then
  pending ch "ch/$backup_id.tar.age" "$details"
else
  $METRILARK backup manifest "done" --store ch --id "$backup_id" \
    --objects-prefix "ch/$backup_id.tar.age" --details "$details"
fi

if [[ "${CH_ROTATE:-1}" != 0 ]]; then
  python3 -I "$HERE/ch_rotate.py"
fi
