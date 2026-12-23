# PostgreSQL 18.6 with pgBackRest 2.60.0, for the ADR-0008 checks in
# scripts/ci/adr0008_pgbackrest.py. Same base image as docker-compose.dev.yml.
FROM postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5

# PGDG keeps only current package versions: when 2.61 ships, this exact pin
# disappears from apt.postgresql.org and the build fails with "version not
# found". Then take it from apt-archive.postgresql.org or move the pin
# together with ADR-0008. iptables: the same image, run as root in the repo2
# proxy's network namespace, drops its packets (a repo that never answers).
RUN apt-get update \
 && apt-get install -y --no-install-recommends pgbackrest=2.60.0-1.pgdg12+1 iptables \
 && rm -rf /var/lib/apt/lists/* \
 && install -d -o postgres -g postgres /pg /var/spool/pgbackrest /var/log/pgbackrest /etc/pgbackrest

COPY cluster.sh /usr/local/bin/cluster.sh
USER postgres
ENTRYPOINT ["sleep", "infinity"]
