"use client";

import { useRef, useState } from "react";

import { secondaryButtonClass } from "@/components/controls";
import { CustomDates, PeriodPresets } from "@/components/reports/period-choices";
import { PERIOD_TEXT, periodLabel } from "@/components/reports/failure-view";
import type { AllowedPeriod } from "@/lib/api/error-details";
import type { ProjectScope } from "@/lib/query/keys";
import { useRangeEstimateCheck, type RangeEstimate, type RangeEstimateParams } from "@/lib/reports/report-queries";
import { useReportRange } from "@/lib/reports/use-report-range";
import { resolvePeriod } from "@/lib/url/period";
import { formatDayRange } from "@/lib/time/format";
import { HOUR_INTERVAL_MAX_DAYS, periodDays, type Period, type ReportState } from "@/lib/url/report-state";

/**
 * The report period: presets and own dates (validated like the portfolio's),
 * applied to the URL. A period that may not fit the report budget — over 31
 * days, with filters or by the hour (D3) — is first checked with
 * `getRangeEstimate` for the reports the screen draws (the overview and the
 * current series by default). A refusal offers
 * the allowed period with one button, or only explains when there is none. The
 * estimate is advice: if it fails, the period is applied and each report block
 * answers with its own 422.
 */


export interface PeriodPickerProps {
  readonly scope: ProjectScope;
  /** Project timezone; null until the project is known. */
  readonly timezone: string | null;
  readonly state: ReportState;
  readonly onChange: (next: ReportState) => void;
  /** The reports the screen draws, to estimate a period for; the overview and its series by default. */
  readonly estimates?: (state: ReportState, timezone: string) => readonly RangeEstimateParams[];
}

/** The state with another period; `hour` falls back to `day` past 31 days, as the URL parser would. */
export function withPeriod(state: ReportState, period: Period): ReportState {
  const interval = state.interval === "hour" && periodDays(period) > HOUR_INTERVAL_MAX_DAYS ? "day" : state.interval;
  return { ...state, period, interval };
}

/** D3: only these periods are checked before they are applied. */
export function needsRangeEstimate(state: ReportState): boolean {
  return periodDays(state.period) > HOUR_INTERVAL_MAX_DAYS || state.filters.length > 0 || state.interval === "hour";
}

export type PeriodVerdict =
  | { readonly kind: "apply" }
  | { readonly kind: "denied"; readonly reason: NonNullable<RangeEstimate["limit_reason"]>; readonly allowedPeriod: AllowedPeriod | null };

type Check =
  | { readonly kind: "checking"; readonly state: ReportState }
  | { readonly kind: "denied"; readonly state: ReportState; readonly verdict: Extract<PeriodVerdict, { kind: "denied" }> };

/** The period both estimates allow: the latest start and the earliest end of their offers. */
function commonAllowedPeriod(denied: readonly RangeEstimate[]): AllowedPeriod | null {
  const offers = denied.map((estimate) => estimate.allowed_period);
  if (offers.some((offer) => offer === undefined)) return null;
  const defined = offers.filter((offer): offer is AllowedPeriod => offer !== undefined);
  const from = defined.map((offer) => offer.from).sort().at(-1);
  const to = defined.map((offer) => offer.to).sort().at(0);
  if (from === undefined || to === undefined || from > to) return null;
  return { from, to, max_days: Math.min(...defined.map((offer) => offer.max_days)) };
}

/** What the estimates of one choice say; a failed estimate lets the choice through. */
export function periodVerdict(results: readonly PromiseSettledResult<RangeEstimate>[]): PeriodVerdict {
  // A failed estimate does not hold the period back: the reports' own 422 is authoritative.
  const answers = results.flatMap((result) => (result.status === "fulfilled" ? [result.value] : []));
  if (answers.length < results.length) return { kind: "apply" };
  const denied = answers.filter((answer) => !answer.allowed);
  const first = denied[0];
  if (first === undefined) return { kind: "apply" };
  return { kind: "denied", reason: first.limit_reason ?? "range_too_large", allowedPeriod: commonAllowedPeriod(denied) };
}

