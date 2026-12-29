# Runner and shared environment for scripts/ci.sh. Sourced, not executed.
# Bash 3.2 compatible: macOS ships it as /bin/bash.
# shellcheck shell=bash

# ROOT is supplied by the entry point; lowercase root belongs to an e2e subshell.
# shellcheck disable=SC2153
CI_WORK="$ROOT/target/ci"
CI_PROJECT="metrilark-ci"
CI_ENV_FILE="$CI_WORK/ci.env"
CI_VENV="$CI_WORK/venv"
CI_SERVICES_FLAG="$CI_WORK/services-up"
CI_SKIP_FILE="$CI_WORK/skip-reason"
# Project name and ports are fixed, so one run per machine: worktrees share them.
# TMPDIR varies between sessions and sandboxes sharing the same Docker daemon.
CI_LOCK="${METRILARK_CI_LOCK:-/tmp/metrilark-ci.lock}"
CI_LOCK_HELD=0
KEEP_SERVICES=0
ONLY=""
SKIP=""
FULL=0
# Live gates are deferred unless --full or the journal path classifier requires them.
# Until the first server deploy the classifier only reports: a journal change
# does not pull journal-live into the default run (owner's decision of
# 2026-11-26: one journal-live run cost a ticket about an hour, several per
# ticket). Set to 1 to restore the automatic gate.
JOURNAL_LIVE_AUTO=0
DEFERRED_STEPS="journal-live,frontend,live-e2e,stage1-gate,stage1-enumeration,integration,restore-live,caddy,privacy-canary,get-safety,response-schemas,schemathesis,compat,adr0008,sdk-live,overload-live,e2e-golden,ch-backup,restore-drill,ch-upgrade-smoke,staging-smoke"
MANDATORY_STEPS="postgres-schema,journal-schema"
# Steps that never start a container. Every other step compares the Docker VM
# clock with the host's first: tests that compare database time with host time
# fail misleadingly when the VM clock drifts (it does after the Mac sleeps).
HOST_ONLY_STEPS="ci-lib,fmt,clippy,test,doctest,deny,release-features,release-label,workflows,openapi,fixtures,ch-templates,tracing-macros,log-canary,sdk-mcp"
CLOCK_SKEW_LIMIT_SECONDS=5
# On a disposable CI runner only: build directories under target/ that no step
# after the named one reads, removed once that step ends (<step>:<directory>).
# target/test-hooks is release_features.py's control build; target/release is
# its release build, which tzdata_offsets.py reuses for its tz_grid example.
# target/debug is read until the last step and is never on this list.
CI_TARGET="$ROOT/target"
CI_RECLAIM="release-features:test-hooks tzdata:release"
# Already pulled by every PostgreSQL step; `date` is all the probe runs.
CLOCK_PROBE_IMAGE="postgres:18.6-bookworm"

# shellcheck source=scripts/ci/versions.sh
source "$ROOT/scripts/ci/versions.sh"

export PATH="$TOOLS_BIN:/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
export CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-never}"
# sops --version would otherwise ask GitHub for a newer release on every call.
export SOPS_DISABLE_VERSION_CHECK=1

# shellcheck source=scripts/ci/steps.sh
source "$ROOT/scripts/ci/steps.sh"

usage() {
  sed -n '2,/^set -Eeuo pipefail$/p' "$ROOT/scripts/ci.sh" | sed '$d' | sed 's/^# \{0,1\}//'
}

parse_args() {
  validate_step_policy || exit 2
  while (($#)); do
    case "$1" in
      --list) for entry in "${STEPS[@]}"; do printf '  %-18s %s\n' "${entry%%:*}" "${entry#*:}"; done; exit 0 ;;
      --full) FULL=1 ;;
      --only) ONLY="${2:?--only needs a list}"; shift ;;
      --skip) SKIP="${2:?--skip needs a list}"; shift ;;
      --keep-services) KEEP_SERVICES=1 ;;
      -h|--help) usage; exit 0 ;;
      *) echo "ci.sh: unknown argument $1" >&2; usage >&2; exit 2 ;;
    esac
    shift
  done
  local name
  for name in ${ONLY//,/ } ${SKIP//,/ }; do
    known_step "$name" || { echo "ci.sh: unknown step $name (see --list)" >&2; exit 2; }
  done
}

