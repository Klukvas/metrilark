"use client";

import { hashKey, useQuery, type QueryKey } from "@tanstack/react-query";
import { useCallback, useState } from "react";

import { unwrap, type ApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch, keepPreviousWhileFiltering, type CacheEpoch } from "@/lib/query/epoch";
import { differsOnlyInRolledDay, queryKeys, type ProjectScope } from "@/lib/query/keys";
import { reportRetry, reportRetryDelay, waitsForRetryAfter } from "@/lib/reports/retry-policy";
import type { Report } from "@/lib/reports/types";
import { useServices } from "@/lib/services";
import { lastDayChange } from "@/lib/time/project-today";
import type { FunnelId, GoalId } from "@/lib/url/ids";
import type { DateRange } from "@/lib/url/period";
import type { CompareMode, Interval, MetricKey } from "@/lib/url/report-state";

/**
 * Data hooks of the stage-4 report screens (overview, detailed reports, 4-02).
 * Every key carries the full scope and every parameter sent, every query
 * function runs under the epoch guard, the organization's report queue is
 * repeated by the S1 policy, and only a change of filters keeps the previous
 * result on screen.
 */

type Schemas = components["schemas"];
export type DimensionList = Schemas["DimensionList"];
export type RangeEstimate = Schemas["RangeEstimate"];

export interface ReportParams {
  readonly range: DateRange;
  /**
   * Project timezone; null until the project is known, and nothing is fetched.
   * Part of the key but not sent: the API uses the project's effective timezone.
   */
  readonly timezone: string | null;
  readonly compare: CompareMode;
  readonly filters: readonly string[];
  readonly goal: GoalId | null;
}

/** `getGoalsReport` has no `goal_id`: every goal of the project is a row. */
export type GoalsReportParams = Omit<ReportParams, "goal">;
/** `getFunnelReport` has neither `goal_id` nor a comparison (OpenAPI). */
export type FunnelReportParams = Omit<ReportParams, "goal" | "compare"> & { readonly funnelId: FunnelId };

export type ReportRequest =
  | { readonly operation: "overview"; readonly params: ReportParams }
  | { readonly operation: "timeseries"; readonly params: ReportParams & { readonly metric: MetricKey; readonly interval: Interval } }
  | { readonly operation: "breakdown"; readonly params: ReportParams & { readonly dimension: string; readonly limit?: number; readonly search?: string } }
  | { readonly operation: "goals"; readonly params: GoalsReportParams }
  | { readonly operation: "funnel"; readonly params: FunnelReportParams };

/** The fields every report query sends besides the operation's own. */
type CommonQuery = {
  environment: ProjectScope["environment"]; from: string; to: string; compare?: CompareMode; filter: string[]; goal_id?: GoalId;
};

/** What a report may send besides the period: the comparison and goal of the operations that take them. */
interface QueryOptions {
  readonly range: DateRange;
  readonly filters: readonly string[];
  readonly compare?: CompareMode;
  readonly goal?: GoalId | null;
}

/** The key fields of the reports that take a comparison and a goal. */
function goalReportKey({ range, timezone, compare, goal, filters }: ReportParams) {
  return { from: range.from, to: range.to, timezone, compare, goal, filters };
}

/** Everything that changes the answer, the timezone included; absent options stay absent. */
function keyParams(request: ReportRequest): Readonly<Record<string, unknown>> {
  const { range, timezone, filters } = request.params;
  switch (request.operation) {
    case "overview":
      return goalReportKey(request.params);
    case "timeseries":
      return { ...goalReportKey(request.params), metric: request.params.metric, interval: request.params.interval };
    case "breakdown":
      return { ...goalReportKey(request.params), dimension: request.params.dimension, limit: request.params.limit ?? null, search: request.params.search ?? null };
    case "goals":
      return { from: range.from, to: range.to, timezone, compare: request.params.compare, filters };
    case "funnel":
      return { from: range.from, to: range.to, timezone, filters, funnel: request.params.funnelId };
  }
}

function commonQuery(scope: ProjectScope, params: QueryOptions): CommonQuery {
  return {
    environment: scope.environment, from: params.range.from, to: params.range.to,
    ...(params.compare === undefined ? {} : { compare: params.compare }),
    filter: [...params.filters],
    ...(params.goal === undefined || params.goal === null ? {} : { goal_id: params.goal }),
  };
}

async function fetchReport(api: ApiClient, scope: ProjectScope, request: ReportRequest, signal: AbortSignal): Promise<Report> {
  const path = { org_id: scope.organizationId, project_id: scope.projectId };
  const query = commonQuery(scope, request.params);
  switch (request.operation) {
    case "overview":
      return unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/overview", { params: { path, query }, signal }));
    case "timeseries": {
      const { metric, interval } = request.params;
      return unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/timeseries", { params: { path, query: { ...query, metric, interval } }, signal }));
    }
    case "breakdown": {
      const { dimension, limit, search } = request.params;
      const options = { ...(limit === undefined ? {} : { limit }), ...(search === undefined || search === "" ? {} : { search }) };
      return unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/breakdown/{dimension}", { params: { path: { ...path, dimension }, query: { ...query, ...options } }, signal }));
    }
    case "goals":
      return unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/goals", { params: { path, query }, signal }));
    case "funnel":
      return unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/funnels/{funnel_id}", { params: { path: { ...path, funnel_id: request.params.funnelId }, query }, signal }));
  }
}

export function reportQueryKey(scope: ProjectScope, request: ReportRequest) {
  return queryKeys.report(scope, request.operation, keyParams(request));
}

