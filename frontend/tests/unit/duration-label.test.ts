import { describe, expect, it } from "vitest";

import { durationLabel } from "@/lib/reports/duration-label";

const plain = (seconds: number): string => durationLabel(seconds).replaceAll("\u00a0", " ");

describe("durationLabel", () => {
  it.each([
    [0, "0 с"], [0.4, "< 1 с"], [1, "1 с"], [42.4, "42 с"], [59.6, "1 мин"], [60, "1 мин"],
    [72.4, "1 мин 12 с"], [119.6, "2 мин"], [600, "10 мин"], [3_599.5, "1 ч"], [3_600, "1 ч"], [3_905, "1 ч 5 мин 5 с"],
  ])("%d с → %s", (seconds, label) => { expect(plain(seconds)).toBe(label); });

  it.each([-1, -0.4, Number.NaN, Number.POSITIVE_INFINITY, undefined])("%s is not a length of time: a dash, not «0 с»", (seconds) => {
    expect(durationLabel(seconds)).toBe("—");
  });

  it("never breaks inside the label", () => { expect(durationLabel(72)).not.toContain(" "); });
});
