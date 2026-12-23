#!/usr/bin/env bash
# The copies of main (4-09 S15c; ADR-0008 пп. 4, 6, 10), run as root by
# main's timers:
#
#   host/backup.sh pg          pgBackRest, full on Sunday and diff otherwise (04:30 UTC)
#   host/backup.sh ch          ClickHouse through the sidecar, then the rotation (03:30 UTC)
#   host/backup.sh metrics     textfile metrics of the copies (every 5 minutes)
#   host/backup.sh cli <pg|ch> <args...>
#                              `metrilark` of the deployed release, as the wrappers call it
#   host/backup.sh repo-detach <1|2> <reason...>
#   host/backup.sh repo-attach <1|2> [--stanza-upgrade]
#                              take a pgBackRest repository out of WAL archiving and put it
#                              back (5-03; runbook wal-archiving-failing), backup/pgbackrest_repo.sh
#   host/backup.sh repo-reapply
#                              install the release's pgbackrest.conf; a detached repository
#                              stays out of it (host/apply.sh runs it on every release)
#   host/backup.sh repo-idle   fail while a repo-detach/attach/reapply holds the lock
#                              (scripts/release.sh asks before it swaps the release directory)
#   host/backup.sh info        read-only: the pgBackRest copies and the WAL archive of the stanza
#   host/backup.sh check       pgBackRest `check`: WAL reaches the repository and a copy can be started
#   host/backup.sh status      read-only: when each store's last copy succeeded and how many records wait
#                              (info, check and status are the single host's day-one checks; docs/operations/runbooks/single-host-bootstrap.md)
#
# Until the read-only backup logins exist (R-19), a node cannot write
# .done.json: each copy and its start manifest are written here, and the
# record of the copy waits in PENDING for the operator's
# scripts/backup_done.sh. metrilark_backup_done_pending_oldest_age_seconds
# shows how long. Copies come from the primary until the replica exists (S9*).
set -euo pipefail

NODE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# ENVIRONMENT, STANZA, the buckets and endpoints, TEXTFILE_DIR, CH_TEXTFILE_DIR:
# rendered from values.toml.
# shellcheck source=/dev/null
source "$NODE_DIR/host/backup.env"
STATE=/var/lib/metrilark/backups
PENDING="$STATE/pending"
SECRETS=/etc/metrilark/secrets
PROJECT=metrilark
CONTROL_PG="$PROJECT-control-pg-1"
PG_EXEC="docker exec -u 999 $CONTROL_PG"
# Inside the control-pg container: where archive-push (async) queues segments
# and the config that holds their size cap (config/pgbackrest/pgbackrest.conf.tmpl).
ARCHIVE_SPOOL=/var/spool/pgbackrest
PGBACKREST_CONF=/etc/pgbackrest/pgbackrest.conf
# The same file on the host. control-pg mounts its directory, which lives
# outside the release directory (deploy/main.yml), so a detach reaches it
# whatever the release did; host/apply.sh installs the release's render
# (RENDERED_PGBACKREST_CONF) there through repo-reapply.
HOST_PGBACKREST_CONF=/etc/metrilark/pgbackrest/pgbackrest.conf
RENDERED_PGBACKREST_CONF="$NODE_DIR/pgbackrest/pgbackrest.conf"
# Under $STATE: copies that went to one repository only (a detached one got none).
SKIPPED_LOG_NAME=single-repository-copies.log
STORES=(pg ch)

die() { echo "host/backup.sh: $*" >&2; exit 1; }
note() { echo "host/backup.sh: $*" >&2; }

deployed_image() {
  python3 -I -c 'import json, sys
print(json.load(open(sys.argv[1]))["services"][sys.argv[2]]["image"])' "$NODE_DIR/compose.json" "$1"
}

