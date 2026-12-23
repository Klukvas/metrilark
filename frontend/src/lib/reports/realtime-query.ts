"use client";

import { useQuery } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectScope } from "@/lib/query/keys";
import { reportRetry, reportRetryDelay } from "@/lib/reports/retry-policy";
import { useServices } from "@/lib/services";
import type { RealtimeReport } from "@/lib/reports/realtime-format";

/**
 * The last 30 minutes of one environment (4-13 S2, `getRealtimeReport`). It
 * is read again every minute — the report has minute granularity (R5) — and
 * not at all in a hidden tab. A refresh keeps the last answer on screen,
 * a failed one included; a `Retry-After` longer than the minute postpones
 * the next read. Another project or environment starts empty: its numbers
 * are not the previous scope's.
 */

export const REALTIME_POLL_MS = 60_000;

/** The next read: in a minute, or when the server's `Retry-After` allows, whichever is later. */
export function realtimeInterval(error: unknown): number {
  return error instanceof ApiError ? Math.max(REALTIME_POLL_MS, error.retryAfterMs) : REALTIME_POLL_MS;
}

export function useRealtime(scope: ProjectScope) {
  const { api, epoch } = useServices();
  return useQuery<RealtimeReport>({
    queryKey: queryKeys.realtime(scope),
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/reports/realtime", {
      params: { path: { org_id: scope.organizationId, project_id: scope.projectId }, query: { environment: scope.environment } }, signal,
    }))),
    refetchInterval: (current) => realtimeInterval(current.state.error),
    refetchIntervalInBackground: false,
    retry: reportRetry,
    retryDelay: (failureCount, error) => reportRetryDelay(failureCount, error),
  });
}
