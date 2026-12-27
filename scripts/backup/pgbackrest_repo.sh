#!/usr/bin/env bash
# Takes one pgBackRest repository out of WAL archiving and puts it back (5-03;
# ADR-0008 п. 4, поправка 2026-12-21).
#
#   pgbackrest_repo.sh detach <1|2> <reason>   probe the other repository, mark, drop repoN-* lines, wait for the queue
#   pgbackrest_repo.sh attach <1|2> [--stanza-upgrade]
#                                              put the lines back, `check`, unmark (or undo)
#   pgbackrest_repo.sh reapply <rendered>      install a freshly rendered config; a detached repository stays out
#   pgbackrest_repo.sh idle                    fail if a detach, attach or reapply holds the lock now (release pre-flight)
#   pgbackrest_repo.sh detached                "<repo> <since>" of the marker, nothing when none is detached
#   pgbackrest_repo.sh without <1|2> <file>    the config without that repository's lines, on stdout
#
# Why: pgBackRest 2.60 archive-push stops after the first error of any
# repository, so a hanging repository stops WAL to the other one as well
# (docs/reviews/5-03-repo2-stall.md). archive-push reads its config on every
# call: without the repoN-* lines the queue drains to the remaining repository
# with no PostgreSQL reload or restart (lab run R2). The keys in
# conf.d/secrets.conf may stay; pgBackRest ignores repoN keys of a repository
# it does not define (R2 for the S3 keys; the adr0008 lab also has the cipher
# passwords there).
#
# The same script runs on main (infra/hosts/backup.sh, config on the host,
# PostgreSQL in control-pg) and in the adr0008 lab (all in one container).
# Environment:
#   CONF          the effective pgbackrest.conf (required). On main
#                 /etc/metrilark/pgbackrest/pgbackrest.conf: control-pg mounts
#                 that DIRECTORY, so a rename in it reaches the container.
#   LIVE_CONF     the same file as PG_EXEC sees it (default /etc/pgbackrest/pgbackrest.conf)
#   STATE_DIR     where the marker, the full config and the lock are kept (required)
#   PG_EXEC       prefix that runs pgbackrest and psql (empty: here)
#   STANZA        default metrilark
#   DATABASE      psql database for the archiver state (default metrilark)
#   BY            who detaches (default: the user)
#   PROBE_SECONDS, CHECK_SECONDS, DRAIN_SECONDS, LOCK_SECONDS
#                 bounds of the calls (60, 300, 300, 30)
#
# Every write of CONF is a temp file in its directory, fsynced, then renamed:
# a reader sees the old file or the new one, never a part. The full config
# (FULL) is the authority while a repository is detached: a truncated or empty
# CONF is rebuilt from it. FULL never takes content without the repository the
# marker names. Prints no keys: CONF holds none (infra-policy rule pg-archive),
# and pgBackRest's own message of a failed probe is filtered (tool_error).
set -euo pipefail

: "${CONF:?CONF names the effective pgbackrest.conf}"
: "${STATE_DIR:?STATE_DIR names where the marker is kept}"
LIVE_CONF="${LIVE_CONF:-/etc/pgbackrest/pgbackrest.conf}"
STANZA="${STANZA:-metrilark}"
DATABASE="${DATABASE:-metrilark}"
PROBE_SECONDS="${PROBE_SECONDS:-60}"
CHECK_SECONDS="${CHECK_SECONDS:-300}"
DRAIN_SECONDS="${DRAIN_SECONDS:-300}"
LOCK_SECONDS="${LOCK_SECONDS:-30}"
MARKER="$STATE_DIR/pgbackrest-detached"
FULL="$STATE_DIR/pgbackrest.conf.full"
LOCK="$STATE_DIR/pgbackrest-repo.lock"
POLL_SECONDS=5
# How much of a failed probe's own message is shown.
ERROR_LINES=40
ERROR_WIDTH=1000
CHANGED=""

fail() { echo "pgbackrest_repo: $*" >&2; exit 1; }
say() { echo "pgbackrest_repo: $*"; }

