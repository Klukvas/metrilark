import type { components } from "@/lib/api/schema.gen";

/**
 * The numbers behind the funnel's bars: each step's share of the first step
 * (the bar's length) and its loss to the previous step, as a share of that
 * step. A funnel nobody started has empty bars, never a division by zero.
 */

type FunnelSteps = NonNullable<components["schemas"]["FunnelResult"]["steps"]>;
type FunnelStep = FunnelSteps[number];

export interface FunnelBar {
  readonly step: FunnelStep;
  /** 0–1 of the first step. */
  readonly shareOfFirst: number;
  /** The loss to the previous step; null on the first step. */
  readonly lost: number | null;
  /** The loss as 0–1 of the previous step; null on the first step or after an empty one. */
  readonly lostShare: number | null;
}

const ratio = (part: number, whole: number): number => (whole === 0 ? 0 : part / whole);

export function funnelBars(steps: FunnelSteps): readonly FunnelBar[] {
  const first = steps[0]?.visitors ?? 0;
  return steps.map((step, index) => {
    const previous = steps[index - 1];
    const lost = previous === undefined ? null : step.dropoff ?? Math.max(0, previous.visitors - step.visitors);
    return {
      step,
      shareOfFirst: ratio(step.visitors, first),
      lost,
      lostShare: lost === null || previous === undefined || previous.visitors === 0 ? null : lost / previous.visitors,
    };
  });
}

/** Bar width in percent: a step that someone reached never shrinks to nothing. */
export const barWidthPercent = (shareOfFirst: number): number => (shareOfFirst <= 0 ? 0 : Math.max(1, Math.min(100, shareOfFirst * 100)));
