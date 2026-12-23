#!/usr/bin/env bash
# Local staging stand (ticket 4-14): one per machine, macOS with Docker Desktop.
#
#   scripts/dev/staging-up.sh up [--state-dir DIR] [--journal light|full] [--secrets generated|sops] [--no-build]
#                                [--ingest-replicas 1|2] [--observability]
#                                [--journal-resources cpus=2,mem=2g,standby-cpus=1,standby-mem=1g]
#   scripts/dev/staging-up.sh stop --state-dir DIR     processes and containers stop, data stays
#   scripts/dev/staging-up.sh start --state-dir DIR    the same stand again, with its data
#   scripts/dev/staging-up.sh status --state-dir DIR
#   scripts/dev/staging-up.sh env --state-dir DIR      prints the path of stack.env
#   scripts/dev/staging-up.sh operator-env --state-dir DIR
#                                                      writes DIR/operator.env (0600), prints its path
#   scripts/dev/staging-up.sh down --state-dir DIR [--keep-logs]   removes everything, data included
#   scripts/dev/staging-up.sh secrets-init age1…       .sops.yaml (if absent) and fresh test values
#                                                      encrypted into deploy/secrets/staging-local.enc.env
#
# `up` builds the stand's artifact (scripts/ci/staging_build.py: release,
# fake-providers, never test-hooks) into target/staging-local, the Next
# standalone server and the browser SDK (skip with --no-build), checks Docker's memory and the
# free disk, generates fresh local test secrets into DIR/secrets (0700/0600)
# (with --secrets sops: decrypts deploy/secrets/staging-local.enc.env there instead),
# starts deploy/local-staging.yml and its journal file as compose project
# metrilark-stand-<id>, migrates control plane, journal and ClickHouse with
# the product CLI, bootstraps the journal and the control plane's ledger
# cursor from its receipt, sets
# the service logins' passwords, writes the bootstrap rows of
# deploy/local-staging/bootstrap as the migration owner, prepares Garage,
# then starts fake-provider, api, ingest, worker, salt-rotator and Next through
# scripts/dev/live_stack.py --profile staging-local. Last,
# scripts/dev/stand_bootstrap.py creates the demo owner, organization and
# project through the API and configures the demo site
# (http://demo.metrilark.localhost:<port>, METRILARK_LIVE_DEMO_* in stack.env).
# All ports are on 127.0.0.1. A failed `up` removes everything
# it started and keeps the logs. Never run it beside scripts/ci.sh services:
# the Docker VM has about 10 GiB.
#
# `stop` ends the host processes and stops the containers; their named
# volumes keep the data, the state directory keeps secrets and logs
# (DIR/logs/run-*), and the stand keeps its lock. `start` starts the same
# containers (Docker picks new loopback ports, read back), the same
# processes on the same host ports, and re-attaches the demo account: an
# event visible before `stop` is visible after `start`.
#
# STAND_JOURNAL_OPERATOR_IPV4 on `up`: one operator source address as seen by
# the journal; from it, as in production, journal_operator and failover log in
# with SCRAM. Empty denies journal_operator on every address and socket, and
# failover over TCP on the full journal. STAND_SUBNET on `up` (opt-in, with
# the operator address only): the stand's default network on that declared
# subnet (deploy/local-staging.operator-net.yml), the address one of its hosts.
# `operator-env` (scripts/dev/stand_operator.py): journal reader and superuser access of
# restore drills (4-07) and runbooks (4-08), METRILARK_OPERATOR_* in a 0600
# file outside every service's environment; write it again after `start`.
#
# --ingest-replicas 2 runs a second ingest behind Caddy (round robin), for
# the 504 drill of 4-08. --observability adds compose profile
# `observability` (4-08 S2: Prometheus, Loki, Grafana, Alloy, exporters, the
# ingest probe) and its memory share to the budget; their loopback ports:
# `staging-up.sh status`.
#
# --journal-resources (5-02 diagnostics only): raised CPU and memory limits of
# journal-pg and journal-pg-standby for this stand, any subset of the four keys,
# in DIR/journal-resources.yml beside the committed files, which stay as they are.
# services.env records it as STAND_JOURNAL_RESOURCES; tests/load/run.py copies it
# into facts.json and marks the verdict «diagnostic: non-default stand», so such
# a run never stands for the profile. The preflight memory budget grows by it.
#
# The processes run with METRILARK__ENV=staging-local; the worker on
# forward_only, a temporary allowance until the standby adapter (4-07, 4-09).
#
# --journal light (default; live-e2e, daily work): a primary and a synchronous
# standby without guards, migrated and bootstrapped by the macOS CLI over
# loopback. --journal full (staging-smoke, 4-07, 4-08; 4-14 S6): the
# dev-compose 2-01 journal itself (deploy/local-staging.journal-full.yml
# extends docker-compose.dev.yml): 3 GiB primary, 1 GiB synchronous standby,
# pg_hba by role, then journal-migrate and journal-init over the primary's
# socket and a journal-guard on each node, started in that order. Its
# containers run the Linux release binaries without features of
# scripts/ci/staging_build.py --linux (a pinned Rust image, a cargo cache
# volume of this worktree), built by `up` unless --no-build; about 7.1 GiB of
# container memory instead of 4.5.
#
# Secrets (decision D-11): --secrets generated (default; CI and agents) makes
# fresh values on every `up`. --secrets sops is the owner's: the stand's age
# key only from SOPS_AGE_KEY_FILE or ~/.config/sops/age/keys.txt, sops and age
# of scripts/ci/install-tools.sh. `secrets-init` takes only the public
# recipient; plaintext goes to sops through a pipe (scripts/dev/stand_sops.py).
set -Eeuo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
DEV="$ROOT/scripts/dev"
COMPOSE_FILE="$ROOT/deploy/local-staging.yml"
STAND_LABEL="metrilark.stand"
STAND_LOCK="${METRILARK_STAND_LOCK:-/tmp/metrilark-stand.lock}"
# Container memory limits of each journal mode (plan §3), in MiB: the light
# journal is 1g + 512m; the dev-compose one 3g + 1g and two 64m guards.
LIGHT_BUDGET_MIB=4608
FULL_BUDGET_MIB=7296
# Prometheus, Loki and Grafana of 4-08 (plan §3).
OBSERVABILITY_BUDGET_MIB=1280
MIN_FREE_GIB=10
# backups-repo2: pgBackRest repo2 on the same Garage (4-07 S7, D-5).
GARAGE_BUCKETS="exports backups backups-repo2 evidence"
SDK_BUILD="$ROOT/sdk/browser/dist/js"
# shellcheck source=scripts/ci/versions.sh
source "$ROOT/scripts/ci/versions.sh"
export PATH="$TOOLS_BIN:/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
export SOPS_DISABLE_VERSION_CHECK=1

