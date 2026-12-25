#!/usr/bin/env bash
# Installs what deploy/images/build.sh needs for the Rust images on a fresh
# machine (stage 6, release workflow): the Rust target of the images,
# cargo-zigbuild and zig at the versions of scripts/ci/versions.sh.
#
#   scripts/deploy/install-build-tools.sh            install, print the zig directory
#   scripts/deploy/install-build-tools.sh --dry-run  print what it would install
#
# cargo-zigbuild comes from crates.io with its lockfile (`cargo install
# --locked`). zig comes from ziglang.org and links the production binaries, so
# its tarball is checked against a digest pinned in the repository
# (ZIG_SHA256_<arch>_<os> below), never against one read from the same site. A
# platform without a pinned digest is refused before anything is installed; a
# mismatch leaves nothing behind. Under GitHub Actions the zig directory is
# appended to $GITHUB_PATH.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# A digest never comes from the environment: only the repository pins it.
unset ZIG_SHA256_x86_64_linux ZIG_SHA256_aarch64_linux ZIG_SHA256_aarch64_macos ZIG_SHA256_x86_64_macos
# shellcheck source=scripts/ci/versions.sh
source "$ROOT/scripts/ci/versions.sh"

# sha256 of zig-x86_64-linux-$ZIG_VERSION.tar.xz, the only platform the release
# workflow builds on. Other platforms stay unpinned and are refused. Empty or
# malformed means not pinned: the script refuses (fails closed).
# Verified: minisign signature against the vendor key from two channels, equal to the vendor's release index; change it together with ZIG_VERSION.
# shellcheck disable=SC2034  # read by name in zig_pin
ZIG_SHA256_x86_64_linux="3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a"

ZIG_DOWNLOAD_PREFIX="https://ziglang.org/download/$ZIG_VERSION"
ZIG_HOME="${METRILARK_ZIG_HOME:-$HOME/.local/share/metrilark/zig-$ZIG_VERSION}"
# The Rust target without the glibc suffix cargo-zigbuild understands.
RUST_TARGET="${RUST_IMAGE_TARGET%%.*}"

ZIG_SCRATCH=""
trap 'rm -rf "$ZIG_SCRATCH"' EXIT

die() { echo "install-build-tools: $*" >&2; exit 1; }

zig_platform() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os/$arch" in
    Linux/x86_64) echo x86_64-linux ;;
    Linux/aarch64) echo aarch64-linux ;;
    Darwin/arm64) echo aarch64-macos ;;
    Darwin/x86_64) echo x86_64-macos ;;
    *) die "no zig build for $os/$arch" ;;
  esac
}

# $1 platform: prints the pinned sha256 of its tarball, or fails.
zig_pin() {
  local name="ZIG_SHA256_${1//-/_}"
  local pin="${!name:-}"
  [[ -n "$pin" ]] || die "zig digest not pinned: set $name in scripts/deploy/install-build-tools.sh"
  [[ "$pin" =~ ^[0-9a-f]{64}$ ]] || die "$name is not a sha256: '$pin'"
  echo "$pin"
}

sha256_of() {
  if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

install_rust_target() {
  rustup target add "$RUST_TARGET"
}

install_cargo_zigbuild() {
  # The same probe as deploy/images/build.sh: `cargo zigbuild --version` is
  # rejected by the build arguments and prints nothing on stdout.
  if [[ "$(cargo-zigbuild --version 2>/dev/null | head -1)" == *"$CARGO_ZIGBUILD_VERSION"* ]]; then
    echo "cargo-zigbuild $CARGO_ZIGBUILD_VERSION already installed"
    return 0
  fi
  cargo install --locked cargo-zigbuild --version "$CARGO_ZIGBUILD_VERSION"
}

install_zig() {
  local platform scratch url sha actual
  if [[ "$("$ZIG_HOME/zig" version 2>/dev/null)" == "$ZIG_VERSION" ]]; then
    echo "zig $ZIG_VERSION already installed in $ZIG_HOME"
    return 0
  fi
  platform="$(zig_platform)"
  sha="$(zig_pin "$platform")"
  url="$ZIG_DOWNLOAD_PREFIX/zig-$platform-$ZIG_VERSION.tar.xz"
  scratch="$(mktemp -d)"
  ZIG_SCRATCH="$scratch"
  curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$scratch/zig.tar.xz" "$url"
  actual="$(sha256_of "$scratch/zig.tar.xz")"
  [[ "$actual" == "$sha" ]] || die "sha256 mismatch for $url: pinned $sha, got $actual"
  mkdir -p "$scratch/unpacked"
  tar -xJf "$scratch/zig.tar.xz" -C "$scratch/unpacked" --strip-components=1
  [[ "$("$scratch/unpacked/zig" version)" == "$ZIG_VERSION" ]] || die "the unpacked zig is not $ZIG_VERSION"
  rm -rf "$ZIG_HOME"
  mkdir -p "$(dirname "$ZIG_HOME")"
  mv "$scratch/unpacked" "$ZIG_HOME"
  echo "zig $ZIG_VERSION installed in $ZIG_HOME"
}

main() {
  local platform pin
  platform="$(zig_platform)"
  case "${1:-}" in
    --dry-run)
      pin="$( (zig_pin "$platform") 2>/dev/null || echo 'NOT PINNED')"
      echo "would install: rust target $RUST_TARGET; cargo-zigbuild $CARGO_ZIGBUILD_VERSION (crates.io, --locked);" \
        "zig $ZIG_VERSION ($platform, sha256 $pin) from $ZIG_DOWNLOAD_PREFIX into $ZIG_HOME"
      return 0
      ;;
    "") ;;
    *) die "usage: scripts/deploy/install-build-tools.sh [--dry-run]" ;;
  esac
  # An unpinned zig is refused before anything else is installed.
  zig_pin "$platform" >/dev/null
  install_rust_target
  install_cargo_zigbuild
  install_zig
  if [[ -n "${GITHUB_PATH:-}" ]]; then
    echo "$ZIG_HOME" >>"$GITHUB_PATH"
  fi
  echo "$ZIG_HOME"
}

main "$@"
