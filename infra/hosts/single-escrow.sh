#!/usr/bin/env bash
# Escrow of the secrets the single host generated (stage 6, docs/plans/stage-6/single-host.md п. 5):
# encrypts the file to the owner's age PUBLIC key and puts the ciphertext into
# the pg backup bucket as escrow/generated-<UTC>.env.age. Without it a lost
# server also loses the pgBackRest cipher and every password.
#
#   host/single-escrow.sh <generated.env> [--force] [--dry-run|--check]
#
# Called by scripts/deploy/host-deploy.sh (step secrets) as root from the
# release's node directory, after the secrets were generated. Does nothing when
# the file is the one already escrowed (--force: always). Never prints a secret
# and never puts one on a command line: the S3 login goes to curl through its
# configuration on stdin. The private half of the key never exists on the host;
# this refuses a recipient file that holds one.
#
# Where things come from (all under /etc/metrilark/store or the release):
#   recipient   the key PINNED at bootstrap (/etc/metrilark/escrow-recipient, root-owned); store/issued.env
#               clickhouse-backup-age-recipient or OWNER_RECOVERY_AGE_RECIPIENT, if present, must equal it
#   S3 login    store/issued.env  s3-backup-access-key-id=…  s3-backup-secret-key=…
#               (or the same names under /etc/metrilark/secrets)
#   bucket      host/backup.env of the release: PG_BUCKET, BACKUP_ENDPOINT, BACKUP_REGION
# Exit: 0 ok or unchanged; 1 usage; 2 an input is missing or wrong, nothing sent; 3 encrypt or upload failed.
# Log: `step <name>: <what>`, then `result: ok key=<object>` | `result: unchanged` | `result: failed step=… exit=…`.
set -euo pipefail

NODE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
STORE_DIR=/etc/metrilark/store
SECRETS_DIR=/etc/metrilark/secrets
WORK_PARENT=/run
RECIPIENT_NAME=clickhouse-backup-age-recipient
ACCESS_KEY_NAME=s3-backup-access-key-id
SECRET_KEY_NAME=s3-backup-secret-key
# A native age public key: age1 + 58 bech32 characters (X25519). The host's age is Debian 13's 1.2.x, which has
# no post-quantum keys; plugin recipients (age1yubikey1…) would make age run a plugin from PATH: both refused.
RECIPIENT_SHAPE='^age1[02-9ac-hj-np-z]{58}$'
PIN_FILE=/etc/metrilark/escrow-recipient
CREDENTIAL_SHAPE='^[A-Za-z0-9/+=._-]+$'
AGE_MAGIC='age-encryption.org/v1'
EMPTY_PAYLOAD_SHA256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855

DRY_RUN=0
FORCE=0
INPUT_FILE=""
RECIPIENT_FILE=""
CURRENT_STEP=start
WORK=""
RECIPIENT=""
ACCESS_KEY=""
SECRET_KEY=""
OBJECT_URL=""
OBJECT_KEY=""

fail() { echo "single-escrow: $2" >&2; exit "$1"; }
die() { fail 2 "$*"; }

on_exit() {
  local status=$?
  [[ -z "$WORK" ]] || rm -rf "$WORK"
  if ((status != 0)); then
    echo "result: failed step=$CURRENT_STEP exit=$status"
  fi
}
trap on_exit EXIT

step() {
  CURRENT_STEP="$1"
  echo "step $1: $2"
}

usage() {
  echo "usage: host/single-escrow.sh <generated.env> [--force] [--recipient-file F] [--store-dir D] [--work-dir D] [--dry-run|--check]" >&2
  exit 1
}

