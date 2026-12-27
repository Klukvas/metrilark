#!/usr/bin/env bash
# Release of the single host, run as root on the host through the deploy gate
# (stage 6, docs/plans/stage-6/single-host.md п. 6, п. 7):
#
#   host-deploy.sh [--restart-control-plane] <sha>     deploy the uploaded release <sha>
#   host-deploy.sh --rollback <sha>                    back to the kept release <sha>
#   host-deploy.sh --dry-run [--rollback] <sha>        print the ordered plan, change nothing
#
# It runs from /var/lib/metrilark/releases/<sha>/scripts/deploy/ (the bundle of
# scripts/deploy/bundle.sh keeps the repository layout), with its steps in
# host-deploy.d/{common,preflight,prepare,journal,rollout}.sh beside it and the
# render scan in placeholder-scan.sh. The same script does
# the first run on an empty host and every later run: each step finds what is
# done from the system's own state (PG_VERSION, journal_meta, the cursor row,
# pg_stat_replication, the repo2 marker, file contents) and repeats safely.
#
# Plan (step names of scripts/release.sh where they mean the same, so CI step
# release-order compares the rollout with docs/operations «Выкат:»):
#   preflight -> pull -> secrets -> install -> backup -> data -> migrate ->
#   migrate-clickhouse -> worker -> api -> ingest -> web -> caddy ->
#   tracker-alias -> record
# Rollback: preflight -> restore -> tracker-alias -> caddy -> web -> ingest ->
#   api -> worker -> record; never data or a migration, the schema stays.
#
# stdout carries only `step <name>: <what>` before each step and one closing
# `result: ok release=<sha>` or `result: failed step=<name> exit=<code>`;
# notes and errors go to stderr. No secret is ever printed or passed on a
# command line: values travel in pipes to stdin and live in 0600 root files.
#
# Exit: 0 ok; 1 wrong call; 2 refused with nothing changed (preflight, or a
# refusal in pull or secrets: /opt/metrilark, the containers and the data are
# untouched; pull may have added images, secrets missing generated values that
# nothing uses yet); 3 failed or refused from step install
# on, before the applications were restarted (the schema may have grown, the
# running applications stay compatible);
# 4 an application step failed and the automatic rollback to the previous
# release passed; 5 that rollback failed, the record failed, or a requested
# rollback failed: a human is needed; 75 another deploy holds the lock
# (nothing changed, never queued).
#
# The environment is not read, except PATH and, with --dry-run only,
# METRILARK_DEPLOY_DRY_ROOT: a directory standing for `/` whose state the
# plan's wording reflects (tests and CI step release-order). A dry run runs no
# docker, network or write.
# shellcheck source-path=SCRIPTDIR
set -euo pipefail
umask 077

