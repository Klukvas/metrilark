#!/usr/bin/env node
/**
 * Fails when a normal build (`pnpm build`, without METRILARK_MOCK_API) carries
 * the mock transport or fixture data (1-07 council, Q3). Run after `pnpm build`.
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", ".next");
const MARKERS = [
  "metrilark-mock-transport",
  "mock-csrf-token-not-a-secret",
  // Organization id used by every contract fixture.
  "org_01j3tw4000e00800000000005h",
];
const SCANNED = /\.(js|mjs|cjs|json|html|rsc|body)$/;

function walk(directory) {
  return readdirSync(directory).flatMap((name) => {
    const full = path.join(directory, name);
    if (name === "cache") {
      return [];
    }
    return statSync(full).isDirectory() ? walk(full) : [full];
  });
}

let files;
try {
  files = walk(root).filter((file) => SCANNED.test(file));
} catch (error) {
  console.error(`No build found at ${root}; run \`pnpm build\` first.`, error);
  process.exit(2);
}

const hits = files.flatMap((file) => {
  const text = readFileSync(file, "utf8");
  return MARKERS.filter((marker) => text.includes(marker)).map((marker) => `${path.relative(root, file)}: ${marker}`);
});

if (hits.length > 0) {
  console.error("Mock code or fixture data found in the build:\n" + hits.join("\n"));
  process.exit(1);
}
process.stdout.write(`OK: ${files.length} build files, no mock markers.\n`);
