#!/usr/bin/env bash
# Local CI for Metrilark. GitHub Actions calls this script (.github/workflows/ci.yml).
#
#   scripts/ci.sh                  quick gate; journal-live waits for --full until the first deploy
#   scripts/ci.sh --full           every step, including the live gates
#   scripts/ci.sh --list           list the steps
#   scripts/ci.sh --only a,b       run only these steps
#   scripts/ci.sh --skip a,b       skip these steps inside the selected set
#   scripts/ci.sh --keep-services  leave the CI containers running afterwards
#
# The default includes mandatory postgres-schema and quick journal-schema.
# Journal paths require journal-live only when JOURNAL_LIVE_AUTO=1 in
# scripts/ci/lib.sh; it is 0 until the first server deploy, and the run only
# names the journal change. --full runs every live gate.
# live-e2e, stage1 and later live gates otherwise wait for --full. frontend also
# waits for --full locally, but GitHub runs it as its own job on every push to
# main and every pull request (scripts/ci.sh --only frontend, ci.yml).
#
# Services run in their own compose project (metrilark-ci) on their own ports
# with throwaway passwords and volumes, so a run never touches a developer's
# containers or data. Its volumes are removed at the end.
#
# A step whose subject does not exist yet (no frontend/, no API routes, no
# migrations) is skipped with the reason and switches itself on when the
# subject appears. Exit code: 0 when nothing failed, 1 otherwise.
set -Eeuo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
# shellcheck source=scripts/ci/lib.sh
source scripts/ci/lib.sh

STEPS=(
  "ci-lib:isolated CI lock and live stack safety tests without Docker"
  "fmt:cargo fmt --check"
  "clippy:cargo clippy, warnings are errors"
  "test:cargo nextest, unit and process tests"
  "doctest:cargo test --doc"
  "deny:cargo deny check; every exception has a reason and a date"
  "release-features:release build has no test-hooks or fake-providers feature"
  "release-label:changes to wire formats carry a release label"
  "workflows:GitHub Actions pinned by SHA, read-only permissions"
  "openapi:@redocly/cli lint of api.openapi.yaml"
  "fixtures:verify.py --require-schema"
  "tzdata:local date changes on the 15-min grid; timezone allow-list"
  "ch-templates:ClickHouse queries use server-side parameters only; every system log table in server.xml is off or has a TTL"
  "clickhouse-schema:ClickHouse migrations, catalog and per-user ACL on real ClickHouse 26.8"
  "tracing-macros:syn audit of tracing macros and the static message catalogue"
  "log-canary:request data never reaches stdout or panic stderr"
  "alert-rules:promtool check and test of ops/observability rules, a firing and a quiet case per rule, Grafana provisioning in sync"
  "alert-metrics:metric names of the alert rules exist in crates/ macros or the closed exporters list; alert-runbooks: rules, alert list and runbooks agree"
  "infra-secrets:no plaintext secret or key-like string in infra/ and deploy/secrets/, state and plans ignored, every LOGIN role has a manifest secret"
  "infra-policy:tofu validate and plan -refresh=false of staging and production with placeholder credentials, then the infra rules on the plans (servers, firewalls, buckets, DNS), the Robot firewall, the manifest keys and the rendered node services (data and applications)"
  "infra-parity:staging and production render the same Compose files and templates and differ only in the values of infra/parity-allowlist.yml"
  "release-order:scripts/release.sh --dry-run follows the rollout order of operations, the rollback reverses it without migrations, and no tool that leaves the machine runs"
  "postgres-schema:control-plane migrations, exact grants and real PostgreSQL invariants"
  "journal-schema:journal migrations, exact ACL and the three canonical red controls on real PostgreSQL"
  "journal-live:(deferred, --full only) the restore journal suite, all 108 red controls, SQL fixtures, S6, E2, E3-E8, adapter repeat, the runtime suite, ingest and worker on an empty journal"
  "frontend:lint, typecheck, tests, API types, builds, Playwright e2e, pnpm audit"
  "sdk-server-ts:server TypeScript SDK: lint, typecheck, unit and loopback tests, build, pnpm audit"
  "sdk-mcp:local read-only MCP server: lint, typecheck, tests over a mock API and stdio, build, pnpm audit"
  "sdk-browser:browser tracker: lint, types, bundle budget, unit, Playwright against the mock, pnpm audit"
  "sdk-live:production server SDK and browser tracker through real Caddy/ingest, exact test and journal evidence"
  "overload-live:G2-12 local two-tenant overload: bounded RSS/in-flight, contractual 503 body_budget/load_shed, neighbor 202"
  "live-e2e:dashboard journeys on the local staging stand, light journal (macOS)"
  "stage1-gate:stage 1 inventory, HTTP, chains, race and browser checks (fresh macOS live stacks)"
  "stage1-enumeration:prepared auth enumeration timing, E2E 1000 samples/class/operation, A/A 3 × 200 (own macOS live stack)"
  "integration:#[ignore] tests against live databases"
  "restore-live:(deferred, --full only) restore step 9 runners of scripts/dev on disposable PostgreSQL and isolated Linux: test-hooks build, 10 modes (scripts/ci/restore_live.py --list)"
  "e2e-golden:golden cases through ingestion HTTP, journal, worker, ClickHouse and the query API (3-07)"
  "caddy:ADR-0010 п. 7 contract test through Caddy"
  "privacy-canary:canary «Данные» in database/journal/raw/quarantine/API/Rust/Caddy"
  "get-safety:18 auth operations preserve business state on safe methods"
  "response-schemas:57 auth/tenancy/project/ingest operations, status/schema/header matrix"
  "schemathesis:54 auth/tenancy/project/ingest operations, positive/negative OpenAPI checks"
  "compat:binaries N-1 against migrations N"
  "adr0008:pgBackRest and Garage checks of ADR-0008"
  "ch-backup:clickhouse-backup 2.8.3 on ClickHouse 26.8: copy by the real backup user, restore into clean ClickHouse, refusals (macOS)"
  "restore-drill:4-07 restore drill on the full local staging stand: pg_hba of cp_failover/cp_restore, pgBackRest, scenarios (a) PITR, (b) ClickHouse replay, (d) unclean ClickHouse (macOS)"
  "ch-upgrade-smoke:(deferred, --full only) 4-11 ClickHouse LTS upgrade and rollback on scratch servers: current pin to \$METRILARK_CH_UPGRADE_TARGET (unset: same-version restart only), schema, rows, checksums, report queries, restore of the pre-upgrade copy; images must be local"
  # Last: it stops the CI services first, the Docker VM cannot hold both (4-14 D-16).
  "staging-smoke:local staging stand from scratch: /readyz of every process, Caddy, no ClickHouse admin password in services, demo site event in getOverview (macOS)"
)

parse_args "$@"
trap ci_cleanup EXIT
run_steps