parse_arguments() {
  while (($#)); do
    case "$1" in
      --dry-run | --check) DRY_RUN=1 ;;
      --force) FORCE=1 ;;
      --recipient-file) (($# >= 2)) || usage; RECIPIENT_FILE="$2"; shift ;;
      --store-dir) (($# >= 2)) || usage; STORE_DIR="$2"; shift ;;
      --pin-file) (($# >= 2)) || usage; PIN_FILE="$2"; shift ;;
      --work-dir) (($# >= 2)) || usage; WORK_PARENT="$2"; shift ;;
      -*) usage ;;
      *) [[ -z "$INPUT_FILE" ]] || usage; INPUT_FILE="$1" ;;
    esac
    shift
  done
  [[ -n "$INPUT_FILE" ]] || usage
}

file_mode() { stat -c '%a' "$1" 2>/dev/null || stat -f '%Lp' "$1"; }

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

dotenv_value() {
  # $1 file, $2 name -> the value of the first NAME=value line, one pair of quotes removed. Never echoed by the caller.
  local value
  [[ -f "$1" ]] || return 0
  value="$(awk -v name="$2" 'index($0, name "=") == 1 { print substr($0, length(name) + 2); exit }' "$1")"
  if [[ "$value" =~ ^\"(.*)\"$ || "$value" =~ ^\'(.*)\'$ ]]; then value="${BASH_REMATCH[1]}"; fi
  printf '%s' "$value"
}

named_value() {
  # $1 name: issued.env of the store first, then the file of that name in the secrets directory.
  local value
  value="$(dotenv_value "$STORE_DIR/issued.env" "$1")"
  if [[ -z "$value" && -f "$SECRETS_DIR/$1" ]]; then
    value="$(head -n 1 "$SECRETS_DIR/$1")"
  fi
  printf '%s' "$value"
}

step_inputs() {
  step inputs "the generated file is a private regular file of this user; the node knows its bucket"
  [[ -f "$INPUT_FILE" && ! -L "$INPUT_FILE" ]] || die "$INPUT_FILE is not a regular file"
  [[ -O "$INPUT_FILE" ]] || die "$INPUT_FILE is not owned by the user running this"
  (($(file_mode "$INPUT_FILE") % 100 == 0)) || die "$INPUT_FILE is readable by group or others (mode $(file_mode "$INPUT_FILE")); it must be 0600"
  [[ -s "$INPUT_FILE" ]] || die "$INPUT_FILE is empty"
  # Both identity families are refused: native (also post-quantum) and plugin.
  local identity_status=0
  grep -Eq 'AGE-(SECRET-KEY|PLUGIN)-' "$INPUT_FILE" || identity_status=$?
  case "$identity_status" in
    0) die "$INPUT_FILE holds an age identity (private key); the private half never lives on the host" ;;
    1) ;;
    *) die "cannot read $INPUT_FILE to check it for an age identity" ;;
  esac
  [[ -f "$NODE_DIR/host/backup.env" ]] || die "no $NODE_DIR/host/backup.env: run this from a release's host directory"
  # PG_BUCKET, BACKUP_ENDPOINT, BACKUP_REGION (rendered, no secrets).
  # shellcheck source=/dev/null
  . "$NODE_DIR/host/backup.env"
  [[ -n "${PG_BUCKET:-}" && "${BACKUP_ENDPOINT:-}" == https://* && -n "${BACKUP_REGION:-}" ]] \
    || die "host/backup.env lacks PG_BUCKET, an https BACKUP_ENDPOINT or BACKUP_REGION"
  case "$PG_BUCKET$BACKUP_REGION" in *PENDING* | *.invalid*) die "host/backup.env still has placeholder values" ;; esac
}

step_recipient() {
  step recipient "the key pinned at bootstrap is the only recipient; the deploy channel may not change it"
  local offered=""
  [[ -f "$PIN_FILE" ]] || die "no pinned recipient $PIN_FILE: run single-bootstrap.sh with --escrow-recipient (the owner's age public key); nothing was escrowed"
  RECIPIENT="$(head -n 1 "$PIN_FILE")"
  check_recipient "the pinned recipient" "$RECIPIENT"
  # What the deploy channel or an operator offers must agree with the pin, or the escrow stops.
  if [[ -n "$RECIPIENT_FILE" ]]; then
    [[ -f "$RECIPIENT_FILE" ]] || die "no recipient file $RECIPIENT_FILE"
    offered="$(head -n 1 "$RECIPIENT_FILE")"
  else
    offered="$(named_value "$RECIPIENT_NAME")"
    [[ -n "$offered" ]] || offered="$(dotenv_value "$STORE_DIR/issued.env" OWNER_RECOVERY_AGE_RECIPIENT)"
  fi
  if [[ -n "$offered" ]]; then
    check_recipient "the offered recipient" "$offered"
    [[ "$offered" == "$RECIPIENT" ]] || die "the recipient offered (${offered:0:10}…) is not the pinned one (${RECIPIENT:0:10}…): refusing; to change the key run single-bootstrap.sh again"
  fi
  echo "  ok: recipient ${RECIPIENT:0:10}…"
}

check_recipient() {
  # $1 what it is called, $2 the text. Only a native public key: age would run age-plugin-* from PATH, as root, for a plugin one.
  [[ "$2" =~ $RECIPIENT_SHAPE ]] || die "$1 is not a native age public key (age1 + 58 characters; a private, plugin or post-quantum key is refused)"
}

step_login() {
  step login "S3 login of the backup project (read here, never printed)"
  ACCESS_KEY="$(named_value "$ACCESS_KEY_NAME")"
  SECRET_KEY="$(named_value "$SECRET_KEY_NAME")"
  [[ -n "$ACCESS_KEY" && -n "$SECRET_KEY" ]] || die "no $ACCESS_KEY_NAME / $SECRET_KEY_NAME in $STORE_DIR/issued.env or $SECRETS_DIR"
  [[ "$ACCESS_KEY" =~ $CREDENTIAL_SHAPE && "$SECRET_KEY" =~ $CREDENTIAL_SHAPE ]] || die "the S3 login has characters a login never has"
  echo "  ok: login present"
}

escrow_state() {
  # What was escrowed: the file AND the key it went to, so a changed recipient is escrowed again.
  printf '%s %s\n' "$(sha256_of "$INPUT_FILE")" "$RECIPIENT" | if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1
}

unchanged() {
  [[ $FORCE -eq 0 && -f "$STORE_DIR/escrow.sha256" && "$(cat "$STORE_DIR/escrow.sha256")" == "$(escrow_state)" ]]
}

step_change() {
  step change "escrow only what changed since the last upload"
  if unchanged; then
    echo "  ok: $INPUT_FILE is already escrowed"
    echo "result: unchanged"
    exit 0
  fi
  echo "  ok: new or changed"
}

step_encrypt() {
  step encrypt "age to the public key, into a private directory in memory"
  OBJECT_KEY="escrow/generated-$(date -u +%Y%m%dT%H%M%SZ).env.age"
  OBJECT_URL="${BACKUP_ENDPOINT%/}/$PG_BUCKET/$OBJECT_KEY"
  if ((DRY_RUN)); then
    echo "  would: age -r <recipient> -o <temp>/escrow.age $INPUT_FILE"
    return
  fi
  WORK="$(umask 077 && mktemp -d "$WORK_PARENT/metrilark-escrow.XXXXXX")"
  age --recipient "$RECIPIENT" --output "$WORK/escrow.age" "$INPUT_FILE" || fail 3 "age failed"
  [[ -s "$WORK/escrow.age" && "$(head -c ${#AGE_MAGIC} "$WORK/escrow.age")" == "$AGE_MAGIC" ]] || fail 3 "the ciphertext is not an age file"
  echo "  ok: $(wc -c <"$WORK/escrow.age" | tr -d ' ') bytes of ciphertext"
}

# curl with the S3 login on its stdin configuration: not in the process list, not in a file.
signed_curl() {
  printf 'user = "%s:%s"\n' "$ACCESS_KEY" "$SECRET_KEY" \
    | curl --config - --silent --show-error --fail --proto '=https' --tlsv1.2 --max-time 300 \
      --aws-sigv4 "aws:amz:$BACKUP_REGION:s3" "$@"
}

step_upload() {
  step upload "PUT $OBJECT_KEY into the pg bucket"
  if ((DRY_RUN)); then
    echo "  would: PUT $OBJECT_URL (SigV4, https only)"
    return
  fi
  local digest
  digest="$(sha256_of "$WORK/escrow.age")"
  signed_curl -H "x-amz-content-sha256: $digest" -H "Expect:" -T "$WORK/escrow.age" "$OBJECT_URL" >/dev/null \
    || fail 3 "the upload of $OBJECT_KEY failed"
  echo "  ok: uploaded"
}

step_verify() {
  step verify "the bucket reports the object with the size we sent"
  if ((DRY_RUN)); then
    echo "  would: HEAD $OBJECT_URL and compare the size"
    return
  fi
  local headers sent got
  sent="$(wc -c <"$WORK/escrow.age" | tr -d ' ')"
  headers="$(signed_curl --head -H "x-amz-content-sha256: $EMPTY_PAYLOAD_SHA256" "$OBJECT_URL")" \
    || fail 3 "the bucket does not show $OBJECT_KEY after the upload"
  got="$(grep -i '^content-length:' <<<"$headers" | tr -dc '0-9')"
  [[ "$got" == "$sent" ]] || fail 3 "the bucket holds $got bytes of $OBJECT_KEY, we sent $sent"
  echo "  ok: $got bytes"
}

step_record() {
  step record "remember what is escrowed (a hash of the file, 0600, in the store)"
  if ((DRY_RUN)); then
    echo "  would: write $STORE_DIR/escrow.sha256 and append $STORE_DIR/escrow.log"
    return
  fi
  (
    umask 077
    escrow_state >"$STORE_DIR/escrow.sha256.partial"
    mv -f "$STORE_DIR/escrow.sha256.partial" "$STORE_DIR/escrow.sha256"
    echo "$(date -u +%Y-%m-%dT%H:%M:%SZ) $OBJECT_KEY $(wc -c <"$WORK/escrow.age" | tr -d ' ') bytes" >>"$STORE_DIR/escrow.log"
  )
}

main() {
  parse_arguments "$@"
  ((DRY_RUN)) && echo "dry run: nothing is sent or written"
  step_inputs
  step_recipient
  step_login
  step_change
  step_encrypt
  step_upload
  step_verify
  step_record
  echo "result: ok key=$OBJECT_KEY"
}

main "$@"