[[ "$STANZA" =~ ^[a-z][a-z0-9-]*$ ]] || fail "bad stanza"
[[ "$DATABASE" =~ ^[a-z][a-z0-9_]*$ ]] || fail "bad database"
for bound in "$PROBE_SECONDS" "$CHECK_SECONDS" "$DRAIN_SECONDS" "$LOCK_SECONDS"; do
  [[ "$bound" =~ ^[1-9][0-9]*$ ]] || fail "bounds are whole seconds"
done

# PG_EXEC is a command prefix: word splitting is the point.
# shellcheck disable=SC2086
on_pg() { ${PG_EXEC:-} "$@"; }

repo_number() {
  [[ "${1:-}" =~ ^[12]$ ]] || fail "repository is 1 or 2, not '${1:-}'"
}

other() { echo $((3 - $1)); }

defines() {
  # $1 repository, $2 file: does the file define it?
  [[ -f "$2" ]] && grep -q "^repo$1-type=" "$2"
}

complete() {
  # $1 file: both repositories and the stanza section, as a release renders it.
  defines 1 "$1" && defines 2 "$1" && grep -qxF "[$STANZA]" "$1"
}

without() {
  # $1 repository, $2 file: the file without that repository's options. The
  # other repository and the stanza section must remain.
  local stripped
  stripped="$(sed "/^repo$1-/d" "$2")"
  grep -q "^repo$(other "$1")-type=" <<<"$stripped" || fail "without repo$1, $2 names no repository"
  grep -qxF "[$STANZA]" <<<"$stripped" || fail "$2 has no [$STANZA] section"
  printf '%s\n' "$stripped"
}

install_file() {
  # $1 source, $2 target: unless equal, a temp file in the target's directory,
  # fsynced, renamed over it. Sets CHANGED when it wrote.
  local target="$2" temp
  CHANGED=""
  cmp -s "$1" "$target" 2>/dev/null && return 0
  temp="$(mktemp "$(dirname "$target")/.$(basename "$target").XXXXXX")"
  cat "$1" >"$temp" || { rm -f "$temp"; fail "could not write $target"; }
  chmod 0644 "$temp"
  # GNU sync fsyncs the named file, then the directory after the rename.
  sync "$temp" 2>/dev/null || true
  mv -f "$temp" "$target"
  sync "$(dirname "$target")" 2>/dev/null || true
  CHANGED=1
}

save_full() {
  # $1 file with every repository, $2 the repository the marker names (or
  # will): FULL never loses a repository a later attach must put back.
  complete "$1" || fail "$1 is not a complete config (both repositories and [$STANZA]): it cannot become $FULL"
  defines "$2" "$1" || fail "$1 lacks repo$2: refusing to save it as $FULL"
  local temp
  temp="$(mktemp "$STATE_DIR/.full.XXXXXX")"
  cat "$1" >"$temp"
  chmod 0600 "$temp"
  mv -f "$temp" "$FULL"
}

marker_field() {
  [[ -f "$MARKER" ]] || return 0
  sed -n "s/^$1=//p" "$MARKER"
}

detached_repo() { marker_field repo; }

write_marker() {
  local temp
  temp="$(mktemp "$STATE_DIR/.marker.XXXXXX")"
  printf '%s\n' "$@" >"$temp"
  chmod 0600 "$temp"
  mv -f "$temp" "$MARKER"
}

need() {
  # $1 tool, $2 what it is for: a missing tool is named, never mistaken for
  # something else (an empty reason, another lock holder).
  command -v "$1" >/dev/null 2>&1 || fail "$1 is not installed on this host; it is needed $2 (install util-linux / libc-bin)"
}

take_lock() {
  # Two operators, or a release racing a detach, must not interleave: one
  # could save the stripped file as FULL. Released before the queue wait.
  need flock "for the lock at $LOCK"
  exec 9>>"$LOCK"
  flock -w "$LOCK_SECONDS" 9 \
    || fail "another repo-detach, repo-attach or release holds $LOCK (waited ${LOCK_SECONDS} s); try again when it is done"
}

drop_lock() { exec 9>&-; }

live_defines() {
  # Does the file control-pg reads define the repository? 1 or 0.
  local count
  count="$(on_pg grep -c "^repo$1-type=" "$LIVE_CONF" || true)"
  [[ "$count" =~ ^[0-9]+$ ]] || fail "cannot read $LIVE_CONF where PostgreSQL runs"
  echo "$count"
}

