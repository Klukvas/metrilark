"use client";

import { onlineManager } from "@tanstack/react-query";
import type { ComponentProps, ReactNode } from "react";

import { secondaryButtonClass } from "@/components/controls";
import { FailureView, type FailureViewProps } from "@/components/reports/failure-view";
import { useReportDeleting } from "@/components/reports/lifecycle-gate";
import { ReportSkeleton } from "@/components/reports/loading";
import { RefreshFailedBanner, temporaryFailureOf } from "@/components/reports/refresh-failed-banner";
import { useScreenPeriodRefusal } from "@/components/reports/screen-period";
import { useScreenStates } from "@/components/reports/screen-states";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import { useErrorOnScreen } from "@/lib/reports/use-error-on-screen";

/**
 * One block of any read DTO in every shared state of stage-4-screens.md
 * («Общие состояния»): the frame of `ReportBlock`, for answers that are not a
 * `ReportEnvelope` (portfolio, diagnostics, usage). Zero is shown only for a
 * successful answer: loading, errors and a failed block never fall through to
 * `render`. A 409 of the project or organization closes the surrounding
 * `LifecycleGate`. A failure stays on screen while the same query is repeated,
 * so the repeat neither blinks into a skeleton nor restarts the failure's
 * countdown and its limit of automatic repeats. Inside `ScreenPeriod` a refused
 * period is explained by the screen, not by the block.
 */

/** What the block reads from `useQuery<T>`; a `UseQueryResult<T>` fits as is. */
export interface DataQuery<T> {
  readonly data: T | undefined;
  readonly error: unknown;
  readonly isError: boolean;
  readonly isFetching: boolean;
  readonly isPlaceholderData: boolean;
  readonly errorUpdatedAt: number;
  readonly refetch: () => Promise<unknown>;
}

export interface DataBlockProps<T> {
  readonly query: DataQuery<T>;
  /** The steady skeleton and its accessible name, e.g. «Загрузка показателей». */
  readonly loading: ComponentProps<typeof ReportSkeleton>;
  readonly render: (data: T) => ReactNode;
  /** «Пусто» of this DTO: a successful answer with nothing to show. */
  readonly isEmpty: (data: T) => boolean;
  /** What «Пусто» says without filters; defaults to «Нет данных за период.». Under filters it is always «Нет результатов». */
  readonly empty?: ReactNode;
  /** «Данные устарели · …» of this DTO, or null for a fresh answer. */
  readonly staleText?: (data: T) => string | null;
  /** What the answer says about itself (period, freshness), shown above the data and above «Пусто» alike. */
  readonly meta?: (data: T) => ReactNode;
  /** Shown under the data or «Пусто» of a successful answer, e.g. the report's partial errors. */
  readonly footer?: (data: T) => ReactNode;
  /** The request's filters as in the URL: «Нет результатов» instead of «Пусто», and the chip of a refused filter. */
  readonly filters?: readonly string[];
  readonly onResetFilters?: () => void;
  readonly onShowPeriod?: FailureViewProps["onShowPeriod"];
  /** `FailureView`'s `title`: what did not load, on a screen that is not a report. */
  readonly failureTitle?: string;
  /** False for a block that is not «no events» when its report is empty (the goals list): it does not vote for the screen's one empty state. */
  readonly countsTowardEmptyScreen?: boolean;
}

function EmptyData({ hasFilters, onResetFilters, empty }: { readonly hasFilters: boolean; readonly onResetFilters: (() => void) | undefined; readonly empty: ReactNode }) {
  if (!hasFilters) return empty ?? <p className="text-sm text-text-secondary">Нет данных за период.</p>;
  return <div className="flex flex-col gap-2 text-sm">
    <p className="font-semibold">Нет результатов</p>
    <p className="text-text-secondary">За период нет данных, которые подходят под фильтры.</p>
    {onResetFilters ? <button type="button" onClick={onResetFilters} className={`${secondaryButtonClass} self-start`}>Сбросить фильтры</button> : null}
  </div>;
}

function StaleMarker({ text }: { readonly text: string | null }) {
  if (text === null) return null;
  return <p className="self-start rounded-control border border-warning bg-warning-subtle px-2 py-1 text-xs">{text}</p>;
}

export function DataBlock<T>({ query, loading, render, isEmpty, empty, staleText, meta, footer, filters = [], onResetFilters, onShowPeriod, failureTitle, countsTowardEmptyScreen = true }: DataBlockProps<T>) {
  const retry = () => void query.refetch();
  const shownError = useErrorOnScreen(query);
  const failure = shownError === null ? null : classifyReportFailure(shownError.error, { receivedAt: shownError.errorUpdatedAt, isOnline: onlineManager.isOnline() });
  useReportDeleting(failure);
  const isPeriodOnScreen = useScreenPeriodRefusal(failure);
  // Successful data of this very scope; placeholder data belongs to another key.
  const ownData = query.isPlaceholderData ? undefined : query.data;
  const refreshFailure = failure !== null && ownData !== undefined ? temporaryFailureOf(failure) : null;
  const shownFailure = failure !== null && refreshFailure === null ? failure : null;
  const isEmptyAnswer = shownFailure === null && !query.isPlaceholderData && query.data !== undefined && filters.length === 0 && isEmpty(query.data);
  const screen = useScreenStates({ failure: shownFailure, isEmpty: isEmptyAnswer, isPending: shownFailure === null && query.data === undefined, votesOnEmpty: countsTowardEmptyScreen, retry, isRetrying: query.isFetching });
  if (failure !== null && refreshFailure === null) {
    // The screen explains the refused period once, with its one «Показать за …».
    if (isPeriodOnScreen) return <p className="text-sm text-text-secondary">Отчёт за выбранный период не построен.</p>;
    // The same for a failure that every block of the screen has: one message and one «Повторить» above.
    if (screen.isFailureShown) return <p className="text-sm text-text-secondary">Отчёт не загружен: причина указана выше.</p>;
    // Other blocks are still loading and may fail the same way; the screen will then speak once, so no alert in the meantime.
    if (screen.isFailureHeld) return <ReportSkeleton {...loading} />;
    // A new kind of failure starts its own retry cycle.
    return <FailureView key={failure.kind} failure={failure} onRetry={screen.retry} isRetrying={query.isFetching} filters={filters} {...(onShowPeriod ? { onShowPeriod } : {})} {...(failureTitle === undefined ? {} : { title: failureTitle })} />;
  }
  const data = query.data;
  // A new scope has no data of its own yet: the previous scope's result is never shown here.
  if (data === undefined) return <ReportSkeleton {...loading} />;
  // The screen says «нет данных» once above, and hides this block's frame; its own text would repeat it.
  if (screen.isEmptyShown) return null;
  return <div className="flex min-w-0 flex-col gap-3" aria-busy={query.isPlaceholderData}>
    {refreshFailure === null ? null : <RefreshFailedBanner key={refreshFailure.kind} failure={refreshFailure} receivedAt={shownError?.errorUpdatedAt ?? query.errorUpdatedAt} onRetry={retry} isRetrying={query.isFetching} />}
    {query.isPlaceholderData ? <span role="status" aria-label="Обновляется" className="inline-flex self-start rounded-control border border-control-border px-2 py-1 text-xs">Обновляется</span> : null}
    <StaleMarker text={staleText?.(data) ?? null} />
    {meta?.(data)}
    {isEmpty(data) ? <EmptyData hasFilters={filters.length > 0} onResetFilters={onResetFilters} empty={empty} /> : render(data)}
    {footer?.(data)}
  </div>;
}
