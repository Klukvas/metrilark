# The stand's backup sidecar (4-07 S1, ADR-0008 п. 6): clickhouse-backup from
# its official image, pinned by digest, plus age from its official GitHub
# release, checked against the release asset's sha256 before it is unpacked.
# Every pin comes from scripts/ci/versions.sh through build arguments; none
# has a default, so a build without them fails instead of fetching something
# unpinned.
ARG CLICKHOUSE_BACKUP_IMAGE
FROM ${CLICKHOUSE_BACKUP_IMAGE}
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
