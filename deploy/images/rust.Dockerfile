# Rust images of staging and production (4-09 S7, ADR-0009 «Образы»).
# Built by deploy/images/build.sh, never by hand: it cross-builds the release
# binaries with cargo-zigbuild, refuses a binary that carries a build-only
# feature, and passes the bases pinned in scripts/ci/versions.sh. The build
# context is build/images/rust/ and holds only bin/. No RUN step, so buildx
# --platform linux/amd64 only packages and needs no emulation.
ARG RUNTIME_IMAGE
ARG JOURNAL_IMAGE

# api, ingest, worker, the metrilark CLI, journal-init, and salt-rotator: the
# worker file under the name it starts by (ADR-0005 §3; the worker reads its
# role from argv[0]). Compose names the command; distroless has no shell.
FROM ${RUNTIME_IMAGE} AS app
COPY --chmod=0555 bin/api bin/ingest bin/worker bin/metrilark bin/metrilark-journal-init bin/salt-rotator /usr/local/bin/
# The nonroot user of distroless.
USER 65532:65532

# journal-guard on the journal's PostgreSQL base, as in docker-compose.dev.yml:
# it reads the slot's PGDATA with the server's own tools.
FROM ${JOURNAL_IMAGE} AS journal
COPY --chmod=0555 bin/metrilark /usr/local/bin/metrilark
# The postgres user of the Debian PostgreSQL image.
USER 999:999
