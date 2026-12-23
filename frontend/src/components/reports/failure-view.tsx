"use client";

import type { ReactNode } from "react";

import { DataText } from "@/components/data/data-text";
import { ROLE_LABELS } from "@/components/management/role-labels";
import { waitText } from "@/lib/actions/wait-text";
import type { AllowedPeriod } from "@/lib/api/error-details";
import { dimensionLabel, FILTER_OP_LABELS } from "@/lib/reports/dimension-labels";
import { parseFilterExpression } from "@/lib/reports/filter-groups";
import type { PeriodUnavailableCode, ReportFailure } from "@/lib/reports/report-failure";
import { useRetryAfter, type AutoRetryPolicy } from "@/lib/reports/use-retry-after";
import { formatDayRange } from "@/lib/time/format";

/**
 * A failed report in place of its data (stage-4-screens.md, «Общие состояния»):
 * an error never looks like zero or like an empty report, and nothing is
 * requested again before `Retry-After`.
 */

const buttonClass = "min-h-11 self-start rounded-control border border-control-border bg-surface px-3 disabled:opacity-60";
const PANEL_CLASS = { danger: "border-danger bg-danger-subtle", neutral: "border-border bg-surface-raised" } as const;

/** The id a filter chip carries, so «Этот фильтр нельзя использовать» can point at it (S6 renders the chips). */
export const filterChipId = (index: number): string => `report-filter-${index}`;

export const PERIOD_TEXT: Readonly<Record<PeriodUnavailableCode, { readonly partly: string; readonly whole: string }>> = {
  range_too_large: { partly: "Период слишком велик для этого отчёта.", whole: "Период слишком велик для этого отчёта." },
  raw_not_retained: { partly: "Подробные данные за начало периода уже не хранятся.", whole: "Подробные данные за этот период уже не хранятся." },
  history_not_retained: { partly: "Данные за начало периода уже не хранятся.", whole: "Данные за этот период уже не хранятся." },
};

export const periodLabel = (period: AllowedPeriod): string => formatDayRange(period.from, period.to);

export interface FailureViewProps {
  readonly failure: ReportFailure;
  readonly onRetry: () => void;
  /** A repeat is in flight (react-query `isFetching`). */
  readonly isRetrying: boolean;
  /** Puts `allowed_period` into the URL; without it the period states only explain. */
  readonly onShowPeriod?: (period: AllowedPeriod) => void;
  /** The request's filters as in the URL, to name the one the server refused. */
  readonly filters?: readonly string[];
  /**
   * What did not load, on a screen that is not a report (e.g. «Данные
   * потребления не загружены»): it replaces «Отчёт не загрузился» and «Отчёт
   * не построен». Reports leave it out.
   */
  readonly title?: string;
  /** What a 403 says on a screen with its own words for it, e.g. the audit log; replaces «Нужна роль …». */
  readonly forbiddenText?: string;
}

function Panel({ tone, title, children }: { readonly tone: keyof typeof PANEL_CLASS; readonly title: string; readonly children?: ReactNode }) {
  return <div className={`flex flex-col gap-2 rounded-card border p-4 text-sm ${PANEL_CLASS[tone]}`}>
    <p role={tone === "danger" ? "alert" : "status"} className="font-semibold">{title}</p>
    {children}
  </div>;
}

function countdownText(secondsLeft: number, willAutoRetry: boolean, isRetrying: boolean): string {
  if (isRetrying) return "Повторяем запрос…";
  if (secondsLeft === 0) return "";
  const wait = waitText(secondsLeft);
  return willAutoRetry ? `Повторим автоматически через ${wait}` : `Повторить можно через ${wait}`;
}

/** «Повторить» that stays unavailable until `retryAt`, with the countdown in a polite live region. */
export function TimedRetry({ retryAt, policy, onRetry, isRetrying }: { readonly retryAt: number; readonly policy: AutoRetryPolicy; readonly onRetry: () => void; readonly isRetrying: boolean }) {
  const { secondsLeft, canRetry, willAutoRetry, retry } = useRetryAfter({ retryAt, policy, onRetry, isRetrying });
  return <>
    <p aria-live="polite" className="tabular text-text-secondary">{countdownText(secondsLeft, willAutoRetry, isRetrying)}</p>
    <button type="button" disabled={!canRetry} onClick={retry} className={buttonClass}>Повторить</button>
  </>;
}

function PlainRetry({ onRetry, isRetrying }: { readonly onRetry: () => void; readonly isRetrying: boolean }) {
  return <button type="button" disabled={isRetrying} onClick={onRetry} className={buttonClass}>{isRetrying ? "Повторяем…" : "Повторить"}</button>;
}