/**
 * The previous result stays on screen while the new one loads when only the
 * filters changed (plan) or when only the calendar moved a preset period by a day
 * (see `differsOnlyInRolledDay`); any other change shows a loading state.
 */
function keepPreviousWhileFilteringOrRolling(currentKey: QueryKey, timezone: string | null) {
  const whileFiltering = keepPreviousWhileFiltering(currentKey);
  return <T,>(previousData: T | undefined, previousQuery: { readonly queryKey: QueryKey } | undefined): T | undefined => {
    const kept = whileFiltering(previousData, previousQuery);
    if (kept !== undefined || timezone === null) return kept;
    const change = lastDayChange(timezone);
    return change !== null && differsOnlyInRolledDay(previousQuery?.queryKey, currentKey, change) ? previousData : undefined;
  };
}

/**
 * One report block: overview, a series of one metric, or a breakdown by one
 * dimension. `isEnabled` holds the request back until the screen knows it may
 * be asked, e.g. until `listDimensions` lists the dimension.
 *
 * At the project's midnight a preset period gets new dates and so a new key. The
 * block keeps what it showed until the new request settles: the data (placeholder),
 * or the failure, which is carried over from the old key so that the screen does
 * not flash a skeleton and unmount what has focus. The new key is asked once and
 * has its own repeat budget.
 */
export function useReport(scope: ProjectScope, request: ReportRequest, isEnabled = true) {
  const { api, epoch, queryClient } = useServices();
  const queryKey = reportQueryKey(scope, request);
  const { timezone } = request.params;
  const keyHash = hashKey(queryKey);
  const [seen, setSeen] = useState<{ readonly hash: string; readonly key: QueryKey }>({ hash: keyHash, key: queryKey });
  const [carriedFrom, setCarriedFrom] = useState<QueryKey | null>(null);
  // Remembered during render («storing information from previous renders»), so no frame shows the skeleton.
  if (seen.hash !== keyHash) {
    setSeen({ hash: keyHash, key: queryKey });
    const change = timezone === null ? null : lastDayChange(timezone);
    setCarriedFrom(change !== null && differsOnlyInRolledDay(seen.key, queryKey, change) ? seen.key : null);
  }
  const result = useQuery({
    queryKey,
    enabled: isEnabled && timezone !== null,
    queryFn: guardEpoch(epoch, (signal) => fetchReport(api, scope, request, signal)),
    retryOnMount: !waitsForRetryAfter(queryClient.getQueryState(queryKey)),
    retry: reportRetry,
    retryDelay: (failureCount, error) => reportRetryDelay(failureCount, error),
    placeholderData: keepPreviousWhileFilteringOrRolling(queryKey, timezone),
  });
  if (carriedFrom !== null && !result.isPending) setCarriedFrom(null);
  const carried = carriedFrom !== null && result.isPending ? queryClient.getQueryState(carriedFrom) : undefined;
  if (carried?.status === "error") {
    return { ...result, isError: true, status: "error", error: carried.error, errorUpdatedAt: carried.errorUpdatedAt } as unknown as typeof result;
  }
  return result;
}

/** `listDimensions`: what can be broken down and filtered in this project and environment. */
export function useDimensions(scope: ProjectScope) {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.report(scope, "dimensions", {}),
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/dimensions", {
      params: { path: { org_id: scope.organizationId, project_id: scope.projectId }, query: { environment: scope.environment } }, signal,
    }))),
  });
}

export interface RangeEstimateParams extends ReportParams {
  readonly report: RangeEstimate["report"];
  readonly metric?: MetricKey;
  readonly interval?: Interval;
  readonly dimension?: string;
}

function rangeEstimateQuery(api: ApiClient, epoch: CacheEpoch, scope: ProjectScope, params: RangeEstimateParams) {
  const { report, metric, interval, dimension } = params;
  const options = {
    ...(metric === undefined ? {} : { metric }), ...(interval === undefined ? {} : { interval }), ...(dimension === undefined ? {} : { dimension }),
  };
  return {
    queryKey: queryKeys.report(scope, "range-estimate", {
      from: params.range.from, to: params.range.to, timezone: params.timezone, compare: params.compare, goal: params.goal, filters: params.filters, report, ...options,
    }),
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/range-estimate", {
      params: { path: { org_id: scope.organizationId, project_id: scope.projectId }, query: { ...commonQuery(scope, params), report, ...options } }, signal,
    }))),
    retry: reportRetry,
    retryDelay: (failureCount: number, error: unknown) => reportRetryDelay(failureCount, error),
  };
}

/**
 * `getRangeEstimate` before a period is applied (D3: over 31 days, with filters
 * or by the hour). The caller decides when; the report's own 422 stays authoritative.
 */
export function useRangeEstimate(scope: ProjectScope, params: RangeEstimateParams, isEnabled: boolean) {
  const { api, epoch } = useServices();
  return useQuery({ ...rangeEstimateQuery(api, epoch, scope, params), enabled: isEnabled && params.timezone !== null });
}

/** The same estimate on demand, for a picker that checks a period at the moment it is chosen; shares the cache with `useRangeEstimate`. */
export function useRangeEstimateCheck(scope: ProjectScope): (params: RangeEstimateParams) => Promise<RangeEstimate> {
  const { api, epoch, queryClient } = useServices();
  return useCallback((params: RangeEstimateParams) => queryClient.fetchQuery(rangeEstimateQuery(api, epoch, scope, params)), [api, epoch, queryClient, scope]);
}
