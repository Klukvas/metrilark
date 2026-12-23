#!/usr/bin/env bash
# One PostgreSQL backup of the control plane (4-07 S7; ADR-0008 п. 4, п. 10).
#
#   pg_backup.sh full|diff <backup_id>
#
# full goes to repo1 and then repo2 (WAL and the weekly full there), diff to
# repo1 only. Around the copy `metrilark backup manifest` writes
# evidence/manifests/pg/<id>.start.json and, only after both repositories
# hold the copy (repo1 alone while repo2 is detached, see DETACHED_REPO),
# .done.json with the label, LSNs, timeline, the migration version and the
# sha256 of every object of the copy in repo1. A copy without .done.json is
# not used by restore.
#
# Runs where pgBackRest runs (the standby in production). Environment:
#   METRILARK_GIT_SHA   the deployed release (required)
#   PG_EXEC             prefix that runs pgbackrest and psql there; empty on
#                       the node, `docker exec -u postgres <ctr>` on the stand
#   METRILARK           the CLI (default: metrilark); its own METRILARK__*
#                       settings name the evidence and backup buckets and the
#                       cp_restore and failover logins
#   STANZA              default metrilark
#   MANIFEST_DONE       operator: no .done.json here, the record of the copy
#                       goes to PENDING_DIR for scripts/backup_done.sh (R-19)
#   DETACHED_REPO       1 or 2 while that repository is out of the config
#                       (scripts/backup/pgbackrest_repo.sh, 5-03): it gets no
#                       copy. Without repo2 the full stays in repo1 and the
#                       operator record says skipped_repos ["repo2"] (stderr
#                       says it in both modes): restore reads repo1's copy.
#                       Without repo1 the copy goes to repo2, nothing is
#                       recorded (the manifest names repo1's objects) and the
#                       run fails
#   SKIPPED_LOG         file that gets one line per copy a detached repository
#                       missed (host/backup.sh: /var/lib/metrilark/backups/
#                       single-repository-copies.log)
#
# The journal is never copied (ADR-0001 §4): the stanza is the control plane's.
set -euo pipefail

type="${1:-}"
backup_id="${2:-}"
STANZA="${STANZA:-metrilark}"
METRILARK="${METRILARK:-metrilark}"
DATABASE=metrilark

fail() { echo "pg_backup: $*" >&2; exit 1; }

case "$type" in full | diff) ;; *) fail "usage: pg_backup.sh full|diff <backup_id>" ;; esac
[[ "$backup_id" =~ ^[a-z0-9-]{1,128}$ ]] || fail "backup id must be [a-z0-9-]+"
[[ "$STANZA" =~ ^[a-z][a-z0-9-]*$ ]] || fail "bad stanza"
[[ "$STANZA" != *journal* ]] || fail "the journal is never copied (ADR-0001 §4)"
[[ "${METRILARK_GIT_SHA:-}" =~ ^[0-9a-f]{7,40}$ ]] || fail "METRILARK_GIT_SHA must name the deployed release"
case "${MANIFEST_DONE:-cli}" in
  cli) ;;
  operator) [[ -d "${PENDING_DIR:-}" ]] || fail "MANIFEST_DONE=operator needs PENDING_DIR" ;;
  *) fail "MANIFEST_DONE is cli or operator" ;;
esac
[[ "${DETACHED_REPO:-}" =~ ^[12]?$ ]] || fail "DETACHED_REPO is 1, 2 or empty"

# PG_EXEC is a command prefix: word splitting is the point.
# shellcheck disable=SC2086
backrest() { ${PG_EXEC:-} pgbackrest --stanza="$STANZA" "$@"; }
# shellcheck disable=SC2086
psql_at() { ${PG_EXEC:-} psql -X -At -v ON_ERROR_STOP=1 -d "$DATABASE" -c "$1"; }

