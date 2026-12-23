#!/usr/bin/env bash
# The whole 4-09 dry-run in one command (4-09 S17), offline:
#
#   scripts/ci/infra_dryrun.sh
#
#   1. render     infra/render.py of staging and production (Compose interpolation included);
#   2. tofu       infra/check.sh: init from the lock files, validate, plan -refresh=false of
#                 both roots and the probe with placeholder credentials behind a dead proxy,
#                 and its negative control (S1: plan without the API works);
#   3. rules      infra-policy on the plans and the rendered nodes, infra-parity, infra-secrets;
#   4. release    release-order: scripts/release.sh --dry-run of both environments, rollback
#                 included, against the rollout order;
#   5. negatives  every offline test suite of 4-09 at its CI floor: each rule's negative
#                 example must still be refused.
#
# Network: the provider registry on the first `tofu init` and PyPI for the CI
# venv only; never a provider API, never Docker. Nothing is applied and no
# state is written. A clean clone needs only the CI venv, created here as
# scripts/ci.sh does.
set -Eeuo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
# shellcheck source=scripts/ci/lib.sh
source scripts/ci/lib.sh
# A worktree may borrow the main checkout's venv.
CI_VENV="${METRILARK_CI_VENV:-$CI_VENV}"
ENVIRONMENTS=(staging production)

phase() { printf '\n== infra-dryrun: %s\n' "$1"; }

# The suites registered under a `# 4-09 …` comment in scripts/ci/steps.sh,
# with their floors: the dry-run and CI never disagree on the count.
infra_suites() {
  awk '/^  # 4-09/ { in_ticket = 1; next }
       /^  #/ { in_ticket = 0; next }
       in_ticket && $1 == "run_offline_tests" && $3 == "scripts/ci/tests" { gsub("\047", "", $4); print $4, $2; next }
       { in_ticket = 0 }' scripts/ci/steps.sh
}

main() {
  ensure_venv
  phase "render"
  local environment
  for environment in "${ENVIRONMENTS[@]}"; do
    py infra/render.py "$environment" >/dev/null
    echo "$environment: rendered into build/infra/$environment"
  done

  phase "tofu validate and plan -refresh=false"
  infra/check.sh

  phase "rules"
  python3 -I scripts/ci/infra_policy.py
  py scripts/ci/infra_compose_policy.py
  py scripts/ci/infra_parity.py
  step_infra_secrets

  phase "release.sh --dry-run"
  step_release_order

  phase "negative examples"
  local suite floor suites=0
  while read -r suite floor; do
    run_offline_tests "$floor" scripts/ci/tests "$suite"
    suites=$((suites + 1))
  done < <(infra_suites)
  ((suites >= 15)) || { echo "infra-dryrun: found $suites suites of 4-09 in scripts/ci/steps.sh, expected 15 or more" >&2; exit 1; }

  printf '\ninfra-dryrun: green (%s suites of negative examples)\n' "$suites"
}

main "$@"
