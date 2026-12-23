#!/usr/bin/env node
/**
 * Fails when src/lib/api/schema.gen.ts is not what openapi-typescript makes
 * from docs/contracts/api.openapi.yaml today: the contract changed and
 * `pnpm gen:api` was not run.
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const frontend = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const committed = path.join(frontend, "src/lib/api/schema.gen.ts");
const workDir = mkdtempSync(path.join(tmpdir(), "metrilark-api-types-"));
const fresh = path.join(workDir, "schema.gen.ts");

try {
  execFileSync(
    "pnpm",
    ["exec", "openapi-typescript", path.join(frontend, "../docs/contracts/api.openapi.yaml"), "--output", fresh],
    { cwd: frontend, stdio: ["ignore", "ignore", "inherit"] },
  );
  if (readFileSync(fresh, "utf8") !== readFileSync(committed, "utf8")) {
    console.error("src/lib/api/schema.gen.ts is stale: run `pnpm gen:api` and commit the result.");
    process.exit(1);
  }
  process.stdout.write("OK: API types match the contract.\n");
} finally {
  rmSync(workDir, { recursive: true, force: true });
}
