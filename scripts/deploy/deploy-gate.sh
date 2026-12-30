#!/usr/bin/env bash
# The deploy gate of the single host (stage 6, docs/plans/stage-6/single-host.md п. 7),
# installed by host/single-bootstrap.sh as /usr/local/sbin/metrilark-deploy-gate.
# The CI key's forced command runs it as root through sudo with NO arguments;
# the request is SSH_ORIGINAL_COMMAND, one of exactly:
#
#   upload <sha>                          a tar.zst bundle on stdin (<= 256 MiB, <= 1 GiB unpacked)
#                                         -> /var/lib/metrilark/releases/<sha>
#   issued                                dotenv `<manifest-name>=<value>` on stdin (<= 64 KiB):
#                                         every issued secret, the optional ones or not, nothing else
#                                         -> /etc/metrilark/store/issued.env
#   deploy <sha>                          releases/<sha>/scripts/deploy/host-deploy.sh <sha>
#   deploy <sha> --restart-control-plane  the same, accepting a control-pg recreate
#   rollback <sha>                        releases/<sha>/scripts/deploy/host-deploy.sh --rollback <sha>
#   status                                `current=<sha|none>`, then `kept=<sha>` per kept release
#
# <sha> is 40 lower-case hex digits. Anything else, an argument, a longer
# request or a character outside [a-z0-9 -] is refused with one fixed line
# and exit 1; nothing of the request or of stdin is ever echoed. A rejected
# upload or issued file exits 2; deploy and rollback exit with
# host-deploy.sh's code (0-5). While another request holds the lock, upload,
# issued, deploy and rollback exit 75 at once, change nothing and never
# queue; status never takes the lock. Parsing uses no eval and no shell: the
# words come from `read -ra` with a fixed IFS and globbing off. Children get a
# fixed PATH and no other environment; nothing is read from the caller's home
# or working directory.
#
# deploy and rollback run host-deploy.sh detached (its own session, stdin
# /dev/null, output into a log under /var/lib/metrilark/state/deploy-logs/,
# 0600, at most LOG_LIMIT bytes each, the last KEEP_LOGS kept),
# so a dropped ssh session or a cancelled CI job never stops it half-way; it
# inherits the gate's lock and holds it until it exits. The gate streams the
# log to the session while the session lasts.
#
# Trust: the CI key's holder is root on this host (it uploads the bundle whose
# scripts the gate runs). See docs/operations/runbooks/single-host-deploy.md
# «Ключ деплоя = root на хосте».
set -euo pipefail
set -f
umask 077
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export PATH
export LC_ALL=C
IFS=$' \t\n'

RELEASES=/var/lib/metrilark/releases
STORE=/etc/metrilark/store
ISSUED_FILE="$STORE/issued.env"
DEPLOY_DIR=/opt/metrilark
LOCK=/run/metrilark-deploy-gate.lock
LOG_DIR=/var/lib/metrilark/state/deploy-logs
KEEP_LOGS=30
# One run's log at most (a release logs well under 1 MiB); past it, one truncation line.
LOG_LIMIT=$((16 * 1024 * 1024))
# Written by host-deploy.sh's step record only (current=).
CURRENT_FILE=/var/lib/metrilark/state/current
MAX_REQUEST=128
MIB=$((1024 * 1024))
# The bundle is configuration, scripts and two small binaries; images come
# from the registry. The workflow bounds its own bundle by UPLOAD_LIMIT.
UPLOAD_LIMIT=$((256 * MIB))
UNPACKED_LIMIT=$((1024 * MIB))
# Free space an upload needs on the releases filesystem before it starts:
# the unpacked limit plus a reserve the databases may share the disk with.
UPLOAD_FREE_RESERVE=$((1024 * MIB))
ISSUED_LIMIT=65536
VALUE_LIMIT=4096
SHA_PATTERN='^[0-9a-f]{40}$'
REQUEST_PATTERN='^[a-z0-9-]+( [a-z0-9-]+){0,2}$'
RESTART_FLAG=--restart-control-plane
# The secrets of deploy/secrets/manifest.toml (node main, source issued) a
# third party hands over, without the placeholders (host_secrets.py
# issued-names prints the same list; scripts/ci/tests/host_deploy_test.py
# holds the two equal).
ISSUED_NAMES=(s3-exports-access-key-id s3-exports-secret-key s3-evidence-access-key-id s3-evidence-secret-key
  s3-backup-access-key-id s3-backup-secret-key smtp-username smtp-password clickhouse-backup-age-recipient
  dns-acme-token)
