#!/usr/bin/env bash
# Live proof of the first-match behaviour of the two pg_hba templates
# (4-08 P4 R2): infra/templates/common/postgresql/{journal,control}-hba.conf.tmpl
# are rendered with fixture addresses and loaded into throwaway PostgreSQL
# containers; each case connects from a fixed source address and must end the
# way the design says. Run by hand (or from CI later):
#
#   METRILARK_PG_LIVE=1 bash scripts/ci/tests/pg_hba_live.sh
#
# Opt-in: without METRILARK_PG_LIVE=1 it prints one line and exits 0.
#
# Only the local image postgres:18.6-bookworm is used (nothing is pulled).
# Every container and network is named mlk-s4-r2-* and exactly those are
# removed on exit. Roles and passwords are throwaway values of this script.
set -Eeuo pipefail

if [ "${METRILARK_PG_LIVE:-}" != 1 ]; then
  echo "pg-hba-live: skipped (opt-in: set METRILARK_PG_LIVE=1; needs Docker and the local postgres:18.6-bookworm image)"
  exit 0
fi

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
IMAGE="postgres:18.6-bookworm"
PREFIX="mlk-s4-r2"
PASSWORD="throwaway-${RANDOM}${RANDOM}"
TEMPLATES="$ROOT/infra/templates/common/postgresql"

# Fixture addresses: wgnet stands for WireGuard, datanet for the compose data
# network, strangenet for any other source (the internet).
WG_NET="172.31.10.0/24"
DATA_NET="172.31.20.0/24"
STRANGE_NET="172.31.30.0/24"
SERVER_WG="172.31.10.2" SERVER_DATA="172.31.20.2" SERVER_STRANGE="172.31.30.2"
PEER="172.31.10.5" OTHER_WG="172.31.10.6" OPERATOR="172.31.10.9"
DATA_CLIENT="172.31.20.7" STRANGE_CLIENT="172.31.30.7"
JOURNAL_DATABASE="mlkjournal"

CONTAINERS=()
NETWORKS=()
WORK="$(mktemp -d)"
FAILURES=0
CASES=0

cleanup() {
  local name
  for name in ${CONTAINERS[@]+"${CONTAINERS[@]}"}; do docker rm -f "$name" >/dev/null 2>&1 || true; done
  for name in ${NETWORKS[@]+"${NETWORKS[@]}"}; do docker network rm "$name" >/dev/null 2>&1 || true; done
  rm -rf "$WORK"
}
trap cleanup EXIT

die() { echo "pg-hba-live: $*" >&2; exit 1; }

docker image inspect "$IMAGE" >/dev/null 2>&1 || die "local image $IMAGE is missing (this script never pulls)"

make_network() {
  docker network create --subnet "$2" "$1" >/dev/null
  NETWORKS+=("$1")
}

make_client() { # name network ip
  docker run -d --rm --name "$1" --network "$2" --ip "$3" --entrypoint sleep "$IMAGE" infinity >/dev/null
  CONTAINERS+=("$1")
}

render() { # template-name -> rendered file path
  local out="$WORK/$1-hba.conf"
  sed -e "s|\${METRILARK_PEER_WIREGUARD_ADDRESS}|$PEER|g" \
      -e "s|\${METRILARK_NETWORK_OPERATOR_WIREGUARD_ADDRESS}|$OPERATOR|g" \
      -e "s|\${METRILARK_DATA_COMPOSE_CIDR}|$DATA_NET|g" \
      -e "s|\${METRILARK_NETWORK_WIREGUARD_CIDR}|$WG_NET|g" \
      -e "s|\${METRILARK_JOURNAL_DATABASE}|$JOURNAL_DATABASE|g" \
      "$TEMPLATES/$1-hba.conf.tmpl" >"$out"
  # shellcheck disable=SC2016  # a literal ${ is what is searched for
  if grep -q '\${' "$out"; then die "unrendered variable left in $out"; fi
  chmod 644 "$out"
  echo "$out"
}

