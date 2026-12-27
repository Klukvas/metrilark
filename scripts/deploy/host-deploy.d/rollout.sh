# shellcheck shell=bash
# host-deploy.sh, rollout.sh — sourced by scripts/deploy/host-deploy.sh only.
# The application steps, tracker-alias, record and the rollback's own steps.

# --- rollout -----------------------------------------------------------------

restart() {
  local service
  for service in "$@"; do
    bash "$DEPLOY_DIR/host/compose.sh" up --detach --no-deps --wait "$service"
  done
}

poll_until() {
  # $1 tries, $2 the pattern an answer must match, rest: the probe. The last answer on stdout.
  local tries="$1" pattern="$2" try status=""
  shift 2
  for ((try = 1; try <= tries; try++)); do
    if status="$("$@")" && [[ "$status" =~ $pattern ]]; then
      echo "$status"
      return 0
    fi
    ((try == tries)) || sleep "$READY_INTERVAL_S"
  done
  echo "${status:-none}"
  return 1
}

readyz() { curl --noproxy '*' --silent --output /dev/null --write-out '%{http_code}' --max-time 5 "http://127.0.0.1:$1/readyz"; }

ops_gate() {
  # $1 service, $2 its ops port on 127.0.0.1: /readyz exactly 200.
  local status
  status="$(poll_until "$READY_TRIES" '^200$' readyz "$2")" \
    || die "$1 did not become ready: /readyz on 127.0.0.1:$2 answered '$status' after $READY_TRIES tries; see \`docker logs $PROJECT-$1-1\`"
}

web_probe() {
  local script
  script="fetch('http://127.0.0.1:$WEB_PORT$WEB_PROBE_PATH',{redirect:'manual',signal:AbortSignal.timeout(4000)})"
  script+=".then(r=>process.stdout.write(String(r.status)),()=>process.exit(1))"
  docker exec "$PROJECT-web-1" node -e "$script"
}

web_gate() {
  local status
  status="$(poll_until "$WEB_READY_TRIES" '^[1-4][0-9][0-9]$' web_probe)" \
    || die "web did not answer under 500 on $WEB_PROBE_PATH inside $PROJECT-web-1: last '$status'"
}

certificate() { find "$CADDY_DIR/caddy/certificates" -name "$(ingest_host).crt" -print -quit 2>/dev/null || true; }

edge_probe() {
  # An ingest's 4xx; 404, 408 and 413 are Caddy's or a proxy's, not ingest's answer.
  local host status
  host="$(ingest_host)"
  status="$(curl --silent --output /dev/null --write-out '%{http_code}' --max-time 10 \
    --resolve "$host:443:127.0.0.1" --request POST "https://$host/v1/events")" || return 1
  [[ ! "$status" =~ ^(404|408|413)$ ]] || status="not-ingest-$status"
  echo "$status"
}

caddy_log() {
  # The end of Caddy's own log, for a failed edge check: a refused DNS token or a
  # slow DNS-01 shows only there. The deploy log is public, so: its stderr only
  # (the dashboard's access log goes to stdout), no line with a part of the DNS
  # token (caddy-dns quotes a malformed one in its error), the zone's name
  # masked, and nothing at all when the token cannot be read.
  local patterns log zone line
  patterns="$(tr -c 'A-Za-z0-9_-' '\n' 2>/dev/null <"$SECRETS/dns-acme-token" | grep -E '.{8}')" || patterns=""
  if [[ -z "$patterns" ]]; then
    note "Caddy's log is withheld: the DNS token cannot be read, so the log cannot be checked for it"
    return 0
  fi
  log="$(docker logs --tail "$CADDY_LOG_SCAN" "$PROJECT-caddy-1" 2>&1 >/dev/null)" \
    || { note "Caddy's log cannot be read"; return 0; }
  log="$(grep -vF -f <(printf '%s\n' "$patterns") <<<"$log" | grep -v '"logger":"http\.log\.access' | tail -n "$CADDY_LOG_LINES")" || true
  zone="$(ingest_host)" && zone="${zone#*.}"
  [[ "$zone" != *.* ]] || log="${log//"$zone"/<zone>}"
  note "the end of Caddy's log ($PROJECT-caddy-1):"
  while IFS= read -r line; do note "| $line"; done <<<"$log"
}