expect_live() {
  # $1 repository, $2 1 (defined) or 0 (not)
  [[ "$(live_defines "$1")" == "$2" ]] && return 0
  fail "PostgreSQL's side reads a $LIVE_CONF that is not $CONF: control-pg does not mount the directory of $CONF (deploy/main.yml). Escalate to the owner; recreating control-pg restarts the primary and is the owner's decision"
}

stripped_from_full() {
  # $1 repository: CONF becomes FULL without it, rebuilt when CONF is empty,
  # truncated or was rendered with it again. CHANGED says whether it wrote.
  complete "$FULL" || fail "no complete saved config at $FULL: cannot rebuild $CONF without repo$1; run host/apply.sh (it renders and installs the config)"
  local content source
  content="$(without "$1" "$FULL")" || exit 1
  source="$(mktemp "$STATE_DIR/.stripped.XXXXXX")"
  printf '%s\n' "$content" >"$source"
  install_file "$source" "$CONF"
  rm -f "$source"
}

archiver_state() {
  # "<waiting .ready files> <last archived segment>"
  local state
  state="$(on_pg psql -X -At -v ON_ERROR_STOP=1 -d "$DATABASE" -c \
    "SELECT (SELECT count(*) FROM pg_ls_archive_statusdir() WHERE name ~ '[.]ready\$') || ' ' || coalesce(last_archived_wal, '-') FROM pg_stat_archiver")" \
    || return 1
  [[ "$state" =~ ^[0-9]+\ [-0-9A-Za-z.]+$ ]] || return 1
  echo "$state"
}

wait_for_queue() {
  # Bounded: PostgreSQL retries a failed segment after its 60 s back-off.
  local start state waiting=-1 deadline
  start="$(archiver_state)" || fail "PostgreSQL's archiver state is unreadable"
  say "archive queue before: ${start% *} waiting, last archived ${start#* }"
  deadline=$((SECONDS + DRAIN_SECONDS))
  while ((SECONDS < deadline)); do
    state="$(archiver_state)" || fail "PostgreSQL's archiver state is unreadable"
    waiting="${state% *}"
    ((waiting == 0)) && break
    sleep "$POLL_SECONDS"
  done
  state="$(archiver_state)" || fail "PostgreSQL's archiver state is unreadable"
  [[ "${state% *}" == 0 ]] || fail "repo$1 alone is configured now, but the archive queue did NOT drain within ${DRAIN_SECONDS} s:" \
    "${state% *} waiting, last archived ${state#* }. repo$1 may be failing too: escalate; see" \
    "pgbackrest_repo_archive_lag_seconds and the async log in control-pg"
  say "archive queue drained to repo$1 within ${DRAIN_SECONDS} s: last archived ${state#* }"
}

no_stanza_yet() {
  # $1 the listing of archive/$STANZA in the remaining repository. True only on a
  # first install: archive-push needs archive.info there, and PostgreSQL has
  # never archived a segment. Until stanza-create no queue can drain.
  grep -qx 'archive.info' <<<"$1" && return 1
  local state
  state="$(archiver_state)" || fail "PostgreSQL's archiver state is unreadable"
  [[ "${state#* }" == - ]]
}

secret_values() {
  # The keys and cipher passwords pgBackRest is configured with, one a line, as
  # PostgreSQL's side reads them. Only for matching: never printed.
  # The script runs where PostgreSQL does, so $1 and $2 are its own.
  # shellcheck disable=SC2016
  on_pg sh -c 'for file in "$1" "$2"/conf.d/*.conf; do [ ! -e "$file" ] || cat "$file" || exit 1; done' \
    sh "$LIVE_CONF" "$(dirname "$LIVE_CONF")" \
    | sed -nE 's/^repo[0-9]+-(s3-key|s3-key-secret|cipher-pass)=//p'
}

