import { describe, expect, it } from "vitest";

import type { SeriesPoint } from "@/lib/reports/chart-geometry";
import { hasComparisonBase } from "@/lib/reports/comparison-base";

const point = (extra: Partial<SeriesPoint>): SeriesPoint => ({ start: "2026-11-01T00:00:00Z", end: "2026-11-02T00:00:00Z", value: 1, ...extra }) as SeriesPoint;

describe("hasComparisonBase", () => {
  it("is true when the previous period has a value above zero", () => {
    expect(hasComparisonBase([point({ previous: 0 }), point({ previous: 12 })])).toBe(true);
  });

  it("is false when the previous period is all zeros", () => {
    expect(hasComparisonBase([point({ previous: 0 }), point({ previous: 0 })])).toBe(false);
  });

  it("is false when nothing was asked for or no reason is given", () => {
    expect(hasComparisonBase([point({}), point({ previous: null })])).toBe(false);
  });

  it("stays true for a value missing for a stated reason: the table explains it", () => {
    expect(hasComparisonBase([point({ previous: null, previous_reason: "data_unavailable" })])).toBe(true);
  });

  it("is false for no points", () => {
    expect(hasComparisonBase([])).toBe(false);
  });
});