known_step() {
  local entry
  for entry in "${STEPS[@]}"; do [[ "${entry%%:*}" == "$1" ]] && return 0; done
  return 1
}

in_list() { [[ ",$2," == *",$1,"* ]]; }

validate_step_policy() {
  local name
  for name in ${MANDATORY_STEPS//,/ }; do
    known_step "$name" || { echo "ci.sh: unknown mandatory step $name" >&2; return 2; }
    if in_list "$name" "$DEFERRED_STEPS"; then
      echo "ci.sh: mandatory step $name cannot be deferred" >&2
      return 2
    fi
  done
  for name in ${DEFERRED_STEPS//,/ }; do
    known_step "$name" || { echo "ci.sh: unknown deferred step $name" >&2; return 2; }
  done
}

lock_busy() {
  printf 'ci.sh: CI lock held by pid %s at %s: %s; the compose project and ports are shared\n' \
    "$1" "$CI_LOCK" "$2" >&2
  printf 'ci.sh: only if the owner is definitely dead, remove it manually: rm -rf -- %q\n' "$CI_LOCK" >&2
  exit 1
}

reclaim_lock() {
  local holder="$1" current
  # Serialize stale-lock cleanup; a delayed contender must not delete a new owner.
  mkdir "$CI_LOCK/reap" 2>/dev/null || lock_busy "$holder" "another contender is checking the lock"
  current="$(cat "$CI_LOCK/pid" 2>/dev/null || true)"
  if [[ "$current" != "$holder" ]]; then
    rmdir "$CI_LOCK/reap"
    lock_busy "${current:-unknown}" "owner changed while checking the lock"
  fi
  echo "ci.sh: removing a stale lock left by pid $holder" >&2
  # Never recursively delete here: rmdir fails safely if publication or another
  # contender added anything, and cannot remove a subsequently recreated lock.
  if ! rm "$CI_LOCK/pid" || ! rmdir "$CI_LOCK/reap" || ! rmdir "$CI_LOCK"; then
    lock_busy "$holder" "stale lock cleanup failed"
  fi
}

acquire_lock() {
  if mkdir "$CI_LOCK" 2>/dev/null; then
    # Publish atomically; a contender seeing no PID must still fail closed.
    if ! printf '%s\n' "$$" > "$CI_LOCK/pid.tmp" || ! mv "$CI_LOCK/pid.tmp" "$CI_LOCK/pid"; then
      lock_busy "$$" "could not publish the lock owner"
    fi
    CI_LOCK_HELD=1
    return 0
  fi
  local holder probe
  holder="$(cat "$CI_LOCK/pid" 2>/dev/null || true)"
  # No age threshold proves that a paused creator is dead. Malformed/unpublished
  # owners require manual recovery, even if the directory has existed a while.
  if [[ ! "$holder" =~ ^[1-9][0-9]*$ ]]; then
    lock_busy "${holder:-unknown}" "owner PID is missing or invalid (possibly still being published)"
  fi
  if probe="$(LC_ALL=C kill -0 "$holder" 2>&1)"; then
    lock_busy "$holder" "owner is alive"
  fi
  # Bash 3.2 (macOS) and Bash 5 (Linux) expose errno through this C-locale
  # diagnostic. EPERM and every unrecognized failure must preserve the lock.
  case "$probe" in
    *": No such process"|*" - No such process") reclaim_lock "$holder" ;;
    *) lock_busy "$holder" "cannot prove owner is dead: ${probe:-unknown kill error}" ;;
  esac
  acquire_lock
}

release_lock() {
  ((CI_LOCK_HELD)) && rm -rf "$CI_LOCK"
  CI_LOCK_HELD=0
}

