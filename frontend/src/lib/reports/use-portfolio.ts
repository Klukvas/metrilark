"use client";

import { useQuery, type QueryKey } from "@tanstack/react-query";
import { useSyncExternalStore } from "react";

import { unwrap, type ApiClient } from "@/lib/api/client";
import { guardEpoch } from "@/lib/query/epoch";
import { portfolioKeyDiffersOnlyInRolledDay, queryKeys } from "@/lib/query/keys";
import { portfolioModel, type PortfolioModel } from "@/lib/reports/portfolio";
import { FALLBACK_TIMEZONE, browserTimezone, previousDay } from "@/lib/reports/portfolio-period";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import { reportRetry, reportRetryDelay, waitsForRetryAfter } from "@/lib/reports/retry-policy";
import type { Portfolio } from "@/lib/reports/types";
import { useServices } from "@/lib/services";
import { lastDayChange, useProjectToday } from "@/lib/time/project-today";
import { resolvePeriodOn, type DateRange } from "@/lib/url/period";
import type { Period, ReportState } from "@/lib/url/report-state";

type PortfolioState = Pick<ReportState, "environment" | "period" | "compare">;

const noSubscription = () => () => undefined;

/**
 * The browser's timezone, null on the server and during hydration: the first
 * client render matches the server's, and the portfolio asks nothing until the
 * browser's calendar is known.
 */
export function useBrowserTimezone(): string | null {
  return useSyncExternalStore(noSubscription, browserTimezone, () => null);
}

/**
 * The dates the portfolio asks for. «Today» is the browser's, read from the
 * shared per-zone store, so the header and the query take the new day in the
 * same commit, at the browser's midnight.
 */
export function usePortfolioRange(period: Period): DateRange | null {
  const timezone = useBrowserTimezone();
  const today = useProjectToday(timezone ?? FALLBACK_TIMEZONE);
  return timezone === null ? null : resolvePeriodOn(period, today);
}

/** At the browser's midnight a preset keeps what it showed until the new day's answer arrives. */
function keepPreviousAcrossMidnight(timezone: string | null, currentKey: QueryKey) {
  return <T,>(previousData: T | undefined, previousQuery: { readonly queryKey: QueryKey } | undefined): T | undefined => {
    const change = timezone === null ? null : lastDayChange(timezone);
    return change !== null && portfolioKeyDiffersOnlyInRolledDay(previousQuery?.queryKey, currentKey, change) ? previousData : undefined;
  };
}

/** Everything that changes the answer: a preset and chosen dates of the same days differ in what a refusal does. */
export function portfolioQueryKey(organizationId: string, state: PortfolioState, timezone: string | null, range: DateRange | null) {
  return queryKeys.portfolio(organizationId, state.environment, {
    timezone, from: range?.from ?? null, to: range?.to ?? null, compare: state.compare, isPreset: state.period.kind === "preset",
  });
}

async function fetchPortfolio(api: ApiClient, organizationId: string, state: PortfolioState, range: DateRange, signal: AbortSignal): Promise<Portfolio> {
  return unwrap(await api.GET("/v1/orgs/{org_id}/reports/portfolio", {
    params: { path: { org_id: organizationId }, query: { environment: state.environment, from: range.from, to: range.to, compare: state.compare } }, signal,
  }));
}

const isPeriodInFuture = (error: unknown): boolean =>
  classifyReportFailure(error, { receivedAt: Date.now(), isOnline: true }).kind === "period_in_future";

/** The answer's own moment; the moment of reading if the answer's is unreadable. */
function momentOf(report: Portfolio): Date {
  const generatedAt = Date.parse(report.generated_at);
  return new Date(Number.isNaN(generatedAt) ? Date.now() : generatedAt);
}

/**
 * The portfolio as one `getPortfolioReport` request for the browser's dates
 * (card 4-02, «Пресеты портфеля между timezone»). When a preset's day has not
 * started at any project (422 `period_in_future`), the previous day is asked
 * exactly once and the answer remembers the shift; chosen dates are never
 * shifted (R9) and keep «Период ещё не начался».
 */
export function usePortfolioReport(organizationId: string, state: PortfolioState) {
  const { api, epoch, queryClient } = useServices();
  const timezone = useBrowserTimezone();
  const range = usePortfolioRange(state.period);
  const queryKey = portfolioQueryKey(organizationId, state, timezone, range);
  return useQuery({
    queryKey,
    enabled: range !== null,
    placeholderData: keepPreviousAcrossMidnight(timezone, queryKey),
    queryFn: guardEpoch(epoch, async (signal): Promise<PortfolioModel> => {
      if (range === null) throw new Error("The browser's calendar is not known yet");
      try {
        const report = await fetchPortfolio(api, organizationId, state, range, signal);
        return portfolioModel(report, null, momentOf(report));
      } catch (error) {
        if (state.period.kind !== "preset" || !isPeriodInFuture(error)) throw error;
        const report = await fetchPortfolio(api, organizationId, state, previousDay(range), signal);
        return portfolioModel(report, range.from, momentOf(report));
      }
    }),
    retryOnMount: !waitsForRetryAfter(queryClient.getQueryState(queryKey)),
    retry: reportRetry,
    retryDelay: (failureCount, error) => reportRetryDelay(failureCount, error),
  });
}
