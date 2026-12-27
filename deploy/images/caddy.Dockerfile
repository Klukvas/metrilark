# Caddy of staging and production (4-09 S11, ADR-0009 «Reverse proxy и TLS»):
# Caddy with the DNS modules of Hetzner (D-4) and Cloudflare, for DNS-01 (snippet tls_dns
# of infra/templates/common/caddy/Caddyfile.tmpl). Built by
# deploy/images/build.sh caddy, which passes the pins of scripts/ci/versions.sh.
# xcaddy runs on the build machine's own platform and cross-compiles for
# linux/amd64, so no emulation is needed; Go checks every module against
# sum.golang.org.
ARG BUILDER_IMAGE
ARG RUNTIME_IMAGE

FROM --platform=$BUILDPLATFORM ${BUILDER_IMAGE} AS build
ARG CADDY_VERSION
ARG CADDY_DNS_MODULE
ARG CADDY_DNS_MODULE_CLOUDFLARE
# IMAGE_REBUILD_EPOCH of scripts/ci/versions.sh: a new value misses the build
# cache here, so the build runs again from the pinned bases.
ARG REBUILD_EPOCH
# The builder image asks xcaddy for a file capability (XCADDY_SETCAP=1), and COPY
# would carry it along: under cap_drop ALL the kernel refuses to start such a binary.
RUN : "rebuild epoch ${REBUILD_EPOCH}" \
 && XCADDY_SETCAP=0 GOOS=linux GOARCH=amd64 CGO_ENABLED=0 xcaddy build "$CADDY_VERSION" \
      --with "$CADDY_DNS_MODULE" --with "$CADDY_DNS_MODULE_CLOUDFLARE" --output /out/caddy \
 && capabilities="$(getcap /out/caddy)" && [ -z "$capabilities" ]

# The base of docker-compose.dev.yml and the stand, with the binary replaced by
# one without a file capability: the container binds 80 and 443 through
# net.ipv4.ip_unprivileged_port_start (deploy/*.yml), which works under
# no-new-privileges, where file capabilities do not.
FROM ${RUNTIME_IMAGE} AS caddy
COPY --from=build --chmod=0555 /out/caddy /usr/bin/caddy
# A dedicated account: its data directory and token file belong to it alone.
USER 2200:2200
