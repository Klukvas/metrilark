#!/usr/bin/env bash
# Offline checks of infra/ (4-09 S1, S3): every root initialises from its lock
# file, validates and plans; the environments plan with every optional
# resource on (the drill VM), and their plan JSON stays in build/infra/plans
# for scripts/ci/infra_policy.py. The probe plans its six resources with placeholder
# credentials behind the dead proxy, and its negative control (a data source
# that must read the API) fails on that proxy. Needs the provider registry for
# the first init only; never a provider API.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TOFU="$ROOT/infra/tofu.sh"
PLAN_DIR="$ROOT/build/infra/plans"
ROOTS=(staging production probe)
PROBE_RESOURCES='["aws_s3_bucket.probe","aws_s3_bucket_lifecycle_configuration.probe","aws_s3_bucket_object_lock_configuration.probe","aws_s3_bucket_versioning.probe","hcloud_firewall.probe","hcloud_server.probe"]'

fail() { echo "infra/check.sh: $*" >&2; exit 1; }

mkdir -p "$PLAN_DIR"
rm -f "$PLAN_DIR"/*.json
trap 'rm -f "$PLAN_DIR"/*.tfplan' EXIT

for root in "${ROOTS[@]}"; do
  "$TOFU" "$root" init -lockfile=readonly -no-color >/dev/null
  "$TOFU" "$root" validate -no-color >/dev/null || fail "$root: tofu validate failed"
  # The environments plan with every optional resource on, so infra-policy sees all of them.
  plan_variables=()
  case "$root" in staging|production) plan_variables=(-var drill_vm_enabled=true) ;; esac
  "$TOFU" "$root" plan -no-color ${plan_variables[@]+"${plan_variables[@]}"} -out="$PLAN_DIR/$root.tfplan" >/dev/null \
    || fail "$root: plan -refresh=false failed"
  "$TOFU" "$root" show -json "$PLAN_DIR/$root.tfplan" >"$PLAN_DIR/$root.json"
  echo "$root: validate and plan -refresh=false passed"
done

python3 -I - "$PLAN_DIR/probe.json" "$PROBE_RESOURCES" <<'PY'
import json
import sys

plan = json.load(open(sys.argv[1]))
expected = json.loads(sys.argv[2])
created = sorted(change["address"] for change in plan.get("resource_changes", [])
                 if change["change"]["actions"] == ["create"])
if created != expected:
    sys.exit(f"probe: planned {created}, expected {expected}")
servers = [change for change in plan["resource_changes"] if change["type"] == "hcloud_server"]
if any(change["change"]["after"].get("backups") is not False for change in servers):
    sys.exit("probe: a server plans provider backups")
print(f"probe: {len(created)} resources planned, provider backups off")
PY

control_log="$PLAN_DIR/negative-control.log"
if "$TOFU" probe plan -no-color -var reach_api=true >"$control_log" 2>&1; then
  fail "negative control: a data source read the API, the wrapper is not offline"
fi
tr "\n" " " <"$control_log" | grep -q "dial tcp 127.0.0.1:9: connect: connection refused" \
  || { cat "$control_log" >&2; fail "negative control failed for another reason than the dead proxy"; }
rm -f "$control_log"
echo "negative control: an API read fails on the dead proxy"
