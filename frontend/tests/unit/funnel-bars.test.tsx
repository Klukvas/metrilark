// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { FunnelBars } from "@/components/funnels/funnel-bars";
import type { components } from "@/lib/api/schema.gen";
import { barWidthPercent, funnelBars } from "@/lib/funnels/funnel-bars";

afterEach(cleanup);

type Steps = NonNullable<components["schemas"]["FunnelResult"]["steps"]>;

const steps: Steps = [
  { index: 1, match: { type: "pageview", path: "/pricing" }, visitors: 1000 },
  { index: 2, match: { type: "event", name: "signup", source_class: "browser" }, visitors: 600, dropoff: 400 },
  { index: 3, match: { type: "event", name: "checkout.start", source_class: "browser" }, visitors: 360, dropoff: 240 },
] as Steps;

describe("funnelBars", () => {
  it("measures each step against the first and the loss against the previous step", () => {
    const bars = funnelBars(steps);
    expect(bars.map((bar) => bar.shareOfFirst)).toEqual([1, 0.6, 0.36]);
    expect(bars.map((bar) => bar.lost)).toEqual([null, 400, 240]);
    expect(bars.map((bar) => bar.lostShare)).toEqual([null, 0.4, 0.4]);
  });

  it("an empty funnel has empty bars, not NaN", () => {
    const empty = funnelBars(steps.map((step) => ({ ...step, visitors: 0 })));
    expect(empty.map((bar) => bar.shareOfFirst)).toEqual([0, 0, 0]);
    expect(empty.map((bar) => bar.lostShare)).toEqual([null, null, null]);
  });

  it("works out the loss when the API gives none", () => {
    const [first, second] = steps;
    if (!first || !second) throw new Error("Missing steps");
    const [, withoutLoss] = funnelBars([first, { index: 2, match: second.match, visitors: 250 }] as Steps);
    expect(withoutLoss?.lost).toBe(750);
  });
});

describe("barWidthPercent", () => {
  it("never makes a reached step invisible, and never overflows", () => {
    expect(barWidthPercent(0)).toBe(0);
    expect(barWidthPercent(0.001)).toBe(1);
    expect(barWidthPercent(0.36)).toBeCloseTo(36);
    expect(barWidthPercent(1.2)).toBe(100);
  });
});

describe("FunnelBars", () => {
  it("draws one bar per step with the count, the share of the first step and the loss, hidden from assistive technology", () => {
    const { container, getByTestId } = render(<FunnelBars steps={steps} />);
    const list = getByTestId("funnel-bars");
    expect(list.getAttribute("aria-hidden")).toBe("true");
    const items = [...container.querySelectorAll("li")];
    expect(items).toHaveLength(3);
    expect(items[0]?.textContent).toContain("Начали воронку");
    expect(items[1]?.textContent).toMatch(/600/);
    expect(items[1]?.textContent).toMatch(/60\s% от первого шага · потеряли 400 \(40\s%\)/);
    expect(items[2]?.textContent).toMatch(/36\s% от первого шага · потеряли 240/);
    const widths = [...container.querySelectorAll<HTMLElement>("li .bg-chart-1")].map((bar) => bar.style.width);
    expect(widths).toEqual(["100%", "60%", "36%"]);
  });
});