BUNDLE="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
PROJECT=metrilark
RELEASES=/var/lib/metrilark/releases
RELEASE_LOG=/var/lib/metrilark/releases.log
DEPLOY_DIR=/opt/metrilark
STORE=/etc/metrilark/store
SECRETS=/etc/metrilark/secrets
GATE_FILES=(/etc/metrilark/node-environment /etc/metrilark/recovery.json /etc/metrilark/recovery-compare.json)
LOCK=/run/metrilark-deploy.lock
ESCROW_PIN=/etc/metrilark/escrow-recipient
PROFILES_FILE=/etc/metrilark/compose-profiles
PROFILE=single
CONTROL_PG_DIR=/srv/control-pg
CONTROL_PG_PGDATA=/var/lib/postgresql/data
JOURNAL_ROOT=/srv/journal
TRACKER_DIR=/srv/tracker
CADDY_DIR=/srv/caddy
TRACKER_ALIAS_RECORD=/var/lib/metrilark/tracker-alias
REPO2_MARKER=/var/lib/metrilark/backups/pgbackrest-detached
REPO2_REASON="single host: repo2 not provisioned"
ACTOR_BIN=/usr/local/lib/metrilark/bin
ACTOR_CONFIG_ROOT=/etc/metrilark
KEEP_RELEASES=3
MIN_FREE_GIB=10
# Memory left to the system beside the release's memory budget: the budget already
# leaves 3-4 GiB of the nominal size for the kernel, dockerd and the page cache, and
# a server shows 0.4-1.5 GiB less than its nominal size (a 16 GB one 15.2-15.6 GiB, a
# 32 GB one 30.5-31.3 GiB); 2 GiB keeps small (13,312 MiB) on 16 GB and full
# (28,672 MiB) on 32 GB, and refuses full on 16 GB and small on 8 GB (п. 16).
MEMORY_RESERVE_MIB=2048
CONTROL_PG_UID=999
APP_UID=65532
CONTROL_DATABASE=metrilark
CLICKHOUSE_DATABASE=metrilark
STANDBY_SLOT=journal_standby
APP_SERVICES='^(api|ingest|worker|salt-rotator|web)$'
GUARDS='^journal-guard-[ab]$'
EDGE='^caddy$'
STANDBY='^journal-pg-b$'
CONFIG_HASH_LABEL=org.metrilark.config-hash
COMPOSE_HASH_LABEL=com.docker.compose.config-hash
COMPOSE_HASH='^[0-9a-f]{64}$'
RUNNING_IDENTITY="{{.Config.Image}}|{{.Image}}|{{index .Config.Labels \"$CONFIG_HASH_LABEL\"}}"
BACKUP_STATE="systemctl is-active metrilark-backup-pg.service || true; pgrep -fc '[b]ackup/pg_backup[.]sh' || true"
# Ops ports published on 127.0.0.1 (single-host.md п. 3), their gates: tries, seconds apart.
WORKER_OPS_PORT=9103
API_OPS_PORT=9101
INGEST_OPS_PORT=9102
READY_TRIES=45
READY_INTERVAL_S=2
WEB_PORT=3000
WEB_PROBE_PATH=/login
WEB_READY_TRIES=30
EDGE_GATE_TRIES=30
EDGE_GATE_ISSUE_TRIES=300
# A failed edge check shows the end of Caddy's log: lines read, lines printed.
CADDY_LOG_SCAN=400
CADDY_LOG_LINES=40
STANDBY_TRIES=60
# pgbackrest exits 50 while another of its processes holds the stanza's lock.
PGBACKREST_LOCKED=50
STANZA_TRIES=30
# pgbackrest exits 82 when a WAL segment did not reach the archive in archive-timeout.
PGBACKREST_ARCHIVE_TIMEOUT=82
# Exit codes (п. 6) and the internal code of a refusal inside a step.
EXIT_USAGE=1
EXIT_REFUSED=2
EXIT_BEFORE_APPS=3
EXIT_ROLLED_BACK=4
EXIT_HUMAN=5
REFUSAL=77
# Steps whose failure triggers the automatic rollback (applications restarted).
APP_STEPS=' worker api ingest web caddy tracker-alias '
SHA_PATTERN='^[0-9a-f]{40}$'
# Steps whose refusal leaves the host as it was (exit 2): the running
# containers, /opt/metrilark and the data are untouched until step install.
UNCHANGED_STEPS=' preflight pull secrets '
STATE_DIR=/var/lib/metrilark/state
# The release the host runs, written only by step record after every check
# passed; the gate's `status` prints it as current=.
CURRENT_FILE=/var/lib/metrilark/state/current
EXIT_BUSY=75
# initdb's encoding and locale, stated: the postgres image's own entrypoint uses
# the same (ENV LANG en_US.utf8 of the Debian image) on the two-node design.
INITDB_ENCODING=UTF8
INITDB_LOCALE=en_US.utf8

DRY_RUN=0
ROLLBACK=0
RESTART_CONTROL_PLANE=0
SHA=""
HOST_ROOT=""
RELEASE_DIR=""
NODE_DIR=""
FAILED_STEP=""
IN_AUTO_ROLLBACK=0

