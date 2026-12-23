import path from "node:path";
import { fileURLToPath } from "node:url";

import type { NextConfig } from "next";

const frontendDir = path.dirname(fileURLToPath(import.meta.url));
// The mock build reads contract fixtures from docs/ (one set for Rust and TS,
// ADR-0009), which lies outside this package.
const repositoryRoot = path.resolve(frontendDir, "..");

const isMockBuild = process.env.METRILARK_MOCK_API === "1";

const nextConfig: NextConfig = {
  output: "standalone",
  poweredByHeader: false,
  reactStrictMode: true,
  outputFileTracingRoot: repositoryRoot,
  turbopack: {
    root: repositoryRoot,
    // A normal build resolves the mock transport to a stub, so the mock
    // router and the fixtures never enter the module graph or a chunk.
    resolveAlias: isMockBuild ? {} : { "@/mocks/transport": "./src/mocks/disabled.ts", "@/mocks/reference": "./src/mocks/disabled.ts" },
  },
  // Build-time constant read by the transport and the startup guard;
  // scripts/check-no-mocks-in-build.mjs verifies a normal build is clean.
  env: { METRILARK_MOCK_API: isMockBuild ? "1" : "0" },
  experimental: {
    cpus: 1,
    // Never reuse a dynamic page from the client router cache: after a role
    // change or an organization switch the user must not see the old render.
    staleTimes: { dynamic: 0 },
  },
  typescript: { ignoreBuildErrors: false },
};

export default nextConfig;
