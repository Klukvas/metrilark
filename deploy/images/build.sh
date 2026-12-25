#!/usr/bin/env bash
# Builds the application images of staging and production on the operator's
# machine (4-09 S7, ADR-0009 «Образы»); scripts/release.sh (S14) tags, pins
# and ships them.
#
#   deploy/images/build.sh rust <tag>   metrilark-app:<tag>, metrilark-journal:<tag> and
#                                       the slot actors' host binaries in build/images/host-bin
#   deploy/images/build.sh web <tag>    metrilark-web:<tag>
#   deploy/images/build.sh caddy <tag>  metrilark-caddy:<tag>, <tag> = `infra/render.py content-tag caddy`
#   deploy/images/build.sh control-pg <tag>  metrilark-control-pg:<tag> (PostgreSQL with pgBackRest),
#                                       <tag> = `infra/render.py content-tag control-pg`
#   deploy/images/build.sh ch-backup <tag>   metrilark-ch-backup:<tag> (clickhouse-backup with age)
#
# Rust: a release build without any feature (so never fake-providers or
# test-hooks), cross-compiled with the pinned cargo-zigbuild for glibc 2.36,
# checked for build-only markers before and after packaging. Needs
# `rustup target add x86_64-unknown-linux-gnu`, cargo-zigbuild and zig at
# the versions of scripts/ci/versions.sh. Images take a few GB: check `df -h /`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/ci/versions.sh
source "$ROOT/scripts/ci/versions.sh"

RUST_BINARIES=(api ingest worker metrilark metrilark-journal-init)
# The slot actors and metrilark-host (the operator key's forced command, root on
# the node) run on the host, not in an image (4-07 S19b, 4-09 S13): built with
# the rest, left in HOST_BIN_DIR for scripts/release.sh to install into
# /usr/local/lib/metrilark/bin.
HOST_BINARIES=(metrilark-journal-readback metrilark-seed-sink metrilark-host)
HOST_BIN_DIR="$ROOT/build/images/host-bin"
RUST_CONTEXT="$ROOT/build/images/rust"
RUST_TARGET_DIR="$ROOT/target/images"
CADDY_CONTEXT="$ROOT/build/images/caddy"

die() { echo "deploy/images/build.sh: $*" >&2; exit 1; }

require_version() {
  # $1 label, $2 expected version, rest: the command printing it
  local label="$1" want="$2" have
  shift 2
  have="$("$@" 2>/dev/null | head -1 || true)"
  [[ "$have" == *"$want"* ]] || die "$label $want required, found '${have:-nothing}'"
}

build_rust() {
  local tag="$1" bin_args=() name
  # The binary itself, not the cargo subcommand: `cargo zigbuild --version`
  # passes --version to the build arguments, which reject it.
  require_version cargo-zigbuild "$CARGO_ZIGBUILD_VERSION" cargo-zigbuild --version
  require_version zig "$ZIG_VERSION" zig version
  for name in "${RUST_BINARIES[@]}" "${HOST_BINARIES[@]}"; do bin_args+=(--bin "$name"); done
  # SQLx reads the committed query data; no database at build time.
  SQLX_OFFLINE=true cargo zigbuild --locked --release --target "$RUST_IMAGE_TARGET" \
    --target-dir "$RUST_TARGET_DIR" "${bin_args[@]}"
  rm -rf "$RUST_CONTEXT"
  mkdir -p "$RUST_CONTEXT/bin"
  # cargo-zigbuild drops the glibc suffix from the output directory.
  for name in "${RUST_BINARIES[@]}"; do
    cp "$RUST_TARGET_DIR/${RUST_IMAGE_TARGET%%.*}/release/$name" "$RUST_CONTEXT/bin/$name"
  done
  # salt-rotator is the worker under the name it starts by (ADR-0005 §3).
  ln "$RUST_CONTEXT/bin/worker" "$RUST_CONTEXT/bin/salt-rotator"
  python3 -I "$ROOT/scripts/ci/image_checks.py" binaries "$RUST_CONTEXT/bin"
  rm -rf "$HOST_BIN_DIR"
  mkdir -p "$HOST_BIN_DIR"
  for name in "${HOST_BINARIES[@]}"; do
    cp "$RUST_TARGET_DIR/${RUST_IMAGE_TARGET%%.*}/release/$name" "$HOST_BIN_DIR/$name"
  done
  python3 -I "$ROOT/scripts/ci/image_checks.py" host-binaries "$HOST_BIN_DIR"
  package rust app "metrilark-app:$tag" "$RUST_CONTEXT" \
    --build-arg "RUNTIME_IMAGE=$RUST_RUNTIME_IMAGE" --build-arg "JOURNAL_IMAGE=$JOURNAL_RUNTIME_IMAGE"
  package rust journal "metrilark-journal:$tag" "$RUST_CONTEXT" \
    --build-arg "RUNTIME_IMAGE=$RUST_RUNTIME_IMAGE" --build-arg "JOURNAL_IMAGE=$JOURNAL_RUNTIME_IMAGE"
}

