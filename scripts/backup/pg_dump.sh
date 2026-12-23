#!/usr/bin/env bash
# A logical dump of the control plane (4-07 S7; ADR-0008 п. 5).
#
#   pg_dump.sh <output-file>
#
# Always --no-unlogged-table-data: the visitor salt lives in an UNLOGGED
# table and never leaves the node in any copy (ADR-0005 п. 3). No other
# option is accepted, so no caller can drop that flag. Only the control
# plane database: the journal is never copied (ADR-0001 §4).
#
# PG_EXEC: prefix that runs pg_dump next to the database (empty on the node,
# `docker exec -u postgres <ctr>` on the stand). The dump goes to stdout of
# that command, so the file is written where this script runs.
set -euo pipefail

DATABASE=metrilark

fail() { echo "pg_dump: $*" >&2; exit 1; }

[[ $# -eq 1 && -n "$1" && "$1" != -* ]] || fail "usage: pg_dump.sh <output-file>"
output="$1"
[[ "${PGDATABASE:-$DATABASE}" == "$DATABASE" ]] || fail "only the $DATABASE database is dumped"
[[ "${PGHOST:-}" != *journal* ]] || fail "the journal is never copied (ADR-0001 §4)"

umask 077
partial="$output.partial"
trap 'rm -f "$partial"' EXIT
# PG_EXEC is a command prefix: word splitting is the point.
# shellcheck disable=SC2086
${PG_EXEC:-} pg_dump --format=custom --no-unlogged-table-data --dbname="$DATABASE" > "$partial"
mv -f "$partial" "$output"
trap - EXIT