# The steps live in host-deploy.d/, sourced from this file's own directory
# (pwd -P), never through PATH or the working directory.
HOST_DEPLOY_PARTS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)/host-deploy.d"
# shellcheck source=host-deploy.d/common.sh
source "$HOST_DEPLOY_PARTS/common.sh"
# shellcheck source=host-deploy.d/preflight.sh
source "$HOST_DEPLOY_PARTS/preflight.sh"
# shellcheck source=host-deploy.d/prepare.sh
source "$HOST_DEPLOY_PARTS/prepare.sh"
# shellcheck source=host-deploy.d/journal.sh
source "$HOST_DEPLOY_PARTS/journal.sh"
# shellcheck source=host-deploy.d/rollout.sh
source "$HOST_DEPLOY_PARTS/rollout.sh"

# --- plans and their failures ------------------------------------------------

failure_exit() {
  # $1 step, $2 its status: the script's exit code (п. 6); "rollback" when the
  # automatic rollback must run.
  local name="$1" status="$2"
  if ((IN_AUTO_ROLLBACK)); then
    # The new release's applications are already partly restarted: whatever fails now needs a person.
    echo "$EXIT_HUMAN"
  elif ((ROLLBACK)); then
    if [[ "$name" == preflight ]]; then echo "$EXIT_REFUSED"; else echo "$EXIT_HUMAN"; fi
  elif [[ "$name" == preflight ]] || { ((status == REFUSAL)) && [[ "$UNCHANGED_STEPS" == *" $name "* ]]; }; then
    # 2 promises "nothing changed": only before step install switches /opt/metrilark.
    echo "$EXIT_REFUSED"
  elif [[ "$APP_STEPS" == *" $name "* ]]; then
    echo rollback
  elif [[ "$name" == record ]]; then
    echo "$EXIT_HUMAN"
  else
    echo "$EXIT_BEFORE_APPS"
  fi
}

finish() {
  # $1 exit code, $2 failed step (empty on success), $3 the step of the
  # automatic rollback that failed too, if any.
  if (($1 == 0)); then
    echo "result: ok release=$SHA"
  elif [[ -n "${3:-}" ]]; then
    echo "result: failed step=$2 exit=$1 rollback-step=$3"
  else
    echo "result: failed step=$2 exit=$1"
  fi
  exit "$1"
}

step() {
  # $1 name, $2 what it does, $3 the function that does it (in a subshell with
  # errexit; its stdout goes to stderr so stdout keeps only step lines).
  local name="$1" what="$2" function="$3" status=0 outcome
  echo "step $name: $what"
  ((DRY_RUN == 0)) || return 0
  set +e
  (set -e; "$function") >&2
  status=$?
  set -e
  ((status != 0)) || return 0
  outcome="$(failure_exit "$name" "$status")"
  if [[ "$outcome" == rollback ]]; then
    auto_rollback "$name"
  fi
  if [[ -n "$FAILED_STEP" ]]; then
    finish "$outcome" "$FAILED_STEP" "$name"
  fi
  finish "$outcome" "$name"
}

auto_rollback() {
  # $1 the failed step: once, to the previous release, by the rollback plan.
  local failed="$1" previous
  FAILED_STEP="$failed"
  previous="$(previous_release "$SHA")" || { note "$failed failed and no earlier release is kept: nothing to go back to"; finish "$EXIT_HUMAN" "$failed"; }
  note "$failed failed: going back to release $previous automatically"
  IN_AUTO_ROLLBACK=1
  SHA="$previous"
  RELEASE_DIR="$RELEASES/$previous"
  NODE_DIR="$RELEASE_DIR/single"
  rollback_plan
  SHA="$previous"
  finish "$EXIT_ROLLED_BACK" "$failed"
}

