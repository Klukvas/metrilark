#!/bin/sh
# Prometheus of the stand (4-08 S2): the Rust processes listen on host ports
# chosen at `up`, which only compose.env knows, so their scrape targets are
# written here as file_sd files before Prometheus starts. The ingest probe's
# file comes later from staging-up.sh: it needs the demo project.
#
# The journal guards (4-08 S5b) exist only with `--journal full`: their file
# names both containers there and no target with the light journal, where a
# target that can never answer would only be a red line in /targets.
set -eu
mkdir -p /tmp/targets
target() {
  job="$1"; shift
  hosts=""
  for port in "$@"; do hosts="$hosts${hosts:+,}\"host.docker.internal:$port\""; done
  printf '[{"targets":[%s]}]\n' "$hosts" > "/tmp/targets/$job.json"
}
target api "$STAND_API_OPS_PORT"
# The second replica of --ingest-replicas 2, when there is one.
target ingest "$STAND_INGEST_OPS_PORT" ${STAND_INGEST_B_OPS_PORT:+"$STAND_INGEST_B_OPS_PORT"}
target worker "$STAND_WORKER_OPS_PORT"
target salt-rotator "$STAND_SALT_ROTATOR_OPS_PORT"
case "$STAND_JOURNAL_GUARDS" in
  1) printf '[{"targets":["journal-guard:9184","journal-guard-standby:9184"]}]\n' ;;
  0) printf '[]\n' ;;
  *) echo "prometheus-start: STAND_JOURNAL_GUARDS must be 0 or 1, not '$STAND_JOURNAL_GUARDS'" >&2; exit 1 ;;
esac > /tmp/targets/journal-guard.json
exec /bin/prometheus "$@"