# Issued secrets a release may leave out (host_secrets.py OPTIONAL_ISSUED, held
# equal by the same test). The release never replaces this gate: a new name
# reaches it only when the operator installs it again (the runbook above).
OPTIONAL_ISSUED_NAMES=(google-oauth-client-secret)
EXIT_REFUSED=1
EXIT_REJECTED=2
# EX_TEMPFAIL: another request holds the lock; the workflow asks again only on this code.
EXIT_BUSY=75

refuse() {
  echo "deploy-gate: request refused" >&2
  exit "$EXIT_REFUSED"
}

reject() {
  # $1 a fixed reason, never text of the request or of stdin.
  echo "deploy-gate: rejected: $1" >&2
  exit "$EXIT_REJECTED"
}

is_sha() { [[ "$1" =~ $SHA_PATTERN ]]; }

parse_request() {
  # $1 the request: prints `<verb> [<sha> [<flag>]]`, or fails.
  local request="$1"
  local -a words=()
  ((${#request} > 0 && ${#request} <= MAX_REQUEST)) || return 1
  [[ "$request" =~ $REQUEST_PATTERN ]] || return 1
  IFS=' ' read -r -a words <<<"$request"
  case "${#words[@]}:${words[0]}" in
    1:status | 1:issued) echo "${words[0]}" ;;
    2:upload | 2:deploy | 2:rollback)
      is_sha "${words[1]}" || return 1
      echo "${words[0]} ${words[1]}"
      ;;
    3:deploy)
      is_sha "${words[1]}" && [[ "${words[2]}" == "$RESTART_FLAG" ]] || return 1
      echo "deploy ${words[1]} $RESTART_FLAG"
      ;;
    *) return 1 ;;
  esac
}

is_issued_name() {
  local name
  for name in "${ISSUED_NAMES[@]}" "${OPTIONAL_ISSUED_NAMES[@]}"; do
    [[ "$1" != "$name" ]] || return 0
  done
  return 1
}

