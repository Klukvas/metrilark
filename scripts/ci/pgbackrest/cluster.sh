#!/usr/bin/env bash
# Steps of the ADR-0008 pgBackRest check, run inside the container as postgres.
# A primary (port 5432) and a streaming standby (5433) share one container so
# pgBackRest reaches both without SSH. Driven by scripts/ci/adr0008_pgbackrest.py.
set -euo pipefail

PRIMARY=/pg/primary
STANDBY=/pg/standby
STANZA=ci

psql_primary() { psql -X -q -v ON_ERROR_STOP=1 -h /var/run/postgresql -p 5432 -d postgres "$@"; }
psql_standby() { psql -X -q -v ON_ERROR_STOP=1 -h /var/run/postgresql -p 5433 -d postgres "$@"; }

write_pgbackrest_conf() {
  local repo
  # As in production: the keys in conf.d/secrets.conf, the repositories in
  # the main file, so a detach (scripts/backup/pgbackrest_repo.sh) edits only
  # the main file and leaves the keys.
  mkdir -p /etc/pgbackrest/conf.d
  {
    echo "[global]"
    for repo in 1 2; do
      echo "repo${repo}-s3-key=${S3_KEY}"
      echo "repo${repo}-s3-key-secret=${S3_SECRET}"
    done
  } > /etc/pgbackrest/conf.d/secrets.conf
  chmod 0600 /etc/pgbackrest/conf.d/secrets.conf
  {
    echo "[global]"
    for repo in 1 2; do
      local host_var="REPO${repo}_HOST" bucket_var="REPO${repo}_BUCKET"
      cat <<CONF
repo${repo}-type=s3
repo${repo}-s3-endpoint=${!host_var}
repo${repo}-s3-bucket=${!bucket_var}
repo${repo}-s3-region=garage
repo${repo}-s3-uri-style=path
repo${repo}-storage-verify-tls=n
repo${repo}-path=/pgbackrest
repo${repo}-retention-full=4
CONF
    done
    # No compression and no cipher here: the canary search reads raw files.
    # Production uses zst and aes-256-cbc (ADR-0008 п. 3); neither changes
    # which relation files pgBackRest copies.
    cat <<CONF
compress-type=none
archive-async=y
spool-path=/var/spool/pgbackrest
archive-push-queue-max=1GiB
archive-timeout=20
# Low so a repo that never answers costs seconds per push, not a minute;
# production keeps the default (60 s). Assumed to change only the timing,
# not the outcome — not checked at 60 s (see the 1-12 report).
io-timeout=10
process-max=2
start-fast=y
log-level-console=warn
log-level-file=info

[${STANZA}]
pg1-path=${PRIMARY}
pg1-port=5432
pg1-socket-path=/var/run/postgresql
pg2-path=${STANDBY}
pg2-port=5433
pg2-socket-path=/var/run/postgresql
CONF
  } > /etc/pgbackrest/pgbackrest.conf
}

init_primary() {
  initdb -D "$PRIMARY" --auth=trust --no-instructions >/dev/null
  cat >> "$PRIMARY/postgresql.conf" <<CONF
listen_addresses = ''
port = 5432
wal_level = replica
archive_mode = on
archive_command = 'pgbackrest --stanza=${STANZA} archive-push %p'
max_wal_senders = 5
hot_standby = on
CONF
  pg_ctl -D "$PRIMARY" -l /pg/primary.log -w start >/dev/null
}

seed() {
  # $1 salt canary (hex, 32 bytes), $2 statistics canary, $3 logged canary
  psql_primary <<SQL
CREATE TABLE logged_canary (v text);
INSERT INTO logged_canary SELECT '$3' FROM generate_series(1, 50);

CREATE UNLOGGED TABLE visitor_salt (salt bytea, salt_hex text, probe text);
ALTER TABLE visitor_salt ALTER COLUMN salt SET STATISTICS 0;
ALTER TABLE visitor_salt ALTER COLUMN salt_hex SET STATISTICS 0;
INSERT INTO visitor_salt
  SELECT decode('$1', 'hex'), '$1', '$2' FROM generate_series(1, 200);
ANALYZE visitor_salt;
CHECKPOINT;
SQL
}

stats_report() {
  psql_primary -At -c "SELECT attname, coalesce(array_to_string(most_common_vals::text::text[], ','), '') FROM pg_stats WHERE tablename = 'visitor_salt' ORDER BY attname"
}

init_standby() {
  pg_basebackup -h /var/run/postgresql -p 5432 -D "$STANDBY" -R -X stream >/dev/null
  sed -i 's/^port = 5432$/port = 5433/' "$STANDBY/postgresql.conf"
  pg_ctl -D "$STANDBY" -l /pg/standby.log -w start >/dev/null
  psql_standby -At -c "SELECT pg_is_in_recovery()"
}