release_sha() {
  local image sha
  image="$(deployed_image worker)"
  sha="${image##*:}"
  [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || die "the deployed worker image $image names no release"
  echo "$sha"
}

backup_id() { date -u +%Y%m%d-%H%M; }

cli() {
  # The release's CLI, one-shot. It reads the four key files as root with
  # DAC_READ_SEARCH only: they belong to their services' uids.
  local store="$1" bucket image
  shift
  image="$(deployed_image worker)"
  case "$store" in
    pg) bucket="$PG_BUCKET" ;;
    ch) bucket="$CH_BUCKET" ;;
    *) die "cli: store pg or ch" ;;
  esac
  docker run --rm --network "${PROJECT}_data" --user 0:0 --cap-drop ALL --cap-add DAC_READ_SEARCH \
    --security-opt no-new-privileges:true --read-only \
    -v "$SECRETS/s3-evidence-access-key-id:/run/keys/evidence-key-id:ro" \
    -v "$SECRETS/s3-evidence-secret-key:/run/keys/evidence-secret:ro" \
    -v "$SECRETS/s3-backup-access-key-id:/run/keys/source-key-id:ro" \
    -v "$SECRETS/s3-backup-secret-key:/run/keys/source-secret:ro" \
    -e "METRILARK__ENV=$ENVIRONMENT" \
    -e "METRILARK__BACKUP_EVIDENCE__ENDPOINT=$EVIDENCE_ENDPOINT" -e "METRILARK__BACKUP_EVIDENCE__BUCKET=$EVIDENCE_BUCKET" \
    -e "METRILARK__BACKUP_EVIDENCE__REGION=$EVIDENCE_REGION" \
    -e METRILARK__BACKUP_EVIDENCE__ACCESS_KEY_ID__FILE=/run/keys/evidence-key-id \
    -e METRILARK__BACKUP_EVIDENCE__SECRET_ACCESS_KEY__FILE=/run/keys/evidence-secret \
    -e "METRILARK__BACKUP_SOURCE__ENDPOINT=$BACKUP_ENDPOINT" -e "METRILARK__BACKUP_SOURCE__BUCKET=$bucket" \
    -e "METRILARK__BACKUP_SOURCE__REGION=$BACKUP_REGION" \
    -e METRILARK__BACKUP_SOURCE__ACCESS_KEY_ID__FILE=/run/keys/source-key-id \
    -e METRILARK__BACKUP_SOURCE__SECRET_ACCESS_KEY__FILE=/run/keys/source-secret \
    --entrypoint /usr/local/bin/metrilark "$image" "$@"
}

succeeded() {
  date -u +%s >"$STATE/last-success-$1.partial"
  mv -f "$STATE/last-success-$1.partial" "$STATE/last-success-$1"
}

repo_tool() {
  # The detach logic shared with the adr0008 lab (scripts/backup/pgbackrest_repo.sh).
  install -d -m 0700 "$STATE"
  CONF="$HOST_PGBACKREST_CONF" LIVE_CONF="$PGBACKREST_CONF" STATE_DIR="$STATE" PG_EXEC="$PG_EXEC" \
    STANZA="$STANZA" BY="${SUDO_USER:-$(id -un)}" bash "$NODE_DIR/backup/pgbackrest_repo.sh" "$@"
}

detached_repo() {
  # The detached repository's number, empty when none is.
  local detached
  detached="$(repo_tool detached)"
  echo "${detached%% *}"
}

pg() {
  # Assigned apart: a failed $(...) in a command's environment would not stop it.
  local type=diff sha id detached
  sha="$(release_sha)"
  id="$(backup_id)"
  detached="$(detached_repo)"
  [[ "$(date -u +%u)" == 7 ]] && type=full
  install -d -m 0700 "$STATE" "$PENDING"
  DETACHED_REPO="$detached" SKIPPED_LOG="$STATE/$SKIPPED_LOG_NAME" \
  MANIFEST_DONE=operator PENDING_DIR="$PENDING" STANZA="$STANZA" METRILARK_GIT_SHA="$sha" \
    PG_EXEC="$PG_EXEC" METRILARK="bash $NODE_DIR/host/backup.sh cli pg" \
    bash "$NODE_DIR/backup/pg_backup.sh" "$type" "$id"
  succeeded pg
}

