#!/usr/bin/env bash
# OpenTofu with the environment's state, which is never open outside one
# run (4-09 S15, D-7):
#
#   infra/state.sh <staging|production> path                   where the encrypted state lives
#   infra/state.sh <staging|production> <command> [--initial] [args...]
#
# Between runs the state exists only encrypted with SOPS/age for the
# recipients of the environment's bundle (values age.recipients): a local
# copy in METRILARK_STATE_DIR (default ~/.local/share/metrilark/state, never
# inside the repository) and, after every change, an object under sops/ of
# the evidence bucket (scripts/release_evidence.py state). One run decrypts
# it into a 0700 temporary directory, runs infra/tofu.sh there with -state,
# encrypts the result if the command changed it and removes the directory,
# whatever the exit. --initial is the only way to start without a state:
# a lost local copy must come back from sops/, not be planned anew.
#
# infra/tofu.sh decides which commands run: in 4-09 plan and show only.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
STATE_DIR="${METRILARK_STATE_DIR:-$HOME/.local/share/metrilark/state}"
PLAIN_NAME=terraform.tfstate

die() { echo "infra/state.sh: $*" >&2; exit 2; }

sha256_of() {
  if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

recipients() {
  # The environment's SOPS recipients, the same as its bundle's.
  python3 -I -c 'import sys, tomllib
print(tomllib.load(open(sys.argv[1], "rb"))["age"]["recipients"])' "$ROOT/infra/envs/$1/values.toml"
}

encrypted_path() {
  local directory
  directory="$(mkdir -p "$STATE_DIR" && cd "$STATE_DIR" && pwd -P)"
  case "$directory/" in
    "$(cd "$ROOT" && pwd -P)/"*) die "METRILARK_STATE_DIR is inside the repository: $directory" ;;
  esac
  printf '%s/%s.tfstate.sops.json\n' "$directory" "$1"
}

encrypt() {
  # $1 environment, $2 open state, $3 encrypted target
  local list
  list="$(recipients "$1")"
  [[ "$list" == age1* && "$list" != *placeholder* ]] || die "$1 has no SOPS recipients yet (values age.recipients, K-1)"
  # The recipients are the environment's; no creation rule of .sops.yaml applies.
  sops --config /dev/null encrypt --age "$list" --input-type json --output-type json "$2" >"$3.new"
  mv "$3.new" "$3"
}

upload() {
  # $1 environment, $2 encrypted state
  local bundle="$ROOT/deploy/secrets/$1.enc.env"
  sops decrypt --input-type dotenv --output-type dotenv "$bundle" \
    | python3 -I "$ROOT/scripts/release_evidence.py" state --environment "$1" --file "$2" \
    || die "the encrypted state is kept in $2 but did not reach sops/: run the upload again"
}

run() {
  local environment="$1" command="$2" initial=0 arguments=()
  shift 2
  local argument
  for argument in "$@"; do
    if [[ "$argument" == --initial ]]; then initial=1; else arguments+=("$argument"); fi
  done
  local encrypted scratch plain before after status=0
  encrypted="$(encrypted_path "$environment")"
  scratch="$(umask 077 && mktemp -d "${TMPDIR:-/tmp}/metrilark-state.XXXXXX")"
  # shellcheck disable=SC2064 # the path is fixed now
  trap "rm -rf '$scratch'" EXIT INT TERM
  plain="$scratch/$PLAIN_NAME"
  if [[ -f "$encrypted" ]]; then
    ((initial == 0)) || die "--initial, but $encrypted exists"
    sops decrypt --input-type json --output-type json "$encrypted" >"$plain"
    before="$(sha256_of "$plain")"
  else
    ((initial == 1)) || die "no state at $encrypted: fetch the latest sops/$environment/state/ object, or pass --initial for the first apply"
    before=none
  fi

  # A failed command may still have changed the state (a partial apply):
  # it is kept all the same, and the command's status is the script's.
  case "$command" in
    show) "$ROOT/infra/tofu.sh" "$environment" show ${arguments[@]+"${arguments[@]}"} "$plain" || status=$? ;;
    *) "$ROOT/infra/tofu.sh" "$environment" "$command" "-state=$plain" ${arguments[@]+"${arguments[@]}"} || status=$? ;;
  esac

  after=none
  [[ -f "$plain" ]] && after="$(sha256_of "$plain")"
  if [[ "$after" != "$before" ]]; then
    [[ "$after" != none ]] || die "the command removed the state; $encrypted is unchanged"
    encrypt "$environment" "$plain" "$encrypted"
    upload "$environment" "$encrypted"
    echo "infra/state.sh: state of $environment changed, encrypted to $encrypted and put under sops/" >&2
  fi
  return "$status"
}

main() {
  (($# >= 2)) || die "usage: infra/state.sh <staging|production> path | <command> [--initial] [args...]"
  case "$1" in staging|production) ;; *) die "unknown environment '$1'" ;; esac
  if [[ "$2" == path ]]; then
    encrypted_path "$1"
    return
  fi
  run "$@"
}

main "$@"
