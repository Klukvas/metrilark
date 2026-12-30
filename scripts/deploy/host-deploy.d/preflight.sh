# shellcheck shell=bash
# host-deploy.sh, preflight.sh — sourced by scripts/deploy/host-deploy.sh only.
# Step preflight: the lock, the bundle against release.json, the render, the host; every guard of
# scripts/release.sh on this host and the Compose hash probe.

# --- step: preflight ---------------------------------------------------------

take_lock() {
  exec 8>>"$LOCK"
  flock -n 8 || { echo "host-deploy: busy: another deploy holds $LOCK" >&2; return 1; }
}

# Every snippet below reads a JSON file of the bundle as root. A file that is not JSON, nests
# deeper than the parser allows, or has another top level than the snippet expects must end in
# one fixed line and a failing status (the preflight refuses), never in a traceback, and
# nothing from the file is repeated: only the name of the exception class.
PY_GUARD='import os, sys
def refuse_unreadable(kind, value, trace):
    sys.stdout.flush()
    sys.stderr.write("host-deploy: a JSON file of the release cannot be read (" + kind.__name__ + ")\n")
    sys.stderr.flush()
    os._exit(1)
sys.excepthook = refuse_unreadable
'

# The bundle's release.json (scripts/deploy/bundle.sh): this sha and the sha256
# of every other file; the tree must hold exactly those files, unchanged. The
# gate checks the same at upload; this repeats it before anything is used.
VERIFY_RELEASE="$PY_GUARD"'import hashlib, json, os, re, sys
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
    # File names and versions come from the bundle: they are printed as an ascii literal, never raw.
    sys.exit("the files differ from release.json: " + ascii(" ".join(sorted(set(found) ^ set(listed)))[:300]))
changed = sorted(name for name in found if found[name] != listed[name])
if changed:
    sys.exit("changed since packing: " + ascii(" ".join(changed)[:300]))'

bundle_complete() {
  local file
  [[ -f "$RELEASE_DIR/release.json" ]] || refuse "the release $SHA has no release.json: upload the bundle again"
  python3 -I -c "$VERIFY_RELEASE" "$RELEASE_DIR" "$SHA" || refuse "the release $SHA does not match its release.json"
  for file in images.lock tracker-version single/compose.json single/host/apply.sh \
    single/host/compose.sh single/host/backup.sh single/host/single-escrow.sh scripts/release_secrets.py \
    scripts/release_control_plane_guard.py scripts/release_clickhouse_guard.py scripts/deploy/host_secrets.py \
    scripts/deploy/placeholder-scan.sh scripts/deploy/host-deploy.d/common.sh scripts/deploy/host-deploy.d/preflight.sh \
    scripts/deploy/host-deploy.d/prepare.sh scripts/deploy/host-deploy.d/journal.sh scripts/deploy/host-deploy.d/rollout.sh \
    deploy/secrets/manifest.toml deploy/local-staging/bootstrap/sdk_release.sql sdk/browser/package.json \
    host-bin/metrilark-journal-readback host-bin/metrilark-seed-sink; do
    [[ -f "$RELEASE_DIR/$file" ]] || refuse "the release $SHA lacks $file: upload the bundle again"
  done
  [[ -f "$RELEASE_DIR/tracker/v$(tracker_version "$RELEASE_DIR")/script.js" ]] || refuse "the release $SHA lacks its tracker script"
}

render_resolved() {
  # The shared scanner of the bundle (scripts/deploy/placeholder-scan.sh): it
  # names the offending files on stderr. No key is exempt, repo2's included.
  local status=0
  bash "$RELEASE_DIR/scripts/deploy/placeholder-scan.sh" "$NODE_DIR" || status=$?
  case "$status" in
    0) ;;
    1) refuse "the render still holds placeholders in the files named above" ;;
    *) refuse "the placeholder scan could not read the render (exit $status)" ;;
  esac
}

sdk_versions_agree() {
  # The shipped SDK, the versions ingest announces (app.sdk_releases) and the
  # sdk_release rows must name one browser version.
  python3 -I -c "$PY_GUARD"'import json, re, sys
version = json.load(open(sys.argv[1]))["version"]
announced = json.loads(json.load(open(sys.argv[2]))["services"]["ingest"]["environment"]["METRILARK__INGEST__SDK_RELEASES"])
rows = re.findall(r"\x27browser\x27,\s*(\d+),\s*(\d+),\s*(\d+)", open(sys.argv[3]).read())
inserted = [".".join(row) for row in rows]
problems = []
if f"browser/{version}" not in announced:
    problems.append(f"app.sdk_releases {announced!a} lacks browser/{version!a}")
if inserted != [version]:
    problems.append(f"sdk_release.sql inserts browser {inserted!a}, the bundle ships {version!a}")
print("; ".join(problems))
sys.exit(1 if problems else 0)' "$RELEASE_DIR/sdk/browser/package.json" "$NODE_DIR/compose.json" \
    "$RELEASE_DIR/deploy/local-staging/bootstrap/sdk_release.sql" >&2 || refuse "the SDK versions disagree"
}

