#!/usr/bin/env bash
# Packs what the single host needs for one release (stage 6, contract §7) into
# one tar.zst for the deploy gate's `upload <sha>` verb.
#
#   scripts/deploy/bundle.sh [--dry-run] [--allow-placeholders] \
#     --sha <40 hex> --render <dir holding single/> --images-lock <file> --out <file.tar.zst> \
#     --host-size <full|size> --memory-budget-mib <MiB>
#
# --host-size and --memory-budget-mib name the host size the render was made for
# (`full` without HOST_SIZE) and its single.memory_budget_mib
# (infra/render.py single [--size S] --budget); they go into release.json, where the
# host's preflight reads them to refuse a server too small for the release.
#
# The bundle keeps the repository layout, because scripts/release_secrets.py
# finds the manifest at parents[1]/deploy/secrets/manifest.toml and takes
# --render as the parent of single/. Unpacked into
# /var/lib/metrilark/releases/<sha>/ it holds:
#
#   single/…                                   the render (compose.json, host/, …)
#   scripts/release_secrets.py
#   scripts/release_control_plane_guard.py, scripts/release_clickhouse_guard.py
#                                              the release guards host-deploy's preflight runs
#   scripts/deploy/{host-deploy.sh,deploy-gate.sh,host_secrets.py,placeholder-scan.sh}
#   scripts/deploy/host-deploy.d/{common,preflight,prepare,journal,rollout}.sh
#   deploy/secrets/manifest.toml               names only, never a value
#   deploy/local-staging/bootstrap/sdk_release.sql
#   sdk/browser/package.json
#   host-bin/<slot actors and metrilark-host>  from deploy/images/build.sh rust
#   tracker/v<version>/script.js, tracker-version
#   images.lock                                images.<key> <ref>:<tag>@sha256:<digest>
#   release.json                               sha, host size and memory budget, tracker version, sha256 of every other member
#
# No secret is ever packed: only the files listed above are copied, and a
# symbolic link anywhere in the stage is refused (it would point outside the
# release and escape release.json). A render that still holds a placeholder,
# as scripts/deploy/placeholder-scan.sh (shared with the host's preflight)
# judges it, is refused; --allow-placeholders exists for an offline check of
# the packing only. A bundle over the gate's size limits is refused.
# --dry-run runs every check and prints the members without writing a bundle.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
HOST_BIN_DIR="$ROOT/build/images/host-bin"
TRACKER_DIST="$ROOT/sdk/browser/dist/js"
HOST_BINARIES=(metrilark-journal-readback metrilark-seed-sink metrilark-host)
REPOSITORY_FILES=(
  scripts/release_secrets.py
  scripts/release_control_plane_guard.py
  scripts/release_clickhouse_guard.py
  scripts/deploy/host-deploy.sh
  scripts/deploy/host-deploy.d/common.sh
  scripts/deploy/host-deploy.d/preflight.sh
  scripts/deploy/host-deploy.d/prepare.sh
  scripts/deploy/host-deploy.d/journal.sh
  scripts/deploy/host-deploy.d/rollout.sh
  scripts/deploy/deploy-gate.sh
  scripts/deploy/host_secrets.py
  scripts/deploy/placeholder-scan.sh
  deploy/secrets/manifest.toml
  deploy/local-staging/bootstrap/sdk_release.sql
  sdk/browser/package.json
)
RENDER_REQUIRED=(compose.json host/single-escrow.sh host/apply.sh host/compose.sh host/backup.sh)
IMAGE_KEYS=(app journal web caddy control_pg ch_backup)
# Tagged by the commit, not by content (infra/render.py CONTENT_TAGGED).
SHA_TAGGED_KEYS=(app journal web ch_backup)
# The one placeholder scanner the host's preflight runs too, so both sides agree
# on what a placeholder is.
PLACEHOLDER_SCAN="scripts/deploy/placeholder-scan.sh"
# These mirror the deploy gate's limits for `upload`: an archive over either is
# refused here, in CI, instead of on the host. Change them together with the gate.
MAX_PACKED_BYTES=$((256 * 1024 * 1024))
MAX_UNPACKED_BYTES=$((1024 * 1024 * 1024))
# Tests may only lower a limit, never raise it.
if [[ "${BUNDLE_TEST_MAX_PACKED_BYTES:-}" =~ ^[0-9]+$ ]] && ((BUNDLE_TEST_MAX_PACKED_BYTES < MAX_PACKED_BYTES)); then
  MAX_PACKED_BYTES="$BUNDLE_TEST_MAX_PACKED_BYTES"
