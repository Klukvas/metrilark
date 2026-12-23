import { describe, expect, it } from "vitest";

import { axisLabelIndices, chartScale, compactTickLabel, niceScale } from "@/lib/reports/chart-scale";

describe("niceScale", () => {
  it("rounds an awkward top to a round scale of at most four intervals", () => {
    expect(niceScale(502, true)).toEqual({ max: 600, ticks: [0, 200, 400, 600] });
    expect(niceScale(500, true)).toEqual({ max: 500, ticks: [0, 250, 500] });
  });

  it("uses a step of 1, 2, 2.5, 5 or 10 times a power of ten", () => {
    expect(niceScale(1240, true).ticks).toEqual([0, 500, 1000, 1500]);
    expect(niceScale(251, true).ticks).toEqual([0, 100, 200, 300]);
    expect(niceScale(100, true).ticks).toEqual([0, 25, 50, 75, 100]);
    expect(niceScale(40, true).ticks).toEqual([0, 10, 20, 30, 40]);
    expect(niceScale(7, true).ticks).toEqual([0, 2, 4, 6, 8]);
  });

  it("never gives a count a fractional tick", () => {
    expect(niceScale(1, true).ticks).toEqual([0, 1]);
    expect(niceScale(3, true).ticks).toEqual([0, 1, 2, 3]);
    expect(niceScale(10, true).ticks.every(Number.isInteger)).toBe(true);
  });

  it("keeps the last tick at or above the top, and never more than five ticks", () => {
    for (const top of [1, 2, 3, 9, 11, 99, 101, 251, 502, 999, 1001, 12345, 99999]) {
      const scale = niceScale(top, true);
      expect(scale.max).toBeGreaterThanOrEqual(top);
      expect(scale.ticks.length).toBeLessThanOrEqual(5);
      expect(scale.ticks[0]).toBe(0);
    }
  });

  it("allows fractional steps for averages", () => {
    expect(niceScale(1.73, false)).toEqual({ max: 2, ticks: [0, 0.5, 1, 1.5, 2] });
  });
});

describe("chartScale", () => {
  it("a fraction always spans 0 to 100 %", () => {
    expect(chartScale("fraction", [0.03, 0.2])).toEqual({ max: 1, ticks: [0, 0.5, 1] });
  });

  it("an empty or all-zero series still has a scale", () => {
    expect(chartScale("count", [])).toEqual({ max: 1, ticks: [0, 1] });
    expect(chartScale("count", [0, 0]).ticks).toEqual([0, 1]);
  });

  it("builds the scale over the highest value", () => {
    expect(chartScale("visitor_days", [10, 502, 40]).max).toBe(600);
  });
});

describe("axisLabelIndices", () => {
  it("labels every point of a short series", () => {
    expect(axisLabelIndices(7, 7)).toEqual([0, 1, 2, 3, 4, 5, 6]);
  });

  it("spreads labels evenly over a long series and keeps the first and the last", () => {
    const indices = axisLabelIndices(31, 7);
    expect(indices).toHaveLength(7);
    expect(indices[0]).toBe(0);
    expect(indices.at(-1)).toBe(30);
    expect(indices).toEqual([0, 5, 10, 15, 20, 25, 30]);
  });

  it("copes with a year of days and with no points", () => {
    expect(axisLabelIndices(365, 7)).toHaveLength(7);
    expect(axisLabelIndices(0, 7)).toEqual([]);
    expect(axisLabelIndices(1, 7)).toEqual([0]);
  });
});

describe("compactTickLabel", () => {
  it("leaves small counts to the usual formatter and shortens big ones", () => {
    expect(compactTickLabel(9_999, "count")).toBeNull();
    expect(compactTickLabel(12_000, "count")?.replace(/\u00a0/g, " ")).toBe("12 тыс.");
    expect(compactTickLabel(1_200_000, "count")?.replace(/\u00a0/g, " ")).toBe("1,2 млн");
    expect(compactTickLabel(1_000_000_000, "visitors")?.replace(/\u00a0/g, " ")).toBe("1 млрд");
    expect(compactTickLabel(1_000_000, "fraction")).toBeNull();
  });

  it("a scale up to 1e9 has round ticks with at most four intervals", () => {
    expect(niceScale(1_000_000_000, true).ticks).toEqual([0, 250_000_000, 500_000_000, 750_000_000, 1_000_000_000]);
    expect(niceScale(1_200_000, true).ticks.length).toBeLessThanOrEqual(5);
  });
});
