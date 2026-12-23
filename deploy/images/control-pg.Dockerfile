# control-pg of staging and production (4-09 S15b, ADR-0008 п. 4): the
# pinned PostgreSQL base of every other PostgreSQL here, plus pgBackRest for
# archive-push, the backups and restore. Built by deploy/images/build.sh
# control-pg with the pins of scripts/ci/versions.sh. The configuration is
# mounted: the directory /etc/pgbackrest from /etc/metrilark/pgbackrest (the
# render, installed by host/apply.sh), conf.d/secrets.conf from the release's
# secrets; the spool is a host directory.
ARG POSTGRES_IMAGE

FROM ${POSTGRES_IMAGE} AS control-pg
ARG PGBACKREST_VERSION
ARG PGBACKREST_PACKAGE
# IMAGE_REBUILD_EPOCH of scripts/ci/versions.sh: a new value misses the build
# cache here, so apt-get fetches the current ca-certificates and dependencies.
ARG REBUILD_EPOCH
RUN : "rebuild epoch ${REBUILD_EPOCH}" \
 && apt-get update \
 && apt-get install -y --no-install-recommends "pgbackrest=${PGBACKREST_PACKAGE}" ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && install -d -o postgres -g postgres -m 0700 /var/spool/pgbackrest /var/log/pgbackrest \
 && install -d -m 0755 /etc/pgbackrest/conf.d \
 && pgbackrest version | grep -qxF "pgBackRest ${PGBACKREST_VERSION}"
# The postgres account of the base image; Compose names the same uid.
USER 999:999