release_plan() {
  local control="refused unless --restart-control-plane (then refused while a pgBackRest copy runs)"
  ((RESTART_CONTROL_PLANE == 0)) || control="accepted by --restart-control-plane, refused while a pgBackRest copy runs"
  step preflight "release $SHA in $RELEASES/$SHA matches the sha256 of every file in its release.json and is complete; no PENDING, .invalid or registry placeholder in the render; compose-profiles=$PROFILE; escrow pin; every issued secret present; SDK version = app.sdk_releases = sdk_release.sql; >= $MIN_FREE_GIB GiB free; the server's MemTotal >= the release's memory budget (release.json) + $MEMORY_RESERVE_MIB MiB; ClickHouse image guard" preflight
  step pull "docker pull of each images.lock entry by digest, tagged as compose.json names it, image IDs compared; the render's other pinned images; control-pg guard: a recreate is $control, a PostgreSQL major change refused" pull
  step secrets "$(secrets_text)" secrets
  step install "$DEPLOY_DIR -> $RELEASES/$SHA/single (link, by rename); actor binaries -> $ACTOR_BIN; host/apply.sh through $DEPLOY_DIR" install_release
  step backup "$(backup_text)" backup
  step data "$(data_text)" data_services
  step migrate "$(migrate_text)" migrate
  step migrate-clickhouse "metrilark migrate-clickhouse in ClickHouse's network namespace" migrate_clickhouse
  step worker "worker and salt-rotator, then /readyz 200 on 127.0.0.1:$WORKER_OPS_PORT ($READY_TRIES tries, $READY_INTERVAL_S s apart)" worker
  step api "api, then /readyz 200 on 127.0.0.1:$API_OPS_PORT ($READY_TRIES tries)" api
  step ingest "ingest, then /readyz 200 on 127.0.0.1:$INGEST_OPS_PORT ($READY_TRIES tries) and, once Caddy runs with a certificate, POST /v1/events over HTTPS -> 4xx" ingest
  step web "Next.js, then a page answer under 500 on $WEB_PROBE_PATH inside its container ($WEB_READY_TRIES tries)" web
  step caddy "Caddy up --no-deps, then POST /v1/events over HTTPS -> an ingest's 4xx ($EDGE_GATE_TRIES tries; $EDGE_GATE_ISSUE_TRIES while no certificate exists)" caddy
  step tracker-alias "/js/v<version>/script.js published once from the bundle, then /js/script.js" tracker_publish
  step record "$RELEASE_LOG and $CURRENT_FILE (current=, only now); releases beyond the last $KEEP_RELEASES removed with their images, content-tagged images no kept release names, dangling images" record
}

rollback_plan() {
  step preflight "release $SHA kept in $RELEASES/$SHA matches its release.json and is complete; compose-profiles=$PROFILE" rollback_preflight
  step restore "$DEPLOY_DIR -> $RELEASES/$SHA/single; its actor binaries; host/apply.sh; control-pg is not recreated, no migration runs" restore
  step tracker-alias "/js/script.js back to the version of release $SHA" tracker_back
  step caddy "Caddy up --no-deps on release $SHA's service, then POST /v1/events over HTTPS -> 4xx" caddy
  step web "Next.js of release $SHA, then the page answer under 500" web
  step ingest "ingest of release $SHA, then /readyz 200 and the routed check" ingest
  step api "api of release $SHA, then /readyz 200" api
  step worker "salt-rotator and worker of release $SHA, then /readyz 200" worker_back
  step record "$RELEASE_LOG gets $SHA, $CURRENT_FILE names it again; releases beyond the last $KEEP_RELEASES removed" record
}

secrets_text() {
  if [[ -s "$(at "$STORE/generated.env")" ]]; then
    echo "host_secrets.py generate adds only missing values to $STORE/generated.env; host/single-escrow.sh (dedupes, fail-closed -> exit 2); release_secrets.py tar --node single -> $SECRETS"
  else
    echo "host_secrets.py generate makes every generated secret in $STORE/generated.env (0600); host/single-escrow.sh uploads it encrypted before any data exists (fail-closed -> exit 2); release_secrets.py tar --node single -> $SECRETS"
  fi
}

