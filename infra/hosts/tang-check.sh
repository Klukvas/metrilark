#!/usr/bin/env bash
# Writes metrilark_tang_up (1: Tang on the secondary answered /adv) into
# node_exporter's textfile directory (4-09 S13b). Run by main's timer:
#   tang-check.sh <tang url> <textfile directory>
set -euo pipefail

url="$1"
directory="$2"
up=0
if curl --fail --silent --show-error --max-time 10 --output /dev/null "$url/adv"; then
  up=1
fi
partial="$directory/.metrilark_tang.prom.$$"
{
  echo "# HELP metrilark_tang_up Whether main reached Tang, its unattended LUKS unlock."
  echo "# TYPE metrilark_tang_up gauge"
  echo "metrilark_tang_up $up"
} >"$partial"
chmod 0644 "$partial" # the unit's umask must not hide the file from node_exporter
# A rename, so node_exporter never reads half a file.
mv -f "$partial" "$directory/metrilark_tang.prom"