die() { echo "staging-up: $*" >&2; exit 1; }
usage() { sed -n '2,/^set -Eeuo pipefail$/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }

COMMAND="${1:-}"
[[ -n "$COMMAND" ]] || { usage >&2; exit 2; }
shift
RECIPIENT=""
if [[ "$COMMAND" == secrets-init && $# -gt 0 && "$1" != -* ]]; then RECIPIENT="$1"; shift; fi
STATE_DIR="${METRILARK_STAND_STATE_DIR:-}"
JOURNAL=light
SECRETS=generated
NO_BUILD=0
KEEP_LOGS=0
INGEST_REPLICAS=1
OBSERVABILITY=0
JOURNAL_RESOURCES=""
while (($#)); do
  case "$1" in
    --state-dir) STATE_DIR="${2:?--state-dir needs a directory}"; shift ;;
    --journal) JOURNAL="${2:?--journal needs light or full}"; shift ;;
    --secrets) SECRETS="${2:?--secrets needs generated or sops}"; shift ;;
    --no-build) NO_BUILD=1 ;;
    --ingest-replicas) INGEST_REPLICAS="${2:?--ingest-replicas needs 1 or 2}"; shift ;;
    --observability) OBSERVABILITY=1 ;;
    --journal-resources) JOURNAL_RESOURCES="${2:?--journal-resources needs cpus=…,mem=…}"; shift ;;
    --keep-logs) KEEP_LOGS=1 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "staging-up: unknown argument $1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

