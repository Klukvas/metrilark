#!/usr/bin/env bash
# Renders config/pgbackrest/pgbackrest.conf.tmpl (4-07 S7).
#
#   pgbackrest_conf.sh <template> <values-dir> <output>
#
# Every @NAME@ of the template is replaced by the content of
# <values-dir>/<name in lower case>; a missing or empty value, or one with
# characters a pgBackRest option cannot hold, stops the render before the
# output exists. The output is written 0600 and moved into place at once.
set -euo pipefail

template="${1:?template}"
values="${2:?values directory}"
output="${3:?output}"

fail() { echo "pgbackrest_conf: $*" >&2; exit 1; }

render() {
  local line name file value
  while IFS= read -r line || [[ -n "$line" ]]; do
    while [[ "$line" =~ @([A-Z0-9_]+)@ ]]; do
      name="${BASH_REMATCH[1]}"
      file="$values/$(printf '%s' "$name" | tr '[:upper:]' '[:lower:]')"
      [[ -r "$file" ]] || fail "no value for $name"
      value="$(<"$file")"
      [[ "$value" =~ ^[A-Za-z0-9._/:+=-]+$ ]] || fail "value of $name is empty or not a plain option value"
      line="${line//@"$name"@/$value}"
    done
    printf '%s\n' "$line"
  done < "$template"
}

umask 077
partial="$output.partial"
render > "$partial" || { rm -f "$partial"; exit 1; }
mv -f "$partial" "$output"
