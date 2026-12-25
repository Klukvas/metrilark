# Next.js image of staging and production (4-09 S7): the standalone server
# of frontend/ (`output: "standalone"`). Built by deploy/images/build.sh with
# the repository as the context (web.Dockerfile.dockerignore sends only
# frontend/ and what the type check of `pnpm build` imports from outside it:
# docs/contracts/fixtures as @fixtures/*, the SDK sources of tests/contract)
# and the base pinned in scripts/ci/versions.sh.
#
# Both stages run on linux/amd64: the dependencies with native parts (sharp,
# the SWC compiler) are installed for the platform that runs them. On an
# arm64 operator machine that means emulation, so this build is slower.
ARG NODE_IMAGE

FROM ${NODE_IMAGE} AS build
ENV CI=1 NEXT_TELEMETRY_DISABLED=1 COREPACK_ENABLE_DOWNLOAD_PROMPT=0
# The tracing root of next.config.ts is the parent of frontend/.
WORKDIR /src/frontend
COPY frontend/package.json frontend/pnpm-lock.yaml frontend/pnpm-workspace.yaml ./
RUN corepack enable && pnpm install --frozen-lockfile
COPY frontend/ ./
COPY docs/contracts/fixtures/ /src/docs/contracts/fixtures/
# tests/contract type-check the snippets against the SDK sources.
COPY sdk/browser/src/ /src/sdk/browser/src/
COPY sdk/server-ts/src/ /src/sdk/server-ts/src/
# `pnpm build` also runs scripts/check-no-mocks-in-build.mjs: the mock
# transport never reaches this image.
RUN pnpm build && node scripts/prepare-standalone.mjs

FROM ${NODE_IMAGE} AS web
ENV NODE_ENV=production NEXT_TELEMETRY_DISABLED=1 PORT=3000 HOSTNAME=0.0.0.0
WORKDIR /app
COPY --from=build /src/frontend/.next/standalone/ ./
# The node user of the official Node image; the files stay root-owned.
USER 1000:1000
EXPOSE 3000
CMD ["node", "frontend/server.js"]
