#!/usr/bin/env bash
# Prepares the local Garage node: layout, an access key and the buckets.
# Idempotent: safe to run after every `docker compose up`.
#
# Needs in the environment (see .env.example):
#   METRILARK_DEV_S3_ACCESS_KEY_ID   GK followed by 24 hex digits
#   METRILARK_DEV_S3_SECRET_KEY      64 hex digits
# Optional: COMPOSE_PROJECT_NAME, METRILARK_DEV_S3_BUCKETS (space-separated);
# METRILARK_GARAGE_COMPOSE_FILE and METRILARK_GARAGE_COMPOSE_ENV_FILE for
# another compose file than docker-compose.dev.yml (the local staging stand).
# `evidence` holds the lifecycle/ copy of ADR-0007 п. 11 (lifecycle_copy.bucket).
set -euo pipefail

compose_file="${METRILARK_GARAGE_COMPOSE_FILE:-$(cd "$(dirname "$0")/../.." && pwd)/docker-compose.dev.yml}"
compose_args=(-f "$compose_file")
if [[ -n "${METRILARK_GARAGE_COMPOSE_ENV_FILE:-}" ]]; then
  compose_args+=(--env-file "$METRILARK_GARAGE_COMPOSE_ENV_FILE")
fi
buckets="${METRILARK_DEV_S3_BUCKETS:-exports backups evidence}"
key_id="${METRILARK_DEV_S3_ACCESS_KEY_ID:?set METRILARK_DEV_S3_ACCESS_KEY_ID in .env}"
secret="${METRILARK_DEV_S3_SECRET_KEY:?set METRILARK_DEV_S3_SECRET_KEY in .env}"

garage() {
  docker compose "${compose_args[@]}" exec -T -e RUST_LOG=warn garage /garage "$@"
}

if ! [[ "$key_id" =~ ^GK[0-9a-f]{24}$ && "$secret" =~ ^[0-9a-f]{64}$ ]]; then
  echo "garage-init: key id must be GK + 24 hex digits, secret 64 hex digits" >&2
  exit 1
fi

# Captured first: `grep -q` closing the pipe early would SIGPIPE the CLI.
layout="$(garage layout show 2>/dev/null || true)"
if [[ "$layout" != *"Current cluster layout version: "[1-9]* ]]; then
  node_id="$(garage node id -q | cut -d@ -f1)"
  garage layout assign -z dev -c 1G "$node_id" >/dev/null
  garage layout apply --version 1 >/dev/null
fi

key="$(garage key info --show-secret "$key_id" 2>/dev/null || true)"
if [[ -z "$key" ]]; then
  garage key import --yes -n metrilark-dev "$key_id" "$secret" >/dev/null
elif [[ "$key" != *"$secret"* ]]; then
  echo "garage-init: key $key_id exists with another secret; recreate the garage volumes or fix .env" >&2
  exit 1
fi

for bucket in $buckets; do
  if ! garage bucket info "$bucket" >/dev/null 2>&1; then
    garage bucket create "$bucket" >/dev/null
  fi
  garage bucket allow --read --write --owner "$bucket" --key "$key_id" >/dev/null
done

echo "garage-init: layout ready, buckets: $buckets"
