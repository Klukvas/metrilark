#!/usr/bin/env bash
# Docker Compose of this node's rendered directory (4-09 S14), for
# scripts/release.sh and the operator:
#
#   /opt/metrilark/host/compose.sh <compose arguments>
#
# The journal slot that runs here is node state, not git: the profile named
# in /etc/metrilark/compose-profiles (journal-a or journal-b), written at the
# node's bootstrap and changed only by the promote procedure (4-07). Without
# it nothing starts: Compose would otherwise start neither slot, or, asked
# for a service by name, a slot that must stay down.
#
# The same file names the slot whose PGDATA this node carries, so it also
# gives the worker its journal_maint.local_slots (4-08 S19a): the rendered
# compose.json keeps ${METRILARK_LOCAL_SLOTS:?...} for Compose to fill in
# here (journal-a -> slot_a, journal-b -> slot_b).
#
# The single host (stage 6, docs/plans/stage-6/single-host.md п. 3) writes
# exactly `single` there: both slots run without a profile and its
# compose.json names the worker's local slots itself (`both`), so neither a
# journal profile nor METRILARK_LOCAL_SLOTS is passed.
set -euo pipefail

NODE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROFILES_FILE=/etc/metrilark/compose-profiles

profiles="$(cat "$PROFILES_FILE" 2>/dev/null || true)"
if [[ "$profiles" == single ]]; then
  exec docker compose --project-directory "$NODE_DIR" --file "$NODE_DIR/compose.json" "$@"
fi
[[ "$profiles" =~ ^journal-[ab]$ ]] \
  || { echo "host/compose.sh: $PROFILES_FILE must name the journal slot (journal-a or journal-b) or be single" >&2; exit 1; }
METRILARK_LOCAL_SLOTS="slot_${profiles#journal-}"
export METRILARK_LOCAL_SLOTS
exec docker compose --project-directory "$NODE_DIR" --file "$NODE_DIR/compose.json" --profile "$profiles" "$@"
