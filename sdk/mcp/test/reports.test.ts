/** Unknown or partial data must not read as zero or as a complete total. */
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { startHarness, type Harness } from "./harness.js";
import { PROJECT } from "./mock-api.js";

let harness: Harness;
beforeEach(async () => {
  harness = await startHarness();
});
afterEach(async () => {
  await harness.close();
});

const gap = { from: "2026-12-10T00:00:00Z", to: "2026-12-11T00:00:00Z" };
const window = { from: "2026-12-29T10:00:00Z", to: "2026-12-29T10:30:00Z" };

async function summaryOf(name: string, args: object, body: object): Promise<string> {
  harness.api.next.push({ body });
  const reply = await harness.client.call(name, args);
  return reply.content[0]?.text ?? "";
}

describe("portfolio", () => {
  const body = (gaps: object[]) => ({
    period: { from: "2026-12-01", to: "2026-12-30" },
    projects: [{ data_gaps: [] }, { data_gaps: gaps }],
    totals: { metrics: [{ key: "pageviews", value: 5 }] },
  });
  const args = { to: "2026-12-30", limit: 1 };

  it("warns about a gap of a project that is not listed", async () => {
    expect(await summaryOf("get_portfolio", args, body([gap]))).toContain(
      "Warning: 1 of 2 projects have data gaps, totals are incomplete.",
    );
  });

  it("says nothing without gaps", async () => {
    expect(await summaryOf("get_portfolio", args, body([]))).not.toContain("Warning");
  });
});

describe("realtime", () => {
  const args = { project_id: PROJECT };
  const body = (pageviews: (number | null)[], gaps: object[] = []) => ({
    window,
    minutes: pageviews.map((count) => ({ pageviews: count })),
    pages: [],
    sources: [],
    data_gaps: gaps,
  });

  it.each([
    [body([]), "Realtime (production): no data yet."],
    [
      body([null, null], [gap]),
      `Realtime (production): pageviews unavailable from ${window.from} to ${window.to}. ` +
        "Warning: the window has data gaps.",
    ],
    [
      body([3, null, 4], [gap]),
      `Realtime (production): 7 pageviews from ${window.from} to ${window.to} ` +
        "(partial: 1 of 3 minutes unavailable). Warning: the window has data gaps.",
    ],
    [body([0, 0]), `Realtime (production): 0 pageviews from ${window.from} to ${window.to}.`],
  ])("summarizes %j", async (report, expected) => {
    expect(await summaryOf("get_realtime", args, report)).toBe(expected);
  });
});

describe("a report without its block", () => {
  const empty = { period: { from: "2026-12-01", to: "2026-12-02" }, data: {} };
  const args = { project_id: PROJECT, to: "2026-12-02" };
  const tools: [string, object, string][] = [
    ["get_overview", args, "metrics"],
    ["get_timeseries", args, "timeseries"],
    ["get_breakdown", { ...args, dimension: "path" }, "breakdown"],
    ["get_goals_report", args, "goals"],
    ["get_funnel_report", { ...args, funnel_id: "fnl_01jcz9b3x4f7m2k8q6r5t0v9wy" }, "funnel"],
  ];

  it.each(tools)("%s refuses it", async (name, input) => {
    expect(await summaryOf(name, input, empty)).toContain("does not match the expected contract");
  });

  it.each(tools)("%s reports it unavailable when errors[] says why", async (name, input, block) => {
    const summary = await summaryOf(name, input, {
      ...empty,
      errors: [{ block, code: "temporarily_unavailable" }],
    });
    expect(summary).toContain(`${block} unavailable (temporarily_unavailable)`);
    expect(summary).not.toMatch(/\b0 (rows|goals)/);
  });
});