start_server() { # name hba-file
  docker create --name "$1" --network "$PREFIX-wg" --ip "$SERVER_WG" --tmpfs /var/lib/postgresql \
    -e POSTGRES_PASSWORD="$PASSWORD" "$IMAGE" postgres -c hba_file=/tmp/pg_hba.conf >/dev/null
  CONTAINERS+=("$1")
  docker network connect --ip "$SERVER_DATA" "$PREFIX-data" "$1"
  docker network connect --ip "$SERVER_STRANGE" "$PREFIX-strange" "$1"
  docker cp "$2" "$1:/tmp/pg_hba.conf"
  docker start "$1" >/dev/null
  local tries=0
  until docker logs "$1" 2>&1 | grep -q "PostgreSQL init process complete" \
        && docker exec -u postgres "$1" pg_isready -q; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || { docker logs "$1" >&2; die "$1 did not become ready"; }
    sleep 1
  done
}

sql() { # server statement
  docker exec -u postgres "$1" psql -U postgres -d postgres -v ON_ERROR_STOP=1 -qc "$2" >/dev/null
}

classify() { # exit-status output
  if [ "$1" -eq 0 ]; then echo ok
  elif grep -q "rejects connection" <<<"$2"; then echo rejects
  elif grep -q "no pg_hba.conf entry" <<<"$2"; then echo noentry
  else echo "other($(head -c 120 <<<"$2" | tr '\n' ' '))"; fi
}

record() { # label expected observed
  CASES=$((CASES + 1))
  if [ "$2" = "$3" ]; then printf '  PASS  %-58s expected %-8s observed %s\n' "$1" "$2" "$3"
  else FAILURES=$((FAILURES + 1)); printf '  FAIL  %-58s expected %-8s observed %s\n' "$1" "$2" "$3"; fi
}

# probe <server> <expected> <client> <source-label> <user> <database|replication>
probe() {
  local server="$1" expected="$2" client="$3" source="$4" user="$5" database="$6" host output status=0
  case "$source" in
    wg) host="$SERVER_WG" ;; data) host="$SERVER_DATA" ;; strange) host="$SERVER_STRANGE" ;;
    *) die "unknown source $source" ;;
  esac
  if [ "$database" = replication ]; then
    output="$(docker exec -e PGPASSWORD="$PASSWORD" -e PGCONNECT_TIMEOUT=5 "$client" \
      psql "host=$host user=$user dbname=replication replication=true" -Atc IDENTIFY_SYSTEM 2>&1)" || status=$?
  else
    output="$(docker exec -e PGPASSWORD="$PASSWORD" -e PGCONNECT_TIMEOUT=5 "$client" \
      psql -h "$host" -U "$user" -d "$database" -Atc 'select 1' 2>&1)" || status=$?
  fi
  record "$user@$database from ${client#"$PREFIX"-}" "$expected" "$(classify "$status" "$output")"
}

# probe_socket <server> <expected> <user> <database>
probe_socket() {
  local output status=0
  output="$(docker exec -u postgres "$1" psql -U "$3" -d "$4" -Atc 'select 1' 2>&1)" || status=$?
  record "$3@$4 over the socket" "$2" "$(classify "$status" "$output")"
}

run_journal() {
  echo "journal-hba.conf.tmpl"
  local server="$PREFIX-journal-pg" db="$JOURNAL_DATABASE"
  start_server "$server" "$(render journal)"
  sql "$server" "CREATE DATABASE $db"
  local role
  for role in monitor failover journal_operator app_login; do sql "$server" "CREATE ROLE $role LOGIN PASSWORD '$PASSWORD'"; done
  sql "$server" "CREATE ROLE replicator LOGIN REPLICATION PASSWORD '$PASSWORD'"
  local peer="$PREFIX-peer" other="$PREFIX-other-wg" operator="$PREFIX-operator" data="$PREFIX-data-client" strange="$PREFIX-strange-client"

  probe "$server" ok "$data" data app_login "$db"
  probe "$server" ok "$other" wg app_login "$db"
  probe "$server" noentry "$strange" strange app_login "$db"
  probe "$server" noentry "$data" data app_login postgres
  probe "$server" ok "$data" data monitor "$db"
  probe "$server" rejects "$other" wg monitor "$db"
  probe "$server" noentry "$strange" strange monitor "$db"
  for role in failover journal_operator; do
    probe "$server" ok "$operator" wg "$role" "$db"
    probe "$server" rejects "$peer" wg "$role" "$db"
    probe "$server" rejects "$data" data "$role" "$db"
    probe "$server" noentry "$strange" strange "$role" "$db"
    probe_socket "$server" rejects "$role" "$db"
  done
  probe "$server" ok "$peer" wg replicator replication
  probe "$server" noentry "$other" wg replicator replication
  probe "$server" noentry "$operator" wg replicator replication
  probe "$server" noentry "$data" data replicator replication
  probe "$server" noentry "$strange" strange replicator replication
  probe "$server" rejects "$peer" wg replicator "$db"
  probe "$server" rejects "$data" data replicator "$db"
  probe "$server" noentry "$peer" wg app_login replication
  probe "$server" noentry "$peer" wg monitor replication
  probe "$server" noentry "$peer" wg ghost_role replication
  docker rm -f "$server" >/dev/null
}