free_space() {
  local free_kib
  free_kib="$(df -Pk /var/lib/docker 2>/dev/null | awk 'NR == 2 {print $4}')"
  [[ "$free_kib" =~ ^[0-9]+$ ]] || free_kib="$(df -Pk / | awk 'NR == 2 {print $4}')"
  ((free_kib >= MIN_FREE_GIB * 1024 * 1024)) || refuse "less than $MIN_FREE_GIB GiB free for images"
}

# The host size and memory budget bundle.sh wrote into release.json (--host-size,
# --memory-budget-mib): `<size> <MiB>`, or a failure for anything else. The budget
# is at most 8 digits, as bundle.sh bounds it, so the sums below cannot overflow.
RELEASE_MEMORY="$PY_GUARD"'import json, re, sys
release = json.load(open(sys.argv[1]))
size, budget = release.get("host_size"), release.get("memory_budget_mib")
if not isinstance(size, str) or not re.fullmatch("[a-z][a-z0-9-]{0,31}", size):
    sys.exit("host_size is missing or not a size name")
if type(budget) is not int or not 0 < budget <= 99999999:
    sys.exit("memory_budget_mib is missing or not a positive whole number of at most 8 digits")
print(size, budget)'

# The compose.json this node runs: the services' mem_limit summed in MiB, against the
# release's budget. A service without a limit, or a limit that is not <number>m or
# <number>g, fails: the limits are what the kernel enforces, so each must be known.
COMPOSE_MEMORY="$PY_GUARD"'import json, re, sys
services = json.load(open(sys.argv[1])).get("services")
budget = int(sys.argv[2])
if not isinstance(services, dict) or not services:
    sys.exit("compose.json names no services")
total = 0
for name, service in services.items():
    limit = service.get("mem_limit") if isinstance(service, dict) else None
    match = re.fullmatch("([1-9][0-9]{0,8})([mg])", limit) if isinstance(limit, str) else None
    if match is None:
        sys.exit(f"service {name!r} has no mem_limit of the form <number>m or <number>g")
    total += int(match[1]) * (1024 if match[2] == "g" else 1)
if total > budget:
    sys.exit(f"the services limit {total} MiB together, over the budget of {budget} MiB")
print(total)'

memory_total_mib() {
  # The server's MemTotal in whole MiB; nothing, and a failure, when it cannot be read as one number.
  local kib
  kib="$(awk '$1 == "MemTotal:" && $3 == "kB" && $2 ~ /^[0-9]+$/ {print $2; exit}' "$(at /proc/meminfo)" 2>/dev/null)" || return 1
  [[ "$kib" =~ ^[1-9][0-9]{0,11}$ ]] || return 1
  echo $((kib / 1024))
}

memory_fits() {
  # Refuse before anything on the host changes when the release's memory budget plus the
  # system's reserve does not fit in the server (the kernel would stop databases otherwise).
  local size budget found needed
  read -r size budget < <(python3 -I -c "$RELEASE_MEMORY" "$RELEASE_DIR/release.json") \
    || refuse "the release $SHA names no host size and memory budget in release.json: upload a bundle made by the current bundle.sh"
  python3 -I -c "$COMPOSE_MEMORY" "$NODE_DIR/compose.json" "$budget" >/dev/null \
    || refuse "the memory limits in $NODE_DIR/compose.json do not fit the release's memory budget of $budget MiB (host size '$size'): render the release with the same HOST_SIZE as the budget"
  found="$(memory_total_mib)" || refuse "the server's memory cannot be read from /proc/meminfo: the release is not deployed unchecked"
  needed=$((budget + MEMORY_RESERVE_MIB))
  ((found >= needed)) || refuse "host size '$size' budgets $budget MiB for the containers and needs $needed MiB with $MEMORY_RESERVE_MIB MiB for the system, but this server has $found MiB: set the Environment variable HOST_SIZE to the size of this server (small is for 16 GB) or use a server with more memory"
}

