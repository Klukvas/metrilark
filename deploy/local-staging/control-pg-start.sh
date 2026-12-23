#!/bin/bash
# Every start of the stand's control-pg (deploy/local-staging.yml), 4-07 S3
# (K-5, D-2): cp_failover and cp_restore connect only from the operator's
# address. On the stand the operator CLI runs on the host, and the host's
# connections through the published port arrive from the gateway of the
# container's default route (Docker Desktop). The internal network app-node
# stands in for an application node: its containers connect from their own
# addresses and the rule refuses the restore roles before any password.
#
# The file lives outside PGDATA and is written before every start, so the
# address follows the networks compose made. Every other line is the image's
# own default (initdb's trust lines, then docker-entrypoint.sh's scram line).
# Production's rule (the operator's WireGuard address) is ticket 4-09.
set -euo pipefail

gateway=""
while read -r _ destination hex _; do
  if [ "$destination" = 00000000 ]; then
    gateway=$hex
    break
  fi
done < <(tail -n +2 /proc/net/route)
case "$gateway" in
  [0-9A-F][0-9A-F][0-9A-F][0-9A-F][0-9A-F][0-9A-F][0-9A-F][0-9A-F]) ;;
  *) echo "control-pg: no default route, the operator's address is unknown" >&2; exit 1 ;;
esac
# /proc/net/route keeps the address little-endian.
operator=$(printf '%d.%d.%d.%d' "0x${gateway:6:2}" "0x${gateway:4:2}" "0x${gateway:2:2}" "0x${gateway:0:2}")

hba=/var/run/postgresql/metrilark_hba.conf
cat > "$hba" <<EOF
# Written by control-pg-start.sh at every start (4-07 S3).
local   all           all                                   trust
host    all           cp_failover,cp_restore  $operator/32  scram-sha-256
host    all           cp_failover,cp_restore  all           reject
host    all           all                     127.0.0.1/32  trust
host    all           all                     ::1/128       trust
local   replication   all                                   trust
host    replication   all                     127.0.0.1/32  trust
host    replication   all                     ::1/128       trust
host    all           all                     all           scram-sha-256
EOF
chown postgres:postgres "$hba"
chmod 0600 "$hba"

# WAL archiving to pgBackRest (4-07 S7, ADR-0008 п. 4) once the values of
# config/pgbackrest/pgbackrest.conf.tmpl are mounted at /run/pgbackrest;
# without them (a stand nobody provisioned) archiving stays off rather than
# piling up WAL for a command that cannot succeed.
archive=()
if [[ -f /run/pgbackrest/stanza ]]; then
  stanza="$(</run/pgbackrest/stanza)"
  [[ "$stanza" =~ ^[a-z][a-z0-9-]*$ ]] || { echo "control-pg: bad pgBackRest stanza" >&2; exit 1; }
  bash /stand/pgbackrest_conf.sh /stand/pgbackrest.conf.tmpl /run/pgbackrest /etc/pgbackrest/pgbackrest.conf
  chown postgres:postgres /etc/pgbackrest/pgbackrest.conf
  archive=(-c archive_mode=on -c "archive_command=pgbackrest --stanza=$stanza archive-push %p"
           -c archive_timeout=60s)
fi
exec docker-entrypoint.sh "$@" -c hba_file="$hba" "${archive[@]}"
