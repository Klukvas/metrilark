# Step functions of scripts/ci.sh. Sourced, not executed.
# shellcheck shell=bash
# Each step_<name> runs in a subshell with `set -e`: exit 0 passes, any other
# exit fails, `skip_because "reason"` skips.

step_fmt() { cargo fmt --all --check; }

# Discovery that silently finds fewer tests (a renamed file, an import that
# hides a class) must fail the step instead of passing on what is left.
run_offline_tests() {
  local floor="$1" dir="$2" pattern="$3" output ran
  output="$(python3 -I -m unittest discover -s "$dir" -p "$pattern" 2>&1)" || { printf '%s\n' "$output"; return 1; }
  ran="$(printf '%s\n' "$output" | sed -n 's/^Ran \([0-9][0-9]*\) tests\{0,1\} in .*/\1/p' | tail -1)"
  echo "$dir/$pattern: ran ${ran:-0} tests (floor $floor)"
  if [[ ! "$ran" =~ ^[0-9]+$ ]] || ((ran < floor)); then
    printf '%s\n' "$output"
    echo "$dir/$pattern: expected at least $floor tests, ran ${ran:-0}" >&2
    return 1
  fi
}

# A bash suite that counts its own checks ("<passed> of <total> checks passed"):
# fewer checks than the floor fail the step like a unittest discovery does.
run_bash_checks() {
  local floor="$1" suite="$2" output total
  output="$(bash "$suite" 2>&1)" || { printf '%s\n' "$output"; return 1; }
  total="$(printf '%s\n' "$output" | sed -n 's/^[0-9][0-9]* of \([0-9][0-9]*\) checks passed$/\1/p' | tail -1)"
  echo "$suite: ran ${total:-0} checks (floor $floor)"
  if [[ ! "$total" =~ ^[0-9]+$ ]] || ((total < floor)); then
    printf '%s\n' "$output"
    echo "$suite: expected at least $floor checks, ran ${total:-0}" >&2
    return 1
  fi
}

step_ci_lib() {
  # Stage 6: the floors of the suites the work packages add, set from the
  # merged tree (a floor only goes up).
  local HOST_DEPLOY_TESTS=91 DEPLOY_GATE_TESTS=24 RELEASE_SECRETS_TESTS=16 RELEASE_ORDER_TESTS=38
  local SINGLE_BOOTSTRAP_CHECKS=184
  bash scripts/ci/tests/ci_lock_test.sh
  run_offline_tests 22 scripts/ci/tests 'ci_lib_test.py'
  run_offline_tests 8 scripts/ci/tests 'journal_paths_test.py'
  # 2026-12-22: orphaned cargo cache volumes of deleted worktrees (dry run in CI, never --apply).
  run_offline_tests 18 scripts/ci/tests 'cache_prune_test.py'
  # 2026-12-21: the down/up harness lists of later grants against the migration sources.
  run_offline_tests 26 scripts/ci/tests 'cp_later_grants_test.py'
  # 2026-12-20: the integration orphan list against the backlog, and the
  # expected-names guards of the journal-live restore and cycle_live runners;
  # 2026-12-21: restore-live ownership, its runner wiring and the services count.
  run_offline_tests 25 scripts/ci/tests 'integration_orphans_test.py'
  run_offline_tests 2 scripts/ci/tests 'admission_observability_test.py'
  # Only Docker-free tests that need no venv; schemathesis_hooks_test runs in its own step.
  # Every tests/stage1_gate/*_test.py is offline; live checks are chains.py, race.py, etc.
  run_offline_tests 57 scripts/ci/tests 'live_stack_test.py'
  run_offline_tests 5 scripts/ci/tests 'auth_http_mail_test.py'
  run_offline_tests 26 scripts/ci/tests 'mailpit_pages_test.py'
  # 4-14 local staging stand: secrets, process settings, the B2-5 search and the step.
  run_offline_tests 9 scripts/ci/tests 'stand_secrets_test.py'
  run_offline_tests 34 scripts/ci/tests 'stand_services_test.py'
  # 4-04 S15: the stand's upgrade-at-the-stop-point check.
  run_offline_tests 4 scripts/ci/tests 'stand_billing_test.py'
  # 4-13 B1, B2, S9, B4: the registry pass now, a property key, project or
  # organization hold, and a ready export past its week on the stand.
  run_offline_tests 19 scripts/ci/tests 'stand_levers_test.py'
  run_offline_tests 21 scripts/ci/tests 'staging_smoke_test.py'
  run_offline_tests 14 scripts/ci/tests 'stand_bootstrap_test.py'
  # 4-14 S7: operator-env, the stop/start phase, stop/start refusals.
  run_offline_tests 11 scripts/ci/tests 'stand_operator_test.py'
  # 4-10: the gate's authorization matrix, portfolio load and break-glass lever on the stand.
  run_offline_tests 18 scripts/ci/tests 'stand_gate_authz_test.py'
  run_offline_tests 13 scripts/ci/tests 'portfolio_load_test.py'
  run_offline_tests 9 scripts/ci/tests 'stand_breakglass_test.py'
  # 4-14 S4, S6: release-features parsers and the stand's build commands (macOS, Linux).
  run_offline_tests 19 scripts/ci/tests 'release_features_test.py'
  # 4-14 S5: the committed deploy/secrets/staging-local.enc.env, no key needed.
  run_offline_tests 19 scripts/ci/tests 'stand_secrets_sops_test.py'
  # 4-07 S1: the ClickHouse backup sidecar's pins, the restore refusals and the comparisons.
  run_offline_tests 14 scripts/ci/tests 'stand_backup_checks_test.py'
  # 4-07 S8: shadow/ cleanup and metric, the manifests around the copy, the rotation.
  run_offline_tests 11 scripts/ci/tests 'ch_backup_wrappers_test.py'
  # 4-07 S3: the restore-role pg_hba verdicts and the stand wiring; the
  # journal's operator line against the production template.
  run_offline_tests 5 scripts/ci/tests 'stand_restore_hba_test.py'
  # 4-07 S24: the restore drill's guard, assertions, exit codes and step wiring (no Docker).
  run_offline_tests 42 scripts/ci/tests 'restore_drill_test.py'
  # 2026-12-21: the drill waits for Caddy to route to a restarted ingest before it sends events.
  run_offline_tests 10 scripts/ci/tests 'restore_drill_proxy_test.py'
  # 4-07 S7: the PostgreSQL backup wrappers, the pgBackRest template and the PITR gap metric;
  # 5-03: a detached repository in the wrappers and the gap metric.
  run_offline_tests 41 scripts/ci/tests 'pg_backup_wrappers_test.py'
  # 4-09 S1: infra/tofu.sh refusals and placeholders, OpenTofu pins, .gitignore.
  run_offline_tests 15 scripts/ci/tests 'infra_tofu_test.py'
  # 4-09 S2: the infra-secrets rules, a negative case each.
  run_offline_tests 47 scripts/ci/tests 'infra_secrets_test.py'
  # 4-09 S3-S5: the infra-policy rules on synthetic plans, a negative case each.
  run_offline_tests 52 scripts/ci/tests 'infra_policy_test.py'
  # 4-09 S6: infra/render.py and the infra-parity rules on synthetic trees.
  run_offline_tests 29 scripts/ci/tests 'infra_parity_test.py'
  # 4-09 S7: the application images' Dockerfiles, pins, build script and checks.
  run_offline_tests 33 scripts/ci/tests 'images_test.py'
  # 4-09 S8: the compose rules of infra-policy on a synthetic node.
  # 5 (release data step): rule release-data-step; 5 (ingest gate): release-ingest-gate.
  run_offline_tests 82 scripts/ci/tests 'infra_compose_policy_test.py'
  # Stage 6: the single host's node rules and the entry point's render error, split off the suite above.
  run_offline_tests 5 scripts/ci/tests 'infra_compose_policy_single_test.py'
  # 4-09 S10: the application rules of infra-policy.
  run_offline_tests 33 scripts/ci/tests 'infra_app_rules_test.py'
  # 4-09 S11: the Caddy rules of infra-policy.
  run_offline_tests 24 scripts/ci/tests 'infra_caddy_test.py'
  # 4-09 S12: the observability rules of infra-policy.
  run_offline_tests 23 scripts/ci/tests 'infra_observability_test.py'
  # 4-09 S13a: the host files of the render and the host rules of infra-policy.
  run_offline_tests 64 scripts/ci/tests 'infra_host_test.py'
  # 4-09 S13b: the installimage render, the host-disks and tang rules.
  run_offline_tests 16 scripts/ci/tests 'infra_disk_test.py'
  # Stage 6 (single host): its generation from deploy/main.yml, the owner's
  # overrides, the pair production/single and the single rule variants.
  run_offline_tests 85 scripts/ci/tests 'infra_single_test.py'
  run_offline_tests 21 scripts/ci/tests 'infra_single_pins_test.py'
  # Stage 6 (п. 16): the host sizes of the single profile, category host-size
  # of infra-parity and memory-budget and database-memory at a size.
  run_offline_tests 55 scripts/ci/tests 'infra_size_test.py'
  # Stage 6: the deploy's placeholder scan against the single render's copied list and a real release render.
  run_offline_tests 3 scripts/ci/tests 'placeholder_scan_render_test.py'
  # Stage 6 (single host): host/single-bootstrap.sh and the escrow on stubs; a
  # bash suite with its own count of checks, not a unittest discovery.
  run_bash_checks "$SINGLE_BOOTSTRAP_CHECKS" scripts/ci/tests/single_bootstrap_test.sh
  # Stage 6 (single host): scripts/deploy/host-deploy.sh and its gate on stubs
  # (steps, preflight, gate grammar, rollback), stdlib only.
  run_offline_tests "$HOST_DEPLOY_TESTS" scripts/ci/tests 'host_deploy_test.py'
  # Stage 6 (single host): the deploy gate's own rules on stubs, stdlib only.
  run_offline_tests "$DEPLOY_GATE_TESTS" scripts/ci/tests 'deploy_gate_test.py'
  # 4-09 S15b: control-pg's WAL archive and pgBackRest options (pg-archive).
  # 5-03: the config directory mount and its install by host/apply.sh.
  run_offline_tests 18 scripts/ci/tests 'infra_backup_test.py'
  # 4-09 S15c: main's copy timers, the operator's .done.json and rule backup-schedule;
  # 5-03: repo-detach/attach/reapply/idle (scripts/backup/pgbackrest_repo.sh).
  run_offline_tests 44 scripts/ci/tests 'backup_timers_test.py'
  # 4-09 S14: the release's secrets and logins, its render, the release-order rules;
  # stage 6: their single-host cases.
  run_offline_tests "$RELEASE_SECRETS_TESTS" scripts/ci/tests 'release_secrets_test.py'
  run_offline_tests "$RELEASE_ORDER_TESTS" scripts/ci/tests 'release_order_test.py'
  # 4-09 S15: sops/ of the evidence bucket and the encrypted OpenTofu state.
  run_offline_tests 17 scripts/ci/tests 'release_evidence_test.py'
  # 4-11: a normal release refuses a changed or unreadable running ClickHouse image.
  run_offline_tests 14 scripts/ci/tests 'release_clickhouse_guard_test.py'
  # 5 (release data step): control-pg and Caddy tagged by content, their
  # configuration hash label, the control-pg guard and the Caddy step.
  run_offline_tests 32 scripts/ci/tests 'release_identity_test.py'
  run_offline_tests 48 scripts/ci/tests 'release_control_plane_guard_test.py'
  # 5 (ingest gate): /readyz and the routed check before the next node's ingest.
  run_offline_tests 14 scripts/ci/tests 'release_ingest_gate_test.py'
  # 5 (api and web gates): /readyz of api and a page answer of web before the later steps; ssh failure is not ready.
  run_offline_tests 14 scripts/ci/tests 'release_app_gate_test.py'
  run_offline_tests 270 tests/stage1_gate '*_test.py'
  # 4-11: the upgrade smoke's snapshot comparison, target handling and cleanup (no Docker).
  run_offline_tests 41 tests/upgrade '*_test.py'
  # 5-02: the load harness's profiles against the documents, the traffic shape
  # and the runner's refusals; offline only, no step runs load.
  run_offline_tests 262 tests/load '*_test.py'
  # 5-03: the failure drills' scenarios against the documents, the verdict, the
  # undo on every exit path and the refusals; offline only, no step runs a drill.
  # The admission-wait tests moved to tests/load with the shared admission.py.
  run_offline_tests 189 tests/chaos '*_test.py'
}

