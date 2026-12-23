"use client";

import { RealtimeChart } from "@/components/realtime/realtime-chart";
import { RealtimeTops } from "@/components/realtime/realtime-tops";
import { DataBlock } from "@/components/reports/data-block";
import type { ProjectScope } from "@/lib/query/keys";
import { hasNoWatermark, lagMinutes, minuteFormat, windowPageviews, type RealtimeReport } from "@/lib/reports/realtime-format";
import { useRealtime } from "@/lib/reports/realtime-query";

/**
 * «Недавняя активность» (4-13 S6): pageviews per minute for the last 30
 * minutes, top pages and sources — no feed of single events. The answer is
 * read again every minute in place: nothing remounts, so focus and the
 * chosen environment stay, and one polite line says when it was updated.
 * Data gaps are «Данные недоступны», never zero; before the first watermark
 * the screen says there is no data yet.
 */

const NO_DATA_YET = "Данных пока нет: первые события ещё обрабатываются. Экран обновится сам.";

function Meta({ report, timezone }: { readonly report: RealtimeReport; readonly timezone: string }) {
  const time = minuteFormat(timezone);
  const lag = lagMinutes(report);
  return <div className="flex flex-col gap-1 text-sm">
    <p role="status" aria-live="polite">Обновлено {time(report.generated_at)}</p>
    {hasNoWatermark(report) ? null : <p className="text-text-secondary">
      Окно {time(report.window.from)}–{time(report.window.to)}{lag > 0 ? ` · данные отстают на ${lag} мин.` : ""}
    </p>}
    {report.data_gaps.map((gap) => <p key={`${gap.from}-${gap.to}`} className="self-start rounded-control border border-warning bg-warning-subtle px-2 py-1 text-xs">
      Данные недоступны с {time(gap.from)} до {time(gap.to)}: после восстановления системы часть событий не вошла в отчёт.
    </p>)}
  </div>;
}

export function RealtimeView({ scope, timezone }: { readonly scope: ProjectScope; readonly timezone: string }) {
  const query = useRealtime(scope);
  return <section aria-labelledby="realtime-title" className="flex min-w-0 flex-col gap-4 rounded-card border border-border bg-surface p-4 md:p-6">
    <h2 id="realtime-title" className="text-lg font-semibold">Просмотры за 30 минут</h2>
    <DataBlock query={query} loading={{ kind: "chart", label: "Загрузка недавней активности", runKey: `${scope.projectId}/${scope.environment}` }} failureTitle="Недавняя активность не загрузилась"
      isEmpty={hasNoWatermark} empty={<p className="text-sm text-text-secondary">{NO_DATA_YET}</p>}
      meta={(report) => <Meta report={report} timezone={timezone} />}
      render={(report) => <>
        <p className="text-2xl font-semibold tabular-nums">{windowPageviews(report)} <span className="text-sm font-normal text-text-secondary">просмотров</span></p>
        <RealtimeChart minutes={report.minutes} timezone={timezone} />
        <RealtimeTops report={report} />
      </>} />
  </section>;
}
