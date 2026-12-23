"use client";

import { useQuery, type UseQueryResult } from "@tanstack/react-query";
import { useCallback } from "react";

import type { Diagnostics } from "@/lib/reports/types";
import { unwrap } from "@/lib/api/client";
import { diagnosticsPollInterval, usePollingWindow } from "@/lib/integration/diagnostics-polling";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectScope } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import { sessionQueryOptions } from "@/lib/session/session-query";

/**
 * Data hooks of the shell. Every key carries the full scope, every query
 * function runs under the epoch guard, and only a same-scope refetch may keep
 * the previous result on screen.
 */

export function useSession() {
  const { api } = useServices();
  return useQuery(sessionQueryOptions(api));
}

export function useProjects(organizationId: string) {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.projects(organizationId),
    queryFn: guardEpoch(epoch, async (signal) =>
      unwrap(await api.GET("/v1/orgs/{org_id}/projects", { params: { path: { org_id: organizationId } }, signal })),
    ),
  });
}

export interface DiagnosticsPolling {
  /** Ten minutes without a change: the screen offers «Проверить ещё раз». */
  readonly stopped: boolean;
  /** «Проверить ещё раз»: asks at once and polls for another 10 minutes. */
  readonly restart: () => void;
}

export interface DiagnosticsResult {
  readonly query: UseQueryResult<Diagnostics>;
  readonly polling: DiagnosticsPolling;
}

export function useDiagnostics(scope: ProjectScope, enabled: boolean): DiagnosticsResult {
  const { api, epoch } = useServices();
  const window = usePollingWindow();
  const query = useQuery<Diagnostics>({
    queryKey: queryKeys.diagnostics(scope), enabled,
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/diagnostics", {
      params: { path: { org_id: scope.organizationId, project_id: scope.projectId }, query: { environment: scope.environment } }, signal,
    }))),
    refetchInterval: window.stopped ? false : (current) => diagnosticsPollInterval(current.state.data),
    refetchIntervalInBackground: false,
  });
  window.observe(query.data);
  const { restart: restartWindow } = window;
  const { refetch } = query;
  const restart = useCallback(() => { restartWindow(); void refetch(); }, [restartWindow, refetch]);
  return { query, polling: { stopped: window.stopped, restart } };
}
