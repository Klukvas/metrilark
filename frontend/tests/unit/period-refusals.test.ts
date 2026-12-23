import { describe, expect, it } from "vitest";

import { combinePeriodRefusals } from "@/lib/reports/period-refusals";

describe("combinePeriodRefusals", () => {
  const period = (from: string, to: string, max_days: number) => ({ from, to, max_days });

  it("nothing refused: no panel", () => {
    expect(combinePeriodRefusals([])).toBeNull();
  });

  it("offers the period every refusing report allows", () => {
    expect(combinePeriodRefusals([
      { code: "raw_not_retained", allowedPeriod: period("2026-08-13", "2026-11-10", 90) },
      { code: "range_too_large", allowedPeriod: period("2026-10-28", "2026-11-12", 16) },
    ])).toEqual({ code: "raw_not_retained", allowedPeriod: period("2026-10-28", "2026-11-10", 16) });
  });

  it("offers nothing when the allowed periods do not overlap", () => {
    expect(combinePeriodRefusals([
      { code: "range_too_large", allowedPeriod: period("2026-11-01", "2026-11-05", 5) },
      { code: "raw_not_retained", allowedPeriod: period("2026-11-06", "2026-11-10", 5) },
    ])).toEqual({ code: "range_too_large", allowedPeriod: null });
  });

  it("offers nothing when one report allows no period, and explains with that report's reason", () => {
    expect(combinePeriodRefusals([
      { code: "raw_not_retained", allowedPeriod: period("2026-11-01", "2026-11-05", 5) },
      { code: "history_not_retained", allowedPeriod: null },
    ])).toEqual({ code: "history_not_retained", allowedPeriod: null });
  });
});
