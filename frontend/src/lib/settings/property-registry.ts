"use client";

import { useQuery, type QueryClient } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectRef } from "@/lib/query/keys";
import { useServices, type AppServices } from "@/lib/services";
import { ENVIRONMENTS } from "@/lib/url/report-state";

/**
 * Changes of the property key registry (4-13 S2). `approve` and `deny` are
 * quick, reversible moderation without a password; `deny` is the urgent
 * measure. `requestPropertyDeletion` destroys the keys' values for good, so
 * the API asks for step-up: the screen runs it through `useAction`, which
 * shows the password prompt on 403 `reauth_required` and repeats it. Every
 * change reads the registry of both environments and the project settings
 * again: a status lives in the registry, a moderation list in the settings.
 */

type Schemas = components["schemas"];
export type PropertyDeletion = Schemas["PropertyDeletion"];
type MutationServices = Pick<AppServices, "api" | "queryClient">;

/** A deletion in progress is asked again this often (R5); it ends within 48 h, the screen only shows the stage. */
export const PROPERTY_DELETION_POLL_MS = 10_000;

const projectPath = (project: ProjectRef) => ({ org_id: project.organizationId, project_id: project.projectId });

async function rereadRegistry(queryClient: QueryClient, project: ProjectRef): Promise<void> {
  await Promise.all([
    ...ENVIRONMENTS.map((environment) => queryClient.invalidateQueries({ queryKey: queryKeys.propertyKeys({ ...project, environment }), exact: true })),
    queryClient.invalidateQueries({ queryKey: queryKeys.projectSettings(project), exact: true }),
  ]);
}

export async function approvePropertyKey({ api, queryClient }: MutationServices, project: ProjectRef, key: string): Promise<void> {
  unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/properties/{property_key}/approve", {
    params: { path: { ...projectPath(project), property_key: key } },
  }));
  await rereadRegistry(queryClient, project);
}

export async function denyPropertyKey({ api, queryClient }: MutationServices, project: ProjectRef, key: string): Promise<void> {
  unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/properties/{property_key}/deny", {
    params: { path: { ...projectPath(project), property_key: key } },
  }));
  await rereadRegistry(queryClient, project);
}

/**
 * 202 with the operation in `hidden`: the keys are already gone from reports,
 * so every report, `listDimensions` and the registry of both environments are
 * read again — a cached breakdown by the key must not outlive it. The
 * operation is stored for `usePropertyDeletion`.
 */
export async function requestPropertyDeletion({ api, queryClient }: MutationServices, project: ProjectRef, keys: readonly string[]): Promise<PropertyDeletion> {
  const deletion = unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/property-deletions", {
    params: { path: projectPath(project) }, body: { keys: [...keys] },
  }));
  queryClient.setQueryData(queryKeys.propertyDeletion(project, deletion.id), deletion);
  await Promise.all([
    ...ENVIRONMENTS.map((environment) => queryClient.invalidateQueries({ queryKey: queryKeys.projectScope({ ...project, environment }) })),
    queryClient.invalidateQueries({ queryKey: queryKeys.projectSettings(project), exact: true }),
  ]);
  return deletion;
}

/** `getPropertyDeletion` every 10 s until `completed`; a hidden tab is not polled. */
export function usePropertyDeletion(project: ProjectRef, deletionId: string | null) {
  const { api, epoch } = useServices();
  return useQuery<PropertyDeletion>({
    queryKey: queryKeys.propertyDeletion(project, deletionId ?? ""),
    enabled: deletionId !== null,
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/property-deletions/{property_deletion_id}", {
      params: { path: { ...projectPath(project), property_deletion_id: deletionId ?? "" } }, signal,
    }))),
    refetchInterval: (current) => {
      const state = current.state.data?.state;
      return state === undefined || state === "completed" ? false : PROPERTY_DELETION_POLL_MS;
    },
    refetchIntervalInBackground: false,
  });
}