/** What every estimate sends: the dates the period has today in the project timezone and the report context. */
export function estimateBase(state: ReportState, timezone: string): Omit<RangeEstimateParams, "report"> {
  return { range: resolvePeriod(state.period, timezone, new Date()), timezone, compare: state.compare, filters: state.filters, goal: state.goal };
}

/** `overview` and the series the overview draws. */
function overviewEstimates(state: ReportState, timezone: string): readonly RangeEstimateParams[] {
  const base = estimateBase(state, timezone);
  return [{ ...base, report: "overview" }, { ...base, report: "timeseries", metric: state.metric, interval: state.interval }];
}

/** A refused period or interval: the allowed period with one button, or only the explanation. */
export function PeriodDenied({ verdict, onShow, onDismiss, dismissLabel = "Оставить прежний период" }: {
  readonly verdict: Extract<PeriodVerdict, { kind: "denied" }>; readonly onShow: (period: AllowedPeriod) => void; readonly onDismiss: () => void; readonly dismissLabel?: string;
}) {
  const { allowedPeriod } = verdict;
  const text = PERIOD_TEXT[verdict.reason];
  return <div className="flex flex-col gap-2 rounded-card border border-border bg-surface-raised p-4 text-sm">
    <p className="font-semibold">Период недоступен</p>
    <p>{allowedPeriod === null ? text.whole : `${text.partly} Отчёт можно построить за ${periodLabel(allowedPeriod)}.`}</p>
    <div className="flex flex-wrap gap-2">
      {allowedPeriod === null ? null : <button type="button" className={secondaryButtonClass} onClick={() => onShow(allowedPeriod)}>Показать за {periodLabel(allowedPeriod)}</button>}
      <button type="button" className={secondaryButtonClass} onClick={onDismiss}>{dismissLabel}</button>
    </div>
  </div>;
}

export function PeriodPicker({ scope, timezone, state, onChange, estimates = overviewEstimates }: PeriodPickerProps) {
  const [check, setCheck] = useState<Check | null>(null);
  const latestCheck = useRef(0);
  const currentRef = useRef<HTMLParagraphElement>(null);
  const estimate = useRangeEstimateCheck(scope);
  const range = useReportRange(state.period, timezone);
  const current = timezone === null ? null : range;

  const choose = async (period: Period) => {
    const next = withPeriod(state, period);
    const id = ++latestCheck.current;
    // Without the project timezone there are no dates to estimate; the report waits for it anyway.
    if (timezone === null || !needsRangeEstimate(next)) { setCheck(null); onChange(next); return; }
    setCheck({ kind: "checking", state: next });
    const verdict = periodVerdict(await Promise.allSettled(estimates(next, timezone).map(estimate)));
    // A later choice, or leaving the screen, makes this answer moot.
    if (id !== latestCheck.current) return;
    if (verdict.kind === "denied") { setCheck({ kind: "denied", state: next, verdict }); return; }
    setCheck(null);
    onChange(next);
  };
  const showAllowed = (period: AllowedPeriod) => {
    const base = check?.state ?? state;
    latestCheck.current += 1;
    setCheck(null);
    onChange(withPeriod(base, { kind: "custom", from: period.from, to: period.to }));
    currentRef.current?.focus();
  };
  const dismiss = () => { latestCheck.current += 1; setCheck(null); };
  const pick = (period: Period) => void choose(period);

  return <div role="group" aria-label="Период отчёта" className="flex min-w-0 flex-col gap-2">
    <PeriodPresets period={state.period} onPick={pick} />
    <p ref={currentRef} tabIndex={-1} className="tabular text-xs text-text-secondary">{current === null ? "Период загружается" : `Период: ${formatDayRange(current.from, current.to)}`}</p>
    <CustomDates current={current} onApply={pick} />
    <div aria-live="polite" className="empty:-mt-2">
      {check?.kind === "checking" ? <p className="text-sm text-text-secondary">Проверяем, можно ли построить отчёт за этот период…</p> : null}
      {check?.kind === "denied" ? <PeriodDenied verdict={check.verdict} onShow={showAllowed} onDismiss={dismiss} /> : null}
    </div>
  </div>;
}
