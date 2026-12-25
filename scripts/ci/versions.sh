# Pinned versions of the CI tools (ADR-0009), one place for scripts/ci.sh,
# scripts/ci/install-tools.sh and the workflow cache key. Sourced.
# shellcheck shell=bash
NEXTEST_VERSION="0.9.151"
DENY_VERSION="0.20.2"
REDOCLY_VERSION="2.77.0"
SCHEMATHESIS_VERSION="4.33.2"
# SOPS and age of the stand's secrets (4-14 S5, deploy/secrets/staging-local.enc.env):
# official GitHub release binaries, sha256 per platform. Both know the
# post-quantum recipient (age1pq1…) the stand uses. SOPS sums are its
# release's checksums.txt; age publishes no sums file, so its are the release
# assets' digests on GitHub.
SOPS_VERSION="3.13.3"
SOPS_SHA256_darwin_arm64="b97c0d434aab577dc40310e8d22ff9e45eef4c80638ab978daae9b4681c59286"
SOPS_SHA256_darwin_amd64="42162d5cef10b74fcf80a045a70e658d7ce6e63d6ea1be6f347e44015714468d"
SOPS_SHA256_linux_amd64="e5bec3346a873ae91d871550f3e698c1aad962aff462a080e40f25fde17fef6b"
SOPS_SHA256_linux_arm64="53b0abacd38ef1b12a66d6c100956691b9cefce018d91f81e73ddf7438b94d77"
AGE_VERSION="1.3.2"
AGE_SHA256_darwin_arm64="e2020b073c44f692685a24d6abc378817eb81ffaaf49fd0531ef8565f767f2f5"
AGE_SHA256_darwin_amd64="1d1e4bc66e1427edad7739ae7616157de0e79db8b6d2a1497d7d9925fb06a539"
AGE_SHA256_linux_amd64="cbe24006683f8eb669266162894b9a522a1af52f2665fbc63a4bb032ed26ac10"
AGE_SHA256_linux_arm64="6b8dc4333c53a5a57c9e5834e3a48f92605d7154014cd07269ff3327db5d37f4"
# The stand's ClickHouse backup sidecar (4-07 S1, deploy/local-staging/clickhouse-backup):
# the official altinity/clickhouse-backup image by its multi-arch index digest
# (Docker Hub, 2.8.3, git 2246a8bf); age inside it is the release above, checked
# against the AGE_SHA256_linux_* sum of the Docker host's architecture.
CLICKHOUSE_BACKUP_VERSION="2.8.3"
CLICKHOUSE_BACKUP_IMAGE="altinity/clickhouse-backup:2.8.3@sha256:4b1138ad35cfafebbf800eae121801415c8713ebe743eb25e007377b95d10dab"
# Observability (ADR-0009, 4-08): promtool of the alert-rules step runs from the
# Prometheus image; Grafana evaluates and delivers the alerts. Multi-arch index
# digests from Docker Hub.
PROMETHEUS_IMAGE="prom/prometheus:v3.16.0@sha256:e04987641b57704f408e31f6373ba4138ecf27cb4a165d24aabb6c38fddd0f06"
GRAFANA_IMAGE="grafana/grafana:13.3.1@sha256:0615ec4fbd4072004b7d86b46ded63013a74b7d6eb1119273dd89e8fa25c13cf"
# The rest of the stand's profile `observability` (4-08 S2); deploy/local-staging.yml
# names the same strings and scripts/ci/observability_config.py compares them.
LOKI_IMAGE="grafana/loki:3.7.9@sha256:0db216b630ae1f348a1584c67f3cead8b4c1fc839169a39501db664744158e28"
ALLOY_IMAGE="grafana/alloy:v1.21.3@sha256:8ab871206bd2d8f89277f53abffee5f452a293980788d52f85fa183a87a505a4"
NODE_EXPORTER_IMAGE="prom/node-exporter:v1.12.1@sha256:1b4e4438faca4dd7e001dd445d161a4a2091b0fededa84093b3a8dfeae1f1be0"
CADVISOR_IMAGE="ghcr.io/google/cadvisor:v0.60.6@sha256:b8e7d1093144fd088f425ff003d75a4aa405de075db78dae3bc563730b1bd07a"
BLACKBOX_EXPORTER_IMAGE="prom/blackbox-exporter:v0.30.0@sha256:a4b19cef2800d1ab47dd77f7feb9cd9295d45419b0354339f45c912358b5286e"
# Pinned, not yet a stand service: it needs a monitor login the control plane does not have.
POSTGRES_EXPORTER_IMAGE="prometheuscommunity/postgres-exporter:v0.20.1@sha256:ac5ec343104fae0e2d84a27bb8d69b38430a11910c5382cad85d478d2bab713e"
# Application images of staging and production (4-09 S7, deploy/images/), by
# multi-arch index digest. The Rust binaries are cross-built on the operator's
# machine (ADR-0009 «Образы») for glibc 2.36, the glibc of Debian 12 that both
# Rust bases run; buildx only packages them. The journal base is the dev
# compose journal image, so journal-guard runs where E4 tested it.
RUST_RUNTIME_IMAGE="gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f"
JOURNAL_RUNTIME_IMAGE="postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5"
# pgBackRest of control-pg in staging and production (ADR-0008 п. 4; 4-09
# S15b), on the same PostgreSQL base. PGDG keeps only current package
# versions: when a newer one ships, take the pin from apt-archive.postgresql.org
# or move it together with ADR-0008 (as deploy/local-staging/control-pg).
PGBACKREST_VERSION="2.60.0"
PGBACKREST_PACKAGE="2.60.0-1.pgdg12+1"
NODE_IMAGE="node:24.24.0-bookworm-slim@sha256:115c0283a4266dd3efe6c0cd3841738842d8fd66fb8b4fd2eebbaee2ff7d27b8"
RUST_IMAGE_TARGET="x86_64-unknown-linux-gnu.2.36"
# Caddy of the nodes (4-09 S11): the dev compose base with the DNS modules
# built in by xcaddy from the official builder image: Hetzner Cloud DNS API
# (D-4; v2 of the module, v1 spoke the retired DNS Console API) for the two-node
# environments, and Cloudflare (the zone of the single host is registered at
# Cloudflare Registrar, which pins Cloudflare's name servers) for the single host.
# The environment picks one in values.toml (domains.acme_dns_provider).
CADDY_VERSION="v2.11.9"
CADDY_DNS_MODULE="github.com/caddy-dns/hetzner/v2@v2.0.1"
CADDY_DNS_MODULE_CLOUDFLARE="github.com/caddy-dns/cloudflare@v0.2.4"
CADDY_BUILDER_IMAGE="caddy:2.11.9-builder-alpine@sha256:9b3b78b3c3217d80a9c3b1ed0bef225f88a08b13b6ab49d2acb9c25236ce2d8b"
CADDY_RUNTIME_IMAGE="caddy:2.11.9-alpine@sha256:0bbb055bda6793c999bde78b1b5ce3e89f829fb031af2cf50056ea1246559fee"
# The rebuild epoch of the images tagged by content (5, infra/render.py
# CONTENT_TAGGED): caddy and control-pg are rebuilt only when their pins
# change, so their package layers (control-pg's ca-certificates and
# dependencies) age. A new date rebuilds both and changes both tags; for
# control-pg that release needs --restart-control-plane. Bump it for security
# updates (docs/backlog/stage-5.md, «Плановая пересборка образов по содержимому»).
IMAGE_REBUILD_EPOCH="2026-12-21"
# cargo-zigbuild from crates.io (`cargo install --locked`), zig from
# ziglang.org (sha256 of the release tarball, its download index). Both
# releases are older than the 7 days of the supply-chain policy.
CARGO_ZIGBUILD_VERSION="0.24.1"
ZIG_VERSION="0.17.1"
# The registry on the runner that the ci job release-build pushes the rehearsed
# images to (scripts/ci/release_rehearsal.py): the official image by its
# multi-arch index digest (Docker Hub, 3.1.3, published 2026-12-04).
REHEARSAL_REGISTRY_IMAGE="registry:3.1.3@sha256:29172d09b5bc18e830ee72cb587f969766f6305b479daacab52575e1bbc27469"
# Release binaries live apart from ~/.cargo/bin and Homebrew, so a pinned age
# never shadows the owner's own one; scripts/ci and staging-up.sh put it first.
TOOLS_BIN="${METRILARK_TOOLS_BIN:-$HOME/.local/share/metrilark/bin}"
