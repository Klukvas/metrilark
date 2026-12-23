"use client";

import { useId } from "react";

import { DataText } from "@/components/data/data-text";
import { DataBlock, type DataQuery } from "@/components/reports/data-block";
import { timestamp } from "@/components/reports/report-meta";
import { NEXT_STEP_TEXT, REASON_TEXT, redactionText, rejectionText, STATUS_TEXT, type StatusTone } from "@/lib/integration/diagnostics-text";
import type { DiagnosticsPolling } from "@/lib/queries";
import type { Diagnostics } from "@/lib/reports/types";

/**
 * The connection status of one environment (4-03 S5): seven statuses in the
 * order of решение 0-14, each in words with its tone — `no_traffic` and
 * `not_checked` are neutral, never a failure. The shared states (loading,
 * rights, offline, 503, 409, server error) come from `DataBlock`; «устарело»
 * has no place here, `processing_delayed` says it. The screen calls
 * `useDiagnostics` once and hands its query and polling to this block; the
 * active checks are shown by the diagnostic check, next to its buttons.
 */

const TONE_CLASS: Readonly<Record<StatusTone, string>> = { positive: "text-positive", neutral: "text-text-primary", warning: "text-warning" };
const ENVIRONMENT_LABELS = { production: "Production", staging: "Staging" } as const;
const UNAVAILABLE = "Данные недоступны";

interface ConnectionStatusProps {
  readonly query: DataQuery<Diagnostics>;
  readonly polling: DiagnosticsPolling;
  /** The project's timezone: every time on the block is shown there. */
  readonly timezone: string;
}

export function ConnectionStatus({ query, polling, timezone }: ConnectionStatusProps) {
  return <DataBlock query={query} loading={{ kind: "diagnostics", label: "Загрузка диагностики" }} isEmpty={() => false}
    render={(data) => <StatusView data={data} polling={polling} timezone={timezone} />} />;
}

/** The status of one diagnostics answer; exported for the reference stories and the fixture test. */
export function StatusView({ data, polling, timezone }: { readonly data: Diagnostics; readonly polling: DiagnosticsPolling; readonly timezone: string }) {
  const statusId = useId();
  const stepsId = useId();
  const status = STATUS_TEXT[data.status];
  return <div className="flex flex-col gap-5">
    <section className="report-panel flex flex-col gap-3" aria-labelledby={statusId}>
      <p className="text-xs text-text-secondary">Состояние сбора · {ENVIRONMENT_LABELS[data.environment]}</p>
      <h2 id={statusId} className={`text-xl font-semibold ${TONE_CLASS[status.tone]}`}>{status.title}</h2>
      <p className="text-sm text-text-secondary">{status.description}</p>
      {data.reason_code ? <div className="flex flex-col gap-1 text-sm">
        <p className="font-semibold">{REASON_TEXT[data.reason_code]}</p>
        <p className="text-xs text-text-secondary">Код причины: <code><DataText value={data.reason_code} /></code></p>
      </div> : null}
      {data.next_steps.length > 0 ? <div className="flex flex-col gap-2">
        <h3 id={stepsId} className="text-sm font-semibold">Что сделать</h3>
        <ol aria-labelledby={stepsId} className="list-decimal space-y-1 pl-5 text-sm">{data.next_steps.map((step) => <li key={step}>{NEXT_STEP_TEXT[step]}</li>)}</ol>
      </div> : null}
      <PollingState polling={polling} />
    </section>
    <CheckTimes data={data} timezone={timezone} />
    <Counters data={data} />
  </div>;
}

function PollingState({ polling }: { readonly polling: DiagnosticsPolling }) {
  if (!polling.stopped) return <p className="text-xs text-text-secondary">Состояние обновляется автоматически.</p>;
  return <div className="flex flex-wrap items-center gap-3 text-sm">
    <p>Автоматическая проверка остановлена: за 10 минут состояние не менялось.</p>
    <button type="button" onClick={polling.restart} className="min-h-11 rounded-control border border-control-border bg-surface px-3">Проверить ещё раз</button>
  </div>;
}

function CheckTimes({ data, timezone }: { readonly data: Diagnostics; readonly timezone: string }) {
  const titleId = useId();
  const isUnavailable = data.status === "check_unavailable";
  const times = [["Последняя проверка", data.checked_at], ["Последнее принятое событие", data.last_accepted_at], ["Обработано до", data.processed_until]] as const;
  return <section className="report-panel" aria-labelledby={titleId}>
    <h2 id={titleId} className="report-heading">Проверка и обработка</h2>
    <dl className="grid gap-4 text-sm sm:grid-cols-3">{times.map(([label, value]) => <div key={label}>
      <dt className="text-xs text-text-secondary">{label}</dt><dd className="tabular mt-1">{isUnavailable ? UNAVAILABLE : timestamp(value, timezone)}</dd>
    </div>)}</dl>
    <p className="mt-3 text-xs text-text-secondary">Время — в часовом поясе проекта {timezone}. Проверка — момент выдачи токена; приём и обработка показаны отдельно.</p>
  </section>;
}

function CountList({ counts, empty, textOf }: { readonly counts: Readonly<Record<string, number>> | undefined; readonly empty: string; readonly textOf: (key: string) => string | undefined }) {
  if (counts === undefined) return <p className="text-sm text-text-secondary">{UNAVAILABLE}</p>;
  const entries = Object.entries(counts);
  if (entries.length === 0) return <p className="text-sm text-text-secondary">{empty}</p>;
  // The sentence says it; the raw code stays as a quiet monospace line for whoever writes to support.
  return <ul className="space-y-2 text-sm">{entries.map(([key, count]) => <li key={key} className="flex items-baseline justify-between gap-3">
    <span className="flex min-w-0 flex-1 flex-col">
      {textOf(key) === undefined ? null : <span>{textOf(key)}</span>}
      <code className="break-all text-xs text-text-secondary"><DataText value={key} /></code>
    </span>
    <span className="tabular shrink-0 text-right">{count}</span>
  </li>)}</ul>;
}

function Counters({ data }: { readonly data: Diagnostics }) {
  const titleId = useId();
  const { counters } = data;
  const isUnavailable = data.status === "check_unavailable";
  const totals = [["Боты", counters.bots], ["Без идентификатора посетителя", counters.events_without_visitor], ["В карантине", counters.quarantined]] as const;
  return <section className="report-panel" aria-labelledby={titleId}>
    <h2 id={titleId} className="report-heading">За 24 часа</h2>
    {isUnavailable ? <p className="text-sm text-text-secondary">{UNAVAILABLE}</p> : <>
      <dl className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,max(7rem,calc(50%_-_0.5rem_-_1px))),1fr))] gap-4 text-sm sm:grid-cols-3">{totals.map(([label, count]) => <div key={label}>
        <dt className="text-xs text-text-secondary">{label}</dt><dd className="tabular mt-1 text-xl font-semibold">{count ?? "—"}</dd>
      </div>)}</dl>
      <h3 className="mb-2 mt-5 text-sm font-semibold">Отклонения по причине</h3>
      <CountList counts={counters.rejected_by_code} empty="Отклонений нет" textOf={rejectionText} />
      <h3 className="mb-2 mt-5 text-sm font-semibold">Очистка персональных данных</h3>
      <CountList counts={counters.privacy_redactions} empty="Срабатываний нет" textOf={redactionText} />
    </>}
  </section>;
}
