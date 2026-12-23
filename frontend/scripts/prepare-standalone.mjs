#!/usr/bin/env node
/**
 * Completes the `output: "standalone"` artifact: Next leaves static assets
 * outside it, the deployment image and the Playwright gate both need them
 * next to server.js. Run after `pnpm build` or `pnpm build:mock`.
 */
import { cpSync, existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const frontend = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
// The tracing root is the repository, so the app sits under frontend/.
const appDir = path.join(frontend, ".next/standalone/frontend");

if (!existsSync(path.join(appDir, "server.js"))) {
  console.error(`No standalone server at ${appDir}; run \`pnpm build\` first.`);
  process.exit(2);
}
cpSync(path.join(frontend, ".next/static"), path.join(appDir, ".next/static"), { recursive: true });
if (existsSync(path.join(frontend, "public"))) {
  cpSync(path.join(frontend, "public"), path.join(appDir, "public"), { recursive: true });
}
process.stdout.write(`OK: static assets copied into ${path.relative(frontend, appDir)}\n`);
