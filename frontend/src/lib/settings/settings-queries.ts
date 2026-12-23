"use client";

import { queryOptions, useQuery, type QueryClient } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectRef, type ProjectScope } from "@/lib/query/keys";
import { useServices, type AppServices } from "@/lib/services";

/**
 * Stage-2 project settings and the property key registry. Settings are saved
 * with optimistic locking (ADR-0005 п. 7): the `ETag` of the last read goes
 * back as `If-Match`. A 412 means someone saved first — the fresh settings are
 * read again so the screen can show them; a 428 is a client bug and is never
 * retried behind the user's back.
 */

type Schemas = components["schemas"];
export type ProjectSettings = Schemas["ProjectSettings"];
export type ProjectSettingsPatch = Schemas["ProjectSettingsPatch"];
export type PropertyKeyList = Schemas["PropertyKeyList"];

export interface VersionedSettings {
  readonly settings: ProjectSettings;
  /** The `ETag` to send as `If-Match` with the next save. */
  readonly etag: string;
}

/** `ConfigETag`: `config_version` in quotes, e.g. `"42"`. */
const CONFIG_ETAG = /^"\d{1,19}"$/;

/** The answer's `ETag`, or the one the contract derives from `config_version` when the header is missing or malformed. */
function etagOf(response: Response, settings: ProjectSettings): string {
  const header = response.headers.get("ETag");
  return header !== null && CONFIG_ETAG.test(header) ? header : `"${settings.config_version}"`;
}

const pathOf = (project: ProjectRef) => ({ org_id: project.organizationId, project_id: project.projectId });

/** `getProjectSettings` with its `ETag`; shared by every reader of the settings (the connection screen reads the domains). */
export function projectSettingsQueryOptions({ api, epoch }: Pick<AppServices, "api" | "epoch">, project: ProjectRef) {
  return queryOptions({
    queryKey: queryKeys.projectSettings(project),
    queryFn: guardEpoch(epoch, async (signal): Promise<VersionedSettings> => {
      const result = await api.GET("/v1/orgs/{org_id}/projects/{project_id}/settings", { params: { path: pathOf(project) }, signal });
      const settings = unwrap(result);
      return { settings, etag: etagOf(result.response, settings) };
    }),
  });
}

export function useProjectSettings(project: ProjectRef) {
  return useQuery(projectSettingsQueryOptions(useServices(), project));
}

async function rereadAfterConflict(queryClient: QueryClient, project: ProjectRef): Promise<void> {
  await queryClient.invalidateQueries({ queryKey: queryKeys.projectSettings(project), exact: true, refetchType: "all" });
}

export async function updateProjectSettings(
  { api, queryClient }: Pick<AppServices, "api" | "queryClient">,
  project: ProjectRef,
  etag: string,
  patch: ProjectSettingsPatch,
): Promise<VersionedSettings> {
  const result = await api.PATCH("/v1/orgs/{org_id}/projects/{project_id}/settings", { params: { path: pathOf(project), header: { "If-Match": etag } }, body: patch });
  try {
    const settings = unwrap(result);
    const saved: VersionedSettings = { settings, etag: etagOf(result.response, settings) };
    queryClient.setQueryData(queryKeys.projectSettings(project), saved);
    return saved;
  } catch (error) {
    if (error instanceof ApiError && error.status === 412) await rereadAfterConflict(queryClient, project);
    throw error;
  }
}

/** `listPropertyKeys`: the registry of one environment (taken by 4-13 as well). */
export function usePropertyKeys(scope: ProjectScope) {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.propertyKeys(scope),
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/properties", {
      params: { path: pathOf(scope), query: { environment: scope.environment } }, signal,
    }))),
  });
}
