#!/bin/bash
# Read by an explicit image interpreter; no executable bind-mount assumption.
(
  set -eu
  echo "host replication replicator samenet trust" >> "$PGDATA/pg_hba.conf"
)