step_clippy() { cargo clippy --workspace --all-targets --all-features --locked -- -D warnings; }

step_test() {
  require_tool_version cargo-nextest "$NEXTEST_VERSION"
  # Every target's packages, not only the host's: the tracing-lint fixtures run
  # `cargo metadata --offline`, which needs redox/windows-only crates too.
  cargo fetch --locked
  cargo nextest run --workspace --locked --profile ci
  cargo nextest run -p metrilark-ingestion --lib --features test-hooks --locked --profile ci
  # 4-08 S19a: both actors as their socket units start them; offline.
  cargo nextest run -p metrilark-ingestion --features test-hooks --test actor_socket_process \
    --locked --profile ci --no-tests=fail
  # 3-02 S6: worker clock / E6 hooks are feature-gated (G-26).
  cargo nextest run -p metrilark-processing --features test-hooks --locked --profile ci
  # S23c: the stand-only ssh lookup of recovery steps and the retained-hold
  # tests (the_local_read_takes_the_gated_hold) exist only with test-hooks;
  # the default run above covers the release side. The whole lib suite under
  # the feature: 411 tests in about 5 s (2026-12-21).
  cargo nextest run -p metrilark-ops --lib --features test-hooks --locked --profile ci --no-tests=fail
  # 3-07: the e2e-golden offline guards (filter echo, mounted operations)
  # compile only with test-hooks; run them per ticket, not just at a gate.
  cargo nextest run -p metrilark-api --features test-hooks --bin api --locked --profile ci \
    -E 'test(/e2e_golden::offline/)'
  # 4-04 S5: the `fake` adapter and the `fake-provider` process exist only
  # behind their features; --no-tests=fail keeps an empty selection red.
  cargo nextest run -p metrilark-billing -p metrilark-testkit --locked --profile ci --no-tests=fail \
    --features metrilark-billing/fake-providers,metrilark-testkit/fake-provider
  # 4-14 S3: a build with fake providers refuses every environment but test
  # and staging-local, in each service binary (process tests behind the feature).
  cargo nextest run -p metrilark-api -p metrilark-ingest -p metrilark-worker --test process \
    --locked --profile ci --no-tests=fail \
    --features metrilark-api/fake-providers,metrilark-ingest/fake-providers,metrilark-worker/fake-providers \
    -E 'test(/^fake_providers::/)'
}

step_doctest() { cargo test --doc --workspace --locked; }

step_deny() {
  require_tool_version cargo-deny "$DENY_VERSION"
  cargo deny --locked check --hide-inclusion-graph
  python3 -I scripts/ci/deny_exceptions.py deny.toml
}

step_release_features() { python3 -I scripts/ci/release_features.py; }

step_release_label() { python3 -I scripts/ci/release_label.py; }

step_workflows() {
  # Stage 6 (WP3): the floors of its two suites, set from the merged tree.
  local WORKFLOW_LINT_TESTS=44 RELEASE_WORKFLOW_TESTS=69
  # 2026-12-25: the release job's build tools against stubs shaped like the real CLI.
  local RELEASE_BUILD_TOOLS_TESTS=7
  # 2026-12-25: the ci job release-build, which rehearses the release's build steps.
  local RELEASE_REHEARSAL_TESTS=22
  # 2026-12-25: the Plan step's ci gate and the owner's without_ci escape.
  local RELEASE_PLAN_TESTS=7
  ensure_venv
  py scripts/ci/workflow_lint.py .github/workflows
  # Stage 6 (WP3): the workflow lint's rules and the release workflow of the
  # single host; both read YAML, so they run in the venv (the packing case also needs zstd).
  run_venv_tests "$WORKFLOW_LINT_TESTS" 'workflow_lint_test.py'
  run_venv_tests "$RELEASE_WORKFLOW_TESTS" 'release_workflow_test.py'
  run_venv_tests "$RELEASE_BUILD_TOOLS_TESTS" 'release_build_tools_test.py'
  run_venv_tests "$RELEASE_REHEARSAL_TESTS" 'release_rehearsal_test.py'
  run_venv_tests "$RELEASE_PLAN_TESTS" 'release_plan_test.py'
}

step_openapi() {
  npx --yes "@redocly/cli@$REDOCLY_VERSION" lint --format=stylish docs/contracts/api.openapi.yaml
}

step_fixtures() {
  ensure_venv
  py docs/contracts/fixtures/verify.py --require-schema
  # 3-04 S6 / 3-05 S4–S6: library golden harness (F + assemble_*), no HTTP/CH:
  # overview/breakdown, funnels 11/18/25, goals 26/36, the overview with
  # goal_id (26/10/39/47), the foreign-timezone overviews of 04 and (3-10 S1)
  # the day/week/month series of 35/49/34/40/41, (S2) the hourly series
  # of 34/35/40/47/48, (S3) the goal series of 36/47, (S4) the breakdowns
  # with goal_id of 26, (S5) the range-estimate DTO cases from fixture JSON
  # (S6) the realtime windows of 38/50 and (S7) the portfolio of 37; 4-06 S10
  # the export cells of cells.json and the export files of 26/39; ADR-0011
  # the pages report of engagement 14.
  local golden=(golden_harness:: golden_funnel:: golden_goals:: golden_inputs:: golden_timeseries:: golden_breakdown_goal:: golden_range_estimate:: golden_realtime:: golden_portfolio:: golden_engagement:: export::fixtures::) listed
  listed="$(cargo test -p metrilark-query --lib --locked -- "${golden[@]}" --list | grep -c ': test$')"
  if [[ "$listed" != 28 ]]; then
    echo "fixtures: expected 28 library golden tests, listed $listed" >&2
    return 1
  fi
  cargo test -p metrilark-query --lib --locked -- "${golden[@]}" --nocapture
}