case "${1:?step}" in
  setup)
    write_pgbackrest_conf
    init_primary
    seed "$2" "$3" "$4"
    # A regular CHECKPOINT does not write UNLOGGED buffers; only the shutdown
    # checkpoint does. Restart so the salt really sits in the primary's files
    # (checked by disk-has), otherwise "absent from the copy" proves nothing.
    pg_ctl -D "$PRIMARY" -l /pg/primary.log -w restart >/dev/null
    init_standby
    pgbackrest --stanza=$STANZA stanza-create
    pgbackrest --stanza=$STANZA check
    ;;
  stats) stats_report ;;
  disk-has)
    # Files of the primary's data directory holding the hex form of $2; the
    # salt_hex column stores it as text, so the bytes are findable there.
    { grep -rlaF "$2" "$PRIMARY/base" || true; } | wc -l
    ;;
  statistic-filenode) psql_primary -At -c "SELECT pg_relation_filepath('pg_statistic')" ;;
  backup)
    # $2 repo number, $3 standby|primary, $4 full (default) or diff.
    # PGBACKREST_* from `docker exec -e` reach pgbackrest as they would
    # through the PG_EXEC of scripts/backup/pg_backup.sh.
    standby_flag=n
    [[ "$3" == standby ]] && standby_flag=y
    backup_type="${4:-full}"
    [[ "$backup_type" == full || "$backup_type" == diff ]] || { echo "backup: full or diff" >&2; exit 2; }
    pgbackrest --stanza=$STANZA --repo="$2" --backup-standby=$standby_flag --type="$backup_type" backup
    pgbackrest --stanza=$STANZA --repo="$2" --output=json info
    ;;
  switch-wal)
    # $2 how many segments to fill and switch
    for _ in $(seq 1 "${2:-1}"); do
      psql_primary -At -c "INSERT INTO logged_canary SELECT md5(random()::text) FROM generate_series(1, 2000); SELECT pg_walfile_name(pg_switch_wal())"
    done
    ;;
  archiver) psql_primary -At -c "SELECT archived_count, last_archived_wal, failed_count, coalesce(last_failed_wal, '') FROM pg_stat_archiver" ;;
  current-wal) psql_primary -At -c "SELECT pg_walfile_name(pg_current_wal_lsn())" ;;
  set-option)
    # $2 option, $3 value: archive-push reads the file on every call.
    [[ "$2" =~ ^[a-z][a-z0-9-]*$ && "$3" =~ ^[A-Za-z0-9]+$ ]] || { echo "set-option: bad option or value" >&2; exit 2; }
    sed -i "s/^$2=.*/$2=$3/" /etc/pgbackrest/pgbackrest.conf
    grep -qxF -- "$2=$3" /etc/pgbackrest/pgbackrest.conf || sed -i "/^\[global\]\$/a $2=$3" /etc/pgbackrest/pgbackrest.conf
    ;;
  ready-count) find "$PRIMARY/pg_wal/archive_status" -name '*.ready' | wc -l ;;
  wal-status)
    # $2 segment: ready (waiting for the archiver), done, or gone (recycled).
    [[ "$2" =~ ^[0-9A-F]{24}$ ]] || { echo "wal-status: bad segment" >&2; exit 2; }
    if [[ -e "$PRIMARY/pg_wal/archive_status/$2.ready" ]]; then echo ready
    elif [[ -e "$PRIMARY/pg_wal/archive_status/$2.done" ]]; then echo done
    else echo gone; fi
    ;;
  tcp-probe)
    # $2 host, $3 port: timeout (no answer), failed (refused, no such host,
    # unreachable), or open.
    [[ "$2" =~ ^[a-z0-9.-]+$ && "$3" =~ ^[0-9]+$ ]] || { echo "tcp-probe: bad host or port" >&2; exit 2; }
    if timeout 5 bash -c "exec 3<>/dev/tcp/$2/$3" 2>/dev/null; then echo open
    elif [[ $? -eq 124 ]]; then echo timeout
    else echo failed; fi
    ;;
  dropped-log) { grep -rh "dropped WAL file" /var/log/pgbackrest || true; } ;;
  repos-configured)
    # The repositories pgbackrest.conf defines, e.g. "1 2" (a detach removes one).
    sed -n 's/^repo\([0-9]\)-type=.*/\1/p' /etc/pgbackrest/pgbackrest.conf | tr '\n' ' '
    ;;
  stray-cipher-pass)
    # $2 on|off: production keeps repo2-cipher-pass in conf.d after a detach
    # strips repo2-cipher-type; the lab has no cipher (canary search), so the
    # leftover is added while repo2 is out and removed before it is back.
    case "${2:-}" in
      on) echo "repo2-cipher-pass=leftover-after-detach" >> /etc/pgbackrest/conf.d/secrets.conf ;;
      off) sed -i '/^repo2-cipher-pass=/d' /etc/pgbackrest/conf.d/secrets.conf ;;
      *) echo "stray-cipher-pass on|off" >&2; exit 2 ;;
    esac
    ;;
  *) echo "unknown step $1" >&2; exit 2 ;;
esac
