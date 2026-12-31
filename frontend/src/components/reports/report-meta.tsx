import type { Report } from "@/lib/reports/types";
import { formatDateTime, formatShortDateTime } from "@/lib/time/format";

export function timestamp(value: string | null | undefined, timezone: string): string {
  if (!value) return "Нет данных";
  return formatDateTime(value, timezone);
}
/**
 * One grey line under a report's title: the zone, whether the period is closed,
 * and how far the data is processed. The range itself sits on the dates button
 * of the bar. Gaps stay separate lines: they are caveats, not meta.
 */
/** The watermark without the year on a phone («11 нояб., 11:59»), so the meta stays one line there; whole from sm up. */
function Processed({ value, timezone }: { readonly value: string | null | undefined; readonly timezone: string }) {
  if (!value) return <>{timestamp(value, timezone)}</>;
  return <><span className="sm:hidden">{formatShortDateTime(value, timezone)}</span><span className="max-sm:hidden">{timestamp(value, timezone)}</span></>;
}

export function ReportMeta({ report }: { readonly report: Report }) {
  const hasCurrentGap = report.data_gaps.some((gap) => !gap.in_comparison);
  const hasComparisonGap = report.data_gaps.some((gap) => gap.in_comparison);
  return <div className="flex flex-col gap-1 text-xs text-text-secondary">
    <p className="tabular">{report.period.timezone} · {report.freshness.is_complete ? "Период закрыт" : "Период ещё не закрыт"} · данные до <Processed value={report.freshness.processed_until} timezone={report.period.timezone} /></p>
    {hasCurrentGap ? <p className="text-warning">Часть данных недоступна. Значения посчитаны по доступной части периода.</p> : null}
    {hasComparisonGap ? <p className="text-warning">Данные прошлого периода недоступны{hasCurrentGap ? " частично" : ""}.</p> : null}
  </div>;
}