step_tzdata() {
  ensure_venv
  ensure_services
  py scripts/ci/tzdata_offsets.py
}

step_ch_templates() {
  run_offline_tests 31 scripts/ci/tests 'ch_template_lint_test.py'
  python3 -I scripts/ci/ch_template_lint.py crates tests/e2e-golden
  # Every system log table the image creates is off or has a TTL in server.xml.
  run_offline_tests 20 scripts/ci/tests 'clickhouse_system_logs_test.py'
  python3 -I scripts/ci/clickhouse_system_logs.py
}

step_clickhouse_schema() {
  # Offline regressions first (no Docker), then the live schema/ACL gate.
  run_offline_tests 10 scripts/ci/tests 'clickhouse_schema_test.py'
  cargo build -p metrilark-cli --locked
  load_ci_env
  export CI_ENV_FILE
  ensure_services
  python3 -I scripts/ci/clickhouse_schema.py
}

# This index pins both architectures; the gate always selects amd64, including
# on Apple Silicon. Change the digest only with a separate baseline refresh commit.
METRILARK_E2E_IMAGE="mcr.microsoft.com/playwright:v1.64.1-noble@sha256:2f05f8a734509a7b3f26a912639488ee08f58a7b292d14d62271bcff9038768f"
METRILARK_E2E_NODE_VERSION="24.22.2" # 2026-10-27; older than two weeks at adoption.
METRILARK_E2E_NODE_SHA256="361718c444e49af2ca5a110c83ba6a8901143f23ab285ebbef0341f391f482a9"

run_e2e_in_image() (
  set -Eeuo pipefail
  snapshot_args=()
  root="$(cd "${ROOT:-.}" && pwd)"
  baseline_mode="readonly"
  case "${METRILARK_E2E_UPDATE:-}" in
    "") ;;
    changed) baseline_mode="readonly=false"; snapshot_args+=(--update-snapshots=changed) ;;
    *) echo "METRILARK_E2E_UPDATE must be empty or changed" >&2; return 1 ;;
  esac
  # Resolve from the pinned index, never from the mutable tag. Docker 24's
  # classic store cannot associate one index digest with two local platforms.
  manifest="$(docker manifest inspect "$METRILARK_E2E_IMAGE" | python3 -I -c '
import json, re, sys
items = [m["digest"] for m in json.load(sys.stdin)["manifests"]
         if m["platform"]["os"] == "linux" and m["platform"]["architecture"] == "amd64"]
assert len(items) == 1 and re.fullmatch(r"sha256:[0-9a-f]{64}", items[0])
print(items[0])')"
  image="${METRILARK_E2E_IMAGE%@*}@$manifest"
  scratch="$(mktemp -d "${TMPDIR:-/tmp}/metrilark-e2e-XXXXXXXX")"
  volume="metrilark-e2e-${scratch##*/}"
  trap '
    status=$?
    docker volume rm "$volume" >/dev/null || echo "Warning: Docker volume $volume was not removed" >&2
    rm -rf "$scratch" || echo "Warning: scratch directory $scratch was not removed" >&2
    exit "$status"
  ' EXIT
  docker volume create "$volume" >/dev/null
  mkdir -p "$scratch/source" "$root/frontend/test-results" \
    "$root/frontend/e2e/reference-screens/linux"
  results="$(mktemp -d "$root/frontend/test-results/image-XXXXXXXX")"
  echo "Playwright artifacts: $results"
  # Stage only build inputs, so .git and secrets are never even mounted.
  # Host node_modules/.next/target are excluded; install and build happen below.
  # The SDK sources are there because `next build` type-checks the frontend's
  # contract tests, which import them (4-03 S2); they need only Node's types.
  COPYFILE_DISABLE=1 tar -C "$root" --exclude=.git --exclude='.env*' \
    --exclude=node_modules --exclude=.next --exclude=target \
    --exclude=test-results --exclude=playwright-report --exclude=storybook-static \
    -cf - frontend docs/contracts sdk/browser/src sdk/server-ts/src | tar -C "$scratch/source" -xf -
  container_args=(
    --rm --platform linux/amd64 --user "$(id -u):$(id -g)"
    --cap-drop ALL --security-opt no-new-privileges --init --shm-size=1g
    # A fresh volume inherits /tmp permissions (1777), allowing our UID to
    # create its workspace without a root initialization container.
    --mount "type=volume,source=$volume,target=/tmp"
    --env HOME=/tmp/metrilark-e2e/home --env CI=true --env METRILARK_ENV=test
    --env NEXT_TELEMETRY_DISABLED=1 --env PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1
    --workdir /tmp/metrilark-e2e/repo/frontend
  )
  # Network is available only for the pinned Node tarball, corepack and install.
  docker run "${container_args[@]}" --workdir /tmp \
    --mount "type=bind,source=$scratch/source,target=/source,readonly" \
    --env "NODE_VERSION=$METRILARK_E2E_NODE_VERSION" \
    --env "NODE_SHA256=$METRILARK_E2E_NODE_SHA256" "$image" bash -euo pipefail -c '
      mkdir -p "$HOME" /tmp/metrilark-e2e/node /tmp/metrilark-e2e/repo
      cp -R /source/. /tmp/metrilark-e2e/repo/
      archive="node-v$NODE_VERSION-linux-x64.tar.gz"
      curl --fail --silent --show-error --location --retry 3 \
        "https://nodejs.org/dist/v$NODE_VERSION/$archive" -o "/tmp/metrilark-e2e/$archive"
      printf "%s  %s\n" "$NODE_SHA256" "/tmp/metrilark-e2e/$archive" | sha256sum --check --strict
      tar -xzf "/tmp/metrilark-e2e/$archive" -C /tmp/metrilark-e2e/node --strip-components=1
      export PATH="/tmp/metrilark-e2e/node/bin:$PATH"
      corepack enable --install-directory /tmp/metrilark-e2e/node/bin
      cd /tmp/metrilark-e2e/repo/frontend
      node --version
      pnpm --version
      pnpm install --frozen-lockfile
      pnpm run build:mock
    '
  # A new container shares only our disposable workspace. No external network,
  # host server, Docker socket, host env, or additional Chromium flags.
  docker run "${container_args[@]}" --network none \
    --mount "type=bind,source=$root/frontend/e2e/reference-screens/linux,target=/tmp/metrilark-e2e/repo/frontend/e2e/reference-screens/linux,$baseline_mode" \
    --mount "type=bind,source=$results,target=/tmp/metrilark-e2e/repo/frontend/test-results" \
    "$image" bash -euo pipefail -c '
      export PATH="/tmp/metrilark-e2e/node/bin:$PATH"
      pnpm exec playwright test "$@"
    ' bash ${snapshot_args[@]+"${snapshot_args[@]}"}
)

step_frontend() {
  [[ -f frontend/package.json ]] || skip_because "no frontend/ yet (ticket 1-07)"
  require_pinned_pnpm frontend
  (
    cd frontend
    # Order from frontend/README.md: the e2e gate runs against the mock build.
    pnpm install --frozen-lockfile
    pnpm run lint
    pnpm run typecheck
    pnpm run test
    # The live specs run only on the stand (live-e2e); here they must at least load (4-01 S11).
    pnpm exec playwright test --config playwright.live.config.ts --list >/dev/null
    pnpm run gen:api:check
    pnpm run build
    pnpm run build:mock
    run_e2e_in_image
    # picomatch <=4.0.7 (GHSA-fc5q-39xc-vjpf) has no patched release. An unfixable
    # advisory stays visible; a later fix fails this step until the lockfile moves.
    pnpm audit --audit-level=high --ignore-unfixable
  )
}

# Fails unless pnpm inside the package is the version its packageManager pins.
require_pinned_pnpm() {
  local package="$1" want have
  want="$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["packageManager"].split("@")[1])' "$package/package.json")"
  have="$(cd "$package" && pnpm --version 2>/dev/null || true)"
  if [[ "$have" != "$want" ]]; then
    echo "need pnpm $want ($package/package.json packageManager), have '${have:-nothing}'; corepack enable" >&2
    return 1
  fi
}

# Loopback HTTP, HTTPS/SNI and redirect tests need python3 and openssl only.
step_sdk_server_ts() {
  [[ -f sdk/server-ts/package.json ]] || skip_because "no sdk/server-ts/ yet (ticket 2-05)"
  require_pinned_pnpm sdk/server-ts
  (
    cd sdk/server-ts
    pnpm install --frozen-lockfile
    pnpm run lint
    pnpm run typecheck
    pnpm run test
    pnpm run build
    # minimatch through ESLint is dev-only and moderate, as in frontend/ (4-08).
    pnpm audit --audit-level=high --ignore-unfixable
  )
}