# Until the read-only backup logins exist (R-19), a node cannot write
# .done.json: MANIFEST_DONE=operator leaves what `manifest done` needs in
# PENDING_DIR, and the operator writes it (scripts/backup_done.sh).
pending() {
  # $1 store, $2 objects prefix, $3 details file, $4 skipped repositories (space separated, may be empty)
  local record="$PENDING_DIR/$1-$backup_id.json"
  python3 -I -c 'import json, sys
record = {"store": sys.argv[1], "id": sys.argv[2], "objects_prefix": sys.argv[3],
          "details": json.load(open(sys.argv[4]))}
if sys.argv[5].split():
    record["skipped_repos"] = sys.argv[5].split()
print(json.dumps(record, sort_keys=True))' "$1" "$backup_id" "$2" "$3" "${4:-}" > "$record.partial"
  mv -f "$record.partial" "$record"
}

details="$(mktemp)"
trap 'rm -f "$details"' EXIT

# shellcheck disable=SC2086
version="$(${PG_EXEC:-} pgbackrest version | awk '{print $2}')"
[[ "$version" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]] || fail "pgbackrest version not readable"
$METRILARK backup manifest start --store pg --id "$backup_id" --tool pgbackrest \
  --tool-version "$version" --git-sha "$METRILARK_GIT_SHA"

skipped=""
case "${DETACHED_REPO:-}" in
  1)
    echo "pg_backup: repo1 is DETACHED (host/backup.sh repo-detach): the $type copy goes to repo2 only" >&2
    backrest --repo=2 --type="$type" backup
    fail "repo1 is detached: copy $backup_id is in repo2 only and gets no manifest record (it names repo1's objects); attach repo1 and take a full there"
    ;;
  2)
    backrest --repo=1 --type="$type" backup
    if [[ "$type" == full ]]; then
      echo "pg_backup: repo2 is DETACHED (host/backup.sh repo-detach): the full goes to repo1 only, repo2 gets NO copy" >&2
      skipped=repo2
    fi
    ;;
  *)
    backrest --repo=1 --type="$type" backup
    if [[ "$type" == full ]]; then
      backrest --repo=2 --type=full backup
    fi
    ;;
esac

migration="$(psql_at "SELECT max(version) FROM public._sqlx_migrations WHERE success")"
[[ "$migration" =~ ^[1-9][0-9]*$ ]] || fail "no applied migration in $DATABASE"
backrest --repo=1 --output=json info | python3 -I -c '
import json, sys
backup = json.load(sys.stdin)[0]["backup"][-1]
start = backup["archive"]["start"]
print(json.dumps({"label": backup["label"], "start_lsn": backup["lsn"]["start"],
                  "stop_lsn": backup["lsn"]["stop"], "timeline": int(start[:8], 16),
                  "migration_version": int(sys.argv[1])}))
' "$migration" > "$details"
label="$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["label"])' "$details")"
[[ "$label" =~ ^[0-9]{8}-[0-9]{6}[FDI](_[0-9]{8}-[0-9]{6}[DI])?$ ]] || fail "unexpected pgBackRest label"

# The manifest's details are exactly the copy's (crates/ops backup/manifest.rs
# pg_details accepts those five fields and no other), so a skipped repository
# cannot ride in .done.json: SKIPPED_LOG keeps it on the host for an audit.
if [[ -n "$skipped" && -n "${SKIPPED_LOG:-}" ]]; then
  printf 'id=%s label=%s skipped=%s at=%s\n' "$backup_id" "$label" "$skipped" "$(date -u +%s)" >>"$SKIPPED_LOG"
fi

if [[ "${MANIFEST_DONE:-}" == operator ]]; then
  pending pg "pg/backup/$STANZA/$label/" "$details" "$skipped"
else
  [[ -z "$skipped" ]] || echo "pg_backup: .done.json of $label stands for repo1's copy only: $skipped was detached" >&2
  $METRILARK backup manifest "done" --store pg --id "$backup_id" \
    --objects-prefix "pg/backup/$STANZA/$label/" --details "$details"
fi
