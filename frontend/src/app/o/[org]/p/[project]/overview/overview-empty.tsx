"use client";

import Link from "next/link";

import { PERIOD_PRESET_LABELS } from "@/components/reports/period-choices";
import { PERIOD_PRESETS, type Period, type PeriodPreset } from "@/lib/url/report-state";

/**
 * The one message of an overview with no events at all in the period (instead
 * of «Нет данных за период.» in every block): what it may mean and two ways on,
 * the connection check and a wider period when there is one.
 */

/** The next longer preset, or null when the period is already the longest or a custom one. */
export function widerPreset(period: Period): PeriodPreset | null {
  if (period.kind !== "preset") return null;
  return PERIOD_PRESETS[PERIOD_PRESETS.indexOf(period.preset) + 1] ?? null;
}

export interface OverviewEmptyProps {
  readonly period: Period;
  readonly rangeText: string;
  readonly integrationHref: string;
  readonly onShowPreset: (preset: PeriodPreset) => void;
}

export function OverviewEmpty({ period, rangeText, integrationHref, onShowPreset }: OverviewEmptyProps) {
  const wider = widerPreset(period);
  return <section aria-labelledby="overview-empty-title" className="flex flex-col gap-2 rounded-card border border-border bg-surface-raised p-4 text-sm">
    <h2 id="overview-empty-title" className="font-semibold">Нет данных за период</h2>
    <p>За {rangeText} события не приходили. Проверьте, что счётчик подключён и события доходят, или выберите другой период.</p>
    <div className="flex flex-wrap gap-2">
      <Link href={integrationHref} className="inline-flex min-h-11 items-center rounded-control border border-control-border bg-surface px-3">Проверить подключение</Link>
      {wider === null ? null : <button type="button" onClick={() => onShowPreset(wider)} className="min-h-11 rounded-control border border-control-border bg-surface px-3">Показать за {PERIOD_PRESET_LABELS[wider].toLowerCase()}</button>}
    </div>
  </section>;
}
