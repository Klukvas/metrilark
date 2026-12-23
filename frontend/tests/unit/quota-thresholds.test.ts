import usage from "@fixtures/dto/usage.json";
import vectors from "@fixtures/vectors/quota_thresholds.json";
import { describe, expect, it } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import { type PlanKind, quotaScale, quotaScaleOf } from "@/lib/billing/quota-scale";

type Usage = components["schemas"]["Usage"];

function planKind(value: string): PlanKind {
  if (value !== "trial" && value !== "paid") throw new Error(`unknown plan_kind in the vectors: ${value}`);
  return value;
}

describe("quota scale on the shared threshold vectors (ADR-0004 п. 11, Q-10, A2-21)", () => {
  it("covers trial and paid, with and without credits", () => {
    const covered = new Set(vectors.vectors.map(({ input }) => `${input.plan_kind}:${input.credits > 0}`));
    expect([...covered].sort()).toEqual(["paid:false", "paid:true", "trial:false", "trial:true"]);
  });

  it.each(vectors.vectors.map((vector) => [vector.id, vector] as const))("%s", (_id, { input, expected }) => {
    // The plan carries the stop point in events; the vector gives it as a percent.
    const stopPointEvents = Math.floor((input.included_events * input.stop_point_pct) / 100);
    expect(stopPointEvents).toBe(expected.stop_point_events);

    const scale = quotaScale({ kind: planKind(input.plan_kind), included: input.included_events, stopPointEvents, credits: input.credits, billable: input.billable });

    expect(scale.marks).toEqual(expected.marks);
    expect(scale.stopMark).toBe(expected.stop_mark);
    expect(scale.level).toBe(expected.level);
    expect(scale.stopPercent).toBe(input.stop_point_pct);
  });

  it("never has a 50 % mark or level on a trial", () => {
    for (const { input } of vectors.vectors.filter((vector) => vector.input.plan_kind === "trial")) {
      const scale = quotaScale({ kind: "trial", included: input.included_events, stopPointEvents: input.included_events, credits: input.credits, billable: input.included_events / 2 });
      expect(scale.marks).not.toHaveProperty("50");
      expect(scale.level).toBe("none");
    }
  });

  it("does not report a stop: that is only Usage.stop_state", () => {
    const scale = quotaScale({ kind: "paid", included: 100, stopPointEvents: 120, credits: 0, billable: 500 });
    expect(Object.keys(scale).sort()).toEqual(["level", "marks", "stopMark", "stopPercent"]);
  });
});

describe("quotaScaleOf on the 4-04 usage fixtures", () => {
  const response = (id: string): Usage => {
    const found = usage.cases.find((item) => item.id === id);
    if (found?.status !== 200) throw new Error(`no 200 usage case ${id}`);
    return found.response as Usage;
  };

  it("draws the paid marks with the window credits and the stop point of the plan", () => {
    const scale = quotaScaleOf(response("usage-paid"));
    expect(scale).toEqual({ marks: { 50: 550_000, 80: 850_000, 100: 1_050_000 }, stopMark: 1_250_000, stopPercent: 120, level: "50" });
  });

  it.each(["usage-trial", "usage-pending-checkout"])("gives %s the trial marks only", (id) => {
    const scale = quotaScaleOf(response(id));
    expect(scale?.marks).toEqual({ 80: 80_000, 100: 100_000 });
    expect(scale?.stopPercent).toBe(100);
    expect(scale?.level).toBe("80");
  });

  it("past the stop mark still leaves the stop fact to stop_state", () => {
    const stopped = response("usage-paid-stopped");
    expect(quotaScaleOf(stopped)?.level).toBe("100");
    expect(stopped.stop_state.stopped).toBe(true);
  });

  it.each(["usage-no-window", "usage-canceled", "usage-internal"])("has no scale for %s", (id) => {
    expect(quotaScaleOf(response(id))).toBeNull();
  });
});
