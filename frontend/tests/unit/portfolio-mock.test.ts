import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { ApiError } from "@/lib/api/errors";
import { MOCK_SECOND_ORG_ID } from "../../fixtures/dto/session";
import { mockPortfolio } from "./support/mock-portfolio";

/**
 * The mock build's `getPortfolioReport` for any dates (4-02 S4), at the
 * reference moment 2026-11-11T23:30:00Z: Tokyo is on the 12th, Los Angeles and
 * UTC on the 11th.
 */

beforeEach(() => { vi.useFakeTimers({ now: Date.parse("2026-11-11T23:30:00Z"), toFake: ["Date"] }); });
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

it("refuses a `from` after the eastern-most project's today with period_in_future", async () => {
  await expect(mockPortfolio({ from: "2026-11-13", to: "2026-11-13" })).rejects.toSatisfy((error) =>
    error instanceof ApiError && error.status === 422 && error.details?.fields?.[0]?.code === "period_in_future");
  await expect(mockPortfolio({ from: "2026-11-12", to: "2026-11-12" })).resolves.toMatchObject({ period: { from: "2026-11-12", to: "2026-11-12", is_current_interval_incomplete: true } });
});

it("refuses `from` after `to`", async () => {
  await expect(mockPortfolio({ from: "2026-11-07", to: "2026-11-01" })).rejects.toSatisfy((error) =>
    error instanceof ApiError && error.details?.fields?.[0]?.code === "from_after_to");
});

it("answers for the dates asked, with a comparison only when asked", async () => {
  const plain = await mockPortfolio({ from: "2026-11-01", to: "2026-11-07" });
  expect(plain.period).toEqual({ from: "2026-11-01", to: "2026-11-07", is_current_interval_incomplete: false });
  expect(plain.comparison).toBeUndefined();
  const compared = await mockPortfolio({ from: "2026-11-01", to: "2026-11-07" }, "previous_period");
  expect(compared.comparison).toEqual({ from: "2026-10-25", to: "2026-10-31" });
});

it("moves the fixture's moments with the clock and keeps their lags", async () => {
  const report = await mockPortfolio({ from: "2026-11-01", to: "2026-11-07" });
  expect(report.generated_at).toBe("2026-11-11T23:30:00Z");
  // The fixture's watermark is 9 minutes behind its answer: the shop's processing is delayed.
  expect(report.freshness.processed_until).toBe("2026-11-11T23:21:00Z");
});

it("a project whose day has not started has zero counters and no rate; it is not in the total", async () => {
  const report = await mockPortfolio({ from: "2026-11-12", to: "2026-11-12" });
  const shop = report.projects.find((project) => project.timezone === "America/Los_Angeles");
  expect(shop?.metrics.find((metric) => metric.key === "pageviews")?.value).toBe(0);
  expect(shop?.metrics.find((metric) => metric.key === "conversion_rate")).toMatchObject({ value: null, reason: "no_denominator" });
  const conversion = report.totals.metrics.find((metric) => metric.key === "conversion_rate");
  // Only the blog (Kyiv, 64 / 3 120) has a primary goal and a started day.
  expect(conversion).toMatchObject({ numerator: 64, denominator: 3120 });
});

it("another organization has no reference projects", async () => {
  vi.stubGlobal("document", { cookie: "" });
  expect((await mockPortfolio({ from: "2026-11-01", to: "2026-11-07" }, "none", MOCK_SECOND_ORG_ID)).projects).toEqual([]);
});

it("`mlk_reference=error` is a server error; a portfolio case of `mlk_report_error` answers instead", async () => {
  vi.stubGlobal("document", { cookie: "mlk_reference=error" });
  await expect(mockPortfolio({ from: "2026-11-01", to: "2026-11-07" })).rejects.toMatchObject({ status: 500, code: "internal_error" });
  vi.stubGlobal("document", { cookie: "mlk_report_error=err-portfolio-filter-not-allowed" });
  await expect(mockPortfolio({ from: "2026-11-01", to: "2026-11-07" })).rejects.toMatchObject({ status: 422, code: "validation_failed" });
});

it("`mlk_portfolio=nine` answers with nine projects and their summed total (QA 4-02)", async () => {
  vi.stubGlobal("document", { cookie: "mlk_portfolio=nine" });
  const report = await mockPortfolio({ from: "2026-11-01", to: "2026-11-07" });
  expect(report.projects).toHaveLength(9);
  expect(report.totals.metrics.find((metric) => metric.key === "pageviews")?.value).toBe(171_990);
});
