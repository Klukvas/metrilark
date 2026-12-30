# shellcheck shell=bash
# host-deploy.sh, common.sh — sourced by scripts/deploy/host-deploy.sh only.
# Shared helpers: messages, the host's state, compose.json fields, secrets on stdin, SQL over docker exec.

note() { echo "host-deploy: $*" >&2; }
die() { echo "host-deploy: $*" >&2; exit 1; }
refuse() { echo "host-deploy: refused: $*" >&2; exit "$REFUSAL"; }

# --- state of the host (read-only; under METRILARK_DEPLOY_DRY_ROOT in a dry run) ---

at() { printf '%s%s' "$HOST_ROOT" "$1"; }
control_pg_initialised() { [[ -s "$(at "$CONTROL_PG_DIR/PG_VERSION")" ]]; }
standby_initialised() { [[ -s "$(at "$JOURNAL_ROOT/slot_b/pgdata/PG_VERSION")" ]]; }
journal_recorded() { [[ -f "$(at "$JOURNAL_ROOT/slot_a/host.record")" ]]; }

gate_files_absent() {
  # The test-machine gate of metrilark-host (host/apply.sh test_gate_absent): a
  # deployed host never has these files, not even as a link.
  local path
  for path in "${GATE_FILES[@]}"; do
    if [[ -e "$(at "$path")" || -L "$(at "$path")" ]]; then
      echo "host-deploy: refused: $path exists: a deployed host never runs the recovery steps; it belongs to test machines only" >&2
      return 1
    fi
  done
}

# --- files of the release --------------------------------------------------

compose_get() {
  # $1 compose.json, rest: the path of a field; prints it (a list one item a line).
  python3 -I -c 'import json, sys
value = json.load(open(sys.argv[1]))
for key in sys.argv[2:]:
    value = value[int(key)] if isinstance(value, list) else value[key]
print("\n".join(map(str, value)) if isinstance(value, list) else value)' "$@"
}

service_field() { compose_get "$NODE_DIR/compose.json" services "$@"; }
service_image() { service_field "$1" image; }
service_uid() { local user; user="$(service_field "$1" user)"; echo "${user%%:*}"; }
journal_database() { service_field journal-guard-a environment METRILARK__JOURNAL_GUARD_DB__DATABASE; }
ingest_host() { service_field caddy environment METRILARK_INGEST_HOST; }
standby_address() { service_field journal-pg-b networks data ipv4_address; }

secrets_env() {
  # The dotenv release_secrets.py reads: generated, issued, the optional ones not issued, the placeholders.
  cat "$STORE/generated.env" "$STORE/issued.env"
  python3 -I "$RELEASE_DIR/scripts/deploy/host_secrets.py" optional --store "$STORE" --secrets "$SECRETS"
  python3 -I "$RELEASE_DIR/scripts/deploy/host_secrets.py" placeholders
}

secret_value() { secrets_env | python3 -I "$RELEASE_DIR/scripts/release_secrets.py" value "$1"; }

compose() { bash "$DEPLOY_DIR/host/compose.sh" "$@"; }

tracker_version() {
  local version
  version="$(cat "$1/tracker-version")"
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "$1/tracker-version is not a version"
  echo "$version"
}

stanza() {
  local name
  name="$(sed -n 's/^STANZA="\{0,1\}\([a-z0-9-]*\)"\{0,1\}$/\1/p' "$DEPLOY_DIR/host/backup.env")"
  [[ "$name" =~ ^[a-z0-9-]+$ ]] || die "host/backup.env names no pgBackRest stanza"
  echo "$name"
}

control_sql() { docker exec -i "$PROJECT-control-pg-1" psql -X -q -A -t -U postgres -d "$CONTROL_DATABASE" -v ON_ERROR_STOP=1 "$@"; }
journal_sql() { docker exec -i "$PROJECT-journal-pg-a-1" psql -X -q -A -t -h /var/run/postgresql -U postgres -d "$(journal_database)" -v ON_ERROR_STOP=1 "$@"; }

count_of() {
  # $1 control or journal, $2 a SELECT count(*): the number, or a failure (never an empty answer read as zero).
  local count
  count="$("$1_sql" -c "$2")"
  [[ "$count" =~ ^[0-9]+$ ]] || die "a count on the $1 cluster did not answer with a number"
  echo "$count"
}
