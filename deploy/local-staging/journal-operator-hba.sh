#!/bin/bash
# 4-08 S16. The host address as seen by this stand must be explicit.
# Never infer it from a container gateway or trust an entire bridge. Keep
# this file outside PGDATA so base backups cannot copy a prior allow rule.
set -euo pipefail

address=${STAND_JOURNAL_OPERATOR_IPV4:-}
if [[ -n $address ]]; then
  octet='(0|[1-9][0-9]{0,2})'
  if ! [[ $address =~ ^$octet\.$octet\.$octet\.$octet$ ]] ||
     (( BASH_REMATCH[1] == 0 || BASH_REMATCH[1] >= 224 ||
        BASH_REMATCH[2] > 255 || BASH_REMATCH[3] > 255 || BASH_REMATCH[4] > 255 )); then
    echo "journal: STAND_JOURNAL_OPERATOR_IPV4 must name one IPv4 host" >&2
    exit 1
  fi
fi

# Both journal variants use the image's fixed PGDATA. Fail closed if a
# later image changes the path instead of including an unexpected file.
[[ $PGDATA == /var/lib/postgresql/18/docker ]]
STAND_JOURNAL_HBA=$(mktemp /tmp/journal-operator.XXXXXXXX)
export STAND_JOURNAL_HBA
{
  echo 'local all journal_operator reject'
  echo 'local replication journal_operator reject'
  echo 'host replication journal_operator all reject'
  # The operator's line admits exactly the roles production admits from the
  # operator address (journal-hba.conf.tmpl): backup_done.sh logs in as
  # failover from there. tests/journal_operator_acl_audit.py compares them.
  if [[ -n $address ]]; then
    printf 'host metrilark_journal failover,journal_operator %s/32 scram-sha-256\n' "$address"
  fi
  echo 'host all journal_operator all reject'
  echo "include $PGDATA/pg_hba.conf"
} > "$STAND_JOURNAL_HBA"
if (( EUID == 0 )); then
  chown postgres:postgres "$STAND_JOURNAL_HBA"
fi

case "$1" in
  light-primary)
    exec docker-entrypoint.sh postgres -c "hba_file=$STAND_JOURNAL_HBA"
    ;;
  # Full journal commands come unchanged from the dev compose template.
  # The light standby starts postgres with its own basebackup command.
  command)
    exec /bin/bash -euo pipefail -c "$2"
    ;;
  *) exit 1 ;;
esac
