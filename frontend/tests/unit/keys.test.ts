import { describe, expect, it } from "vitest";

import { differsOnlyInFilters, differsOnlyInRolledDay, portfolioKeyDiffersOnlyInRolledDay, queryKeys, type ProjectScope } from "@/lib/query/keys";

const scope: ProjectScope = { organizationId: "org_a", projectId: "prj_a", environment: "production" };
const params = { from: "2026-11-01", to: "2026-11-07", timezone: "Europe/Kyiv", compare: "none", filters: [] as string[] };
const key = (overrides: Partial<typeof params> = {}, scopeOverrides: Partial<typeof scope> = {}, operation = "timeseries") =>
  queryKeys.report({ ...scope, ...scopeOverrides }, operation, { ...params, ...overrides });

describe("differsOnlyInFilters", () => {
  it("is true when only the filters differ", () => {
    expect(differsOnlyInFilters(key(), key({ filters: ["path:is:/a"] }))).toBe(true);
  });

  it.each([
    ["organization", key({}, { organizationId: "org_b" })],
    ["project", key({}, { projectId: "prj_b" })],
    ["environment", key({}, { environment: "staging" })],
    ["operation", key({}, {}, "breakdown")],
    ["period", key({ from: "2026-10-01" })],
    ["timezone", key({ timezone: "Etc/UTC" })],
    ["comparison", key({ compare: "previous_period" })],
  ])("is false when the %s differs", (_name, other) => {
    expect(differsOnlyInFilters(key(), other)).toBe(false);
  });

  it("is false without a previous key or for keys of another shape", () => {
    expect(differsOnlyInFilters(undefined, key())).toBe(false);
    expect(differsOnlyInFilters(queryKeys.projects("org_a"), key())).toBe(false);
  });
});

describe("differsOnlyInRolledDay", () => {
  const change = { from: "2026-11-07", to: "2026-11-08" };
  const rolled = { from: "2026-11-02", to: "2026-11-08" };

  it("is true when the same report moved both ends by the days that changed", () => {
    expect(differsOnlyInRolledDay(key({ from: "2026-11-01", to: "2026-11-07" }), key(rolled), change)).toBe(true);
  });

  it.each([
    ["the end is not the day that ended", key({ from: "2026-11-01", to: "2026-11-06" }), key(rolled)],
    ["a window of another length", key({ from: "2026-11-01", to: "2026-11-07" }), key({ from: "2026-11-03", to: "2026-11-08" })],
    ["another filter", key({ from: "2026-11-01", to: "2026-11-07" }), key({ ...rolled, filters: ["path:is:/a"] })],
    ["another comparison", key({ from: "2026-11-01", to: "2026-11-07" }), key({ ...rolled, compare: "previous_period" })],
    ["another operation", key({ from: "2026-11-01", to: "2026-11-07" }), key(rolled, {}, "breakdown")],
    ["another environment", key({ from: "2026-11-01", to: "2026-11-07" }), key(rolled, { environment: "staging" })],
  ])("is false for %s", (_name, previous, next) => {
    expect(differsOnlyInRolledDay(previous, next, change)).toBe(false);
  });

  it("is false when the new end is not the day that began, or without a previous key", () => {
    expect(differsOnlyInRolledDay(key({ from: "2026-11-01", to: "2026-11-07" }), key({ from: "2026-11-03", to: "2026-11-09" }), change)).toBe(false);
    expect(differsOnlyInRolledDay(undefined, key(rolled), change)).toBe(false);
  });
});

describe("portfolioKeyDiffersOnlyInRolledDay", () => {
  const change = { from: "2026-11-07", to: "2026-11-08" };
  const params = (from: string, to: string, extra: Record<string, unknown> = {}) =>
    ({ timezone: "Europe/Kyiv", from, to, compare: "none", isPreset: true, ...extra });
  const before = queryKeys.portfolio("org_a", "production", params("2026-11-01", "2026-11-07"));

  it("shows the previous table for a pure preset roll in the same organisation and environment", () => {
    expect(portfolioKeyDiffersOnlyInRolledDay(before, queryKeys.portfolio("org_a", "production", params("2026-11-02", "2026-11-08")), change)).toBe(true);
  });

  it("never shows another organisation's table", () => {
    expect(portfolioKeyDiffersOnlyInRolledDay(before, queryKeys.portfolio("org_b", "production", params("2026-11-02", "2026-11-08")), change)).toBe(false);
  });

  it("never shows another environment's table", () => {
    expect(portfolioKeyDiffersOnlyInRolledDay(before, queryKeys.portfolio("org_a", "staging", params("2026-11-02", "2026-11-08")), change)).toBe(false);
  });

  it("does not roll chosen dates", () => {
    const custom = queryKeys.portfolio("org_a", "production", params("2026-11-02", "2026-11-08", { isPreset: false }));
    expect(portfolioKeyDiffersOnlyInRolledDay(before, custom, change)).toBe(false);
  });
});