export function PeriodUnavailable({ failure, onShowPeriod }: { readonly failure: Extract<ReportFailure, { kind: "period_unavailable" }>; readonly onShowPeriod: FailureViewProps["onShowPeriod"] }) {
  const { allowedPeriod } = failure;
  const text = PERIOD_TEXT[failure.code];
  return <Panel tone="neutral" title="Период недоступен">
    <p>{allowedPeriod === null ? text.whole : `${text.partly} Отчёт можно построить за ${periodLabel(allowedPeriod)}.`}</p>
    {allowedPeriod !== null && onShowPeriod ? <button type="button" onClick={() => onShowPeriod(allowedPeriod)} className={buttonClass}>Показать за {periodLabel(allowedPeriod)}</button> : null}
  </Panel>;
}

/** The filter in the chip's own words («Браузер равно Chrome»); an expression that does not parse stays as written. */
function FilterName({ raw }: { readonly raw: string }) {
  const expression = parseFilterExpression(raw);
  if (expression === null) return <DataText value={raw} />;
  return <>{dimensionLabel(expression.dimension)} {FILTER_OP_LABELS[expression.op]} <DataText value={expression.value} /></>;
}

function FilterNotAllowed({ filterIndex, filters }: { readonly filterIndex: number | null; readonly filters: readonly string[] | undefined }) {
  const filter = filterIndex === null ? undefined : filters?.[filterIndex];
  return <Panel tone="neutral" title="Этот фильтр нельзя использовать">
    <p>Отчёт по этому ключу не строится. Уберите фильтр или выберите другой.</p>
    {filter !== undefined && filterIndex !== null ? <a href={`#${filterChipId(filterIndex)}`} className="self-start underline underline-offset-4">Перейти к фильтру: <FilterName raw={filter} /></a> : null}
  </Panel>;
}

/** No role stands above the owner, so «или выше» is only for the others. */
const requiredRoleText = (role: NonNullable<Extract<ReportFailure, { kind: "forbidden" }>["requiredRole"]>): string =>
  role === "owner" ? `Нужна роль «${ROLE_LABELS[role]}».` : `Нужна роль «${ROLE_LABELS[role]}» или выше.`;

export function FailureView({ failure, onRetry, isRetrying, onShowPeriod, filters, title, forbiddenText }: FailureViewProps) {
  switch (failure.kind) {
    case "unavailable":
      return <Panel tone="danger" title="Временно недоступно"><p>{title ?? "Отчёт не загрузился"}. Это не нулевые данные.</p><TimedRetry retryAt={failure.retryAt} policy="limited" onRetry={onRetry} isRetrying={isRetrying} /></Panel>;
    case "restoring":
      return <Panel tone="danger" title="Отчёты восстанавливаются после сбоя"><p>Остальной кабинет работает. Отчёт появится, когда восстановление закончится.</p><TimedRetry retryAt={failure.retryAt} policy="while_visible" onRetry={onRetry} isRetrying={isRetrying} /></Panel>;
    case "queued":
      return <Panel tone="danger" title="Отчёты в очереди"><p>Сейчас строится много отчётов одновременно — ваших или всей организации.</p><TimedRetry retryAt={failure.retryAt} policy="none" onRetry={onRetry} isRetrying={isRetrying} /></Panel>;
    case "rate_limited":
      return <Panel tone="danger" title="Слишком много запросов"><TimedRetry retryAt={failure.retryAt} policy="none" onRetry={onRetry} isRetrying={isRetrying} /></Panel>;
    case "period_unavailable":
      return <PeriodUnavailable failure={failure} onShowPeriod={onShowPeriod} />;
    case "period_in_future":
      return <Panel tone="neutral" title="Период ещё не начался"><p>Выберите период, который начинается не позже сегодняшнего дня.</p></Panel>;
    case "period_invalid":
      return <Panel tone="neutral" title="Период задан неверно"><p>{failure.fieldCode === "from_after_to" ? "Начало периода позже его конца." : "Период длиннее допустимого."}</p></Panel>;
    case "filter_not_allowed":
      return <FilterNotAllowed filterIndex={failure.filterIndex} filters={filters} />;
    case "forbidden":
      return <Panel tone="neutral" title="Недостаточно прав">{forbiddenText !== undefined ? <p>{forbiddenText}</p> : failure.requiredRole === null ? null : <p>{requiredRoleText(failure.requiredRole)}</p>}</Panel>;
    case "access_lost":
      // The query cache already ends the session or leaves the organization (services.ts).
      return failure.isHandledByShell ? null : <Panel tone="neutral" title="Нет доступа к этой организации." />;
    case "not_found":
      return <Panel tone="neutral" title="Проект не найден в этой организации." />;
    case "deleting":
      // A 409 is the same for deletion and registry hold (G3): the screen re-reads the
      // entity and picks the lifecycle screen (S4/S8); until then nothing names deletion.
      return <Panel tone="neutral" title="Отчёт сейчас недоступен" />;
    case "server_error":
      return <Panel tone="danger" title="Ошибка сервера"><p>{title ?? "Отчёт не построен"}, частичных данных нет.</p><PlainRetry onRetry={onRetry} isRetrying={isRetrying} /></Panel>;
    case "offline":
    case "unknown":
      return <Panel tone="danger" title="Не удалось загрузить данные."><PlainRetry onRetry={onRetry} isRetrying={isRetrying} /></Panel>;
  }
}
