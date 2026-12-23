#!/usr/bin/env bash
# The .done.json of the copies main made, from the operator's machine
# (4-09 S15c). Until the read-only backup logins exist (R-19), only the
# operator holds the logins `metrilark backup manifest done` reads with
# (cp_restore and journal failover, K-6), so main's timers leave a record of
# each copy in /var/lib/metrilark/backups/pending and this writes the rest:
#
#   scripts/backup_done.sh <staging|production> [--dry-run]
#
# Oldest record first: copy it here, run `metrilark backup manifest done`
# with the record's store, id, objects prefix and details, and only then
# remove the record on main. A copy without .done.json is not used by
# restore; the alert on metrilark_backup_done_pending_oldest_age_seconds
# fires at 26 h (runbook backup-done-pending).
#
# The cursors are read now, not at the time of the copy: restore takes its
# cursors from the restored data (ADR-0008 «Манифест»), the manifest's only
# choose compatible copies, so run this within the day.
#
# Needs the environment of `metrilark backup manifest` (the runbook lists
# it): METRILARK__ENV, METRILARK__BACKUP_EVIDENCE__*,
# METRILARK__BACKUP_SOURCE__{ENDPOINT,REGION,ACCESS_KEY_ID__FILE,SECRET_ACCESS_KEY__FILE}
# (the bucket comes from values per store), METRILARK__RESTORE_DB__* and
# METRILARK__JOURNAL_FAILOVER_DB__* over the SSH tunnel to the databases.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PENDING=/var/lib/metrilark/backups/pending
RECORD='^(pg|ch)-[0-9]{8}-[0-9]{4}\.json$'
METRILARK="${METRILARK:-metrilark}"
REQUIRED=(METRILARK__ENV METRILARK__BACKUP_EVIDENCE__BUCKET METRILARK__BACKUP_SOURCE__ENDPOINT
          METRILARK__RESTORE_DB__PASSWORD_FILE METRILARK__JOURNAL_FAILOVER_DB__PASSWORD_FILE)

die() { echo "backup_done: $*" >&2; exit 1; }

value() {
  python3 -I -c 'import sys, tomllib
table = tomllib.load(open(sys.argv[1], "rb"))
for part in sys.argv[2].split("."):
    table = table[part]
print(table)' "$ROOT/infra/envs/$1/values.toml" "$2"
}

field() {
  # $1 record file, $2 field; details is written to $3 when asked for
  python3 -I -c 'import json, sys
record = json.load(open(sys.argv[1]))
if sys.argv[2] == "details":
    json.dump(record["details"], open(sys.argv[3], "w"))
else:
    print(record[sys.argv[2]])' "$@"
}

main() {
  local environment="${1:-}" dry_run=0
  [[ "$environment" == staging || "$environment" == production ]] || die "usage: scripts/backup_done.sh <staging|production> [--dry-run]"
  [[ "${2:-}" == --dry-run ]] && dry_run=1
  local name
  if ((dry_run == 0)); then
    for name in "${REQUIRED[@]}"; do [[ -n "${!name:-}" ]] || die "$name is not set (runbook backup-done-pending)"; done
  fi
  local main scratch records=() record store id prefix skipped
  main="root@$(value "$environment" nodes.main.public_ipv4)"
  scratch="$(umask 077 && mktemp -d)"
  # shellcheck disable=SC2064 # the path is fixed now
  trap "rm -rf '$scratch'" EXIT
  # macOS bash 3.2 has no mapfile.
  while IFS= read -r record; do records+=("$record"); done < <(
    ssh -n -o BatchMode=yes "$main" "ls -1 $PENDING 2>/dev/null || true" | grep -E "$RECORD" | sort -t- -k2 || true)
  ((${#records[@]} > 0)) || { echo "backup_done: no copy waits for .done.json"; return; }
  for record in "${records[@]}"; do
    ssh -n -o BatchMode=yes "$main" "cat $PENDING/$record" >"$scratch/record.json"
    store="$(field "$scratch/record.json" store)"
    id="$(field "$scratch/record.json" id)"
    prefix="$(field "$scratch/record.json" objects_prefix)"
    [[ "$record" == "$store-$id.json" ]] || die "$record holds store $store and id $id"
    field "$scratch/record.json" details "$scratch/details.json"
    # pg_backup.sh names the repositories a detached state left without this copy (5-03).
    skipped="$(python3 -I -c 'import json, sys
print(" ".join(json.load(open(sys.argv[1])).get("skipped_repos", [])))' "$scratch/record.json")"
    if [[ -n "$skipped" ]]; then
      echo "backup_done: $store $id: NO copy in $skipped (detached then); its .done.json stands for repo1's copy only" >&2
    fi
    if ((dry_run == 1)); then
      echo "backup_done: would write .done.json of $store $id ($prefix)"
      continue
    fi
    METRILARK__BACKUP_SOURCE__BUCKET="$(value "$environment" "buckets.$store")" \
      $METRILARK backup manifest "done" --store "$store" --id "$id" --objects-prefix "$prefix" \
      --details "$scratch/details.json"
    ssh -n -o BatchMode=yes "$main" "rm -f $PENDING/$record"
    echo "backup_done: $store $id done"
  done
}

main "$@"
