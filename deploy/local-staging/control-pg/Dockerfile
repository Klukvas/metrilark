# The stand's control-pg (4-07 S7, ADR-0008 п. 4): the pinned PostgreSQL 18.6
# image of every other control plane, plus pgBackRest 2.60.0 for
# archive-push and the backups of scripts/backup/pg_backup.sh.
#
# PGDG keeps only current package versions: when 2.61 ships, this exact pin
# disappears from apt.postgresql.org and the build fails with "version not
# found" — take it from apt-archive.postgresql.org or move the pin together
# with ADR-0008 (same as scripts/ci/pgbackrest/Dockerfile).
FROM postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5

RUN apt-get update \
 && apt-get install -y --no-install-recommends pgbackrest=2.60.0-1.pgdg12+1 \
 && rm -rf /var/lib/apt/lists/* \
 && install -d -o postgres -g postgres -m 0700 /var/spool/pgbackrest /var/log/pgbackrest /etc/pgbackrest \
 && pgbackrest version | grep -qxF 'pgBackRest 2.60.0'
