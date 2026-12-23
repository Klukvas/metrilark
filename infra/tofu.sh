#!/usr/bin/env bash
# OpenTofu for infra/, offline only (4-09 S1). Usage:
#   infra/tofu.sh <staging|production|probe> <command> [args...]
#
# 4-09 never touches a provider (O-1, O-9): no apply, import, refresh or state
# commands, no backend, no real credentials. This wrapper enforces that:
#   - it installs the pinned binary (infra/versions.sh) after a sha256 check;
#   - only version, init, validate, plan, show, providers and fmt pass;
#   - init never configures a backend, plan never refreshes;
#   - provider credentials are always placeholders, whatever the caller's
#     environment holds, and validate/plan/show run behind a dead proxy, so a
#     provider that tried to reach its API would fail instead of calling it.
# Registry downloads (init, providers lock) are the only network use.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
# shellcheck source=infra/versions.sh
source "$ROOT/infra/versions.sh"
TOOLS_BIN="${METRILARK_TOOLS_BIN:-$HOME/.local/share/metrilark/bin}"
PLUGIN_CACHE="${METRILARK_TOFU_PLUGIN_CACHE:-$HOME/.local/share/metrilark/tofu-plugins}"
DEAD_PROXY="http://127.0.0.1:9"
# hcloud checks the token's length (64) before anything else; zeros are no token.
PLACEHOLDER_HCLOUD_TOKEN="$(printf '0%.0s' {1..64})"
PLACEHOLDER_S3_KEY="placeholder-not-a-key"

die() { echo "infra/tofu.sh: $*" >&2; exit 2; }

platform() {
  local os arch
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m)"
  case "$arch" in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; esac
  case "$os/$arch" in
    darwin/arm64|darwin/amd64|linux/amd64|linux/arm64) printf '%s_%s\n' "$os" "$arch" ;;
    *) die "no pinned OpenTofu for $os/$arch" ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

install_tofu() {
  local version_line
  version_line="$("$TOOLS_BIN/tofu" version 2>/dev/null | head -1 || true)"
  [[ "$version_line" == "OpenTofu v$OPENTOFU_VERSION" ]] && return 0
  local target key scratch archive actual
  target="$(platform)"
  key="OPENTOFU_SHA256_$target"
  scratch="$(mktemp -d)"
  archive="$scratch/tofu.tar.gz"
  curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$archive" \
    "https://github.com/opentofu/opentofu/releases/download/v$OPENTOFU_VERSION/tofu_${OPENTOFU_VERSION}_${target}.tar.gz"
  actual="$(sha256_of "$archive")"
  if [[ "$actual" != "${!key}" ]]; then
    rm -rf "$scratch"
    die "sha256 mismatch for OpenTofu $OPENTOFU_VERSION $target: expected ${!key}, got $actual"
  fi
  tar -xzf "$archive" -C "$scratch" tofu
  mkdir -p "$TOOLS_BIN"
  install -m 0755 "$scratch/tofu" "$TOOLS_BIN/tofu"
  rm -rf "$scratch"
  echo "OpenTofu $OPENTOFU_VERSION installed in $TOOLS_BIN" >&2
}

root_dir() {
  case "$1" in
    staging|production) printf '%s\n' "$ROOT/infra/envs/$1" ;;
    probe) printf '%s\n' "$ROOT/infra/probe" ;;
    *) die "unknown root '$1' (staging, production or probe)" ;;
  esac
}

# Arguments a command may never carry, whatever else it is given.
refuse_arguments() {
  local argument
  for argument in "$@"; do
    case "$argument" in
      -backend=true|-backend-config*|-reconfigure|-migrate-state|-force-copy)
        die "init never configures a backend in 4-09: $argument" ;;
      -refresh=true|-refresh-only|-destroy|-replace=*|-target=*)
        die "plan only plans new resources without refresh in 4-09: $argument" ;;
    esac
  done
}

# One placeholder key per Object Storage project (infra/envs/*/providers.tf).
placeholder_s3_keys() {
  local project entries=()
  for project in backup exports evidence repo2; do
    entries+=("\"$project\":{\"access_key\":\"$PLACEHOLDER_S3_KEY\",\"secret_key\":\"$PLACEHOLDER_S3_KEY\"}")
  done
  local IFS=,
  printf '{%s}\n' "${entries[*]}"
}

offline_environment() {
  export HTTPS_PROXY="$DEAD_PROXY" HTTP_PROXY="$DEAD_PROXY" https_proxy="$DEAD_PROXY" http_proxy="$DEAD_PROXY"
  export NO_PROXY="" no_proxy=""
}

main() {
  (($# >= 2)) || die "usage: infra/tofu.sh <staging|production|probe> <command> [args...]"
  local root="$1" command="$2" dir
  shift 2
  dir="$(root_dir "$root")"
  # Refusals come before the install: a refused call downloads nothing.
  case "$command" in
    version|fmt|init|validate|show|plan) ;;
    providers) [[ "${1:-}" == lock || "${1:-}" == schema ]] || die "only 'providers lock' and 'providers schema' pass" ;;
    *) die "'$command' is not allowed in 4-09 (no apply, import, refresh or state commands)" ;;
  esac
  refuse_arguments "$@"

  # Nothing the caller exported reaches a provider.
  unset HCLOUD_TOKEN AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN AWS_PROFILE
  while IFS= read -r name; do unset "$name"; done < <(env | sed -n 's/^\(TF_VAR_[A-Za-z0-9_]*\)=.*/\1/p')
  export TF_VAR_hcloud_token="$PLACEHOLDER_HCLOUD_TOKEN" TF_VAR_hcloud_dns_token="$PLACEHOLDER_HCLOUD_TOKEN"
  export TF_VAR_s3_access_key="$PLACEHOLDER_S3_KEY" TF_VAR_s3_secret_key="$PLACEHOLDER_S3_KEY"
  TF_VAR_s3_keys="$(placeholder_s3_keys)"
  export TF_VAR_s3_keys
  export TF_DATA_DIR="$ROOT/build/infra/tofu/$root" TF_PLUGIN_CACHE_DIR="$PLUGIN_CACHE"
  export TF_IN_AUTOMATION=1 TF_INPUT=0
  mkdir -p "$TF_DATA_DIR" "$TF_PLUGIN_CACHE_DIR"
  install_tofu

  local tofu=("$TOOLS_BIN/tofu" "-chdir=$dir")
  case "$command" in
    version|fmt) exec "${tofu[@]}" "$command" "$@" ;;
    init) exec "${tofu[@]}" init -backend=false -input=false "$@" ;;
    providers) exec "${tofu[@]}" providers "$@" ;;
    validate|show) offline_environment; exec "${tofu[@]}" "$command" "$@" ;;
    plan) offline_environment; exec "${tofu[@]}" plan -refresh=false -lock=false -input=false "$@" ;;
  esac
}

main "$@"