tool_error() {
  # $1 what pgBackRest printed: to stderr, bounded, without any line that holds
  # a key or password (the deploy log is public). pgBackRest redacts its request
  # headers, but a provider's answer may name the key. Unreadable keys: nothing
  # is shown, as it cannot be checked.
  local secrets value line shown=0
  local -a values=()
  if ! secrets="$(secret_values 2>/dev/null)" || [[ -z "$secrets" ]]; then
    echo "pgbackrest_repo: pgBackRest's message is withheld: the configured keys cannot be read, so it cannot be checked for them" >&2
    return 0
  fi
  while IFS= read -r value; do values+=("$value"); done <<<"$secrets"
  while IFS= read -r line && ((shown < ERROR_LINES)); do
    for value in "${values[@]}"; do
      [[ "$line" != *"$value"* ]] || line="(line withheld: it holds a configured secret)"
    done
    printf 'pgbackrest_repo: | %s\n' "${line:0:ERROR_WIDTH}" >&2
    shown=$((shown + 1))
  done <<<"$1"
}

reason_text() {
  # One line for the marker: control characters go (a newline would forge a
  # field), UTF-8 stays; at most 400 bytes, cut on a whole character.
  # iconv is checked before (need): without it the cut could split a character.
  printf '%s' "$*" | tr -d '\000-\037\177' | head -c 400 | { iconv -c -f UTF-8 -t UTF-8 2>/dev/null || true; }
}

detach() {
  repo_number "${1:-}"
  local repo="$1" keep reason current
  keep="$(other "$repo")"
  need iconv "to keep the reason valid UTF-8 in the marker"
  reason="$(reason_text "${*:2}")"
  [[ -n "${reason// /}" ]] || fail "usage: detach <1|2> <reason>: say why, it stays in the marker"
  install -d -m 0700 "$STATE_DIR"
  take_lock
  current="$(detached_repo)"
  if [[ "$current" == "$repo" ]]; then
    # Rerun, or the first run stopped half-way: finish it from what is saved.
    complete "$FULL" || save_full "$CONF" "$repo"
    stripped_from_full "$repo"
    if [[ -n "$CHANGED" ]]; then
      say "repo$repo is detached since $(marker_field since); $CONF was rebuilt without it from $FULL"
    else
      say "repo$repo is already detached since $(marker_field since) ($(marker_field reason)); nothing changed"
    fi
    expect_live "$repo" 0
    return 0
  fi
  [[ -z "$current" ]] || fail "repo$current is detached already: never take out both; attach it first"
  complete "$CONF" || fail "$CONF is not a complete config (both repositories and [$STANZA]): run host/apply.sh before detaching"
  # The other repository must answer: it lists its archive within the bound.
  # That proves it is reachable and readable, not that a write will pass.
  local listing status=0
  listing="$(on_pg timeout "$PROBE_SECONDS" pgbackrest --stanza="$STANZA" --repo="$keep" repo-ls "archive/$STANZA" 2>&1)" || status=$?
  if ((status != 0)); then
    tool_error "$listing"
    fail "repo$keep did not answer within ${PROBE_SECONDS} s (repo-ls of archive/$STANZA, exit $status): refusing to detach repo$repo, it would leave no repository known to answer"
  fi
  say "repo$keep answers (it lists archive/$STANZA)"
  save_full "$CONF" "$repo"
  write_marker "repo=$repo" "since=$(date -u +%s)" "by=$(reason_text "${BY:-$(id -un)}")" "reason=$reason"
  stripped_from_full "$repo"
  expect_live "$repo" 0
  drop_lock
  say "repo$repo detached: archive-push and backups use repo$keep only. The marker is $MARKER"
  if no_stanza_yet "$listing"; then
    say "repo$keep holds no stanza yet and nothing was ever archived: the queue is not waited for, its WAL stays in pg_wal until stanza-create, then check"
    return 0
  fi
  wait_for_queue "$keep"
}