host_ready() {
  [[ "$(cat "$PROFILES_FILE" 2>/dev/null || true)" == "$PROFILE" ]] || refuse "$PROFILES_FILE must say $PROFILE (host/single-bootstrap.sh)"
  [[ -s "$ESCROW_PIN" ]] || refuse "$ESCROW_PIN is missing: run host/single-bootstrap.sh with --escrow-recipient first"
  python3 -I "$RELEASE_DIR/scripts/deploy/host_secrets.py" check-issued --store "$STORE" \
    || refuse "issued secrets are missing (named above): send them with the gate's \`issued\` verb"
  python3 -I "$RELEASE_DIR/scripts/deploy/host_secrets.py" check-google --store "$STORE" --secrets "$SECRETS" \
    --compose "$NODE_DIR/compose.json" || refuse "the sign-in with Google has a client id and no client secret (above)"
}

preflight() {
  [[ "$RELEASE_DIR" == "$RELEASES/$SHA" ]] || refuse "this script runs from $RELEASE_DIR, not from $RELEASES/$SHA"
  bundle_complete
  render_resolved
  host_ready
  sdk_versions_agree
  memory_fits
  free_space
  clickhouse_image_guard
}

# --- guards of scripts/release.sh, on this host ------------------------------

clickhouse_image_guard() {
  # A release never changes the ClickHouse server (4-11).
  local wanted container=absent running="" running_id="" wanted_id="?"
  wanted="$(service_image clickhouse)"
  if [[ -n "$(docker ps -a --filter "name=^${PROJECT}-clickhouse-1\$" --format '{{.Names}}')" ]]; then
    container=present
    read -r running running_id < <(docker inspect --format '{{.Config.Image}} {{.Image}}' "${PROJECT}-clickhouse-1" || echo "? ?")
    wanted_id="$(docker image inspect --format '{{.Id}}' "$wanted" 2>/dev/null)" || wanted_id="?"
  fi
  python3 -I "$RELEASE_DIR/scripts/release_clickhouse_guard.py" --wanted "$wanted" --container "$container" \
    --running "$running" --running-id "$running_id" --wanted-id "$wanted_id" || refuse "the ClickHouse image guard"
}

postgres_major() {
  # $1 image: the PostgreSQL major it runs (its own `postgres -V`).
  local version
  version="$(docker run --rm --network none --read-only --cap-drop ALL --security-opt no-new-privileges \
    --user "$CONTROL_PG_UID:$CONTROL_PG_UID" --entrypoint postgres "$1" -V)"
  [[ "$version" =~ \(PostgreSQL\)\ ([0-9]+)\. ]] || die "$1: cannot read its PostgreSQL version"
  echo "${BASH_REMATCH[1]}"
}

compose_hash() {
  # $1 service: Compose's hash of it in the deployed directory (one line, its name first).
  local output
  output="$(compose config --hash "$1")" || return 1
  [[ "$output" != *$'\n'* && "${output%% *}" == "$1" ]] || return 1
  echo "${output#* }"
}

running_compose_hash() {
  docker ps -a --filter "name=^${PROJECT}-$1-1\$" --format "{{.Label \"$COMPOSE_HASH_LABEL\"}}"
}

control_plane_guard() {
  # $1 preflight or data: a release that recreates control-pg is refused unless
  # --restart-control-plane, and then while a pgBackRest copy runs; a major change always.
  local stage="$1" wanted_image wanted_hash wanted_major container=absent running="?" wanted_id="?"
  local pgdata="?" backup="" wanted_compose="" running_compose=""
  local -a flag=()
  wanted_image="$(service_image control-pg)"
  wanted_hash="$(service_field control-pg labels "$CONFIG_HASH_LABEL")"
  wanted_major="$(postgres_major "$wanted_image")"
  if [[ -n "$(docker ps -a --filter "name=^${PROJECT}-control-pg-1\$" --format '{{.Names}}')" ]]; then
    container=present
    running="$(docker inspect --format "$RUNNING_IDENTITY" "${PROJECT}-control-pg-1")" || running="?"
    wanted_id="$(docker image ls --quiet --no-trunc "$wanted_image")" || wanted_id="?"
    pgdata="$(cat "$CONTROL_PG_DIR/PG_VERSION")" || pgdata="?"
    backup="$(bash -c "$BACKUP_STATE")" || backup="?"
    if [[ "$stage" == data ]]; then
      wanted_compose="$(compose_hash control-pg)" || wanted_compose="?"
      running_compose="$(running_compose_hash control-pg)" || running_compose="?"
    fi
  fi
  ((RESTART_CONTROL_PLANE == 0)) || flag=(--restart-control-plane)
  python3 -I "$RELEASE_DIR/scripts/release_control_plane_guard.py" --stage "$stage" \
    --wanted-compose-hash "$wanted_compose" --running-compose-hash "$running_compose" --wanted-image "$wanted_image" \
    --wanted-hash "$wanted_hash" --wanted-major "$wanted_major" --container "$container" --running "$running" \
    --wanted-id "$wanted_id" --pgdata-major "$pgdata" --backup-unit "${backup%%$'\n'*}" \
    --backup-processes "${backup#*$'\n'}" ${flag[@]+"${flag[@]}"} >&2 || refuse "the control-pg guard ($stage)"
}