build_web() {
  local tag="$1"
  # The repository as the context: `pnpm build` type-checks frontend/fixtures,
  # which import docs/contracts/fixtures (web.Dockerfile.dockerignore keeps the rest out).
  package web web "metrilark-web:$tag" "$ROOT" --build-arg "NODE_IMAGE=$NODE_IMAGE"
}

build_caddy() {
  local tag="$1"
  # The context is empty: the image only compiles Caddy and copies it.
  rm -rf "$CADDY_CONTEXT"
  mkdir -p "$CADDY_CONTEXT"
  package caddy caddy "metrilark-caddy:$tag" "$CADDY_CONTEXT" \
    --build-arg "BUILDER_IMAGE=$CADDY_BUILDER_IMAGE" --build-arg "RUNTIME_IMAGE=$CADDY_RUNTIME_IMAGE" \
    --build-arg "CADDY_VERSION=$CADDY_VERSION" --build-arg "CADDY_DNS_MODULE=$CADDY_DNS_MODULE" \
    --build-arg "CADDY_DNS_MODULE_CLOUDFLARE=$CADDY_DNS_MODULE_CLOUDFLARE" \
    --build-arg "REBUILD_EPOCH=$IMAGE_REBUILD_EPOCH"
}

build_control_pg() {
  local tag="$1" context="$ROOT/build/images/control-pg"
  # The context is empty: the image only installs a package.
  rm -rf "$context"
  mkdir -p "$context"
  package control-pg control-pg "metrilark-control-pg:$tag" "$context" \
    --build-arg "POSTGRES_IMAGE=$JOURNAL_RUNTIME_IMAGE" \
    --build-arg "PGBACKREST_VERSION=$PGBACKREST_VERSION" --build-arg "PGBACKREST_PACKAGE=$PGBACKREST_PACKAGE" \
    --build-arg "REBUILD_EPOCH=$IMAGE_REBUILD_EPOCH"
}

build_ch_backup() {
  local tag="$1" context="$ROOT/build/images/ch-backup"
  rm -rf "$context"
  mkdir -p "$context"
  package ch-backup ch-backup "metrilark-ch-backup:$tag" "$context" \
    --build-arg "CLICKHOUSE_BACKUP_IMAGE=$CLICKHOUSE_BACKUP_IMAGE" --build-arg "AGE_VERSION=$AGE_VERSION" \
    --build-arg "AGE_ARCH=amd64" --build-arg "AGE_SHA256=$AGE_SHA256_linux_amd64"
}

package() {
  # $1 Dockerfile, $2 target and check kind, $3 image, $4 context, rest: build args.
  # Built under a temporary reference and tagged only once its checks pass: a
  # content tag left by a failed check would be taken for a good build later.
  local dockerfile="$1" kind="$2" image="$3" context="$4" unchecked
  shift 4
  unchecked="${image%%:*}:unchecked-${image#*:}"
  docker buildx build --platform linux/amd64 --provenance=false --load \
    --file "$ROOT/deploy/images/$dockerfile.Dockerfile" --target "$kind" --tag "$unchecked" "$@" "$context"
  if ! python3 -I "$ROOT/scripts/ci/image_checks.py" image "$kind" "$unchecked"; then
    docker image rm "$unchecked" >/dev/null
    die "$image fails its checks; not tagged"
  fi
  docker tag "$unchecked" "$image"
  docker image rm "$unchecked" >/dev/null
}

main() {
  [[ $# -eq 2 ]] || die "usage: deploy/images/build.sh <rust|web|caddy|control-pg|ch-backup> <tag>"
  local want
  case "$1" in
    caddy | control-pg)
      # Tagged by content, not by release (infra/render.py CONTENT_TAGGED): the
      # tag names exactly the Dockerfile and the pins passed below.
      want="$(python3 -I "$ROOT/infra/render.py" content-tag "$1")"
      [[ "$2" == "$want" ]] || die "$1 is tagged by its content: $want (infra/render.py content-tag $1), got '$2'"
      ;;
    *) [[ "$2" =~ ^[0-9a-f]{7,40}$ ]] || die "the tag is a git sha, got '$2'" ;;
  esac
  case "$1" in
    rust) build_rust "$2" ;;
    web) build_web "$2" ;;
    caddy) build_caddy "$2" ;;
    control-pg) build_control_pg "$2" ;;
    ch-backup) build_ch_backup "$2" ;;
    *) die "unknown image set '$1'" ;;
  esac
}

main "$@"