# The local MCP server over a loopback mock of the report API; `test` builds it first.
step_sdk_mcp() {
  [[ -f sdk/mcp/package.json ]] || skip_because "no sdk/mcp/ yet"
  require_pinned_pnpm sdk/mcp
  (
    cd sdk/mcp
    pnpm install --frozen-lockfile
    pnpm run lint
    pnpm run typecheck
    pnpm run test
    pnpm run build
    # minimatch through ESLint is dev-only and moderate, as in sdk/server-ts.
    pnpm audit --audit-level=high --ignore-unfixable
  )
}

# Playwright runs on the host against the package's own mock on localhost:3184/3185;
# the step owns no metrilark-ci services.
step_sdk_browser() {
  [[ -f sdk/browser/package.json ]] || skip_because "no sdk/browser/ yet (ticket 2-04)"
  require_pinned_pnpm sdk/browser
  (
    cd sdk/browser
    pnpm install --frozen-lockfile
    pnpm run lint
    pnpm run typecheck
    pnpm run build # fails above the 12 000 B gzip budget
    # The connection snippets name this build's path and SRI (4-03 R4).
    pnpm --dir ../../frontend run sdk:check
    pnpm run test:unit
    if ! node -e 'const fs = require("node:fs"); const { chromium } = require("@playwright/test"); process.exit(fs.existsSync(chromium.executablePath()) ? 0 : 1)'; then
      echo "Chromium is missing; run: cd sdk/browser && pnpm exec playwright install chromium" >&2
      return 1
    fi
    pnpm exec playwright test
    pnpm audit --audit-level=high
  )
}

step_sdk_live() {
  python3 -I scripts/ci/caddy_contract.py --static-only || return $?
  if is_linux && [[ "${CI:-}" != true ]]; then
    skip_because "Linux outside CI would expose ingest on 0.0.0.0; run with CI=true on a throwaway machine"
  fi
  run_offline_tests 10 scripts/ci/tests 'sdk_live_test.py'
  run_offline_tests 9 scripts/ci/tests 'sdk_live_control_test.py'
  run_offline_tests 19 scripts/ci/tests 'ingest_fixture_test.py'
  require_pinned_pnpm sdk/server-ts
  require_pinned_pnpm sdk/browser
  df -h /
  (cd sdk/server-ts && pnpm install --frozen-lockfile)
  (
    cd sdk/browser
    pnpm install --frozen-lockfile
    pnpm run build
    if ! node -e 'const fs = require("node:fs"); const { chromium } = require("@playwright/test"); process.exit(fs.existsSync(chromium.executablePath()) ? 0 : 1)'; then
      echo "Chromium is missing; run: cd sdk/browser && pnpm exec playwright install chromium" >&2
      return 1
    fi
  )
  ensure_services
  cargo test --locked -p metrilark-ingest --features test-hooks --test edge --no-run
  cargo build --workspace --bins --locked
  python3 -I scripts/ci/sdk_live.py
}

step_overload_live() {
  # G2-12 local «Перегрузка» (ADR-0001 «Позже»); full 5-02 remains separate.
  python3 -I scripts/ci/caddy_contract.py --static-only || return $?
  if is_linux && [[ "${CI:-}" != true ]]; then
    skip_because "Linux outside CI would expose ingest on 0.0.0.0; run with CI=true on a throwaway machine"
  fi
  run_offline_tests 9 scripts/ci/tests 'overload_live_test.py'
  df -h /
  ensure_services
  cargo test --locked -p metrilark-ingest --features test-hooks --test edge --no-run
  cargo build --workspace --bins --locked
  python3 -I scripts/ci/overload_live.py
}

# This step owns no metrilark-ci services; run_steps still holds the shared lock.
run_live_checks() (
  live_suite="$1"
  # live-e2e runs on the local staging stand (step_live_e2e, 4-14 D-10).
  case "$live_suite" in stage1-gate|stage1-enumeration) ;; *) return 1 ;; esac
  if is_linux; then
    skip_because "live Linux stack is ticket 5-04: Caddy host.docker.internal cannot reach loopback host processes" || return $?
  fi
  want="$(python3 -I -c 'import json; print(json.load(open("frontend/package.json"))["packageManager"].split("@")[1])')"
  have="$(cd frontend && pnpm --version 2>/dev/null || true)"
  if [[ "$have" != "$want" ]]; then
    echo "need pnpm $want, have '${have:-nothing}'; run corepack enable" >&2
    return 1
  fi
  if ! docker info >/dev/null 2>&1; then
    echo "$live_suite needs Docker Desktop running; start Docker Desktop and retry" >&2
    return 1
  fi
  if [[ "$live_suite" != stage1-enumeration ]] && ! (cd frontend && node -e 'const fs = require("node:fs"); const { chromium } = require("@playwright/test"); if (!fs.existsSync(chromium.executablePath())) process.exit(1)'); then
    echo "Chromium is missing; run: cd frontend && pnpm exec playwright install chromium" >&2
    return 1
  fi
  live_state="$(mktemp -d "$CI_WORK/$live_suite-XXXXXXXX")"
  echo "$live_suite logs and results: $live_state"
  live_status=0
  live_cleanup_args=()
  trap '
    live_status=$?
    trap - EXIT INT TERM
    live_cleanup_args=()
    if [[ "$live_status" != 0 ]]; then
      live_cleanup_args+=(--keep-logs)
    fi
    if ! python3 -I "$ROOT/scripts/dev/live_stack.py" down --state-dir "$live_state" ${live_cleanup_args[@]+"${live_cleanup_args[@]}"}; then
      live_status=1
    fi
    if [[ -d "$live_state" ]] && ! rmdir "$live_state" 2>/dev/null; then
      echo "$live_suite: state directory retained: $live_state" >&2
    fi
    exit "$live_status"
  ' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  unset METRILARK_ENV METRILARK_MOCK_API CARGO_TARGET_DIR
  (cd frontend && pnpm build)
  # The CLI that migrates the stack's ClickHouse (report reads), and the API
  # with test-hooks,fake-providers plus the fake-provider in target/live-fake.
  python3 -I scripts/dev/live_stack.py build --repo "$ROOT"
  python3 -I scripts/dev/live_stack.py up --repo "$ROOT" --frontend "$ROOT/frontend" \
    --no-build --state-dir "$live_state"
  # stack.env is strictly parsed/quoted by the producer, never user .env.
  set -a
  # shellcheck disable=SC1090,SC1091
  source "$live_state/stack.env"
  set +a
  if [[ "$live_suite" == stage1-enumeration ]]; then
    python3 -I tests/stage1_gate/enumeration.py --state-dir "$live_state" \
      --output-dir "$live_state/stage1-enumeration" --samples 1000 --warmup 10 --aa-runs 3 --aa-samples 200
    return $?
  fi
  if [[ "$live_suite" == stage1-gate ]]; then
    gate_status=0
    python3 -I tests/stage1_gate/run.py --state-dir "$live_state" \
      --output-dir "$live_state/stage1-gate-http" || gate_status=1
    # Each additional HTTP module needs its own actual limiter/mail budget.
    # run.py fixture spends six password attempts (full phase stays <=10);
    # chains spends seven + one mail;
    # race spends three + one mail. Never append these to the shared fixture.
    gate_phase_status="$gate_status"
    for gate_module in chains race; do
      gate_cleanup_args=()
      if [[ "$gate_phase_status" != 0 ]]; then gate_cleanup_args+=(--keep-logs); fi
      python3 -I scripts/dev/live_stack.py down --state-dir "$live_state" \
        ${gate_cleanup_args[@]+"${gate_cleanup_args[@]}"} || return 1
      live_state="$(mktemp -d "$CI_WORK/stage1-gate-$gate_module-XXXXXXXX")"
      echo "stage1-gate $gate_module logs and results: $live_state"
      python3 -I scripts/dev/live_stack.py up --repo "$ROOT" --frontend "$ROOT/frontend" \
        --no-build --state-dir "$live_state"
      set -a
      # shellcheck disable=SC1090,SC1091
      source "$live_state/stack.env"
      set +a
      gate_phase_status=0
      python3 -I "tests/stage1_gate/$gate_module.py" --state-dir "$live_state" \
        --output-dir "$live_state/stage1-gate-$gate_module" || gate_phase_status=1
      if [[ "$gate_phase_status" != 0 ]]; then gate_status=1; fi
    done
    # Explicit partition: every gate file runs once, even after an ordinary
    # test failure. Each phase owns a new database and real-IP mail budget.
    gate_context_specs=()
    gate_authorization_specs=()
    gate_token_specs=()
    for gate_spec in frontend/e2e-live/gate-*.live.spec.ts; do
      case "${gate_spec##*/}" in
        gate-authorization.live.spec.ts) gate_authorization_specs+=("${gate_spec##*/}") ;;
        gate-token-actions.live.spec.ts) gate_token_specs+=("${gate_spec##*/}") ;;
        *) gate_context_specs+=("${gate_spec##*/}") ;;
      esac
    done
    ((${#gate_context_specs[@]} && ${#gate_authorization_specs[@]} && ${#gate_token_specs[@]})) || {
      echo "stage1-gate needs context, authorization and independent token specs" >&2
      return 1
    }
    # gate_phase_status describes the preceding race stack for log retention.
    # Real-IP anonymous mail budget per fresh stack: context = 3 registrations;
    # authorization = 3 registrations; token-actions = 3 registrations +
    # 2 recovery requests (all <= 5). Invitation accepts do not use this bucket.
    for gate_phase in context authorization token-actions; do
      # Stop only the preceding owned stack. A cleanup/setup failure cannot
      # safely continue; test failures still run the next independent phase.
      gate_cleanup_args=()
      if [[ "$gate_phase_status" != 0 ]]; then gate_cleanup_args+=(--keep-logs); fi
      python3 -I scripts/dev/live_stack.py down --state-dir "$live_state" \
        ${gate_cleanup_args[@]+"${gate_cleanup_args[@]}"} || return 1
      live_state="$(mktemp -d "$CI_WORK/stage1-gate-browser-$gate_phase-XXXXXXXX")"
      echo "stage1-gate browser $gate_phase logs and results: $live_state"
      python3 -I scripts/dev/live_stack.py up --repo "$ROOT" --frontend "$ROOT/frontend" \
        --no-build --state-dir "$live_state"
      set -a
      # shellcheck disable=SC1090,SC1091
      source "$live_state/stack.env"
      set +a
      case "$gate_phase" in
        context) gate_specs=("${gate_context_specs[@]}") ;;
        authorization) gate_specs=("${gate_authorization_specs[@]}") ;;
        token-actions) gate_specs=("${gate_token_specs[@]}") ;;
      esac
      gate_phase_status=0
      (cd frontend && METRILARK_LIVE_STATE_DIR="$live_state" pnpm e2e:live "${gate_specs[@]}" \
        --max-failures=0 --output "$live_state/stage1-gate-browser") || gate_phase_status=1
      if [[ "$gate_phase_status" != 0 ]]; then gate_status=1; fi
    done
    return "$gate_status"
  fi
)