# The hash probe's compose file: a copy of the rendered control-pg service
# (image, command, environment, labels, volumes, secrets, user, hardening:
# everything its Compose hash covers) without what would clash with the real
# container or start anything: ports, depends_on, networks (network_mode none),
# container_name. Top-level secrets and configs come along; top-level volumes
# do not: control-pg mounts host paths only, and a named volume in the probe
# would be one more thing to create and remove.
PROBE_COMPOSE="$PY_GUARD"'import json, sys
document = json.load(open(sys.argv[1]))
service = dict(document["services"]["control-pg"])
for key in ("ports", "depends_on", "networks", "container_name", "hostname", "links", "network_mode"):
    service.pop(key, None)
service["network_mode"] = "none"
probe = {"name": "metrilark-hash-probe", "services": {"control-pg": service}}
for key in ("secrets", "configs"):
    if key in document:
        probe[key] = document[key]
print(json.dumps(probe, indent=2, sort_keys=True))'
PROBE_PROJECT=metrilark-hash-probe

hash_probe() {
  # stdout: `<config --hash> <container label>` of the probe, created (never
  # started) from the deployed directory and removed again, even on failure.
  # Runs inside $( ), where errexit is off: every step is checked by hand.
  local probe
  probe="$(mktemp -d "$STATE_DIR/.hash-probe.XXXXXX")" || return 1
  # shellcheck disable=SC2064 # the path is fixed now, on purpose
  trap "docker compose --project-name '$PROBE_PROJECT' --project-directory '$DEPLOY_DIR' --file '$probe/compose.json' down >/dev/null 2>&1; rm -rf '$probe'" EXIT
  python3 -I -c "$PROBE_COMPOSE" "$DEPLOY_DIR/compose.json" >"$probe/compose.json" || return 1
  local -a probe_compose=(docker compose --project-name "$PROBE_PROJECT" --project-directory "$DEPLOY_DIR" --file "$probe/compose.json")
  "${probe_compose[@]}" create --force-recreate control-pg >/dev/null || return 1
  local wanted running
  wanted="$("${probe_compose[@]}" config --hash control-pg)" || return 1
  running="$(docker ps -a --filter "name=^${PROBE_PROJECT}-control-pg-1\$" --format "{{.Label \"$COMPOSE_HASH_LABEL\"}}")"
  echo "${wanted#control-pg } ${running:-?}"
}

hash_prefix() {
  # The first 12 characters of a Compose hash for a message, or `?` when the value (it comes from
  # docker, a label and the bundle's files) does not have the shape of a hash: never printed raw.
  if [[ "$1" =~ $COMPOSE_HASH ]]; then echo "${1:0:12}"; else echo '?'; fi
}

compose_hash_self_test() {
  # release.sh recreates node-exporter as its sentinel; the single host has
  # none and no service it may restart before the migrations. A copy of the
  # rendered control-pg service (PROBE_COMPOSE) in a throwaway project is
  # created instead: its label must equal `config --hash`, with the same
  # volumes, labels and bind sources the data step compares; otherwise this
  # Compose cannot tell the data step what it recreates.
  local probe wanted running
  probe="$( (hash_probe) )" || refuse "the Compose hash probe could not be created"
  read -r wanted running <<<"$probe"
  [[ "$wanted" =~ $COMPOSE_HASH && "$wanted" == "$running" ]] \
    || refuse "Compose $(docker compose version --short) prints '$(hash_prefix "$wanted")' for a fresh container labelled '$(hash_prefix "$running")': the data step cannot compare hashes"
}

clickhouse_compose_guard() {
  local running wanted
  running="$(running_compose_hash clickhouse)"
  [[ -n "$running" ]] || return 0
  wanted="$(compose_hash clickhouse)" || wanted="?"
  [[ "$wanted" =~ $COMPOSE_HASH && "$running" =~ $COMPOSE_HASH ]] || refuse "Compose's hash of ClickHouse cannot be read"
  [[ "$wanted" == "$running" ]] || refuse "the data step would recreate ClickHouse under running writers (docs/operations/runbooks/clickhouse-lts.md)"
}