ch() {
  local status=0 sha id
  sha="$(release_sha)"
  id="$(backup_id)"
  install -d -m 0700 "$STATE" "$PENDING"
  MANIFEST_DONE=operator PENDING_DIR="$PENDING" METRILARK_GIT_SHA="$sha" \
    METRILARK="bash $NODE_DIR/host/backup.sh cli ch" \
    SIDECAR="bash $NODE_DIR/host/compose.sh run --rm --no-deps -T clickhouse-backup" \
    METRILARK__BACKUP_SOURCE__ENDPOINT="$BACKUP_ENDPOINT" METRILARK__BACKUP_SOURCE__BUCKET="$CH_BUCKET" \
    METRILARK__BACKUP_SOURCE__REGION="$BACKUP_REGION" \
    METRILARK__BACKUP_SOURCE__ACCESS_KEY_ID__FILE="$SECRETS/s3-backup-access-key-id" \
    METRILARK__BACKUP_SOURCE__SECRET_ACCESS_KEY__FILE="$SECRETS/s3-backup-secret-key" \
    bash "$NODE_DIR/backup/ch_backup_run.sh" "$id" || status=$?
  publish_sidecar_textfile
  ((status == 0)) || exit "$status"
  succeeded ch
}

publish_sidecar_textfile() {
  # The sidecar (uid 101) cannot write root's textfile directory: its file
  # is copied in whole. The copy keeps the source's mtime: a sidecar that
  # stopped writing must show as a stale node_textfile_mtime_seconds, not as a
  # file refreshed every time this function runs.
  local source="$CH_TEXTFILE_DIR/clickhouse_backup.prom"
  [[ -f "$source" ]] || return 0
  install -m 0644 "$source" "$TEXTFILE_DIR/.clickhouse_backup.prom.partial"
  touch -r "$source" "$TEXTFILE_DIR/.clickhouse_backup.prom.partial"
  mv -f "$TEXTFILE_DIR/.clickhouse_backup.prom.partial" "$TEXTFILE_DIR/clickhouse_backup.prom"
}

# The size of the archive-push queue and its cap, for pgbackrest_archive_queue_half.
# The cap is read from the config pgBackRest itself uses, not repeated here.
archive_queue_metrics() {
  local -a pg_exec
  local queue limit
  read -ra pg_exec <<<"$PG_EXEC"
  # No queue directory yet means nothing was ever queued. The script runs in the container, so $1 is its own.
  # shellcheck disable=SC2016
  queue="$("${pg_exec[@]}" sh -c 'if [ -d "$1" ]; then du -sb "$1" | cut -f1; else echo 0; fi' sh \
    "$ARCHIVE_SPOOL/archive/$STANZA/out")" || return 1
  limit="$("${pg_exec[@]}" sed -n 's/^archive-push-queue-max=//p' "$PGBACKREST_CONF")" || return 1
  python3 -I - "$queue" "$limit" "$TEXTFILE_DIR/pgbackrest_archive_queue.prom" <<'PY'
import os
import re
import sys
from pathlib import Path

queue, limit, target = sys.argv[1], sys.argv[2].strip(), Path(sys.argv[3])
UNITS = {"": 1, "b": 1, "k": 1024, "kb": 1024, "kib": 1024, "m": 1024**2, "mb": 1024**2, "mib": 1024**2,
         "g": 1024**3, "gb": 1024**3, "gib": 1024**3, "t": 1024**4, "tb": 1024**4, "tib": 1024**4}
size = re.fullmatch(r"(\d+)\s*([a-z]*)", limit.lower())
if not re.fullmatch(r"\d+", queue) or size is None or size[2] not in UNITS or int(size[1]) == 0:
    sys.exit(f"host/backup.sh: archive queue: unreadable size {queue!r} or archive-push-queue-max {limit!r}")
lines = [
    "# HELP pgbackrest_archive_push_queue_bytes Bytes waiting in the archive-push queue of the stanza.",
    "# TYPE pgbackrest_archive_push_queue_bytes gauge",
    f"pgbackrest_archive_push_queue_bytes {queue}",
    "# HELP pgbackrest_archive_push_queue_max_bytes The archive-push-queue-max of pgBackRest.",
    "# TYPE pgbackrest_archive_push_queue_max_bytes gauge",
    f"pgbackrest_archive_push_queue_max_bytes {int(size[1]) * UNITS[size[2]]}",
]
partial = target.with_name(f".{target.name}.partial")
partial.write_text("\n".join(lines) + "\n")
os.chmod(partial, 0o644)
partial.replace(target)
PY
}

