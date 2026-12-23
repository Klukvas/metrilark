# The ClickHouse backup sidecar of staging and production (4-09 S15c,
# ADR-0008 п. 6): the stand's sidecar (deploy/local-staging/clickhouse-backup,
# tested by 4-07 S1/S8) under the clickhouse uid. clickhouse-backup from its
# official image pinned by digest, age from its GitHub release checked
# against its sha256; every pin from scripts/ci/versions.sh, no default.
ARG CLICKHOUSE_BACKUP_IMAGE

FROM ${CLICKHOUSE_BACKUP_IMAGE} AS ch-backup
ARG AGE_VERSION
ARG AGE_ARCH
ARG AGE_SHA256
RUN set -eu; \
    test -n "$AGE_VERSION" && test -n "$AGE_ARCH" && test -n "$AGE_SHA256"; \
    curl -fsSL --proto '=https' --tlsv1.2 -o /tmp/age.tar.gz \
      "https://github.com/FiloSottile/age/releases/download/v${AGE_VERSION}/age-v${AGE_VERSION}-linux-${AGE_ARCH}.tar.gz"; \
    echo "${AGE_SHA256}  /tmp/age.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/age.tar.gz -C /tmp; \
    install -m 0755 /tmp/age/age /usr/local/bin/age; \
    install -m 0755 /tmp/age/age-keygen /usr/local/bin/age-keygen; \
    rm -rf /tmp/age /tmp/age.tar.gz; \
    test "$(age --version)" = "v${AGE_VERSION}"
# The clickhouse uid of the server: it reads and cleans the frozen shadow/.
USER 101:101
