import { readdirSync, readFileSync } from "node:fs";
import { join, sep } from "node:path";
import { describe, expect, it } from "vitest";

/**
 * A write refreshes its reads through `refreshAfterWrite`: a bare
 * `invalidateQueries` joins a first read still in flight, and the screen keeps
 * the answer from before the write. The sites below were reviewed in stage 5
 * and their write cannot meet that read's first load; a new write goes through
 * the helper, or is reviewed the same way and added here with its count.
 */
const CHECKED_BARE_SITES: Readonly<Record<string, number>> = {
  "components/account/account-view.tsx": 2,
  "components/billing/checkout-status.tsx": 2,
  "components/billing/plan-change-dialog.tsx": 2,
  "components/deletion/deletion-panel.tsx": 1,
  "components/deletion/organization-deletion-gate.tsx": 1,
  "components/management/environment-view.tsx": 1,
  "components/management/organization-settings.tsx": 3,
  "components/management/project-config.tsx": 1,
  "components/management/project-settings.tsx": 1,
  "components/management/team-view.tsx": 3,
  "lib/billing/billing-actions.ts": 1,
  "lib/deletion/deletion-target.ts": 3,
  "lib/query/refresh-after-write.ts": 1,
  "lib/settings/property-registry.ts": 4,
  "lib/settings/settings-queries.ts": 1,
};

const SOURCE_ROOT = join(import.meta.dirname, "../../src");

function bareSites(): Record<string, number> {
  const found: Record<string, number> = {};
  for (const entry of readdirSync(SOURCE_ROOT, { recursive: true, encoding: "utf8" })) {
    if (!/\.tsx?$/.test(entry)) continue;
    const count = readFileSync(join(SOURCE_ROOT, entry), "utf8").split("invalidateQueries(").length - 1;
    if (count > 0) found[entry.split(sep).join("/")] = count;
  }
  return found;
}

describe("refresh after a write", () => {
  it("has no bare invalidateQueries beyond the checked sites", () => {
    expect(bareSites()).toEqual(CHECKED_BARE_SITES);
  });
});
