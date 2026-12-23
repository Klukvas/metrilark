# Journal primary of the 3-07 golden E2E: PostgreSQL 18.6 (same base as
# scripts/ci/pgbackrest/Dockerfile) with Debian libfaketime. The harness owns
# the primary's wall clock: `received_at` is `pg_catalog.clock_timestamp()`
# inside `journal.lock_keys` (2-16) and the golden fixtures fix it to the
# millisecond, so product SQL stays unchanged and only time is moved.
#
# The clock file starts at "+0" (real time). The fixture superuser freezes it
# with `COPY (SELECT '<UTC timestamp>') TO '/var/lib/metrilark-clock/now'`;
# FAKETIME_NO_CACHE makes every time call read the file again. A frozen clock
# never fires wall-clock timeouts or ends pg_sleep, so this image is for the
# serial harness only and never for the standby or a product deployment.
#
# realwait.so goes ahead of libfaketime: libfaketime reads the real clock in a
# signal handler that interrupts one of its wrapped waits, and PostgreSQL's
# SIGALRM handler then ended idle transactions on a deadline set on the frozen
# clock (3-07 S4; see realwait.c).
FROM postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5 AS realwait
RUN apt-get update \
 && apt-get install -y --no-install-recommends gcc libc6-dev \
 && rm -rf /var/lib/apt/lists/*
COPY realwait.c /src/realwait.c
RUN gcc -O2 -Wall -Wextra -Werror -shared -fPIC -o /src/realwait.so /src/realwait.c -ldl

FROM postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5

RUN apt-get update \
 && apt-get install -y --no-install-recommends libfaketime=0.9.10-2.1 \
 && rm -rf /var/lib/apt/lists/* \
 && install -d /usr/local/lib/metrilark-clock \
 && ln -s /usr/lib/*-linux-gnu/faketime/libfaketimeMT.so.1 /usr/local/lib/metrilark-clock/libfaketime.so.1 \
 && test -e /usr/local/lib/metrilark-clock/libfaketime.so.1 \
 && install -d -o postgres -g postgres -m 0700 /var/lib/metrilark-clock \
 && printf '+0\n' > /var/lib/metrilark-clock/now \
 && chown postgres:postgres /var/lib/metrilark-clock/now

COPY --from=realwait /src/realwait.so /usr/local/lib/metrilark-clock/realwait.so

ENV LD_PRELOAD="/usr/local/lib/metrilark-clock/realwait.so /usr/local/lib/metrilark-clock/libfaketime.so.1" \
    FAKETIME_TIMESTAMP_FILE=/var/lib/metrilark-clock/now \
    FAKETIME_NO_CACHE=1 \
    FAKETIME_DONT_FAKE_MONOTONIC=1
USER postgres
