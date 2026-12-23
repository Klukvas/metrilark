import { describe, expect, it } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import { isPortfolioStale, isStale, portfolioStaleMarkerText, processedUntilLabel, STALE_AFTER_MS, staleMarkerText } from "@/lib/reports/freshness";
import type { Report } from "@/lib/reports/types";

import { overview } from "../../fixtures/dto/overview";
import { portfolio } from "../../fixtures/dto/portfolio";

type PortfolioReport = components["schemas"]["PortfolioReport"];

const firstCase = overview.cases[0];
if (!firstCase) throw new Error("Missing overview fixture");
const base: Report = firstCase.response;

/** The fixture report generated `lagMs` after its watermark. */
function reportWithLag(lagMs: number): Report {
  const processedUntil = Date.parse(base.freshness.processed_until);
  return { ...base, generated_at: new Date(processedUntil + lagMs).toISOString() };
}

describe("freshness: «устарело» is generated_at − processed_until > 120 s (D13, metrics.md)", () => {
  it("the threshold is the contract's 120 s", () => {
    expect(STALE_AFTER_MS).toBe(120_000);
  });

  it("the usual 33–45 s lag and exactly 120 s are fresh; one millisecond more is stale", () => {
    expect(isStale(reportWithLag(33_000))).toBe(false);
    expect(isStale(reportWithLag(45_000))).toBe(false);
    expect(isStale(reportWithLag(120_000))).toBe(false);
    expect(isStale(reportWithLag(120_001))).toBe(true);
  });

  it("every shared overview fixture is fresh", () => {
    for (const item of overview.cases) expect(isStale(item.response)).toBe(false);
  });

  it("an unreadable moment never marks the report stale", () => {
    expect(isStale({ ...base, generated_at: "not a date" })).toBe(false);
    expect(isStale({ ...base, freshness: { ...base.freshness, processed_until: "" } })).toBe(false);
  });

  it("the marker names the watermark in the report's timezone, and a fresh report has none", () => {
    const stale = reportWithLag(10 * 60_000);
    expect(staleMarkerText(stale)).toBe(`Данные устарели · обработано до ${processedUntilLabel(stale)}`);
    expect(processedUntilLabel({ ...stale, period: { ...stale.period, timezone: "Etc/UTC" }, freshness: { ...stale.freshness, processed_until: "2026-11-11T09:58:30Z" } })).toBe("11\u00A0нояб.\u00A02026, 09:58");
    expect(staleMarkerText(reportWithLag(40_000))).toBeNull();
  });
});

describe("freshness of the portfolio: the earliest watermark of its projects, which may be null", () => {
  const portfolioCase = portfolio.cases[0];
  if (!portfolioCase) throw new Error("Missing portfolio fixture");
  const withLag = (lagMs: number): PortfolioReport => ({ ...portfolioCase.response, generated_at: new Date(Date.parse(portfolioCase.response.freshness.processed_until ?? "") + lagMs).toISOString() });
  const fresh = withLag(40_000);

  it("the same 120 s threshold as a report", () => {
    expect(isPortfolioStale(withLag(120_000))).toBe(false);
    expect(isPortfolioStale(withLag(120_001))).toBe(true);
  });

  it("the contract cases: generated 9 min after the earliest watermark is stale, 40 s is not", () => {
    expect(portfolio.cases.map((item) => [item.id, isPortfolioStale(item.response)])).toEqual([
      ["portfolio-four-projects-compare", true], ["portfolio-never-received", false], ["portfolio-outcome-flush-stale", false],
    ]);
  });

  it("no watermark at any project is not «устарело»: there is nothing to lag behind", () => {
    const none: PortfolioReport = { ...withLag(10 * 60_000), freshness: { ...fresh.freshness, processed_until: null } };
    expect(isPortfolioStale(none)).toBe(false);
    expect(portfolioStaleMarkerText(none, "Etc/UTC")).toBeNull();
  });

  it("the marker names the watermark in the given timezone, and a fresh portfolio has none", () => {
    const stale: PortfolioReport = { ...fresh, generated_at: "2026-11-11T10:30:00Z", freshness: { ...fresh.freshness, processed_until: "2026-11-11T09:58:30Z" } };
    expect(portfolioStaleMarkerText(stale, "Etc/UTC")).toBe("Данные устарели · обработано до 11\u00A0нояб.\u00A02026, 09:58");
    expect(portfolioStaleMarkerText(stale, "Asia/Tokyo")).toBe("Данные устарели · обработано до 11\u00A0нояб.\u00A02026, 18:58");
    expect(portfolioStaleMarkerText(withLag(40_000), "Etc/UTC")).toBeNull();
  });
});
