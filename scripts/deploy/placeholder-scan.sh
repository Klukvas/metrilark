#!/usr/bin/env bash
# The placeholder scan of a rendered single host (stage 6, single-host.md п. 6),
# one file for both sides: the bundler runs it in CI, host-deploy.sh's
# preflight runs it from the bundle before anything changes.
#
#   placeholder-scan.sh <dir>      <dir>: the rendered single/ directory
#
# Exit 0: clean. Exit 1: placeholders found; the offending file names,
# relative to <dir>, one a line on stderr (names only, never content).
# Exit 2: wrong call, an unreadable directory or file, or an entry that is
# neither a regular file nor a directory (symlink, FIFO, device). Nothing on stdout.
#
# Rule:
# - compose.json: the bare word PENDING (the whole of scripts/release.sh's own
#   check, `grep -l PENDING */compose.json`) and the git placeholders of the
#   overridable values;
# - every other RENDERED file: a value placeholder, which always reads
#   PENDING-<digits>…, and the same git placeholders;
# - COPIED_FILES are byte-for-byte copies of repository scripts: code, checked
#   by sha256 through release.json, whose own checks name these words
#   (host/single-escrow.sh refuses `*.invalid*` values); not scanned;
# - host/installimage.conf holds the OS image name the owner supplies at
#   install time (IMAGE PENDING-6-01); only the bootstrap reads it, never a
#   deploy; not scanned.
set -euo pipefail

COMPOSE_PLACEHOLDERS='PENDING|\.invalid([^A-Za-z0-9-]|$)|registry-namespace-placeholder'
FILE_PLACEHOLDERS='PENDING-[0-9]|\.invalid([^A-Za-z0-9-]|$)|registry-namespace-placeholder'
INSTALL_IMAGE=host/installimage.conf
# The render's copies under single/ (infra/render_single.py single_copies:
# main's COPIED and COPIED_TREES, then SINGLE_COPIED). A merged-tree test
# compares this list with the render's, so drift fails in CI.
COPIED_FILES=(
  backup/ch_backup.sh
  backup/ch_backup_run.sh
  backup/ch_restore_attach.sh
  backup/ch_restore_load.sh
  backup/ch_rotate.py
  backup/ch_schema_fingerprint.sql
  backup/pg_archive_gap.py
  backup/pg_backup.sh
  backup/pg_dump.sh
  backup/pgbackrest_conf.sh
  backup/pgbackrest_repo.sh
  caddy/Caddyfile.common
  clickhouse/server.xml
  clickhouse/users.xml
  host/apply.sh
  host/backup.sh
  host/compose.sh
  host/install.sh
  host/single-escrow.sh
  host/tang-check.sh
  host/unlock.sh
  observability/alloy/config.alloy
  observability/postgres-exporter/queries.yml
  ops/observability/maintenance.py
  ops/observability/prometheus_api.py
  ops/status-page/build.py
  ops/status-page/maintenance.json
)

usage() { echo "usage: placeholder-scan.sh <rendered single/ directory>" >&2; exit 2; }

is_copied() {
  local copied
  for copied in "${COPIED_FILES[@]}"; do
    [[ "$1" != "$copied" ]] || return 0
  done
  return 1
}

holds() {
  # $1 pattern, $2 file: 0 holds it, 1 does not; unreadable stops the scan (exit 2).
  local status=0
  grep -IqE "$1" "$2" || status=$?
  ((status <= 1)) || { echo "placeholder-scan: cannot read $2" >&2; exit 2; }
  return "$status"
}

scan() {
  local dir="$1" path relative special found=0
  [[ -f "$dir/compose.json" ]] || { echo "placeholder-scan: $dir has no compose.json" >&2; exit 2; }
  # A subdirectory find cannot read would hide its files from the loop below.
  find "$dir" >/dev/null || { echo "placeholder-scan: cannot list all of $dir" >&2; exit 2; }
  # The loop below reads regular files only; a symlink, FIFO or device would pass it unread as clean.
  special="$(find "$dir" ! -type f ! -type d -print -quit)"
  [[ -z "$special" ]] || { echo "placeholder-scan: ${special#"$dir"/} is neither a regular file nor a directory" >&2; exit 2; }
  while IFS= read -r -d '' path; do
    relative="${path#"$dir"/}"
    if [[ "$relative" == compose.json ]]; then
      holds "$COMPOSE_PLACEHOLDERS" "$path" || continue
    elif [[ "$relative" == "$INSTALL_IMAGE" ]] || is_copied "$relative"; then
      continue
    else
      holds "$FILE_PLACEHOLDERS" "$path" || continue
    fi
    echo "$relative" >&2
    found=1
  done < <(find "$dir" -type f -print0 | LC_ALL=C sort -z)
  return "$found"
}

main() {
  (($# == 1)) || usage
  [[ -d "$1" && -r "$1" && -x "$1" ]] || { echo "placeholder-scan: $1 is not a readable directory" >&2; exit 2; }
  local dir
  dir="$(cd "$1" && pwd -P)"
  scan "$dir"
}

main "$@"