issued_text() {
  # $1 the dotenv: prints it back line by line when every line is an issued
  # name once with a printable value and every issued name but the optional is there.
  local line name value seen=" "
  local -a lines=()
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ -n "$line" ]] || continue
    [[ "$line" == *=* ]] || return 1
    name="${line%%=*}"
    value="${line#*=}"
    is_issued_name "$name" || return 1
    [[ "$seen" != *" $name "* ]] || return 1
    ((${#value} > 0 && ${#value} <= VALUE_LIMIT)) || return 1
    [[ "$value" =~ ^[[:print:]]+$ ]] || return 1
    seen+="$name "
    lines+=("$line")
  done <<<"$1"
  for name in "${ISSUED_NAMES[@]}"; do
    [[ "$seen" == *" $name "* ]] || return 1
  done
  printf '%s\n' "${lines[@]}"
}

write_private() {
  # $1 path; content on stdin: 0600 root through a temporary file and a rename.
  local temporary
  temporary="$(mktemp "$(dirname "$1")/.$(basename "$1").XXXXXX")"
  cat >"$temporary"
  chown 0:0 "$temporary"
  chmod 0600 "$temporary"
  mv -f "$temporary" "$1"
}

store_ready() {
  # The bootstrap makes the store 0700 root; it is made or corrected only when it is not.
  if [[ -z "$(find "$STORE" -maxdepth 0 -type d -perm 0700 -user 0 2>/dev/null)" ]]; then
    install -d -o 0 -g 0 -m 0700 "$STORE"
  fi
}

issued() {
  local text checked
  # The `x` keeps trailing newlines out of the count's way; the cap is one byte over the limit.
  text="$(head -c $((ISSUED_LIMIT + 1)); echo x)"
  text="${text%x}"
  ((${#text} <= ISSUED_LIMIT)) || reject "issued: more than $ISSUED_LIMIT bytes"
  checked="$(issued_text "$text")" || reject "issued: every line must be <issued manifest name>=<printable value>, each name once, all of: ${ISSUED_NAMES[*]}; optional: ${OPTIONAL_ISSUED_NAMES[*]}"
  store_ready
  printf '%s\n' "$checked" | write_private "$ISSUED_FILE"
  echo "deploy-gate: issued.env written ($(grep -c . <<<"$checked") names)" >&2
}

# Python, -I, reading the tar stream on stdin: every member a regular file or
# a directory, a relative path without `..`, the running total under the
# limit; each member extracted as it passes, with the `data` filter (no links,
# devices, absolute paths or set-id bits either way). Without the filter
# (a Python before 3.11.4) nothing is extracted. The rest of the stream is
# read to its end so the decompressor never sees a closed pipe.
VALIDATE_TAR='import sys, tarfile
target, limit = sys.argv[1], int(sys.argv[2])
if not hasattr(tarfile, "data_filter"):
    sys.exit("this Python has no tarfile extraction filter")
total = 0
with tarfile.open(fileobj=sys.stdin.buffer, mode="r|") as archive:
    for member in archive:
        name = member.name
        if (not name or name.startswith("/") or ".." in name.split("/") or "\\" in name
                or any(ord(c) < 32 or ord(c) == 127 for c in name) or not (member.isfile() or member.isdir())):
            sys.exit("a member is not a plain relative file or directory")
        total += member.size
        if total > limit:
            sys.exit("the unpacked bundle is larger than the limit")
        archive.extract(member, target, filter="data")
while sys.stdin.buffer.read(65536):
    pass'

# Python, -I: release.json names this sha and the sha256 of every other file
# of the tree, and the tree holds exactly those files (bundle.sh writes it).
# host-deploy.sh's preflight repeats the check before it uses the release.
VERIFY_RELEASE='import hashlib, json, os, re, sys
tree, sha = sys.argv[1], sys.argv[2]
release = json.load(open(os.path.join(tree, "release.json")))
listed = release.get("files")
if release.get("sha") != sha or not isinstance(listed, dict) or not listed:
    sys.exit("release.json does not name this sha and its files")
found = {}
for directory, _, names in os.walk(tree):
    for name in names:
        path = os.path.join(directory, name)
        relative = os.path.relpath(path, tree)
        if relative != "release.json":
            with open(path, "rb") as handle:
                found[relative] = hashlib.sha256(handle.read()).hexdigest()
if set(found) != set(listed) or any(not re.fullmatch("[0-9a-f]{64}", str(v)) for v in listed.values()):
    sys.exit("the files differ from release.json")
if any(found[name] != listed[name] for name in found):
    sys.exit("a file does not match its sha256 in release.json")'

free_for_upload() {
  # Room for the largest unpacked bundle plus the reserve, before a byte is read.
  local free_kib
  free_kib="$(df -Pk "$RELEASES" | awk 'NR == 2 {print $4}')"
  [[ "$free_kib" =~ ^[0-9]+$ ]] || reject "upload: cannot read the free space of $RELEASES"
  ((free_kib * 1024 >= UNPACKED_LIMIT + UPLOAD_FREE_RESERVE)) \
    || reject "upload: less than $(((UNPACKED_LIMIT + UPLOAD_FREE_RESERVE) / MIB)) MiB free under $RELEASES"
}

unpack() {
  # stdin, the zstd bundle; $1 an empty directory: the validated tree. Nothing
  # is written but the tree: the compressed and the tar stream stay in pipes,
  # each cut one byte past its limit so an oversize stream fails as truncated.
  if ! head -c $((UPLOAD_LIMIT + 1)) | zstd -q -d -c | head -c $((UNPACKED_LIMIT + 1)) \
    | python3 -I -c "$VALIDATE_TAR" "$1" "$UNPACKED_LIMIT" >/dev/null 2>&1; then
    reject "upload: not a zstd tar within $UPLOAD_LIMIT bytes ($UNPACKED_LIMIT unpacked), or it holds a link, an absolute or .. path or another member type"
  fi
  # Containers read the release's configuration through /opt/metrilark (uid 999, 2101, …): no credential of
  # ours is in it. The Sentry DSN, a write-only ingest address, is deliberately carried in compose.json (ADR-0012).
  chmod -R u+rwX,go+rX,go-w "$1"
}

recorded_current() {
  # The sha host-deploy.sh's step record wrote last, or nothing.
  local sha=""
  [[ ! -f "$CURRENT_FILE" ]] || IFS= read -r sha <"$CURRENT_FILE" || true
  if is_sha "$sha"; then echo "$sha"; fi
  return 0
}

linked_sha() {
  # The release /opt/metrilark points at (it may be one a deploy is still trying).
  local target
  target="$(readlink -f "$DEPLOY_DIR" 2>/dev/null || true)"
  [[ "$target" == "$RELEASES"/*/single ]] || return 0
  target="${target%/single}"
  echo "${target##*/}"
}

remove_stale_uploads() {
  # Under the lock: what a killed upload left behind.
  find "$RELEASES" -mindepth 1 -maxdepth 1 -type d -name '.incoming-*' -exec rm -rf {} +
}

upload() {
  # $1 sha: stdin, bounded, into a NEW directory under releases/, then in place.
  local sha="$1" incoming
  [[ -d "$RELEASES" ]] || install -d -o 0 -g 0 -m 0755 "$RELEASES"
  remove_stale_uploads
  [[ ! -L "$RELEASES/$sha" ]] || reject "upload: releases/$sha is a link"
  free_for_upload
  incoming="$(mktemp -d "$RELEASES/.incoming-$sha.XXXXXX")"
  # shellcheck disable=SC2064 # the path is fixed now, on purpose
  trap "rm -rf '$incoming'" EXIT
  mkdir "$incoming/tree"
  unpack "$incoming/tree"
  python3 -I -c "$VERIFY_RELEASE" "$incoming/tree" "$sha" >/dev/null 2>&1 \
    || reject "upload: release.json does not name this sha, or a file is missing, extra or changed"
  if [[ -e "$RELEASES/$sha" ]]; then
    if [[ "$(linked_sha)" == "$sha" || "$(recorded_current)" == "$sha" ]]; then
      echo "deploy-gate: release $sha is the deployed one: it is kept, the upload discarded" >&2
      return 0
    fi
    mv "$RELEASES/$sha" "$incoming/replaced"
  fi
  mv "$incoming/tree" "$RELEASES/$sha"
  echo "deploy-gate: release $sha uploaded" >&2
}

status() {
  # Never takes or waits on the lock: it reads two directories and one file.
  # Globbing is off in the gate: the directory is listed, not expanded.
  local current name
  current="$(recorded_current)"
  echo "current=${current:-none}"
  while IFS= read -r name; do
    if is_sha "$name" && [[ -d "$RELEASES/$name" && ! -L "$RELEASES/$name" ]]; then echo "kept=$name"; fi
  done < <(find "$RELEASES" -mindepth 1 -maxdepth 1 -type d -exec basename {} \; 2>/dev/null | LC_ALL=C sort)
  return 0
}

new_log() {
  # $1 verb, $2 sha: a fresh 0600 log; the oldest beyond KEEP_LOGS go.
  local log
  [[ -d "$LOG_DIR" ]] || install -d -o 0 -g 0 -m 0700 "$LOG_DIR"
  log="$LOG_DIR/$(date -u +%Y%m%dT%H%M%SZ)-$1-$2.log"
  : >"$log"
  find "$LOG_DIR" -mindepth 1 -maxdepth 1 -type f -name '*.log' | LC_ALL=C sort \
    | awk -v keep="$KEEP_LOGS" '{ line[NR] = $0 } END { for (i = 1; i <= NR - keep; i++) print line[i] }' \
    | while IFS= read -r old; do rm -f "$old"; done
  echo "$log"
}

follow_log() {
  # $1 log, $2 a file whose presence means the run ended: copies what the log
  # gains to stdout, once more after the end. A closed session ends only this.
  local log="$1" ended="$2" offset=0 size finished
  while :; do
    finished=0
    [[ ! -e "$ended" ]] || finished=1
    size="$(wc -c <"$log" | tr -d ' ')"
    if ((size > offset)); then
      # head may close the pipe before tail finishes when the log grows mid-copy: only this
      # live stream loses a chunk (the log itself is whole), so it must not end the follower.
      tail -c +"$((offset + 1))" "$log" | head -c "$((size - offset))" || true
      offset="$size"
    fi
    ((finished == 0)) || return 0
    sleep 1
  done
}

# The writer of a run's log, inside the run's session: the command's stdout and
# stderr go to the log up to a cap, then one truncation line, then the rest is
# read and dropped (the run never blocks or dies on a full pipe). Exits with
# the command's code (128 + signal when killed). The lock (fd 9) stays open in
# both, so it is held until the run ends.
CAPPED_RUN='import os, subprocess, sys
log, cap = sys.argv[1], int(sys.argv[2])
child = subprocess.Popen(sys.argv[3:], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                         stderr=subprocess.STDOUT, close_fds=False)
written, truncated = 0, False
with open(log, "ab", buffering=0) as out:
    while True:
        chunk = os.read(child.stdout.fileno(), 65536)
        if not chunk:
            break
        part = chunk[: max(cap - written, 0)]
        out.write(part)
        written += len(part)
        if len(part) < len(chunk) and not truncated:
            out.write(b"\ndeploy-gate: log truncated at %d bytes; the run goes on, see status\n" % cap)
            truncated = True
status = child.wait()
sys.exit(status if status >= 0 else 128 - status)'

run_deploy() {
  # $1 verb, $2 sha, rest: host-deploy.sh's arguments. host-deploy.sh runs in
  # its own session with the gate's lock (fd 9) inherited; the gate waits for
  # it (setsid -w) and exits with its code, while it lasts.
  local verb="$1" sha="$2" log child follower status=0
  shift 2
  local script="$RELEASES/$sha/scripts/deploy/host-deploy.sh"
  [[ -d "$RELEASES/$sha" && ! -L "$RELEASES/$sha" && -f "$script" && ! -L "$script" ]] \
    || reject "release $sha is not uploaded"
  log="$(new_log "$verb" "$sha")"
  setsid -w python3 -I -c "$CAPPED_RUN" "$log" "$LOG_LIMIT" env -i "PATH=$PATH" "LC_ALL=C" bash "$script" "$@" \
    </dev/null >/dev/null 2>&1 &
  child=$!
  echo "deploy-gate: $verb $sha runs detached; its log: $log" >&2
  follow_log "$log" "$log.ended" &
  follower=$!
  wait "$child" || status=$?
  : >"$log.ended"
  wait "$follower" || true
  rm -f "$log.ended"
  exit "$status"
}

take_lock() {
  exec 9>>"$LOCK"
  if ! flock -n 9; then
    echo "deploy-gate: busy: another request is running; nothing was changed" >&2
    exit "$EXIT_BUSY"
  fi
}

dispatch() {
  # $1 verb, $2 sha, $3 flag (already parsed).
  local verb="$1" sha="${2:-}" flag="${3:-}"
  if [[ "$verb" == status ]]; then
    status
    return 0
  fi
  take_lock
  case "$verb" in
    issued) issued ;;
    upload) upload "$sha" ;;
    deploy) run_deploy deploy "$sha" ${flag:+"$flag"} "$sha" ;;
    rollback) run_deploy rollback "$sha" --rollback "$sha" ;;
    *) refuse ;;
  esac
}

main() {
  (($# == 0)) || refuse
  local request="${SSH_ORIGINAL_COMMAND:-}" parsed verb="" sha="" flag=""
  unset SSH_ORIGINAL_COMMAND
  cd /
  parsed="$(parse_request "$request")" || refuse
  [[ $EUID -eq 0 ]] || refuse
  IFS=' ' read -r verb sha flag <<<"$parsed"
  dispatch "$verb" "$sha" "$flag"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