fi
if [[ "${BUNDLE_TEST_MAX_UNPACKED_BYTES:-}" =~ ^[0-9]+$ ]] && ((BUNDLE_TEST_MAX_UNPACKED_BYTES < MAX_UNPACKED_BYTES)); then
  MAX_UNPACKED_BYTES="$BUNDLE_TEST_MAX_UNPACKED_BYTES"
fi

DRY_RUN=0
ALLOW_PLACEHOLDERS=0
SHA=""
RENDER=""
IMAGES_LOCK=""
OUT=""
HOST_SIZE=""
MEMORY_BUDGET_MIB=""
STAGE=""

die() { echo "bundle.sh: $*" >&2; exit 1; }
cleanup() { if [[ -n "$STAGE" ]]; then rm -rf "$STAGE"; fi; }
trap cleanup EXIT

usage() {
  die "usage: scripts/deploy/bundle.sh [--dry-run] [--allow-placeholders] --sha <40 hex> --render <dir> --images-lock <file> --out <file.tar.zst> --host-size <full|size> --memory-budget-mib <MiB>"
}

parse_args() {
  while (($# > 0)); do
    case "$1" in
      --dry-run) DRY_RUN=1; shift ;;
      --allow-placeholders) ALLOW_PLACEHOLDERS=1; shift ;;
      --sha | --render | --images-lock | --out | --host-size | --memory-budget-mib)
        (($# >= 2)) || usage
        case "$1" in
          --sha) SHA="$2" ;;
          --render) RENDER="$2" ;;
          --images-lock) IMAGES_LOCK="$2" ;;
          --out) OUT="$2" ;;
          --host-size) HOST_SIZE="$2" ;;
          --memory-budget-mib) MEMORY_BUDGET_MIB="$2" ;;
        esac
        shift 2
        ;;
      *) usage ;;
    esac
  done
  [[ -n "$SHA" && -n "$RENDER" && -n "$IMAGES_LOCK" && -n "$OUT" && -n "$HOST_SIZE" && -n "$MEMORY_BUDGET_MIB" ]] || usage
  [[ "$SHA" =~ ^[0-9a-f]{40}$ ]] || die "--sha takes a full lowercase git sha, got '$SHA'"
  [[ "$HOST_SIZE" =~ ^[a-z][a-z0-9-]{0,31}$ ]] || die "--host-size takes full or a size name, got '$HOST_SIZE'"
  [[ "$MEMORY_BUDGET_MIB" =~ ^[1-9][0-9]{0,7}$ ]] || die "--memory-budget-mib takes a positive whole number of MiB, got '$MEMORY_BUDGET_MIB'"
}

check_render() {
  local single="$RENDER/single" file code=0
  [[ -d "$single" ]] || die "no rendered single/ under $RENDER (infra/render.py single --release $SHA --out $RENDER)"
  for file in "${RENDER_REQUIRED[@]}"; do
    [[ -f "$single/$file" ]] || die "the render lacks single/$file"
  done
  if ((ALLOW_PLACEHOLDERS == 0)); then
    # Exit 1: placeholders (the scanner names the files on stderr); 2: usage or unreadable.
    bash "$ROOT/$PLACEHOLDER_SCAN" "$single" || code=$?
    case "$code" in
      0) ;;
      1) die "the render still holds placeholders (set the Environment variables)" ;;
      *) die "$PLACEHOLDER_SCAN could not scan $single (exit $code)" ;;
    esac
  fi
}

check_images_lock() {
  local key line ref count compose="$RENDER/single/compose.json"
  count="$(grep -c . "$IMAGES_LOCK" || true)"
  [[ "$count" == "${#IMAGE_KEYS[@]}" ]] || die "$IMAGES_LOCK must hold ${#IMAGE_KEYS[@]} lines, has $count"
  for key in "${IMAGE_KEYS[@]}"; do
    line="$(grep -E "^images\.$key " "$IMAGES_LOCK" || true)"
    [[ "$(grep -c . <<<"$line")" == 1 && -n "$line" ]] || die "$IMAGES_LOCK: images.$key must appear exactly once"
    [[ "$line" =~ ^images\.$key\ ([a-z0-9][a-z0-9._-]*/metrilark-[a-z-]+:[A-Za-z0-9._-]+)@sha256:[0-9a-f]{64}$ ]] \
      || die "$IMAGES_LOCK: malformed line for images.$key: $line"
    ref="${BASH_REMATCH[1]}"
    if [[ " ${SHA_TAGGED_KEYS[*]} " == *" $key "* && "${ref##*:}" != "$SHA" ]]; then
      die "$IMAGES_LOCK: images.$key is not tagged $SHA: $ref"
    fi
    grep -qF "\"$ref\"" "$compose" || die "$IMAGES_LOCK: images.$key $ref is not the image the render runs"
  done
}

tracker_version() {
  python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["version"])' "$ROOT/sdk/browser/package.json"
}