run_control() {
  echo "control-hba.conf.tmpl"
  local server="$PREFIX-control-pg" db="metrilark"
  start_server "$server" "$(render control)"
  sql "$server" "CREATE DATABASE $db"
  local role
  for role in cp_monitor cp_failover cp_restore cp_operator_cli app_login; do
    sql "$server" "CREATE ROLE $role LOGIN PASSWORD '$PASSWORD'"
  done
  sql "$server" "CREATE ROLE cp_replicator LOGIN REPLICATION PASSWORD '$PASSWORD'"
  local peer="$PREFIX-peer" other="$PREFIX-other-wg" operator="$PREFIX-operator" data="$PREFIX-data-client" strange="$PREFIX-strange-client"

  probe "$server" ok "$data" data app_login "$db"
  probe "$server" ok "$other" wg app_login "$db"
  probe "$server" noentry "$strange" strange app_login "$db"
  probe "$server" noentry "$data" data app_login postgres
  probe "$server" ok "$data" data cp_monitor "$db"
  probe "$server" rejects "$other" wg cp_monitor "$db"
  probe "$server" noentry "$strange" strange cp_monitor "$db"
  for role in cp_failover cp_restore cp_operator_cli; do
    probe "$server" ok "$operator" wg "$role" "$db"
    probe "$server" rejects "$peer" wg "$role" "$db"
    probe "$server" rejects "$data" data "$role" "$db"
    probe "$server" noentry "$strange" strange "$role" "$db"
    probe_socket "$server" noentry "$role" "$db"
  done
  probe "$server" ok "$peer" wg cp_replicator replication
  probe "$server" noentry "$other" wg cp_replicator replication
  probe "$server" noentry "$operator" wg cp_replicator replication
  probe "$server" noentry "$data" data cp_replicator replication
  probe "$server" noentry "$strange" strange cp_replicator replication
  probe "$server" rejects "$peer" wg cp_replicator "$db"
  probe "$server" rejects "$data" data cp_replicator "$db"
  probe "$server" noentry "$peer" wg app_login replication
  probe "$server" noentry "$peer" wg cp_monitor replication
  probe "$server" noentry "$peer" wg ghost_role replication
  docker rm -f "$server" >/dev/null
}

main() {
  make_network "$PREFIX-wg" "$WG_NET"
  make_network "$PREFIX-data" "$DATA_NET"
  make_network "$PREFIX-strange" "$STRANGE_NET"
  make_client "$PREFIX-peer" "$PREFIX-wg" "$PEER"
  make_client "$PREFIX-other-wg" "$PREFIX-wg" "$OTHER_WG"
  make_client "$PREFIX-operator" "$PREFIX-wg" "$OPERATOR"
  make_client "$PREFIX-data-client" "$PREFIX-data" "$DATA_CLIENT"
  make_client "$PREFIX-strange-client" "$PREFIX-strange" "$STRANGE_CLIENT"
  run_journal
  run_control
  echo "pg-hba-live: $CASES cases, $FAILURES failed"
  [ "$FAILURES" -eq 0 ]
}

main "$@"