edge_gate() {
  # $1 tries: POST /v1/events without a body through Caddy over HTTPS must get an ingest's 4xx.
  local status
  status="$(poll_until "$1" '^4[0-9][0-9]$' edge_probe)" && return 0
  caddy_log || note "Caddy's log could not be shown"
  die "Caddy does not reach an ingest over HTTPS after $1 tries (last status '$status')"
}

caddy_running() { [[ -n "$(docker ps -q --filter "name=^${PROJECT}-caddy-1\$" --filter status=running)" ]]; }

worker() {
  restart worker salt-rotator
  ops_gate worker "$WORKER_OPS_PORT"
}

worker_back() {
  restart salt-rotator worker
  ops_gate worker "$WORKER_OPS_PORT"
}

api() {
  restart api
  ops_gate api "$API_OPS_PORT"
}

ingest() {
  restart ingest
  ops_gate ingest "$INGEST_OPS_PORT"
  if caddy_running && [[ -n "$(certificate)" ]]; then
    edge_gate "$EDGE_GATE_TRIES"
  else
    note "no Caddy with a certificate runs yet (first run): the routed check waits for step caddy"
  fi
}

web() {
  restart web
  web_gate
}

caddy() {
  local tries="$EDGE_GATE_TRIES"
  [[ -n "$(certificate)" ]] || tries="$EDGE_GATE_ISSUE_TRIES"
  if ! bash "$DEPLOY_DIR/host/compose.sh" up --detach --no-deps --wait caddy; then
    caddy_log || note "Caddy's log could not be shown"
    die "Caddy did not start"
  fi
  edge_gate "$tries"
}

publish_alias() {
  # $1 version: /js/script.js becomes a copy of /js/v<version>/script.js, by rename.
  local js="$TRACKER_DIR/js"
  [[ -f "$js/v$1/script.js" ]] || die "$js/v$1/script.js is not published"
  cp "$js/v$1/script.js" "$js/.script.js.new"
  chmod 0644 "$js/.script.js.new"
  mv -f "$js/.script.js.new" "$js/script.js"
  echo "$1" >"$TRACKER_ALIAS_RECORD"
}

tracker_publish() {
  # /js/v<version>/script.js is published once and never changes.
  local version dir
  version="$(tracker_version "$RELEASE_DIR")"
  dir="$TRACKER_DIR/js/v$version"
  if [[ -f "$dir/script.js" ]]; then
    cmp -s "$RELEASE_DIR/tracker/v$version/script.js" "$dir/script.js" \
      || die "v$version/script.js differs from the published file: a published version never changes"
  else
    install -d -m 0755 "$TRACKER_DIR/js" "$dir"
    install -m 0644 "$RELEASE_DIR/tracker/v$version/script.js" "$dir/.script.js.new"
    mv -f "$dir/.script.js.new" "$dir/script.js"
  fi
  publish_alias "$version"
}

tracker_back() { publish_alias "$(tracker_version "$RELEASE_DIR")"; }

# --- step: record ------------------------------------------------------------

record_current() {
  # $1 sha: the one place CURRENT_FILE changes, by rename, after every check of
  # the release (or of the rollback) passed. A failed release never reaches it.
  local temporary
  install -d -m 0755 "$(dirname "$CURRENT_FILE")"
  temporary="$(mktemp "$(dirname "$CURRENT_FILE")/.current.XXXXXX")"
  echo "$1" >"$temporary"
  chmod 0644 "$temporary"
  mv -f "$temporary" "$CURRENT_FILE"
}