backup_text() {
  if control_pg_initialised; then
    echo "host/backup.sh pg into repo1 before any migration (skipped only while repo2's detach marker or the stanza does not exist yet, or no migration has ever succeeded); a failure stops the release (exit 3)"
  else
    echo "skipped: control-pg has no PG_VERSION (first run, no data)"
  fi
}

data_text() {
  local text="compose hash method check (throwaway project); control-pg guard on Compose's hash; ClickHouse's service unchanged; "
  if control_pg_initialised; then
    text+="PGDATA kept (PG_VERSION); "
  else
    text+="initdb of control-pg and journal-pg-a (same image, service uid, --pwfile from stdin); "
  fi
  text+="up --wait --no-deps of the data services"
  standby_initialised && text+=" with journal-pg-b"
  text+="; the databases of control-pg and the journal, created when absent"
  if [[ -f "$(at "$REPO2_MARKER")" ]]; then
    text+="; repo2 stays detached (marker); pgBackRest stanza-create and check"
  else
    text+="; host/backup.sh repo-detach 2, then pgBackRest stanza-create and check"
  fi
  echo "$text"
}

migrate_text() {
  local text="metrilark migrate, metrilark migrate-journal (expand only), login passwords of both clusters; "
  if journal_recorded; then
    text+="journal origin kept (journal_meta active); ledger_cursor kept if its row exists; "
  else
    text+="journal-init of slot A; ledger_cursor_bootstrap from its receipt; "
  fi
  text+="sdk_release rows; actor configs of slot_a and slot_b when changed; "
  if standby_initialised; then
    text+="slot B: slot $STANDBY_SLOT checked (lost -> wiped and copied again), streaming awaited; "
  else
    text+="slot B: slot $STANDBY_SLOT, pg_basebackup -S, conninfo without password, streaming awaited, then the first synchronous mode; "
  fi
  echo "${text}journal-guard-a and journal-guard-b"
}

# --- entry -------------------------------------------------------------------

usage() {
  echo "usage: host-deploy.sh [--restart-control-plane] <sha> | --rollback <sha> | --dry-run [--rollback] <sha>" >&2
  exit "$EXIT_USAGE"
}

parse_arguments() {
  local argument
  for argument in "$@"; do
    case "$argument" in
      --dry-run) DRY_RUN=1 ;;
      --rollback) ROLLBACK=1 ;;
      --restart-control-plane) RESTART_CONTROL_PLANE=1 ;;
      -*) usage ;;
      *) [[ -z "$SHA" ]] || usage; SHA="$argument" ;;
    esac
  done
  [[ "$SHA" =~ $SHA_PATTERN ]] || usage
  ((ROLLBACK == 0 || RESTART_CONTROL_PLANE == 0)) || usage
}

main() {
  parse_arguments "$@"
  if ((DRY_RUN)); then
    HOST_ROOT="${METRILARK_DEPLOY_DRY_ROOT:-}"
  fi
  RELEASE_DIR="$BUNDLE"
  ((ROLLBACK == 0 || DRY_RUN)) || RELEASE_DIR="$RELEASES/$SHA"
  NODE_DIR="$RELEASE_DIR/single"
  gate_files_absent || finish "$EXIT_REFUSED" preflight
  if ((DRY_RUN == 0)); then
    [[ $EUID -eq 0 ]] || { note "refused: run as root through the deploy gate"; finish "$EXIT_REFUSED" preflight; }
    # Busy: nothing changed, nothing queued; the caller may ask again.
    take_lock || finish "$EXIT_BUSY" preflight
    # Nothing below reads the caller's stdin (docker exec -i would take it).
    exec </dev/null
    install -d -m 0755 "$STATE_DIR"
  fi
  if ((ROLLBACK)); then rollback_plan; else release_plan; fi
  finish 0 ""
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
