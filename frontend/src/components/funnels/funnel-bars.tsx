import { GoalCondition } from "@/components/goals/goal-condition";
import type { components } from "@/lib/api/schema.gen";
import { barWidthPercent, funnelBars } from "@/lib/funnels/funnel-bars";

/**
 * The funnel as bars, one per step, shorter at each step down (the product's
 * main picture). Each carries the step, how many reached it, the share of the
 * first step and the loss to the previous one in words. The steps table below
 * holds the same numbers and is what assistive technology reads, so the
 * picture is hidden from it.
 */

type FunnelSteps = NonNullable<components["schemas"]["FunnelResult"]["steps"]>;

const integer = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 0 });
const percent = new Intl.NumberFormat("ru-RU", { style: "percent", maximumFractionDigits: 1 });

export function FunnelBars({ steps }: { readonly steps: FunnelSteps }) {
  return <ol aria-hidden="true" data-testid="funnel-bars" className="flex flex-col gap-4">
    {funnelBars(steps).map((bar) => <li key={bar.step.index} className="flex min-w-0 flex-col gap-1.5">
      <div className="flex items-baseline justify-between gap-3 text-sm">
        <span className="min-w-0"><span className="text-text-secondary">{bar.step.index}.</span> <GoalCondition match={bar.step.match} /></span>
        <span className="tabular shrink-0 text-base font-semibold">{integer.format(bar.step.visitors)}</span>
      </div>
      <div className="h-3 overflow-hidden rounded-control border border-border bg-surface-raised">
        <div className="h-full rounded-control bg-chart-1" style={{ width: `${barWidthPercent(bar.shareOfFirst)}%` }} />
      </div>
      <p className="tabular text-xs text-text-secondary">
        {bar.lost === null ? "Начали воронку" : `${percent.format(bar.shareOfFirst)} от первого шага · потеряли ${integer.format(bar.lost)}${bar.lostShare === null ? "" : ` (${percent.format(bar.lostShare)})`}`}
      </p>
    </li>)}
  </ol>;
}