# No `head` here: under pipefail it would stop reading early and fail the pipeline once the log outgrows the pipe.
kept_releases() { tac "$RELEASE_LOG" | awk -v keep="$KEEP_RELEASES" '!seen[$0]++ && count++ < keep'; }

prune_release() {
  # $1 sha: its directory and the images tagged with it.
  # Called from an `||` list, where errexit is off: a failed removal must be said, not lost.
  rm -rf "${RELEASES:?}/$1" || note "kept ${RELEASES:?}/$1: its directory could not be removed"
  docker image ls --format '{{.Repository}}:{{.Tag}}' | grep ":$1\$" | xargs -r docker image rm >/dev/null \
    || note "kept an image of $1: a container uses it"
}

prune_content_images() {
  # A content-tagged image is shared by releases: it goes when no kept compose.json names it.
  local ref named
  while read -r ref; do
    [[ -n "$ref" ]] || continue
    # One grep over the files, no pipe: `cat | grep -q` dies of SIGPIPE under pipefail once the
    # files outgrow the pipe, and a kept release's image would then read as unused.
    # Exit 2 (a file cannot be read, or none exists) is not "unnamed": the image stays.
    named=0
    grep -qsF -- "\"$ref\"" "$RELEASES"/*/single/compose.json || named=$?
    case "$named" in
      0) continue ;;
      1) ;;
      *) note "kept $ref: the kept compose.json files cannot all be read"; continue ;;
    esac
    docker image rm "$ref" >/dev/null || note "kept $ref: a container uses it"
  done < <(docker image ls --format '{{.Repository}}:{{.Tag}}' | grep -E '/metrilark-(caddy|control-pg):content-' || true)
}

record() {
  # The release log; the pruning, whose failure is only a warning (the release
  # runs either way); then CURRENT_FILE, the last action: a session that was
  # lost reads current= as success, so it is written only once nothing can fail after it.
  echo "$SHA" >>"$RELEASE_LOG"
  local status=0
  set +e
  (set -e; prune_releases)
  status=$?
  set -e
  ((status == 0)) || note "warning: pruning old releases failed (exit $status); release $SHA is recorded, clean up by hand"
  record_current "$SHA"
}

prune_releases() {
  # The last KEEP_RELEASES releases stay (directories, images); dangling images go, volumes never.
  local keep current dir name
  keep="$(kept_releases)"
  current="$(basename "$(dirname "$(readlink -f "$DEPLOY_DIR")")")"
  for dir in "$RELEASES"/*/; do
    name="$(basename "$dir")"
    [[ "$name" =~ $SHA_PATTERN && "$name" != "$current" ]] || continue
    grep -qx "$name" <<<"$keep" || prune_release "$name"
  done
  prune_content_images
  docker image prune --force >/dev/null || note "docker image prune failed; dangling images stay"
}

# --- rollback ----------------------------------------------------------------

deployed_before() {
  # $1 sha: recorded in the release log, so its migrations, secrets and actor configs ran once.
  [[ -f "$RELEASE_LOG" ]] && grep -qx "$1" "$RELEASE_LOG"
}

rollback_preflight() {
  deployed_before "$SHA" || refuse "release $SHA was never deployed on this host (not in $RELEASE_LOG): a rollback only goes back to a release that ran here"
  bundle_complete
  [[ "$(cat "$PROFILES_FILE" 2>/dev/null || true)" == "$PROFILE" ]] || refuse "$PROFILES_FILE must say $PROFILE"
}

restore() { activate; }

previous_release() {
  # The newest recorded release other than $1 whose directory is kept.
  local sha
  [[ -s "$RELEASE_LOG" ]] || return 1
  while read -r sha; do
    if [[ "$sha" =~ $SHA_PATTERN && "$sha" != "$1" && -d "$RELEASES/$sha/single" ]]; then
      echo "$sha"
      return 0
    fi
  done < <(tac "$RELEASE_LOG" | awk '!seen[$0]++')
  return 1
}