metrics() {
  local status=0 detached repo since
  local -a detached_args=()
  install -d -m 0700 "$STATE" "$PENDING"
  # A detached repository is reported as such, not read (it is out of the config).
  if detached="$(repo_tool detached)"; then
    read -r repo since <<<"$detached"
    [[ -z "${repo:-}" ]] || detached_args=(--detached-repo "$repo" --detached-since "${since:-0}")
  else
    status=1
    note "the detach marker is unreadable"
  fi
  python3 -I "$NODE_DIR/backup/pg_archive_gap.py" --textfile "$TEXTFILE_DIR/pgbackrest.prom" --stanza "$STANZA" \
    --exec "$PG_EXEC" ${detached_args[@]+"${detached_args[@]}"} || { status=$?; note "pg_archive_gap.py failed ($status)"; }
  archive_queue_metrics || { status=$?; note "archive queue metrics failed ($status)"; }
  python3 -I - "$STATE" "$TEXTFILE_DIR/backup_copies.prom" "${STORES[@]}" <<'PY'
import os
import sys
import time
from pathlib import Path

state, target, stores = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3:]
now = time.time()
lines = [
    "# HELP metrilark_backup_done_pending Copies whose .done.json the operator has not written yet (R-19).",
    "# TYPE metrilark_backup_done_pending gauge",
    "# HELP metrilark_backup_done_pending_oldest_age_seconds Age of the oldest such copy; 0 when none.",
    "# TYPE metrilark_backup_done_pending_oldest_age_seconds gauge",
    "# HELP metrilark_backup_last_success_timestamp_seconds End of the last copy the timer finished.",
    "# TYPE metrilark_backup_last_success_timestamp_seconds gauge",
]
for store in stores:
    records = sorted(state.glob(f"pending/{store}-*.json"))
    oldest = max((now - record.stat().st_mtime for record in records), default=0)
    lines.append(f'metrilark_backup_done_pending{{store="{store}"}} {len(records)}')
    lines.append(f'metrilark_backup_done_pending_oldest_age_seconds{{store="{store}"}} {int(oldest)}')
    success = state / f"last-success-{store}"
    if success.is_file():
        lines.append(f'metrilark_backup_last_success_timestamp_seconds{{store="{store}"}} {int(success.read_text())}')
partial = target.with_name(f".{target.name}.partial")
partial.write_text("\n".join(lines) + "\n")
os.chmod(partial, 0o644)
partial.replace(target)
PY
  publish_sidecar_textfile
  return "$status"
}

pgbackrest_report() {
  # $1 pgbackrest command (info or check) of the stanza, inside control-pg.
  local -a pg_exec
  read -ra pg_exec <<<"$PG_EXEC"
  "${pg_exec[@]}" pgbackrest --stanza="$STANZA" "$1"
}

status() {
  local store
  for store in "${STORES[@]}"; do
    if [[ -f "$STATE/last-success-$store" ]]; then
      echo "$store last-success-epoch=$(cat "$STATE/last-success-$store")"
    else
      echo "$store last-success-epoch=none"
    fi
    echo "$store pending-done-records=$(find "$PENDING" -maxdepth 1 -name "$store-*.json" 2>/dev/null | wc -l | tr -d ' ')"
  done
}

main() {
  [[ $EUID -eq 0 ]] || die "run as root on main"
  case "${1:-}" in
    pg) pg ;;
    ch) ch ;;
    metrics) metrics ;;
    cli) shift; cli "$@" ;;
    repo-detach) shift; repo_tool detach "$@" ;;
    repo-attach) shift; repo_tool attach "$@" ;;
    repo-reapply) repo_tool reapply "$RENDERED_PGBACKREST_CONF" ;;
    repo-idle) repo_tool idle ;;
    info) pgbackrest_report info ;;
    check) pgbackrest_report check ;;
    status) status ;;
    *) die "usage: host/backup.sh pg|ch|metrics|cli <pg|ch> <args...>|repo-detach <1|2> <reason>|repo-attach <1|2> [--stanza-upgrade]|repo-reapply|repo-idle|info|check|status" ;;
  esac
}

# Sourced by scripts/ci/tests/backup_timers_test.py for its functions.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