skip_without_stand() {
  if is_linux; then
    skip_because "local staging stand runs host upstreams behind Docker Desktop; Linux is ticket 5-04"
  fi
}

# pnpm of frontend/package.json and Playwright's Chromium for the live specs.
require_live_playwright() {
  require_pinned_pnpm frontend || return 1
  if ! (cd frontend && node -e 'const fs = require("node:fs"); const { chromium } = require("@playwright/test"); if (!fs.existsSync(chromium.executablePath())) process.exit(1)'); then
    echo "Chromium is missing; run: cd frontend && pnpm exec playwright install chromium" >&2
    return 1
  fi
}

# Runs <checks> <state dir> against a fresh local staging stand (4-14) with
# the <journal> mode (light or full) and its stack.env exported; further
# arguments go to `staging-up.sh up`. The CI services stop first: the Docker
# VM cannot hold both (D-16). The stand is always removed; its logs stay when
# anything failed.
run_on_stand() (
  stand_label="$1"
  stand_checks="$2"
  stand_journal="$3"
  shift 3
  if ! docker info >/dev/null 2>&1; then
    echo "$stand_label needs Docker Desktop running; start Docker Desktop and retry" >&2
    return 1
  fi
  release_ci_services
  stand_state="$(mktemp -d "$CI_WORK/$stand_label-XXXXXXXX")"
  echo "$stand_label logs and state: $stand_state"
  stand_status=0
  stand_down_args=()
  trap '
    stand_status=$?
    trap - EXIT INT TERM
    stand_down_args=()
    if [[ "$stand_status" != 0 ]]; then stand_down_args+=(--keep-logs); fi
    if ! "$ROOT/scripts/dev/staging-up.sh" down --state-dir "$stand_state" ${stand_down_args[@]+"${stand_down_args[@]}"}; then
      stand_status=1
    fi
    exit "$stand_status"
  ' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  unset METRILARK_ENV METRILARK_MOCK_API CARGO_TARGET_DIR
  "$ROOT/scripts/dev/staging-up.sh" up --journal "$stand_journal" --state-dir "$stand_state" "$@" || return 1
  # stack.env is strictly parsed/quoted by its producer, never a user .env.
  set -a
  # shellcheck disable=SC1090,SC1091
  source "$stand_state/live/stack.env"
  set +a
  export METRILARK_LIVE_STATE_DIR="$stand_state/live"
  "$stand_checks" "$stand_state"
)