services_file() { printf '%s/services.env' "$STATE_DIR"; }
stand_value() { python3 -I "$DEV/stand_services.py" get --services-file "$(services_file)" "$1"; }
full_journal() { [[ "$(stand_value STAND_JOURNAL)" == full ]]; }
# The stand's compose project: its files and profiles from stand_services.py.
# compose.env decides every value it names: the same names exported in this
# shell (a developer's .env) would otherwise win over it.
compose_with() {
  local flags=() args=() line
  [[ "$1" == base ]] && flags=(--without-journal-profile)
  shift
  while IFS= read -r line; do args+=("$line"); done < <(
    python3 -I "$DEV/stand_services.py" compose-args --services-file "$(services_file)" ${flags[@]+"${flags[@]}"})
  ((${#args[@]})) || die "no compose command for the stand in $STATE_DIR"
  (
    if [[ -f "$STATE_DIR/compose.env" ]]; then
      while IFS='=' read -r name _; do unset "$name"; done < "$STATE_DIR/compose.env"
    fi
    docker "${args[@]}" "$@"
  )
}
stand_compose() { compose_with all "$@"; }
# A plain `up`: without the full journal's profile, whose services start in order.
stand_compose_base() { compose_with base "$@"; }
owned() { [[ -f "$STATE_DIR/.metrilark-stand-owned" ]]; }

# The product CLI with only the given METRILARK__ settings, none inherited.
cli() (
  for name in $(compgen -e); do
    case "$name" in METRILARK__*) unset "$name" ;; esac
  done
  # shellcheck disable=SC2163 # "$1" is a NAME=value assignment.
  while [[ "$1" == *=* ]]; do export "$1"; shift; done
  exec "$(stand_value STAND_BIN_DIR)/metrilark" "$@"
)

# --------------------------------------------------------------------- up

check_mode() {
  [[ "$JOURNAL" == light || "$JOURNAL" == full ]] || die "--journal must be light or full"
  [[ "$SECRETS" == generated || "$SECRETS" == sops ]] || die "--secrets must be generated or sops"
  if [[ "$SECRETS" == sops && ! -f "$ROOT/deploy/secrets/staging-local.enc.env" ]]; then
    die "--secrets sops: no deploy/secrets/staging-local.enc.env; create it with: $0 secrets-init age1…"
  fi
  [[ "$INGEST_REPLICAS" == 1 || "$INGEST_REPLICAS" == 2 ]] || die "--ingest-replicas must be 1 or 2"
  # Values are checked before the platform so a typo is reported the same way everywhere.
  [[ "$(uname -s)" == Darwin ]] || die "the stand needs Docker Desktop on macOS; Linux is ticket 5-04"
  docker info >/dev/null 2>&1 || die "Docker Desktop is not running"
}

acquire_lock() {
  local running
  running="$(docker ps -aq --filter "label=$STAND_LABEL")"
  [[ -z "$running" ]] || die "a stand already has containers (label $STAND_LABEL); stop it with: $0 down --state-dir $(cat "$STAND_LOCK/state" 2>/dev/null || echo '<its directory>')"
  if ! mkdir "$STAND_LOCK" 2>/dev/null; then
    die "one stand per machine: $STAND_LOCK holds $(cat "$STAND_LOCK/state" 2>/dev/null || echo 'an unknown stand'); run down for it, or remove the lock if that stand is gone"
  fi
  printf '%s\n' "$STATE_DIR" > "$STAND_LOCK/state"
}

release_lock() {
  if [[ -d "$STAND_LOCK" && "$(cat "$STAND_LOCK/state" 2>/dev/null)" == "$STATE_DIR" ]]; then
    rm -f "$STAND_LOCK/state"
    rmdir "$STAND_LOCK"
  fi
}

prepare_state() {
  if [[ -z "$STATE_DIR" ]]; then
    STATE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/metrilark-stand-XXXXXXXX")"
  fi
  mkdir -p "$STATE_DIR"
  STATE_DIR="$(cd "$STATE_DIR" && pwd -P)"
  [[ -z "$(ls -A "$STATE_DIR")" ]] || die "$STATE_DIR is not empty; use a fresh directory"
  chmod 700 "$STATE_DIR"
}

build() {
  if ((NO_BUILD)); then return 0; fi
  # The one build command of the stand's artifact; release-features checks the same.
  python3 -I "$ROOT/scripts/ci/staging_build.py"
  if full_journal; then
    # A warning only: orphaned cache volumes of deleted worktrees fill the Docker VM disk.
    python3 -I "$ROOT/scripts/ci/cache_prune.py" --warn || true
    python3 -I "$ROOT/scripts/ci/staging_build.py" --linux
  fi
  (unset METRILARK_ENV METRILARK_MOCK_API; cd "$ROOT/frontend" && pnpm install --frozen-lockfile && pnpm build)
  (cd "$ROOT/sdk/browser" && pnpm install --frozen-lockfile && pnpm run build)
}

# The demo container mounts the SDK build; a missing one would be created empty.
check_sdk_build() {
  [[ -f "$SDK_BUILD/script.js" ]] || die "no browser SDK build at $SDK_BUILD; run staging-up.sh without --no-build"
}

# The full journal binds its Linux binaries as files; a missing one would be created as a directory.
check_linux_build() {
  local dir binary
  full_journal || return 0
  dir="$(stand_value STAND_LINUX_BIN_DIR)"
  for binary in metrilark metrilark-journal-init; do
    [[ -f "$dir/$binary" ]] || die "no Linux $binary in $dir; run staging-up.sh without --no-build"
  done
}

# The dev-compose order (scripts/ci/journal_e8.py): primary, synchronous
# standby, then the one-shot migrate and init over the primary's socket,
# then a guard on each node. The one-shots cannot ride `up --wait`.
journal_up() {
  local service
  stand_compose up -d --wait --quiet-pull journal-pg journal-pg-standby
  for service in journal-migrate journal-init; do
    stand_compose up --no-deps --abort-on-container-exit --exit-code-from "$service" "$service" \
      || die "$service failed (its output is above)"
  done
  stand_compose up -d --wait --no-deps journal-guard journal-guard-standby
}

# After `stop`: the same nodes and guards; migrate and init ran once, at `up`.
journal_start() {
  stand_compose up -d --wait --no-recreate --no-deps journal-pg journal-pg-standby
  stand_compose up -d --wait --no-recreate --no-deps journal-guard journal-guard-standby
}

# Rows no API writes, as their owner after the migrations (decision D-12).
bootstrap_rows() {
  local file
  for file in "$ROOT"/deploy/local-staging/bootstrap/*.sql; do
    stand_compose exec -T control-pg psql -X -q -U postgres -d metrilark -v ON_ERROR_STOP=1 -f - < "$file" >/dev/null
  done
}

wait_until() {
  local what="$1" seconds="$2"; shift 2
  local deadline=$((SECONDS + seconds))
  until "$@" >/dev/null 2>&1; do
    ((SECONDS < deadline)) || die "$what did not happen in ${seconds}s"
    sleep 1
  done
}

journal_sql() { stand_compose exec -T journal-pg psql -X -q -A -t -U postgres -d metrilark_journal -v ON_ERROR_STOP=1 -c "$1"; }
journal_synchronous() { [[ "$(journal_sql "SELECT count(*) FROM pg_stat_replication WHERE sync_state='sync' AND state='streaming'")" == 1 ]]; }

# The journal's e1 receipt, only while the live journal is still that origin.
JOURNAL_RECEIPT="SELECT r.receipt_id, encode(r.receipt_sha256, 'hex'), r.receipt_body::text
  FROM journal.dataset_bootstrap_receipt r
  JOIN journal.journal_meta m ON m.dataset_id = r.dataset_id
  JOIN journal.journal_cursor c ON c.dataset_id = m.dataset_id AND c.activation_id = m.activation_id AND c.epoch = m.epoch
  WHERE m.phase = 'active' AND m.activation_id::text = r.receipt_body->>'activation_id'
    AND m.epoch::text = r.receipt_body->>'epoch'
    AND r.receipt_sha256 = sha256(convert_to(r.receipt_body::text, 'UTF8'))"

# The control plane's initial ledger_cursor from that receipt, by the
# migration identity through the typed bootstrap (migration 202612100003).
bootstrap_ledger_cursor() {
  local receipt receipt_id digest body
  receipt="$(stand_compose exec -T journal-pg psql -X -q -A -t -F $'\t' -U postgres -d metrilark_journal \
    -v ON_ERROR_STOP=1 -c "$JOURNAL_RECEIPT")"
  IFS=$'\t' read -r receipt_id digest body <<< "$receipt"
  [[ -n "$body" && "$receipt" != *$'\n'* ]] || die "the journal has no single bootstrap receipt of its active origin"
  printf '%s\n' "SELECT public.ledger_cursor_bootstrap(:'receipt_id'::uuid, decode(:'digest', 'hex'), :'body'::jsonb);" |
    stand_compose exec -T control-pg psql -X -q -A -t -U postgres -d metrilark -v ON_ERROR_STOP=1 \
      -v receipt_id="$receipt_id" -v digest="$digest" -v body="$body" -f - >/dev/null
}

migrate() {
  local secrets="$STATE_DIR/secrets" epoch
  cli METRILARK__MIGRATION_DB__HOST=127.0.0.1 METRILARK__MIGRATION_DB__PORT="$(stand_value STAND_CONTROL_PG_PORT)" \
    METRILARK__MIGRATION_DB__USER=postgres METRILARK__MIGRATION_DB__DATABASE=metrilark \
    METRILARK__MIGRATION_DB__PASSWORD_FILE="$secrets/control-pg-admin" migrate
  python3 -I "$DEV/stand_secrets.py" roles --dir "$secrets" --container "$(stand_compose ps -q control-pg)"
  bootstrap_rows
  wait_until "synchronous journal standby" 90 journal_synchronous
  # The full journal was migrated and bootstrapped by journal-migrate and
  # journal-init (journal_up); its superuser has no TCP login.
  if ! full_journal; then
    # Trust over loopback for the light journal (E3/E5); the password file is unused.
    cli METRILARK__JOURNAL_MIGRATION_DB__HOST=127.0.0.1 METRILARK__JOURNAL_MIGRATION_DB__PORT="$(stand_value STAND_JOURNAL_PORT)" \
      METRILARK__JOURNAL_MIGRATION_DB__USER=postgres METRILARK__JOURNAL_MIGRATION_DB__DATABASE=metrilark_journal \
      METRILARK__JOURNAL_MIGRATION_DB__PASSWORD_FILE="$secrets/journal-admin" \
      METRILARK__JOURNAL_MIGRATION_DB__MAX_CONNECTIONS=2 migrate-journal
    journal_sql "SELECT dataset_id FROM journal.bootstrap_dataset()" >/dev/null
  fi
  python3 -I "$DEV/stand_secrets.py" journal-role --dir "$secrets" --container "$(stand_compose ps -q journal-pg)"
  epoch="$(journal_sql "SELECT epoch FROM journal.journal_meta WHERE phase='active'")"
  [[ "$epoch" =~ ^[1-9][0-9]*$ ]] || die "no active journal epoch after bootstrap"
  python3 -I "$DEV/stand_services.py" set --services-file "$(services_file)" "STAND_JOURNAL_EPOCH=$epoch"
  bootstrap_ledger_cursor
  cli METRILARK__CLICKHOUSE__URL="http://127.0.0.1:$(stand_value STAND_CLICKHOUSE_PORT)" \
    METRILARK__CLICKHOUSE__USER=metrilark METRILARK__CLICKHOUSE__DATABASE=metrilark \
    METRILARK__CLICKHOUSE__PASSWORD_FILE="$secrets/clickhouse-admin" migrate-clickhouse
  (
    export COMPOSE_PROJECT_NAME METRILARK_GARAGE_COMPOSE_FILE METRILARK_GARAGE_COMPOSE_ENV_FILE
    export METRILARK_DEV_S3_ACCESS_KEY_ID METRILARK_DEV_S3_SECRET_KEY METRILARK_DEV_S3_BUCKETS
    COMPOSE_PROJECT_NAME="$(stand_value STAND_PROJECT)"
    METRILARK_GARAGE_COMPOSE_FILE="$COMPOSE_FILE"
    METRILARK_GARAGE_COMPOSE_ENV_FILE="$STATE_DIR/compose.env"
    METRILARK_DEV_S3_ACCESS_KEY_ID="$(cat "$secrets/s3-access-key-id")"
    METRILARK_DEV_S3_SECRET_KEY="$(cat "$secrets/s3-secret-key")"
    METRILARK_DEV_S3_BUCKETS="$GARAGE_BUCKETS"
    "$DEV/garage-init.sh"
  )
}

UP_DONE=0
on_up_exit() {
  local status=$?
  trap - EXIT
  if ((UP_DONE == 0)) && [[ -n "$STATE_DIR" ]]; then
    echo "staging-up: up failed (exit $status); removing what was started, logs kept in $STATE_DIR/logs" >&2
    KEEP_LOGS=1
    stand_down || echo "staging-up: cleanup incomplete; retry: $0 down --state-dir $STATE_DIR" >&2
  fi
  exit "$status"
}

stand_up() {
  local started=$SECONDS stand_id
  check_mode
  trap 'exit 130' INT
  trap 'exit 143' TERM
  prepare_state
  acquire_lock
  trap on_up_exit EXIT
  stand_id="$(openssl rand -hex 6)"
  printf '%s\n' "$stand_id" > "$STATE_DIR/.metrilark-stand-owned"
  local budget=$LIGHT_BUDGET_MIB
  [[ "$JOURNAL" == light ]] || budget=$FULL_BUDGET_MIB
  local allocate=(--ingest-replicas "$INGEST_REPLICAS" --journal "$JOURNAL")
  if [[ -n "$JOURNAL_RESOURCES" ]]; then
    local extra
    # A bad spec stops `up` here, before anything starts.
    extra="$(python3 -I "$DEV/stand_services.py" resources-budget --journal "$JOURNAL" \
      --journal-resources "$JOURNAL_RESOURCES")"
    budget=$((budget + extra))
    allocate+=(--journal-resources "$JOURNAL_RESOURCES")
    echo "staging-up: diagnostic stand, journal resources $JOURNAL_RESOURCES (not the committed limits)"
  fi
  local preflight=(--budget-mib "$((budget + OBSERVABILITY * OBSERVABILITY_BUDGET_MIB))")
  ((OBSERVABILITY == 0)) || allocate+=(--observability)
  ((NO_BUILD)) || preflight+=(--disk "$ROOT" --min-free-gib "$MIN_FREE_GIB")
  python3 -I "$DEV/stand_preflight.py" "${preflight[@]}"
  provide_secrets
  (umask 077; set -C; : > "$STATE_DIR/bounces.jsonl")
  python3 -I "$DEV/stand_services.py" allocate --state-dir "$STATE_DIR" --repo "$ROOT" --stand-id "$stand_id" \
    "${allocate[@]}"
  python3 -I "$DEV/stand_services.py" compose-env --services-file "$(services_file)"
  build
  check_sdk_build
  check_linux_build
  echo "staging-up: starting compose project $(stand_value STAND_PROJECT) (journal $JOURNAL)"
  if ! stand_compose_base up -d --wait --quiet-pull; then
    # Compose's own error is above, unchanged. A declared subnet that overlaps
    # another network fails here; the fix is the caller's declaration.
    if [[ -n "${STAND_SUBNET:-}" ]]; then
      die "compose up failed on the declared subnet $STAND_SUBNET (operator $STAND_JOURNAL_OPERATOR_IPV4);" \
        "if compose reports an overlapping pool, change the caller's STAND_SUBNET and" \
        "STAND_JOURNAL_OPERATOR_IPV4 (restore-drill: RESTORE_DRILL_STAND_SUBNET and" \
        "RESTORE_DRILL_OPERATOR_IPV4 in scripts/ci/steps.sh)"
    fi
    die "compose up failed"
  fi
  if full_journal; then journal_up; fi
  python3 -I "$DEV/stand_services.py" discover --services-file "$(services_file)"
  migrate
  start_processes
  python3 -I "$DEV/stand_bootstrap.py" --state-dir "$STATE_DIR"
  # Only after the demo quota window has been published. Its bootstrap
  # checks the stand's first organization before a second tenant exists.
  if [[ "$(stand_value STAND_OBSERVABILITY)" == 1 ]]; then
    python3 -I "$DEV/stand_secrets.py" probe --dir "$STATE_DIR" --container "$(stand_compose ps -q control-pg)" \
      --cli "$(stand_value STAND_BIN_DIR)/metrilark" --port "$(stand_value STAND_CONTROL_PG_PORT)"
  fi
  probe_targets
  UP_DONE=1
  echo "staging-up: stand up in $((SECONDS - started))s"
  print_urls
}

# The same files either way: fresh values, or the owner's encrypted ones.
provide_secrets() {
  if [[ "$SECRETS" == sops ]]; then
    python3 -I "$DEV/stand_sops.py" load --dir "$STATE_DIR/secrets"
  else
    python3 -I "$DEV/stand_secrets.py" generate --dir "$STATE_DIR/secrets"
  fi
}

# Same expired event and route as the blackbox exporter. Pin TLS traffic to
# the local Caddy listener and ignore proxies and user curl configuration.
probe_accepted() {
  local host port status
  host="$(stand_value STAND_INGEST_HOST)"
  port="$(stand_value STAND_HTTPS_PORT)"
  status="$(curl -q --silent --insecure --max-time 5 --noproxy '*' \
    --resolve "$host:$port:127.0.0.1" --output /dev/null --write-out '%{http_code}' \
    --header 'Content-Type: text/plain' \
    --data-binary '{"batch_id":"blackbox","events":[{"schema_version":1,"event_id":"00000000-0000-4000-8000-00000000b0b0","name":"probe","occurred_at":"2026-01-01T00:00:00Z"}]}' \
    "https://$host:$port/v1/events?pid=$1")" || return 1
  [[ "$status" == 202 ]]
}

# The dedicated internal project survives stop/start. Publish only its
# production public id to the Prometheus file_sd target.
# Both A addresses of production are the stand's one Caddy here.
probe_targets() {
  local pid url
  [[ "$(stand_value STAND_OBSERVABILITY)" == 1 ]] || return 0
  pid="$(cat "$STATE_DIR/probe-public-id")"
  [[ "$pid" =~ ^mlk_prod_pk_[0-9a-z]{33}$ ]] || die "missing internal ingest probe id"
  wait_until "HTTP 202 from the internal ingestion probe" 45 probe_accepted "$pid"
  url="https://$(stand_value STAND_INGEST_HOST):$(stand_value STAND_HTTPS_PORT)/v1/events?pid=$pid"
  printf '[{"targets":["%s"],"labels":{"address":"a"}},{"targets":["%s"],"labels":{"address":"b"}}]\n' "$url" "$url" |
    stand_compose exec -T prometheus sh -c 'cat > /tmp/targets/.probe && mv /tmp/targets/.probe /tmp/targets/ingest-probe.json'
}

start_processes() {
  python3 -I "$DEV/live_stack.py" up --profile staging-local --services-file "$(services_file)" \
    --repo "$ROOT" --frontend "$ROOT/frontend" --no-build --state-dir "$STATE_DIR/live"
}

print_urls() {
  echo "  dashboard  https://$(stand_value STAND_APP_HOST):$(stand_value STAND_HTTPS_PORT)"
  echo "  ingest     https://$(stand_value STAND_INGEST_HOST):$(stand_value STAND_HTTPS_PORT)"
  echo "  mailpit    http://127.0.0.1:$(stand_value STAND_MAILPIT_PORT)"
  echo "  demo site  http://$(stand_value STAND_DEMO_HOST):$(stand_value STAND_DEMO_PORT)/"
  echo "  state      $STATE_DIR (stack.env: $STATE_DIR/live/stack.env)"
  echo "  pause with $0 stop --state-dir $STATE_DIR (data kept)"
  echo "  remove with $0 down --state-dir $STATE_DIR"
}

# ------------------------------------------------------------- stop/start

require_stand() {
  [[ -n "$STATE_DIR" ]] || die "$COMMAND needs --state-dir"
  [[ -d "$STATE_DIR" ]] || die "$STATE_DIR does not exist"
  STATE_DIR="$(cd "$STATE_DIR" && pwd -P)"
  owned && [[ -f "$(services_file)" && -f "$STATE_DIR/compose.env" ]] || die "$STATE_DIR holds no stand"
}

stopped() { [[ -f "$STATE_DIR/.stopped" ]]; }

# Host processes end (their logs move to DIR/logs/run-<n>), containers stop.
stop_stand() {
  if [[ -d "$STATE_DIR/live" ]]; then
    python3 -I "$DEV/live_stack.py" down --keep-logs --state-dir "$STATE_DIR/live"
    local run=1
    mkdir -p "$STATE_DIR/logs"
    while [[ -e "$STATE_DIR/logs/run-$run" ]]; do run=$((run + 1)); done
    mv "$STATE_DIR/live" "$STATE_DIR/logs/run-$run"
  fi
  stand_compose stop --timeout 30 >/dev/null
  touch "$STATE_DIR/.stopped"
}

stand_stop() {
  require_stand
  stopped && { echo "staging-up: the stand in $STATE_DIR is already stopped"; return 0; }
  stop_stand
  echo "staging-up: stand stopped, data kept; start it with: $0 start --state-dir $STATE_DIR"
}

START_DONE=0
on_start_exit() {
  local status=$?
  trap - EXIT
  if ((START_DONE == 0)); then
    echo "staging-up: start failed (exit $status); stopping again, logs in $STATE_DIR/logs" >&2
    stop_stand || echo "staging-up: could not stop cleanly; retry: $0 stop --state-dir $STATE_DIR" >&2
  fi
  exit "$status"
}

stand_start() {
  local started=$SECONDS
  require_stand
  stopped || die "the stand in $STATE_DIR is running; stop it first"
  docker info >/dev/null 2>&1 || die "Docker Desktop is not running"
  trap 'exit 130' INT
  trap 'exit 143' TERM
  trap on_start_exit EXIT
  rm -f "$STATE_DIR/.stopped"
  # The same containers; --no-recreate keeps them, and their volumes, as they were.
  stand_compose_base up -d --wait --no-recreate --quiet-pull
  if full_journal; then journal_start; fi
  python3 -I "$DEV/stand_services.py" discover --services-file "$(services_file)"
  wait_until "synchronous journal standby" 90 journal_synchronous
  start_processes
  python3 -I "$DEV/stand_bootstrap.py" --state-dir "$STATE_DIR" --reattach
  probe_targets
  START_DONE=1
  echo "staging-up: stand started in $((SECONDS - started))s"
  print_urls
}

operator_env() {
  require_stand
  stopped && die "the stand is stopped; its ports are known only after start"
  python3 -I "$DEV/stand_operator.py" write --services-file "$(services_file)"
}

# ----------------------------------------------------------- secrets-init

secrets_init() {
  [[ -n "$RECIPIENT" ]] || die "secrets-init needs the stand's public age recipient: $0 secrets-init age1…"
  python3 -I "$DEV/stand_sops.py" init --recipient "$RECIPIENT"
}

# ------------------------------------------------------------------- down

# Every container in compose.log, and each database also on its own: the evidence of a load run
# (checkpoints, restarts, errors; PostgreSQL 18 logs checkpoints by default).
DATABASE_SERVICES="journal-pg journal-pg-standby control-pg clickhouse"
save_compose_logs() {
  local service
  mkdir -p "$STATE_DIR/logs"
  stand_compose logs --no-color --timestamps > "$STATE_DIR/logs/compose.log" 2>&1 || true
  for service in $DATABASE_SERVICES; do
    stand_compose logs --no-color --timestamps "$service" > "$STATE_DIR/logs/$service.log" 2>&1 || true
  done
}

remove_containers() {
  local stand_id project leftovers networks volumes
  stand_id="$(stand_value STAND_ID)"
  project="$(stand_value STAND_PROJECT)"
  if [[ -f "$STATE_DIR/compose.env" ]]; then
    ((KEEP_LOGS == 0)) || save_compose_logs
    stand_compose down -v --remove-orphans --timeout 20 >/dev/null 2>&1 || true
  fi
  # Whatever compose missed (no env file after an early failure): by exact label.
  leftovers="$(docker ps -aq --filter "label=$STAND_LABEL=$stand_id")"
  if [[ -n "$leftovers" ]]; then
    # shellcheck disable=SC2086
    docker rm -f -v $leftovers >/dev/null
  fi
  networks="$(docker network ls -q --filter "label=com.docker.compose.project=$project")"
  if [[ -n "$networks" ]]; then
    # shellcheck disable=SC2086
    docker network rm $networks >/dev/null
  fi
  # The named data volumes compose missed, by the stand's exact label.
  volumes="$(docker volume ls -q --filter "label=$STAND_LABEL=$stand_id")"
  if [[ -n "$volumes" ]]; then
    # shellcheck disable=SC2086
    docker volume rm $volumes >/dev/null
  fi
  [[ -z "$(docker ps -aq --filter "label=$STAND_LABEL=$stand_id")" ]] || die "containers of stand $stand_id remain"
}

stand_down() {
  [[ -n "$STATE_DIR" ]] || die "down needs --state-dir"
  [[ -d "$STATE_DIR" ]] || { echo "staging-up: $STATE_DIR does not exist; nothing to stop"; release_lock; return 0; }
  STATE_DIR="$(cd "$STATE_DIR" && pwd -P)"
  if ! owned; then
    echo "staging-up: $STATE_DIR holds no stand; nothing to stop"
    release_lock
    return 0
  fi
  local live_args=()
  ((KEEP_LOGS == 0)) || live_args+=(--keep-logs)
  if [[ -d "$STATE_DIR/live" ]]; then
    python3 -I "$DEV/live_stack.py" down --state-dir "$STATE_DIR/live" ${live_args[@]+"${live_args[@]}"}
  fi
  # Containers exist only after services.env names the project.
  if [[ -f "$(services_file)" ]]; then
    remove_containers
  fi
  rm -rf "${STATE_DIR:?}/secrets" "${STATE_DIR:?}/bin" "${STATE_DIR:?}/demo"
  ((KEEP_LOGS)) || rm -rf "${STATE_DIR:?}/logs"
  rm -f "$STATE_DIR/bounces.jsonl" "$STATE_DIR/probe-public-id"
  rm -f "$STATE_DIR/compose.env" "$STATE_DIR/services.env" "$STATE_DIR/services.tmp" "$STATE_DIR/operator.env" \
    "$STATE_DIR/operator.tmp" "$STATE_DIR/.stopped" "$STATE_DIR/.metrilark-stand-owned" "$STATE_DIR/journal-resources.yml"
  release_lock
  if ((KEEP_LOGS)); then
    echo "staging-up: stand removed; logs kept in $STATE_DIR"
  else
    rmdir "$STATE_DIR" 2>/dev/null || echo "staging-up: preserving nonempty $STATE_DIR" >&2
    echo "staging-up: stand removed"
  fi
}

stand_status() {
  [[ -n "$STATE_DIR" && -f "$(services_file)" ]] || die "status needs --state-dir of a stand"
  if stopped; then
    echo "stopped (data kept); start it with: $0 start --state-dir $STATE_DIR"
  else
    python3 -I "$DEV/live_stack.py" status --state-dir "$STATE_DIR/live" || true
  fi
  stand_compose ps --format 'table {{.Service}}\t{{.Status}}\t{{.Ports}}'
}

case "$COMMAND" in
  up) stand_up ;;
  stop) stand_stop ;;
  start) stand_start ;;
  operator-env) operator_env ;;
  secrets-init) secrets_init ;;
  down) stand_down ;;
  status) stand_status ;;
  env)
    [[ -n "$STATE_DIR" && -f "$STATE_DIR/live/stack.env" ]] || die "env needs --state-dir of a running stand"
    printf '%s\n' "$STATE_DIR/live/stack.env"
    ;;
  -h|--help) usage ;;
  *) echo "staging-up: unknown command $COMMAND" >&2; usage >&2; exit 2 ;;
esac
