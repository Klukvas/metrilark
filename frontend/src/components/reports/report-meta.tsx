import type { Report, ReportContext } from "@/lib/reports/types";
import { formatDateTime, formatDay, formatDayRange } from "@/lib/time/format";

export function timestamp(value: string | null | undefined, timezone: string): string {
  if (!value) return "Нет данных";
  return formatDateTime(value, timezone);
}
export function ReportMeta({ report, context }: { readonly report: Report; readonly context?: ReportContext }) {
  const hasCurrentGap = report.data_gaps.some((gap) => !gap.in_comparison);
  const hasComparisonGap = report.data_gaps.some((gap) => gap.in_comparison);
  return <div className="flex flex-col gap-1 text-xs text-text-secondary">
    <p className="tabular">{formatDayRange(report.period.from, report.period.to)} · {report.period.timezone} · {report.freshness.is_complete ? "Период закрыт" : "Период ещё не закрыт"}</p>
    <p>Обработано до {timestamp(report.freshness.processed_until, report.period.timezone)}</p>
    {context ? <p>Первый аналитический день: {formatDay(context.first_analytic_date)} · {context.project_timezone}</p> : null}
    {hasCurrentGap ? <p className="text-warning">Часть данных недоступна. Значения посчитаны по доступной части периода.</p> : null}
    {hasComparisonGap ? <p className="text-warning">Данные прошлого периода недоступны{hasCurrentGap ? " частично" : ""}.</p> : null}
  </div>;
}
