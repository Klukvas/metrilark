"use client";

import { useRef, useState } from "react";

import { MetricChart } from "@/components/reports/metric-chart";
import { estimateBase, needsRangeEstimate, PeriodDenied, periodVerdict, withPeriod, type PeriodVerdict } from "@/components/reports/period-picker";
import { ReportBlock, type ReportBlockProps, type ReportQuery } from "@/components/reports/report-block";
import type { AllowedPeriod } from "@/lib/api/error-details";
import type { ProjectScope } from "@/lib/query/keys";
import { useRangeEstimateCheck } from "@/lib/reports/report-queries";
import { HOUR_INTERVAL_MAX_DAYS, periodDays, type Interval, type ReportState } from "@/lib/url/report-state";

/**
 * The overview chart with its interval buttons. Switching to an interval the
 * report budget may not allow — by the hour, or with filters or a long period
 * (D3, decision 2026-12-10 for S6/S7) — first asks `getRangeEstimate` for the
 * series; a refusal offers the allowed period or only explains, as the period
 * picker does. A failed estimate does not hold the interval back.
 */

type Denied = Extract<PeriodVerdict, { readonly kind: "denied" }>;

export interface OverviewChartProps {
  readonly scope: ProjectScope;
  readonly timezone: string | null;
  readonly state: ReportState;
  readonly onChange: (next: ReportState) => void;
  readonly query: ReportQuery;
  readonly blockProps: Pick<ReportBlockProps, "filters" | "onResetFilters" | "onShowPeriod">;
  /** Where focus goes after the allowed period was applied. */
  readonly onPeriodShown: () => void;
  /** The cards' report lists the comparison among its errors. */
  readonly isComparisonFailed: boolean;
}

export function OverviewChart({ scope, timezone, state, onChange, query, blockProps, onPeriodShown, isComparisonFailed }: OverviewChartProps) {
  const estimate = useRangeEstimateCheck(scope);
  const [denied, setDenied] = useState<{ readonly next: ReportState; readonly verdict: Denied } | null>(null);
  const latestCheck = useRef(0);

  const changeInterval = async (interval: Interval) => {
    const next = { ...state, interval };
    const id = ++latestCheck.current;
    setDenied(null);
    if (timezone === null || !needsRangeEstimate(next)) { onChange(next); return; }
    const params = { ...estimateBase(next, timezone), report: "timeseries" as const, metric: next.metric, interval: next.interval };
    const verdict = periodVerdict(await Promise.allSettled([estimate(params)]));
    // A later choice, or leaving the screen, makes this answer moot.
    if (id !== latestCheck.current) return;
    if (verdict.kind === "denied") { setDenied({ next, verdict }); return; }
    onChange(next);
  };
  const showAllowed = (period: AllowedPeriod) => {
    const base = denied?.next ?? state;
    latestCheck.current += 1;
    setDenied(null);
    onChange(withPeriod(base, { kind: "custom", from: period.from, to: period.to }));
    onPeriodShown();
  };
  const dismiss = () => { latestCheck.current += 1; setDenied(null); };

  return <ReportBlock query={query} loading={{ kind: "chart", label: "Загрузка динамики" }} {...blockProps}
    render={(report) => <div className="flex min-w-0 flex-col gap-3">
      <div aria-live="polite">
        {denied === null ? null : <PeriodDenied verdict={denied.verdict} onShow={showAllowed} onDismiss={dismiss} dismissLabel="Оставить прежний интервал" />}
      </div>
      <MetricChart report={report} interval={state.interval} isHourAvailable={periodDays(state.period) <= HOUR_INTERVAL_MAX_DAYS} isCompareOn={state.compare === "previous_period"} isComparisonFailed={isComparisonFailed} onIntervalChange={(interval) => void changeInterval(interval)} />
    </div>} />;
}