# Every journey spec; gate specs run only in stage1-gate (light stack).
live_e2e_specs() {
  local live_specs=() live_spec
  for live_spec in frontend/e2e-live/*.live.spec.ts; do
    case "${live_spec##*/}" in gate-*) ;; *) live_specs+=("${live_spec##*/}") ;; esac
  done
  ((${#live_specs[@]})) || { echo "no non-gate live specs found" >&2; return 1; }
  (cd frontend && pnpm e2e:live "${live_specs[@]}" --max-failures=0)
}

# The journeys, then 4-04 S15's upgrade at the stop point through the fake
# provider's https page, its webhook and ingest (202 within 60 s), as a new
# organization of its own so no journey sees it.
live_e2e_checks() {
  local stand_state="$1"
  live_e2e_specs || return $?
  python3 -I scripts/ci/stand_billing.py --state-dir "$stand_state"
}

# 4-14 D-10: the dashboard journeys run on the local staging stand (light journal).
step_live_e2e() {
  skip_without_stand || return $?
  require_live_playwright || return 1
  run_on_stand live-e2e live_e2e_checks light
}

# 4-07 S1, clickhouse_backup_2_8_3_on_26_8: a copy by the real `backup` user
# through the stand's sidecar and its restore into clean ClickHouse servers
# (migrate --to N, fingerprint, restore --data, migrate to head).
ch_backup_checks() { python3 -I scripts/ci/stand_backup_checks.py --state-dir "$1"; }

step_ch_backup() {
  skip_without_stand || return $?
  run_on_stand ch-backup ch_backup_checks light
}

# 4-07 restore drill. S3: restore_roles_refused_from_app_node, pg_hba of
# control-pg admits cp_failover/cp_restore only from the operator's address.
# S7: pgBackRest on the stand (full/diff to repo1 and repo2, WAL to both,
# manifests through the CLI, the salt canary, retention by time).
restore_drill_checks() {
  python3 -I scripts/ci/stand_restore_hba.py --state-dir "$1" || return 1
  python3 -I scripts/ci/stand_pg_backup_checks.py --state-dir "$1"
}

# S24: scenarios (a), (b), (d) of scripts/ci/restore_drill.py need the full
# journal (4-14 D-8). b and d both move the journal cursor, so they never share
# a stand: a+b run on one full stand and d on another, after the light one above
# (the cost is a second stand build and a second wait for 10 min of checkpoint
# history). The drill refuses any stand but restore-drill-full-* with the
# STAND_ID given here. Scenario (c) is manual (docs/reviews/4-07-restore-drill.md).
# Exit 2 = every automated assertion passed, manual steps are pending: the step
# passes and the list is printed; 1 (failed) and 3 (refused) fail the step.
restore_drill_run() {
  local state="$1" stand_id status=0 scenario scenario_args=() report
  shift
  report="$CI_WORK/restore-drill-$(IFS=-; echo "$*").md"
  stand_id="$(sed -n 's/^STAND_ID=//p' "$state/services.env")"
  for scenario in "$@"; do scenario_args+=(--scenario "$scenario"); done
  python3 -I scripts/ci/restore_drill.py --state-dir "$state" --stand-id "$stand_id" \
    --report-md "$report" "${scenario_args[@]}" || status=$?
  if [[ "$status" == 2 ]]; then
    echo "RESTORE-DRILL: automated checks passed; MANUAL STEPS ARE STILL PENDING (listed above, report $report)" >&2
    return 0
  fi
  return "$status"
}
restore_drill_scenarios_ab() { restore_drill_run "$1" a b; }
restore_drill_scenario_d() { restore_drill_run "$1" d; }

# The full drill stand's operator address, DECLARED (4-08 S16: never inferred
# from a gateway at run time). `backup done` logs in to the journal as failover
# from the host, and the full journal admits failover only from this address,
# as production admits it only from the operator's /32. Connections to a
# published port reach the container from the first address of the stand's
# network, so the stand's network gets this declared subnet and the operator
# address is its first host. 10.x lies outside Docker's default address pools
# (172.17-172.31/16 and 192.168.0.0/16, Docker Desktop's VM 192.168.65.0/24),
# so Docker never hands it to another network on its own. One pair suffices:
# the CI lock admits one full drill stand at a time, and each is removed before
# the next. A wrong declaration is not corrected: the drill's first failover
# login fails with journal_failover_db_login_rejected and says so.
RESTORE_DRILL_STAND_SUBNET=10.247.81.0/24
RESTORE_DRILL_OPERATOR_IPV4=10.247.81.1

run_on_drill_full_stand() (
  export STAND_SUBNET="$RESTORE_DRILL_STAND_SUBNET" STAND_JOURNAL_OPERATOR_IPV4="$RESTORE_DRILL_OPERATOR_IPV4"
  run_on_stand "$1" "$2" full
)

# The light stand's checks (restore pg_hba, pgBackRest and its manifests) gate
# both full stands: the scenarios take their copies the same way. a+b and d run
# on separate stands, so a failed a+b does not skip d: both run and both exit
# codes are printed. An interrupt (130, 143) stops the step at once.
step_restore_drill() {
  local ab=0 d=0
  skip_without_stand || return $?
  run_on_stand restore-drill restore_drill_checks light || return 1
  run_on_drill_full_stand restore-drill-full restore_drill_scenarios_ab || ab=$?
  if ((ab == 130 || ab == 143)); then return "$ab"; fi
  run_on_drill_full_stand restore-drill-full-d restore_drill_scenario_d || d=$?
  echo "restore-drill: full stand a+b exit $ab, full stand d exit $d"
  ((ab == 0 && d == 0))
}

# 4-11: the ClickHouse LTS upgrade and its rollback on scratch servers
# (tests/upgrade/run.py). No compose services and no stand: containers named
# metrilark-ci-chup-<run>-*, started from images that must already be local
# (the step never pulls). METRILARK_CH_UPGRADE_TARGET selects the target
# version; unset, it proves the harness with a same-version restart and says so.
step_ch_upgrade_smoke() {
  docker info >/dev/null 2>&1 || { echo "ch-upgrade-smoke needs Docker running; start Docker and retry" >&2; return 1; }
  cargo build -p metrilark-cli --locked
  python3 -I tests/upgrade/run.py --run-dir "$CI_WORK/ch-upgrade-smoke"
}

# Phase 1: readiness, Caddy, B2-5, the synchronous journal with both guards
# and one ingest 202; phase 2: the demo site's event in getOverview; phase 3:
# stop/start keeps it, operator-env reaches no process.
staging_smoke_checks() {
  local stand_state="$1" phase2_started
  python3 -I scripts/ci/staging_smoke.py --state-dir "$stand_state" || return 1
  phase2_started=$SECONDS
  (cd frontend && pnpm e2e:live staging-smoke.live.spec.ts --max-failures=0) || return 1
  echo "staging-smoke: phase 2 PASS in $((SECONDS - phase2_started))s (demo site event in getOverview)"
  python3 -I scripts/ci/stand_restart.py --state-dir "$stand_state" || return 1
}

# 4-14 S5: the decryption path of `staging-up.sh up --secrets sops` on an
# ephemeral age key made here (never the owner's): fresh values encrypted for
# it, decrypted into 0600 files and checked; a second key must open nothing.
stand_sops_roundtrip() (
  require_tool_version sops "$SOPS_VERSION" || return 1
  require_tool_version age-keygen "$AGE_VERSION" || return 1
  sops_work="$(mktemp -d "$CI_WORK/staging-smoke-sops-XXXXXXXX")"
  trap 'rm -rf "$sops_work"' EXIT
  python3 -I scripts/dev/stand_sops.py roundtrip --work "$sops_work"
)

# 4-14: the sops round trip, then the local staging stand from scratch and
# the three phases. The dev-compose journal with guards and two ingest
# replicas here (S6, S7), the light journal and one replica in live-e2e: both
# shapes start in CI.
step_staging_smoke() {
  skip_without_stand || return $?
  require_live_playwright || return 1
  stand_sops_roundtrip || return 1
  run_on_stand staging-smoke staging_smoke_checks full --ingest-replicas 2
}

step_stage1_enumeration() { run_live_checks stage1-enumeration; }

step_stage1_gate() {
  python3 -I tests/stage1_gate/inventory.py --check || return $?
  run_live_checks stage1-gate
}

# #[ignore] tests whose harness no CI step starts (2026-12-20, stage-5 backlog
# "Живые тесты без шага CI"; scripts/ci/tests/integration_orphans_test.py keeps
# the two lists equal). One exact nextest filter term per test, joined with `|`.
# Each fails within milliseconds in `integration` on a variable that only its
# own harness sets, or on a Linux-root assertion: that is no evidence either way.
# Temporary: remove a line (and lower the count with it) once a step runs it.
# The tests the restore runners do run belong to `restore-live` instead
# (RESTORE_LIVE below), not to this list.
INTEGRATION_ORPHANS=(
  # scripts/dev/restore_window_live.py
  'test(=restore::services::live_window::tests::physical::original_status_on_a_new_connection)'
  # scripts/dev/restore_ledger_live.py
  'test(=ledger_comparison::compare_three_stores)'
)
# Tests the orphan filter selects. A filter that drifts to more tests (a new
# test under a matching name) or fewer (a rename) stops `integration` first.
INTEGRATION_ORPHAN_COUNT=2

integration_orphans() {
  local IFS='|'
  printf '%s' "${INTEGRATION_ORPHANS[*]}"
}

# The #[ignore] tests the deferred step `restore-live` runs through the
# scripts/dev runners (test-hooks builds, disposable PostgreSQL pairs, root in
# an isolated Linux runner). Its MODES table is the one source: `integration`
# excludes exactly these, and integration_orphans_test.py proves each name is
# invoked by a runner of a mode that claims it.
RESTORE_LIVE=scripts/ci/restore_live.py

restore_live_owned() { python3 -I "$RESTORE_LIVE" --integration-filter; }

# Fails when a nextest filter selects other than the pinned number of tests.
check_pinned_selection() {
  local label="$1" filter="$2" pinned="$3" listed count
  listed="$(cargo nextest list --workspace --locked --run-ignored ignored-only \
    --message-format oneline -E "$filter")" || return $?
  count="$(printf '%s\n' "$listed" | grep -c '[^[:space:]]' || true)"
  echo "$label: $count tests selected (pinned $pinned)"
  if [[ "$count" != "$pinned" ]]; then
    printf '%s\n' "$listed"
    echo "$label: the filter selects $count tests, expected $pinned" >&2
    return 1
  fi
}

check_integration_orphans() {
  check_pinned_selection "integration orphans" "$(integration_orphans)" "$INTEGRATION_ORPHAN_COUNT"
}

check_restore_live_owned() {
  local owned pinned
  owned="$(restore_live_owned)" || return $?
  pinned="$(python3 -I "$RESTORE_LIVE" --owned-count)" || return $?
  check_pinned_selection "restore-live owned" "$owned" "$pinned"
}

step_integration() {
  require_tool_version cargo-nextest "$NEXTEST_VERSION"
  ensure_services
  # Journal-fixture cycle_live tests are fail-closed without METRILARK_S4_JOURNAL_* /
  # METRILARK_LEDGER_CYCLE_* and run only from journal-schema (journal_processing.py /
  # journal_ledger.py), not ignored-only; so does the 3-07 M3 leader-session test.
  # 4-06 S7 journal_purge_live needs METRILARK_PURGE_JOURNAL_* and runs from journal_purge.py.
  # 4-06 S21 deletion_e2e_live needs the same journal clone and runs from deletion_e2e.py.
  # 4-07 S18 cycle_live replay::* run from journal_processing.py (journal-schema);
  # 4-07 S13 restore_allocator runs from journal_allocator.py (journal-schema, journal-live).
  # 4-07 S23b restore_cursor_rollback_live, restore_verify_live and the two S12
  # rebase_live journal cases run from journal_restore_live.py (journal-live, deferred,
  # --full only; alone: journal_schema.py --live-only journal-restore): a journal
  # clone, a one-secret ClickHouse, an owned control plane.
  # INTEGRATION_ORPHANS above need a harness that no CI step starts yet (scripts/dev
  # runners): they are listed as a coverage hole in docs/backlog/stage-5.md, not dropped.
  # The restore-live tests (held::remote::process::step_nine_across_process_exits
  # needs a metrilark-ops/test-hooks build: featureless, the operator runs
  # /usr/bin/ssh) run from the deferred step restore-live.
  check_integration_orphans || return $?
  check_restore_live_owned || return $?
  local orphans owned
  orphans="$(integration_orphans)"
  owned="$(restore_live_owned)" || return $?
  cargo nextest run --workspace --locked --profile ci --run-ignored ignored-only \
    -E "not (binary(deletion_queue_live) | binary(deletion_verify_live) | test(cursor_bootstrap_from_journal_receipt_starts_the_ledger) | test(cursor_bootstrap_refuses_other_epochs_and_foreign_callers) | test(run_once_journal_ch_bottom_empty_advance_and_crash_replay) | test(stop_between_raw_checkpoint_cas_keeps_final_sums) | test(bisect_quarantines_bad_row_advances_cursor) | test(crash_restarts_go_single_row_then_quarantine_the_record) | test(leader_session_keeps_the_lock_across_ticks_and_the_builder) | test(lag_after_cp_downtime_catches_full_tail) | test(batch_over_limit_matches_single_pass_total) | test(replay_of_same_tail_does_not_change_usage) | test(foreign_epoch_stops_without_cp_dml) | test(late_row_into_sealed_hour_writes_adjustment) | test(mirror_writes_only_after_commit_and_purges_old_history) | test(hourly_invalid_interval_maps_to_invalid_interval) | test(window_close_insert_path) | test(reconcile_job_pass_and_window_close) | test(expire_step_monthly_live) | binary(journal_purge_live) | binary(deletion_e2e_live) | test(maint_waits_zombie_insert_and_kills_old_worker_query) | binary(ch_restore_live) | (binary(cycle_live) & (test(=replay::full_replay_from_start_matches_reference) | test(=replay::unclean_clickhouse_refuses_start_rollback_replay_no_loss))) | binary(restore_allocator) | binary(restore_cursor_rollback_live) | binary(restore_verify_live) | test(=restore_entrypoint_mirrors_the_rebased_cursor_on_journal) | test(=reservation::step8_rechecks_the_pending_lineage_and_readback_before_publish) | $orphans | $owned)" || return $?
  # 4-06 S16: the zombie check kills every INSERT of `worker` older than its
  # ack, so it runs alone, after the tests whose worker INSERTs it would hit.
  cargo nextest run --workspace --locked --profile ci --run-ignored ignored-only \
    -E 'test(maint_waits_zombie_insert_and_kills_old_worker_query)'
  # 4-06 S17: the queue waits for and kills every unfinished mutation of the
  # deletion tables and stops merges of `visits`: alone, one test at a time.
  cargo nextest run --workspace --locked --profile ci --run-ignored ignored-only \
    --test-threads 1 -E 'binary(deletion_queue_live)'
  # 4-06 S18: verifying issues and waits for mutations and detaches a part of
  # its own day; it waits for the queue tests' mutations to be done: alone too.
  cargo nextest run --workspace --locked --profile ci --run-ignored ignored-only \
    --test-threads 1 -E 'binary(deletion_verify_live)' || return $?
  # 4-07 S21: the registry pass names its mutations by the table's ids before
  # and after (restore runs alone); its own binary, alone, one at a time.
  cargo nextest run --workspace --locked --profile ci --run-ignored ignored-only \
    --test-threads 1 -E 'binary(ch_restore_live)'
}

step_e2e_golden() {
  # 3-07 S1: every golden case through the product chain on owned fixtures
  # (journal pair on a frozen clock, control plane, ClickHouse); not the
  # compose stack. Every golden report is compared, none skipped.
  python3 -I tests/e2e-golden/run.py
}

step_caddy() {
  # Fail the cheap deadline inequalities before starting Docker or building.
  python3 -I scripts/ci/caddy_contract.py --static-only || return $?
  python3 -I scripts/ci/tests/caddy_support_test.py
  python3 -I scripts/ci/tests/caddy_rust_test.py
  # On Linux the upstreams must listen on 0.0.0.0 (lib.sh, load_ci_env); with
  # live database credentials that is only acceptable on a throwaway runner.
  if is_linux && [[ "${CI:-}" != true ]]; then
    skip_because "Linux outside CI would expose api/ingest on 0.0.0.0; run with CI=true on a throwaway machine"
  fi
  ensure_services
  # The CLI migrates the journal; Python migrates its disposable control plane
  # before seeding real product tenants. Public binaries stay featureless for release
  # parity; test-hooks belongs only to the separately compiled seed target.
  cargo test --locked -p metrilark-ingest --features test-hooks --test edge --no-run
  cargo build --workspace --bins --locked
  python3 -I scripts/ci/caddy_contract.py
  rendered_settings_load
}

# 4-09 S18 (F4): rendered_settings_load (infra_app_rules_test.py) on the
# featureless debug binaries: each service starts with its staging and
# production environment and must pass configuration.
# salt-rotator is the worker under that name, as in the image.
# The caddy contract's tenant seed runs `cargo test -p metrilark-ingest
# --features test-hooks`, which links the test-hooks build back to
# target/debug/ingest (cargo re-links a fresh unit too), and that build
# refuses production. Rebuilding the featureless set here compiles nothing
# new and links the plain binaries back before the links below are taken.
rendered_settings_load() {
  local bin_dir output status=0
  cargo build --workspace --bins --locked || return $?
  bin_dir="$(mktemp -d)"
  ln -s "$ROOT/target/debug/api" "$bin_dir/api"
  ln -s "$ROOT/target/debug/ingest" "$bin_dir/ingest"
  ln -s "$ROOT/target/debug/worker" "$bin_dir/worker"
  ln -s "$ROOT/target/debug/worker" "$bin_dir/salt-rotator"
  ensure_venv
  output="$(METRILARK_RENDERED_SETTINGS_BIN_DIR="$bin_dir" \
    py -m unittest discover -s scripts/ci/tests -p 'infra_app_rules_test.py' -k rendered_settings_load 2>&1)" \
    || status=$?
  rm -rf "$bin_dir"
  printf '%s\n' "$output"
  # A skip would pass silently: the test must have run.
  if ((status == 0)) && ! printf '%s\n' "$output" | grep -qx 'OK'; then
    echo "rendered_settings_load did not run (skipped)" >&2
    return 1
  fi
  return "$status"
}

step_privacy_canary() {
  python3 -I scripts/ci/caddy_contract.py --static-only || return $?
  local skip_ingest=0
  if is_linux && [[ "${CI:-}" != true ]]; then
    skip_ingest=1
    echo "ingest behind Caddy: skipped (Linux outside CI would bind ingest on 0.0.0.0; needs CI=true); ClickHouse and PostgreSQL canaries still run"
  fi
  python3 -I scripts/ci/tests/ingest_steps_test.py
  python3 -I scripts/ci/tests/ingest_fixture_test.py
  python3 -I scripts/ci/tests/privacy_canary_test.py
  python3 -I scripts/ci/tests/privacy_canary_raw_test.py
  ensure_venv
  ensure_services
  # Preserve the plain ingest executable before the fixture seeds with test-hooks.
  if [[ "$skip_ingest" == 0 ]]; then
    cargo test --locked -p metrilark-ingest --features test-hooks --test edge --no-run
  fi
  cargo build --workspace --bins --locked
  # The real worker writes the canary into events_raw, staging raw and
  # quarantine: the schema must exist even when clickhouse-schema was not selected.
  load_ci_env
  "$ROOT/target/debug/metrilark" migrate-clickhouse
  # The canary reaches journal-pg through `compose exec`; name its profile.
  if [[ "$skip_ingest" == 1 ]]; then
    COMPOSE_PROFILES=journal py scripts/ci/privacy_canary.py --skip-ingest
  else
    COMPOSE_PROFILES=journal py scripts/ci/privacy_canary.py
  fi
}

# Public routes anywhere in the workspace: a router built in crates/identity
# and merged into api counts as much as one written in crates/api. The ops
# router (crates/server) and test helpers (crates/testkit) do not count.
# grep exits 1 for "no match"; anything above is an error, not "no routes".
has_public_routes() {
  local dirs=() dir status
  for dir in crates/*/src; do
    [[ -d "$dir" ]] || continue
    case "$dir" in crates/server/src|crates/testkit/src) continue ;; esac
    dirs+=("$dir")
  done
  ((${#dirs[@]})) || return 1
  set +e
  grep -rqE '\.(route|nest|merge|route_service|nest_service)\(' "${dirs[@]}"
  status=$?
  set -e
  case "$status" in
    0) return 0 ;;
    1) return 1 ;;
    *) echo "has_public_routes: grep failed with $status" >&2; exit 1 ;;
  esac
}

# auth_ci.py runs the same API suites in every mode, and its live report tests
# (reports::http_tests) fail closed without query_ro ClickHouse: every step that
# runs it starts the services, exports their env and applies the ClickHouse
# migrations, so the step passes with --only as well as after clickhouse-schema.
prepare_report_clickhouse() {
  ensure_services
  cargo build -p metrilark-cli --locked
  load_ci_env
  export CI_ENV_FILE
  "$ROOT/target/debug/metrilark" migrate-clickhouse
}

step_get_safety() {
  has_public_routes || skip_because "no public routes yet"
  ensure_venv
  prepare_report_clickhouse
  py scripts/ci/auth_ci.py --mode get-safety
}

step_response_schemas() {
  has_public_routes || skip_because "no public routes yet"
  python3 -I scripts/ci/caddy_contract.py --static-only || return $?
  local skip_ingest=0
  if is_linux && [[ "${CI:-}" != true ]]; then
    skip_ingest=1
    echo "ingest behind Caddy: skipped (Linux outside CI would bind ingest on 0.0.0.0; needs CI=true); auth response schemas still run"
  fi
  ensure_venv
  py -I scripts/ci/tests/ingest_schemas_test.py
  prepare_report_clickhouse
  # Preserve the plain ingest executable before the fixture seeds with test-hooks.
  if [[ "$skip_ingest" == 0 ]]; then
    cargo test --locked -p metrilark-ingest --features test-hooks --test edge --no-run
  fi
  cargo build --workspace --bins --locked
  METRILARK_CI_SKIP_INGEST="$skip_ingest" py scripts/ci/auth_ci.py --mode response-schemas
}

step_schemathesis() {
  has_public_routes || skip_because "no public routes yet"
  python3 -I scripts/ci/caddy_contract.py --static-only || return $?
  local skip_ingest=0
  if is_linux && [[ "${CI:-}" != true ]]; then
    skip_ingest=1
    echo "ingest behind Caddy: skipped (Linux outside CI would bind ingest on 0.0.0.0; needs CI=true); auth Schemathesis still runs"
  fi
  ensure_venv
  prepare_report_clickhouse
  # Preserve the plain ingest executable before the fixture seeds with test-hooks.
  if [[ "$skip_ingest" == 0 ]]; then
    cargo test --locked -p metrilark-ingest --features test-hooks --test edge --no-run
  fi
  cargo build --workspace --bins --locked
  local venv="$CI_WORK/schemathesis"
  export HYPOTHESIS_STORAGE_DIRECTORY="$CI_WORK/hypothesis"
  if [[ "$(cat "$venv/.version" 2>/dev/null)" != "$SCHEMATHESIS_VERSION" ]]; then
    python3 -m venv "$venv"
    "$venv/bin/pip" install --quiet --disable-pip-version-check "schemathesis==$SCHEMATHESIS_VERSION"
    echo "$SCHEMATHESIS_VERSION" > "$venv/.version"
  fi
  "$venv/bin/python" -I scripts/ci/tests/schemathesis_hooks_test.py
  "$venv/bin/python" -I scripts/ci/tests/ingest_schemathesis_test.py
  METRILARK_CI_SKIP_INGEST="$skip_ingest" py scripts/ci/auth_ci.py --mode schemathesis --st "$venv/bin/st"
}

step_compat() {
  [[ -d migrations ]] || skip_because "no migrations yet (1-03)"
  # cp_compat.py compares N-1 with the HEAD api, ingest, worker and migrate CLI;
  # with --only on a fresh tree no earlier step has built them.
  cargo build --workspace --bins --locked
  python3 -I scripts/ci/cp_compat.py
}

# Owns one resource-bounded disposable PostgreSQL cluster and cleans it in
# finally. It never adopts the compose project's containers or developer DBs.
step_postgres_schema() { python3 -I scripts/ci/cp_schema.py; }

step_journal_schema() {
  load_ci_env
  export CI_ENV_FILE
  # S5 fail-closed run_once journal+CH needs compose ClickHouse even when this
  # step runs alone under feature-only CI (owner 2026-12-07).
  ensure_services
  python3 -I scripts/ci/journal_schema.py
}

step_journal_live() {
  # Only a one-line warning on stderr, never a removal and never a failure.
  python3 -I scripts/ci/cache_prune.py --warn || true
  load_ci_env
  export CI_ENV_FILE
  # The evidence of an earlier run must not outlive a red one: journal_schema.py
  # writes the file again only at the end of a green pass.
  rm -f "$CI_WORK/evidence/journal-live.json"
  # The live pass runs ingest_stack.py first and counts it as `ingest-stack`.
  python3 -I scripts/ci/journal_schema.py --live
}

# 2026-12-21: the restore runners of scripts/dev, mode by mode (the MODES table
# of restore_live.py): step 9 on disposable PostgreSQL pairs with the test-hooks
# build, the hours host and the supervised services in an isolated Linux
# runner. Each runner starts and stops its own labelled containers; the step
# removes any a mode left and fails it. No compose services.
step_restore_live() {
  require_tool_version cargo-nextest "$NEXTEST_VERSION"
  # The owned list must select exactly its tests before an hour of runners.
  check_restore_live_owned || return $?
  python3 -I "$RESTORE_LIVE"
}

step_adr0008() {
  ensure_venv
  ensure_services
  py scripts/ci/adr0008_pgbackrest.py
}

# Pure source/runtime logging checks: no databases, venv, or ensure_services.
step_tracing_macros() {
  # Its fixtures resolve offline (see step_test); also when run with --only.
  cargo fetch --locked
  python3 -I scripts/ci/log_canary.py --tracing
}

step_log_canary() { python3 -I scripts/ci/log_canary.py; }

step_alert_rules() {
  # 4-08 D-1: Prometheus rule files are the source, Grafana alerts from the
  # converted provisioning file; promtool runs in the pinned image.
  ensure_venv
  py scripts/ci/alert_rules.py --self-test
  py scripts/ci/alert_rules.py
  # 4-08 S17: the status page and the monthly SLO report on a fake
  # Prometheus API; the report's queries are the promtool cases above, and
  # the series they read must exist (PyYAML from the CI venv).
  py -m unittest discover -s scripts/ci/tests -p 'status_page_test.py'
  py -m unittest discover -s scripts/ci/tests -p 'slo_report_test.py'
  # 4-08 S2 (S-16): observability only on loopback/WireGuard, Grafana
  # without anonymous access, Caddy access logs without client IP.
  py scripts/ci/observability_config.py --self-test
  py scripts/ci/observability_config.py
}

# 4-09 S2 (finding S-9): secrets of the deployed environments only through
# SOPS and the manifest; no network, no Docker.
step_infra_secrets() { python3 -I scripts/ci/infra_secrets.py; }

# 4-09 S3: the plans come from infra/check.sh (pinned OpenTofu, placeholder
# credentials, dead proxy: never a provider API; the provider registry only on
# the first init).
step_infra_policy() {
  infra/check.sh
  python3 -I scripts/ci/infra_policy.py
  # 4-09 S8: the rules on the rendered node configuration; PyYAML from the
  # CI venv, whose run also covers the repository case of the test.
  ensure_venv
  py scripts/ci/infra_compose_policy.py
  # 4-09 S18 (F4): the suites whose repository cases need PyYAML run here in
  # the venv; ci-lib runs them under `python3 -I`, where those cases skip.
  # Stage 6: the single-host profile's generation, overrides and rule variants.
  run_venv_tests 82 'infra_compose_policy_test.py'
  run_venv_tests 5 'infra_compose_policy_single_test.py'
  run_venv_tests 32 'infra_app_rules_test.py'
  run_venv_tests 85 'infra_single_test.py'
  run_venv_tests 21 'infra_single_pins_test.py'
  run_venv_tests 55 'infra_size_test.py'
  run_venv_tests 3 'placeholder_scan_render_test.py'
}

# Like run_offline_tests, in the CI venv (PyYAML), where a skipped test does
# not count toward the floor: a suite whose repository cases skip here fails.
run_venv_tests() {
  local floor="$1" suite="$2" output ran skipped executed
  output="$(py -m unittest discover -s scripts/ci/tests -p "$suite" 2>&1)" || { printf '%s\n' "$output"; return 1; }
  ran="$(printf '%s\n' "$output" | sed -n 's/^Ran \([0-9][0-9]*\) tests\{0,1\} in .*/\1/p' | tail -1)"
  skipped="$(printf '%s\n' "$output" | sed -n 's/^OK (.*skipped=\([0-9][0-9]*\).*/\1/p' | tail -1)"
  executed=$((${ran:-0} - ${skipped:-0}))
  echo "scripts/ci/tests/$suite: executed $executed of ${ran:-0} tests in the venv (floor $floor)"
  if ((executed < floor)); then
    printf '%s\n' "$output"
    echo "scripts/ci/tests/$suite: expected at least $floor executed tests, $executed ran without a skip" >&2
    return 1
  fi
}

# 4-09 S6: staging and production render the same Compose files and templates
# and differ only in the allowlisted values. PyYAML comes from the CI venv;
# the repository case of infra_parity_test.py, skipped in ci-lib, runs here.
# 4-09 S14: scripts/release.sh --dry-run of both environments against the
# rollout order of operations, with stubs for every tool that leaves the machine.
step_release_order() {
  python3 -I scripts/ci/release_order.py
}

step_infra_parity() {
  ensure_venv
  py scripts/ci/infra_parity.py
  py -m unittest discover -s scripts/ci/tests -p 'infra_parity_test.py'
}

step_alert_metrics() {
  # 4-08 D-3: no rule on a series nobody defines. D-7: every runbook exists,
  # so the alert-runbooks check (rules, alert list, runbooks) runs here too.
  ensure_venv
  py scripts/ci/alert_metrics.py --self-test
  py scripts/ci/alert_metrics.py
  py scripts/ci/alert_runbooks.py --self-test
  py scripts/ci/alert_runbooks.py
  # 4-08 S11: the Grafana dashboards are the generator's output, query only
  # series this step knows and link to runbooks that exist.
  py scripts/ci/dashboards.py --self-test
  py scripts/ci/dashboards.py --check
}