run_steps() {
  validate_step_policy || return 2
  mkdir -p "$CI_WORK"
  acquire_lock
  # A run always starts from fresh secrets and containers.
  rm -f "$CI_ENV_FILE" "$CI_SERVICES_FLAG"
  local entry name status started elapsed reason journal_live_reason="" classifier_status
  if [[ -z "$ONLY" && "$FULL" -eq 0 ]]; then
    classifier_status=0
    journal_live_reason="$(python3 -I "$ROOT/scripts/ci/journal_paths.py")" || classifier_status=$?
    if [[ "$classifier_status" != 0 ]]; then
      echo "ci.sh: journal path classifier failed (exit $classifier_status)" >&2
      return 2
    fi
    case "$journal_live_reason" in
      required:*|deferred:*) ;;
      *) echo "ci.sh: invalid journal path decision" >&2; return 2 ;;
    esac
    if [[ "$JOURNAL_LIVE_AUTO" != 1 && "$journal_live_reason" == required:* ]]; then
      journal_live_reason="deferred until the first deploy, run scripts/ci.sh --only journal-live (${journal_live_reason})"
    fi
    printf 'journal-live: %s\n' "$journal_live_reason"
  fi
  local -a passed=() failed=() skipped=()
  local clock_checked=0
  report_disk "at start" || true
  for entry in "${STEPS[@]}"; do
    name="${entry%%:*}"
    if [[ -n "$ONLY" ]] && ! in_list "$name" "$ONLY"; then continue; fi
    if [[ -n "$SKIP" ]] && in_list "$name" "$SKIP"; then continue; fi
    if [[ -z "$ONLY" && "$FULL" -eq 0 ]] && in_list "$name" "$DEFERRED_STEPS"; then
      if [[ "$name" != journal-live || "$journal_live_reason" != required:* ]]; then
        reason="deferred, scripts/ci.sh --full"
        [[ "$name" != journal-live ]] || reason="$journal_live_reason"
        skipped+=("$name: $reason")
        printf '<== %s: skipped — %s\n' "$name" "$reason"
        continue
      fi
    fi
    if [[ "$clock_checked" == 0 ]] && ! in_list "$name" "$HOST_ONLY_STEPS"; then
      check_docker_clock || return 2
      clock_checked=1
    fi
    printf '\n==> %s: %s\n' "$name" "${entry#*:}"
    rm -f "$CI_SKIP_FILE"
    started=$SECONDS
    set +e
    ( set -Eeuo pipefail; "step_${name//-/_}" )
    status=$?
    set -e
    elapsed=$((SECONDS - started))
    # Exit 3 is a skip only when the step said why; a tool that happens to
    # exit 3 is a failure.
    if [[ "$status" == 3 && -s "$CI_SKIP_FILE" && "$name" != journal-live ]] && ! in_list "$name" "$MANDATORY_STEPS"; then
      reason="$(cat "$CI_SKIP_FILE")"
      skipped+=("$name: $reason"); printf '<== %s: skipped — %s\n' "$name" "$reason"
    elif [[ "$status" == 0 ]]; then
      passed+=("$name"); printf '<== %s: ok (%ss)\n' "$name" "$elapsed"
    else
      failed+=("$name"); printf '<== %s: FAILED (exit %s, %ss)\n' "$name" "$status" "$elapsed"
    fi
    rm -f "$CI_SKIP_FILE"
    after_step "$name" || true
  done
  printf '\n==== summary\n'
  [[ -z "$ONLY" ]] || printf 'partial: --only %s\n' "$ONLY"
  [[ -z "$SKIP" ]] || printf 'partial: --skip %s\n' "$SKIP"
  [[ -z "$journal_live_reason" ]] || printf 'journal-live: %s\n' "$journal_live_reason"
  printf 'passed:  %s\n' "${passed[*]:-none}"
  local line
  for line in ${skipped[@]+"${skipped[@]}"}; do printf 'skipped: %s\n' "$line"; done
  printf 'failed:  %s\n' "${failed[*]:-none}"
  ((${#failed[@]} == 0))
}

# The Docker VM clock against the host's, read once before the first step
# that needs Docker. The probe's own start-up time falls between the two host
# readings, so it never counts as skew. ci.sh never sets any clock itself.
check_docker_clock() {
  local before vm after
  before="$(date +%s)"
  if ! vm="$(docker run --rm --entrypoint date "$CLOCK_PROBE_IMAGE" +%s 2>/dev/null)"; then
    echo "ci.sh: cannot read the Docker VM clock (docker run $CLOCK_PROBE_IMAGE failed); is Docker running?" >&2
    return 1
  fi
  after="$(date +%s)"
  clock_skew_verdict "$before" "$vm" "$after"
}

# Fails when the VM clock `vm` is outside [before, after] by more than the
# limit; all three are Unix seconds.
clock_skew_verdict() {
  local before="$1" vm="$2" after="$3" skew=0 side=""
  if [[ ! "$vm" =~ ^[0-9]+$ ]]; then
    echo "ci.sh: the Docker VM clock answered '$vm', not Unix seconds" >&2
    return 1
  fi
  if ((vm < before)); then
    skew=$((before - vm)) side="behind"
  elif ((vm > after)); then
    skew=$((vm - after)) side="ahead of"
  fi
  if ((skew > CLOCK_SKEW_LIMIT_SECONDS)); then
    echo "ci.sh: the Docker VM clock is ${skew} s ${side} the host clock (limit ${CLOCK_SKEW_LIMIT_SECONDS} s)." >&2
    echo "ci.sh: tests that compare database time with host time would fail for that reason alone." >&2
    echo "ci.sh: restart Docker Desktop (Quit, then open it again) to resync the VM clock, then rerun." >&2
    return 1
  fi
}

# A step whose subject does not exist yet calls `skip_because "reason"`.
# Steps run in a subshell, so the reason travels through a file.
skip_because() {
  printf '%s' "$1" > "$CI_SKIP_FILE"
  return 3
}

# ------------------------------------------------------------ disk between steps

# A GitHub Actions runner is thrown away after the job; a developer's tree is
# not, and its incremental build directories are never removed here.
ci_runner_is_disposable() { [[ "${CI:-}" == true && "${GITHUB_ACTIONS:-}" == true ]]; }

# After every step, failed or not: reclaim on a disposable runner, then one
# line of free space, so a run that fills the disk shows the curve. Docker is
# looked at only after a step that may use it (host-only steps never call it).
after_step() {
  local name="$1" uses_docker=""
  in_list "$name" "$HOST_ONLY_STEPS" || uses_docker=docker
  if ci_runner_is_disposable; then reclaim_after "$name" "$uses_docker"; fi
  report_disk "after $name" "$uses_docker"
}

reclaim_after() {
  local name="$1" uses_docker="$2" entry directory
  for entry in $CI_RECLAIM; do
    [[ "${entry%%:*}" == "$name" ]] || continue
    directory="${entry#*:}"
    case "$directory" in
      ""|.|..|*/*|debug) echo "ci.sh: not reclaiming target/$directory" >&2; continue ;;
    esac
    if [[ -d "$CI_TARGET/$directory" ]]; then
      rm -rf -- "${CI_TARGET:?}/$directory"
      echo "reclaimed target/$directory after $name"
    fi
  done
  # Dangling images and anonymous volumes no container uses: what finished
  # test containers leave. Named volumes and running services stay.
  if [[ -n "$uses_docker" ]] && command -v docker >/dev/null 2>&1; then
    docker image prune --force >/dev/null 2>&1 || true
    docker volume prune --force >/dev/null 2>&1 || true
  fi
}

# Numbers only: no path, name or label of anything on the disk.
report_disk() {
  local label="$1" uses_docker="${2:-}" free docker_usage=""
  free="$(df -Pk "$ROOT" 2>/dev/null | awk 'NR == 2 { printf "%.1f GiB free of %.1f GiB", $4 / 1048576, $2 / 1048576 }')" || free=""
  if [[ -n "$uses_docker" ]] && ci_runner_is_disposable && command -v docker >/dev/null 2>&1; then
    docker_usage="$(docker system df --format '{{.Type}} {{.Size}}' 2>/dev/null | paste -s -d ',' -)" || docker_usage=""
  fi
  printf 'disk %s: %s%s\n' "$label" "${free:-unknown}" "${docker_usage:+; docker: $docker_usage}"
}

# ------------------------------------------------------------ environment

is_linux() { [[ "$(uname -s)" == Linux ]]; }

# Throwaway secrets and CI ports, written once per run. Every variable that
# docker-compose.dev.yml reads is set here, so nothing comes from a
# developer's .env (compose also gets --env-file, see `compose`).
#
# The journal cluster has two kinds of logins. METRILARK_DEV_JOURNAL_ADMIN_* is
# its superuser, the migration identity: compose creates it and refuses it over
# TCP (ADR-0001 §12). The METRILARK__JOURNAL_*_DB__* sections are the working
# roles the binaries log in as; pg_hba trusts them, so their passwords only
# have to be present.
write_ci_env() {
  (
    hex() { openssl rand -hex "$1"; }
    umask 077
    # Migration admin password is shared with METRILARK__CLICKHOUSE__PASSWORD
    # so existing probes keep working against user metrilark. Builder password
    # is shared between Settings and users.xml (compose from_env).
    ch_migration_password=$(hex 16)
    ch_builder_password=$(hex 16)
    ch_query_ro_password=$(hex 16)
    ch_maint_password=$(hex 16)
    cat > "$CI_ENV_FILE" <<EOF
COMPOSE_PROJECT_NAME=$CI_PROJECT
METRILARK__CONTROL_DB__USER=metrilark
METRILARK__CONTROL_DB__DATABASE=metrilark
METRILARK__CONTROL_DB__PASSWORD=$(hex 16)
METRILARK__CONTROL_DB__PORT=25432
METRILARK__COLLECTOR_DB__PASSWORD=$(hex 16)
METRILARK__JOURNAL_DB__USER=ingest_writer
METRILARK__JOURNAL_DB__DATABASE=metrilark_journal
METRILARK__JOURNAL_DB__PASSWORD=$(hex 16)
METRILARK__JOURNAL_DB__PORT=25433
METRILARK_DEV_JOURNAL_ADMIN_USER=metrilark
METRILARK_DEV_JOURNAL_ADMIN_PASSWORD=$(hex 16)
METRILARK_DEV_JOURNAL_STANDBY_PORT=25434
METRILARK__JOURNAL_SAMPLER_DB__PORT=25433
METRILARK__JOURNAL_SAMPLER_DB__PASSWORD=$(hex 16)
METRILARK__JOURNAL_SAMPLER__INSTANCE_ID=ci-ingest-1
METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES=42949672960
METRILARK__JOURNAL_MAINT_DB__PORT=25433
METRILARK__JOURNAL_MAINT_DB__PASSWORD=$(hex 16)
METRILARK__JOURNAL_MAINT_STANDBY_DB__PORT=25434
METRILARK__JOURNAL_MAINT_STANDBY_DB__PASSWORD=$(hex 16)
METRILARK__JOURNAL_WORKER_DB__PORT=25433
METRILARK__JOURNAL_WORKER_DB__PASSWORD=$(hex 16)
METRILARK__JOURNAL_LEDGER_DB__PORT=25433
METRILARK__JOURNAL_LEDGER_DB__PASSWORD=$(hex 16)
METRILARK__LEDGER_DB__PASSWORD=$(hex 16)
METRILARK__PROCESSING__MAX_ROWS=50000
METRILARK__PROCESSING__MAX_BYTES=33554432
METRILARK__PROCESSING__SOFT_FLUSH_MS=2000
METRILARK__PROCESSING__HARD_FLUSH_MS=5000
METRILARK__PROCESSING__MAX_IN_FLIGHT=2
METRILARK__PROCESSING__EMPTY_CHECKPOINT_MS=5000
METRILARK__PROCESSING__WATERMARK_LAG_MS=31000
METRILARK__PROCESSING__CH_TIMEOUT_MS=60000
METRILARK__PROCESSING__STREAM=main
# 3-06: SDK versions the live SDKs send (sdk/browser 0.2.1, sdk/server-ts 0.1.0)
# and the published browser 0.1.0 and 0.2.0, which pinned tags keep loading.
# Must match rows in control-plane sdk_release (seeded by ingest_fixture).
METRILARK__INGEST__SDK_RELEASES='["browser/0.1.0","browser/0.2.0","browser/0.2.1","node/0.1.0"]'
METRILARK__JOURNAL_MAINT__ROUNDS=forward_only
METRILARK__CLICKHOUSE__USER=metrilark
METRILARK__CLICKHOUSE__DATABASE=metrilark
METRILARK_DEV_CLICKHOUSE_MIGRATION_PASSWORD=$ch_migration_password
METRILARK__CLICKHOUSE__PASSWORD=$ch_migration_password
METRILARK_DEV_CLICKHOUSE_WORKER_PASSWORD=$(hex 16)
METRILARK_DEV_CLICKHOUSE_BUILDER_PASSWORD=$ch_builder_password
METRILARK__CLICKHOUSE_BUILDER__PASSWORD=$ch_builder_password
METRILARK__CLICKHOUSE_BUILDER__URL=http://127.0.0.1:28123
METRILARK__CLICKHOUSE_BUILDER__USER=builder
METRILARK__CLICKHOUSE_BUILDER__DATABASE=metrilark
METRILARK_DEV_CLICKHOUSE_QUERY_RO_PASSWORD=$ch_query_ro_password
METRILARK__CLICKHOUSE_QUERY__PASSWORD=$ch_query_ro_password
METRILARK__CLICKHOUSE_QUERY__URL=http://127.0.0.1:28123
METRILARK__CLICKHOUSE_QUERY__USER=query_ro
METRILARK__CLICKHOUSE_QUERY__DATABASE=metrilark
METRILARK_DEV_CLICKHOUSE_MAINT_PASSWORD=$ch_maint_password
METRILARK__CLICKHOUSE_MAINT__PASSWORD=$ch_maint_password
METRILARK__CLICKHOUSE_MAINT__URL=http://127.0.0.1:28123
METRILARK__CLICKHOUSE_MAINT__USER=maint
METRILARK__CLICKHOUSE_MAINT__DATABASE=metrilark
METRILARK_DEV_CLICKHOUSE_REPROCESS_PASSWORD=$(hex 16)
METRILARK_DEV_CLICKHOUSE_BACKUP_PASSWORD=$(hex 16)
# 3-13: do NOT export METRILARK__OPERATOR_DB__* / METRILARK__CLICKHOUSE_REPROCESS__*
# here — Settings deny_unknown_fields. Operator CLI reads only those sections
# (no CONTROL_DB / DEV fallback); CLI tests pass them via Command::env.
# Compose still needs METRILARK_DEV_CLICKHOUSE_REPROCESS_PASSWORD for users.xml.
METRILARK__CLICKHOUSE__URL=http://127.0.0.1:28123
METRILARK_DEV_CLICKHOUSE_PORT=28123
METRILARK_DEV_SMTP_PORT=21025
METRILARK_DEV_MAILPIT_UI_PORT=28025
METRILARK_DEV_S3_PORT=23900
METRILARK_DEV_HTTPS_PORT=28443
METRILARK_DEV_HTTP_PORT=28088
METRILARK_DEV_GARAGE_RPC_SECRET=$(hex 32)
METRILARK_DEV_GARAGE_ADMIN_TOKEN=$(hex 32)
METRILARK_DEV_S3_ACCESS_KEY_ID=GK$(hex 12)
METRILARK_DEV_S3_SECRET_KEY=$(hex 32)
METRILARK_DEV_S3_BUCKETS="exports backups evidence pgbr-repo1 pgbr-repo2"
METRILARK_API_UPSTREAM=host.docker.internal:28080
METRILARK_API_OPS_PORT=29180
METRILARK_INGEST_UPSTREAMS="host.docker.internal:28081 host.docker.internal:28082"
METRILARK_INGEST_OPS_PORT=29181
METRILARK_WEB_UPSTREAM=host.docker.internal:23000
CI_HTTPS_PORT=28443
CI_HTTP_PORT=28088
CI_API_PORT=28080
CI_API_OPS_PORT=29180
CI_INGEST_PORT=28081
CI_INGEST_OPS_PORT=29181
CI_INGEST_PORT_B=28082
CI_INGEST_OPS_PORT_B=29182
EOF
  )
}

load_ci_env() {
  [[ -f "$CI_ENV_FILE" ]] || write_ci_env
  set -a
  # shellcheck disable=SC1090
  source "$CI_ENV_FILE"
  set +a
  # Caddy in a container reaches processes on the host through
  # host.docker.internal. Docker Desktop maps it to the host's loopback; on
  # Linux it is the bridge gateway, so the processes must listen beyond
  # loopback. Only on a throwaway CI runner (CI=true); see step_caddy.
  if is_linux && [[ "${CI:-}" == true ]]; then export CI_BIND=0.0.0.0; else export CI_BIND=127.0.0.1; fi
  export CI_BIN_DIR="$ROOT/target/debug"
}

compose() { docker compose --env-file "$CI_ENV_FILE" -f "$ROOT/docker-compose.dev.yml" "$@"; }

# Steps run in subshells, so "already started" is a file, not a variable.
ensure_services() {
  load_ci_env
  [[ -f "$CI_SERVICES_FLAG" ]] && return 0
  echo "starting services in compose project $CI_PROJECT"
  compose --profile journal down -v --remove-orphans >/dev/null 2>&1 || true
  compose up -d --wait --quiet-pull >/dev/null
  "$ROOT/scripts/dev/garage-init.sh"
  # journal-pg lives in the `journal` profile behind one-shot migrate and init
  # services, so a plain `up` no longer starts it: bring it up in order, as E8 does.
  python3 -I "$ROOT/scripts/ci/journal_e8.py" --services
  touch "$CI_SERVICES_FLAG"
}

# The local staging stand (4-14) never shares the Docker VM with this run's
# services: stop them; the next step that needs them starts them again.
release_ci_services() {
  if [[ -f "$CI_ENV_FILE" ]]; then
    load_ci_env
    echo "stopping compose project $CI_PROJECT before the local staging stand"
    compose --profile journal down -v --remove-orphans >/dev/null 2>&1 || true
  fi
  rm -f "$CI_SERVICES_FLAG"
}

ci_cleanup() {
  # A run that lost the lock owns nothing: the services belong to the winner.
  ((CI_LOCK_HELD)) || return 0
  if [[ ! -f "$CI_ENV_FILE" ]]; then release_lock; return 0; fi
  if ((KEEP_SERVICES)); then
    echo "services kept: COMPOSE_PROJECT_NAME=$CI_PROJECT, env in $CI_ENV_FILE"
    release_lock
    return 0
  fi
  load_ci_env
  compose --profile journal down -v --remove-orphans >/dev/null 2>&1 || true
  rm -f "$CI_ENV_FILE" "$CI_SERVICES_FLAG"
  release_lock
}

# Python 3 venv with the pinned packages of scripts/ci/requirements.txt,
# rebuilt when that file changes.
ensure_venv() {
  local stamp="$CI_VENV/.requirements.sha256" want
  want="$(python3 -I -c 'import hashlib, sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' "$ROOT/scripts/ci/requirements.txt")"
  if [[ ! -x "$CI_VENV/bin/python" || "$(cat "$stamp" 2>/dev/null)" != "$want" ]]; then
    rm -rf "$CI_VENV"
    python3 -m venv "$CI_VENV"
    "$CI_VENV/bin/pip" install --quiet --disable-pip-version-check --no-deps \
      --only-binary :all: -r "$ROOT/scripts/ci/requirements.txt"
    echo "$want" > "$stamp"
  fi
}

py() { "$CI_VENV/bin/python" -I "$@"; }

require_tool_version() {
  # $1 command, $2 expected version
  local have
  have="$($1 --version 2>/dev/null | head -1 || true)"
  if [[ "$have" != *"$2"* ]]; then
    echo "need $1 $2, have '${have:-nothing}'. Install: scripts/ci/install-tools.sh" >&2
    return 1
  fi
}
