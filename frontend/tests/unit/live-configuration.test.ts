import { readFileSync } from "node:fs";
import path from "node:path";

import { expect, it } from "vitest";

it("keeps every live runner setting in METRILARK_LIVE_* and documents it", () => {
  const frontend = path.resolve(import.meta.dirname, "../..");
  const sources = ["playwright.live.config.ts", "e2e-live/mailpit.ts"].map((name) => readFileSync(path.join(frontend, name), "utf8"));
  const variables = sources.flatMap((source) => [...source.matchAll(/process\.env\.(METRILARK_[A-Z_]+)/g)].map((match) => match[1]));
  expect(variables).toContain("METRILARK_LIVE_MAILPIT_URL");
  expect(variables.every((name) => name?.startsWith("METRILARK_LIVE_"))).toBe(true);
  const readme = readFileSync(path.join(frontend, "README.md"), "utf8");
  for (const name of variables) expect(readme).toContain(`\`${name}\``);
});
