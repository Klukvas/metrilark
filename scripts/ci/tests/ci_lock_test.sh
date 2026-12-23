#!/usr/bin/env bash
# Keep lock regressions isolated from any real CI run, including under a sandbox.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
lock_test_tmp="$(mktemp -d "${TMPDIR:-/tmp}/metrilark-ci-lock-test.XXXXXXXX")"
sleep_pid=""
cleanup() {
  if [[ -n "$sleep_pid" ]]; then
    kill "$sleep_pid" 2>/dev/null || true
    wait "$sleep_pid" 2>/dev/null || true
  fi
  rm -rf "$lock_test_tmp"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

# shellcheck source=scripts/ci/lib.sh
source "$ROOT/scripts/ci/lib.sh"
CI_LOCK="$lock_test_tmp/lock"
checks_passed=0

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { checks_passed=$((checks_passed + 1)); echo "PASS: $*"; }
reset_lock() { rm -rf "$CI_LOCK"; mkdir "$CI_LOCK"; }

expect_busy() {
  local label="$1" holder="$2" status=0 output before
  before="$(cat "$CI_LOCK/pid" 2>/dev/null || true)"
  output="$( (acquire_lock) 2>&1)" || status=$?
  [[ "$status" == 1 ]] || fail "$label: expected exit 1, got $status: $output"
  [[ -d "$CI_LOCK" ]] || fail "$label: lock removed"
  [[ "$(cat "$CI_LOCK/pid" 2>/dev/null || true)" == "$before" ]] || fail "$label: pid changed"
  [[ "$output" == *"$holder"* && "$output" == *"$CI_LOCK"* && "$output" == *"rm -rf"* ]] ||
    fail "$label: missing holder, lock path or manual recovery: $output"
  pass "$label"
}

expect_acquired() {
  local label="$1" status=0 output
  output="$( (acquire_lock; [[ "$CI_LOCK_HELD" == 1 ]]) 2>&1)" || status=$?
  [[ "$status" == 0 ]] || fail "$label: expected success, got $status: $output"
  [[ "$(cat "$CI_LOCK/pid")" == "$$" ]] || fail "$label: wrong owner"
  [[ ! -e "$CI_LOCK/pid.tmp" ]] || fail "$label: unpublished pid remains"
  pass "$label"
}

# Deterministic denial coverage even when running as root; also require C locale.
for diagnostic in "Operation not permitted" "Permission denied" "unexpected failure" ""; do
  (
    kill() {
      printf '%s' "${LC_ALL:-}" > "$lock_test_tmp/probe-locale"
      printf 'kill: (%s) - %s\n' "$2" "$diagnostic" >&2
      return 1
    }
    reset_lock
    echo 12345 > "$CI_LOCK/pid"
    expect_busy "unknown/denied probe: ${diagnostic:-empty}" 12345
    [[ "$(cat "$lock_test_tmp/probe-locale")" == C ]] || fail "kill probe must use LC_ALL=C"
  )
  checks_passed=$((checks_passed + 1))
done

sleep 60 &
sleep_pid=$!
reset_lock
echo "$sleep_pid" > "$CI_LOCK/pid"
expect_busy "live child" "$sleep_pid"

reset_lock
echo 1 > "$CI_LOCK/pid"
expect_busy "pid 1 (success or EPERM)" 1

kill "$sleep_pid"
wait "$sleep_pid" 2>/dev/null || true
dead_pid="$sleep_pid"
sleep_pid=""
reset_lock
echo "$dead_pid" > "$CI_LOCK/pid"
expect_acquired "exited child reclaimed"

# Cover both builtin diagnostic layouts without requiring a second OS.
for diagnostic in 'kill: (12345) - No such process' 'kill: 12345: No such process'; do
  (
    kill() { echo "$diagnostic" >&2; return 1; }
    reset_lock
    echo 12345 > "$CI_LOCK/pid"
    expect_acquired "ESRCH diagnostic: $diagnostic"
  )
  checks_passed=$((checks_passed + 1))
done

(
  kill() {
    echo "$$" > "$CI_LOCK/pid"
    echo 'kill: (12345) - No such process' >&2
    return 1
  }
  reset_lock
  echo 12345 > "$CI_LOCK/pid"
  owner_status=0
  (acquire_lock) > "$lock_test_tmp/changed-owner-output" 2>&1 || owner_status=$?
  [[ "$owner_status" == 1 && "$(cat "$CI_LOCK/pid")" == "$$" ]] || fail "replacement owner removed"
)
pass "owner replaced during stale probe is preserved"

reset_lock
echo "$dead_pid" > "$CI_LOCK/pid"
mkdir "$CI_LOCK/reap"
expect_busy "stale cleanup already in progress" "$dead_pid"

reset_lock
expect_busy "pid not published after mkdir" unknown
[[ ! -e "$CI_LOCK/pid" ]] || fail "missing pid was replaced"
reset_lock
: > "$CI_LOCK/pid"
expect_busy "empty pid" unknown
for invalid_pid in invalid -1 0 '1 2'; do
  reset_lock
  echo "$invalid_pid" > "$CI_LOCK/pid"
  expect_busy "invalid pid: $invalid_pid" "$invalid_pid"
done

rm -rf "$CI_LOCK"
expect_acquired "free lock"

(
  unset METRILARK_CI_LOCK
  # Session changes stay inside this subshell so cleanup keeps its real TMPDIR.
  # shellcheck disable=SC2030
  TMPDIR="$lock_test_tmp/session-a"
  source "$ROOT/scripts/ci/lib.sh"
  [[ "$CI_LOCK" == /tmp/metrilark-ci.lock ]] || fail "default depends on TMPDIR"
  TMPDIR="$lock_test_tmp/session-b"
  source "$ROOT/scripts/ci/lib.sh"
  [[ "$CI_LOCK" == /tmp/metrilark-ci.lock ]] || fail "default differs between sessions"
)
pass "machine-wide default independent of TMPDIR (no acquisition)"
(
  export METRILARK_CI_LOCK="$lock_test_tmp/override lock"
  source "$ROOT/scripts/ci/lib.sh"
  [[ "$CI_LOCK" == "$METRILARK_CI_LOCK" ]] || fail "lock override ignored"
  expect_acquired "METRILARK_CI_LOCK override"
)
checks_passed=$((checks_passed + 1))

echo "All $checks_passed CI lock checks passed."
