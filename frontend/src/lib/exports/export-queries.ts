"use client";

import { useInfiniteQuery, useQuery } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectRef } from "@/lib/query/keys";
import { refreshAfterWrite } from "@/lib/query/refresh-after-write";
import { useServices, type AppServices } from "@/lib/services";

/**
 * Data of the export screens (4-13 S2, contract 4-06). The jobs belong to the
 * organization: `listExports` pages through every project's jobs by cursor,
 * `getExport` follows one job until it settles. Creating a job is an action:
 * the screen runs `createExport` through `useAction`, which handles the
 * organization's limit (429 with `Retry-After`) and `reports_restoring`.
 * The file is a plain link to the API (R4): the browser downloads it by
 * `Range` itself, so nothing here fetches it.
 */

type Schemas = components["schemas"];
export type ExportJob = Schemas["ExportJob"];
export type ExportJobPage = Schemas["ExportJobPage"];
export type ExportRequest = Schemas["ExportRequest"];

/** A job in `queued` or `running` is asked again this often (R5): an export takes minutes, not seconds. */
export const EXPORT_POLL_MS = 10_000;
export const EXPORTS_PAGE_LIMIT = 20;

const SETTLED_STATES: ReadonlySet<ExportJob["state"]> = new Set(["ready", "failed", "expired"]);
export const isExportSettled = (job: ExportJob): boolean => SETTLED_STATES.has(job.state);

const orgPath = (organizationId: string) => ({ org_id: organizationId });

/** `listExports`: newest first, one page per `next_cursor`. */
export function useExports(organizationId: string) {
  const { api, epoch } = useServices();
  return useInfiniteQuery({
    queryKey: queryKeys.exports(organizationId),
    initialPageParam: null as string | null,
    queryFn: ({ signal, pageParam }) => guardEpoch(epoch, async (guarded): Promise<ExportJobPage> => unwrap(await api.GET("/v1/orgs/{org_id}/exports", {
      params: { path: orgPath(organizationId), query: { limit: EXPORTS_PAGE_LIMIT, ...(pageParam === null ? {} : { cursor: pageParam }) } }, signal: guarded,
    })))({ signal }),
    getNextPageParam: (lastPage) => lastPage.next_cursor,
  });
}

/**
 * `getExport` every 10 s while the job is `queued` or `running`; a settled
 * job is not asked again. A hidden tab is not polled.
 */
export function useExportJob(organizationId: string, exportId: string | null) {
  const { api, epoch } = useServices();
  return useQuery<ExportJob>({
    queryKey: queryKeys.exportJob(organizationId, exportId ?? ""),
    enabled: exportId !== null,
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/exports/{export_id}", {
      params: { path: { ...orgPath(organizationId), export_id: exportId ?? "" } }, signal,
    }))),
    refetchInterval: (current) => {
      const job = current.state.data;
      return job === undefined || isExportSettled(job) ? false : EXPORT_POLL_MS;
    },
    refetchIntervalInBackground: false,
  });
}

/**
 * `createExport`: 202 with a new job, or the running one with the same
 * parameters. The job is stored for `useExportJob`, and the list is read again.
 */
export async function createExport(
  { api, queryClient }: Pick<AppServices, "api" | "queryClient">,
  project: ProjectRef,
  request: ExportRequest,
): Promise<ExportJob> {
  const job = unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/exports", {
    params: { path: { org_id: project.organizationId, project_id: project.projectId } }, body: request,
  }));
  queryClient.setQueryData(queryKeys.exportJob(project.organizationId, job.id), job);
  await refreshAfterWrite(queryClient, { queryKey: queryKeys.exports(project.organizationId), exact: true });
  return job;
}

/**
 * A fresh `getExport` right before the file is offered (R4): the list may be
 * minutes old, and a file expires or is destroyed with a deleted key meanwhile.
 */
export async function fetchFreshExport(
  { api, queryClient }: Pick<AppServices, "api" | "queryClient">,
  organizationId: string,
  exportId: string,
): Promise<ExportJob> {
  const job = unwrap(await api.GET("/v1/orgs/{org_id}/exports/{export_id}", { params: { path: { ...orgPath(organizationId), export_id: exportId } } }));
  queryClient.setQueryData(queryKeys.exportJob(organizationId, exportId), job);
  return job;
}

/** The API path of the file, for a link with `download` (R4); the browser adds the `/api` origin's cookies itself. */
export function exportFileHref(organizationId: string, exportId: string): string {
  return `/api/v1/orgs/${encodeURIComponent(organizationId)}/exports/${encodeURIComponent(exportId)}/file`;
}