attach() {
  repo_number "${1:-}"
  local repo="$1" upgrade=""
  case "${2:-}" in
    "") ;;
    --stanza-upgrade) upgrade=1 ;;
    *) fail "usage: attach <1|2> [--stanza-upgrade]" ;;
  esac
  install -d -m 0700 "$STATE_DIR"
  take_lock
  case "$(detached_repo)" in
    "$repo") ;;
    "")
      defines "$repo" "$CONF" || fail "repo$repo is not in $CONF and not detached: a release renders it, look before changing anything"
      expect_live "$repo" 1
      say "repo$repo is attached; nothing changed"
      return 0 ;;
    *) fail "repo$(detached_repo) is the detached one, not repo$repo" ;;
  esac
  complete "$FULL" || fail "no complete saved config at $FULL: cannot put repo$repo back; run host/apply.sh, then attach again"
  install_file "$FULL" "$CONF"
  expect_live "$repo" 1
  if [[ -n "$upgrade" ]]; then
    # Not proven on the stand: after a PostgreSQL major upgrade during the
    # detach, repo$repo's stanza still names the old version ([044]/[028]).
    say "repo$repo is back in $CONF; pgbackrest stanza-upgrade (at most ${CHECK_SECONDS} s)"
    if ! on_pg timeout "$CHECK_SECONDS" pgbackrest --stanza="$STANZA" stanza-upgrade; then
      stripped_from_full "$repo"
      expect_live "$repo" 0
      fail "stanza-upgrade failed: repo$repo stays detached (config restored without it)"
    fi
  fi
  say "repo$repo is back in $CONF; pgbackrest check of both repositories (at most ${CHECK_SECONDS} s)"
  if ! on_pg timeout "$CHECK_SECONDS" pgbackrest --stanza="$STANZA" check; then
    stripped_from_full "$repo"
    expect_live "$repo" 0
    fail "check failed: repo$repo stays detached (config restored without it). Error [044]/[028] (database mismatch) after a major upgrade: run attach $repo --stanza-upgrade"
  fi
  rm -f "$MARKER" "$FULL"
  say "repo$repo attached: check passed, the marker is gone"
  say "NEXT, mandatory: a full backup to repo$repo, then verify. repo$repo misses the WAL of the detached time; its older backups restore only to points before the detach, with an explicit --type=time --target:"
  say "  ${PG_EXEC:+$PG_EXEC }pgbackrest --stanza=$STANZA --repo=$repo --type=full backup"
  say "  ${PG_EXEC:+$PG_EXEC }pgbackrest --stanza=$STANZA verify    (every configured repository)"
}

reapply() {
  # $1 the freshly rendered config (both repositories): install it as CONF,
  # without the detached repository if one is.
  local rendered="${1:?reapply <rendered config>}" repo
  complete "$rendered" || fail "$rendered is not a complete config (both repositories and [$STANZA])"
  install -d -m 0700 "$STATE_DIR"
  take_lock
  repo="$(detached_repo)"
  if [[ -z "$repo" ]]; then
    install_file "$rendered" "$CONF"
    return 0
  fi
  repo_number "$repo"
  save_full "$rendered" "$repo"
  stripped_from_full "$repo"
  say "repo$repo stays detached (since $(marker_field since)): installed this release's config without it"
}

idle() {
  # A release's pre-flight, before it swaps the release directory: refuse
  # while a detach, attach or reapply holds the lock, so the release stops
  # before activate rather than in host/apply.sh after it. A check, not a
  # hold: an attach started right after it still makes reapply wait up to
  # LOCK_SECONDS and fail, and re-running apply.sh then finishes the release.
  [[ -e "$LOCK" ]] || return 0
  need flock "for the lock at $LOCK"
  exec 9>>"$LOCK"
  flock -n 9 || fail "a repo-detach, repo-attach or reapply holds $LOCK now (attach runs pgbackrest check for up to ${CHECK_SECONDS} s): release after it is done"
  drop_lock
}

main() {
  case "${1:-}" in
    detach) shift; detach "$@" ;;
    attach) shift; attach "$@" ;;
    reapply) shift; reapply "$@" ;;
    idle) idle ;;
    detached)
      local repo
      repo="$(detached_repo)"
      [[ -z "$repo" ]] || { repo_number "$repo"; echo "$repo $(marker_field since)"; } ;;
    without) repo_number "${2:-}"; without "$2" "${3:?file}" ;;
    *) fail "usage: pgbackrest_repo.sh detach <1|2> <reason> | attach <1|2> [--stanza-upgrade] | reapply <rendered> | idle | detached | without <1|2> <file>" ;;
  esac
}

main "$@"