check_inputs() {
  local file name
  for file in "${REPOSITORY_FILES[@]}"; do
    [[ -f "$ROOT/$file" ]] || die "missing $file in the checkout"
  done
  for name in "${HOST_BINARIES[@]}"; do
    [[ -x "$HOST_BIN_DIR/$name" ]] || die "missing host binary $HOST_BIN_DIR/$name (deploy/images/build.sh rust $SHA)"
  done
  check_render
  check_images_lock
}

stage() {
  local version file
  version="$(tracker_version)"
  [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "sdk/browser/package.json has no X.Y.Z version: '$version'"
  [[ -f "$TRACKER_DIST/v$version/script.js" ]] || die "no $TRACKER_DIST/v$version/script.js (pnpm run build in sdk/browser)"
  STAGE="$(mktemp -d)"
  cp -R "$RENDER/single" "$STAGE/single"
  for file in "${REPOSITORY_FILES[@]}"; do
    mkdir -p "$STAGE/$(dirname "$file")"
    cp "$ROOT/$file" "$STAGE/$file"
  done
  mkdir -p "$STAGE/host-bin" "$STAGE/tracker/v$version"
  for file in "${HOST_BINARIES[@]}"; do
    cp "$HOST_BIN_DIR/$file" "$STAGE/host-bin/$file"
  done
  cp "$TRACKER_DIST/v$version/script.js" "$STAGE/tracker/v$version/script.js"
  echo "$version" >"$STAGE/tracker-version"
  cp "$IMAGES_LOCK" "$STAGE/images.lock"
  refuse_links
  write_release_json "$version"
  check_unpacked_size
}

check_unpacked_size() {
  local bytes
  bytes="$(python3 -I -c '
import os, sys
print(sum(os.path.getsize(os.path.join(directory, name))
          for directory, _, names in os.walk(sys.argv[1]) for name in names))
' "$STAGE")"
  ((bytes <= MAX_UNPACKED_BYTES)) || die "the bundle unpacks to $bytes bytes, over the gate's limit of $MAX_UNPACKED_BYTES"
}

refuse_links() {
  local links
  links="$(cd "$STAGE" && find . -type l -print | sed 's|^\./||')"
  [[ -z "$links" ]] || die "symbolic links are not packed: ${links//$'\n'/ }"
}

write_release_json() {
  # The host's preflight checks the bundle is whole against these digests.
  python3 -I -c '
import hashlib, json, os, sys
stage, sha, version, size, budget = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], int(sys.argv[5])
files = {}
for directory, _, names in os.walk(stage):
    for name in names:
        path = os.path.join(directory, name)
        relative = os.path.relpath(path, stage)
        with open(path, "rb") as handle:
            files[relative] = hashlib.sha256(handle.read()).hexdigest()
release = {"sha": sha, "profile": "single", "host_size": size, "memory_budget_mib": budget,
           "tracker_version": version, "files": dict(sorted(files.items()))}
with open(os.path.join(stage, "release.json"), "w") as handle:
    json.dump(release, handle, indent=2)
    handle.write("\n")
' "$STAGE" "$SHA" "$1" "$HOST_SIZE" "$MEMORY_BUDGET_MIB"
}

list_members() {
  (cd "$STAGE" && find . -type f -print | sed 's|^\./||' | LC_ALL=C sort)
}

pack() {
  local owner_flags=() bytes digest
  if tar --version 2>/dev/null | grep -q 'GNU tar'; then
    owner_flags=(--owner=0 --group=0 --numeric-owner --sort=name)
  fi
  mkdir -p "$(dirname "$OUT")"
  tar -C "$STAGE" ${owner_flags[@]+"${owner_flags[@]}"} -cf - . | zstd --quiet -T0 -19 -o "$OUT.tmp" -f
  mv "$OUT.tmp" "$OUT"
  bytes="$(wc -c <"$OUT" | tr -d ' ')"
  if ((bytes > MAX_PACKED_BYTES)); then
    rm -f "$OUT"
    die "the bundle is $bytes bytes compressed, over the gate's limit of $MAX_PACKED_BYTES"
  fi
  if command -v sha256sum >/dev/null; then digest="$(sha256sum "$OUT")"; else digest="$(shasum -a 256 "$OUT")"; fi
  echo "bundle: wrote $OUT bytes=$bytes sha256=${digest%% *}"
}

main() {
  parse_args "$@"
  check_inputs
  stage
  list_members | sed 's/^/bundle: /'
  if ((DRY_RUN == 1)); then
    echo "bundle: dry run, nothing written (would write $OUT)"
    return 0
  fi
  command -v zstd >/dev/null || die "zstd is required"
  pack
}

main "$@"
