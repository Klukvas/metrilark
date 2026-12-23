#!/usr/bin/env bash
# Installs the pinned CI tools that do not come with the toolchain (ADR-0009).
# Node (for npx @redocly/cli), Python 3.11+ and Docker are expected already.
set -euo pipefail
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
# shellcheck source=scripts/ci/versions.sh
source "$(dirname "$0")/versions.sh"

install_crate() {
  # $1 crate, $2 version, $3 command
  if [[ "$($3 --version 2>/dev/null | head -1)" == *"$2"* ]]; then
    echo "$1 $2 already installed"
  else
    cargo install --locked "$1" --version "$2"
  fi
}

install_crate cargo-nextest "$NEXTEST_VERSION" cargo-nextest
install_crate cargo-deny "$DENY_VERSION" cargo-deny

# ------------------------------------------- release binaries (4-14 S5)

platform() {
  local os arch
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m)"
  case "$arch" in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; esac
  case "$os/$arch" in
    darwin/arm64|darwin/amd64|linux/amd64|linux/arm64) printf '%s_%s\n' "$os" "$arch" ;;
    *) echo "install-tools: no pinned release binaries for $os/$arch" >&2; return 1 ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

# $1 URL, $2 expected sha256, $3 destination; a mismatch leaves nothing behind.
download_verified() {
  curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$3" "$1"
  local actual
  actual="$(sha256_of "$3")"
  if [[ "$actual" != "$2" ]]; then
    rm -f "$3"
    echo "install-tools: sha256 mismatch for $1: expected $2, got $actual" >&2
    return 1
  fi
}

installed() {
  # $1 command, $2 version
  [[ "$(SOPS_DISABLE_VERSION_CHECK=1 "$TOOLS_BIN/$1" --version 2>/dev/null | head -1)" == *"$2"* ]]
}

install_sops() {
  local key="SOPS_SHA256_$1" scratch
  if installed sops "$SOPS_VERSION"; then echo "sops $SOPS_VERSION already installed"; return 0; fi
  scratch="$(mktemp -d)"
  download_verified \
    "https://github.com/getsops/sops/releases/download/v$SOPS_VERSION/sops-v$SOPS_VERSION.${1/_/.}" \
    "${!key}" "$scratch/sops" || { rm -rf "$scratch"; return 1; }
  install -m 0755 "$scratch/sops" "$TOOLS_BIN/sops"
  rm -rf "$scratch"
  echo "sops $SOPS_VERSION installed in $TOOLS_BIN"
}

install_age() {
  local key="AGE_SHA256_$1" scratch
  if installed age "$AGE_VERSION" && installed age-keygen "$AGE_VERSION"; then
    echo "age $AGE_VERSION already installed"
    return 0
  fi
  scratch="$(mktemp -d)"
  download_verified \
    "https://github.com/FiloSottile/age/releases/download/v$AGE_VERSION/age-v$AGE_VERSION-${1/_/-}.tar.gz" \
    "${!key}" "$scratch/age.tar.gz" || { rm -rf "$scratch"; return 1; }
  tar -xzf "$scratch/age.tar.gz" -C "$scratch" age/age age/age-keygen
  install -m 0755 "$scratch/age/age" "$TOOLS_BIN/age"
  install -m 0755 "$scratch/age/age-keygen" "$TOOLS_BIN/age-keygen"
  rm -rf "$scratch"
  echo "age $AGE_VERSION installed in $TOOLS_BIN"
}

PLATFORM="$(platform)"
mkdir -p "$TOOLS_BIN"
install_sops "$PLATFORM"
install_age "$PLATFORM"
