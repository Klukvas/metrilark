"use client";

import { useQuery } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectRef } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import type { FunnelId } from "@/lib/url/ids";

/**
 * Reads of the 4-02 definitions: goals, funnels and the event-name registry.
 * They belong to the project, not to an environment, and live under the
 * project's key prefix, so a project's deletion drops them with its reports.
 * Every query function runs under the epoch guard.
 */

type Schemas = components["schemas"];
export type Goal = Schemas["Goal"];
export type GoalInput = Schemas["GoalInput"];
export type Funnel = Schemas["Funnel"];
export type FunnelInput = Schemas["FunnelInput"];
export type FunnelPatch = Schemas["FunnelPatch"];
export type StepMatch = Schemas["StepMatch"];
export type EventName = Schemas["EventName"];

const pathOf = (project: ProjectRef) => ({ org_id: project.organizationId, project_id: project.projectId });

export function useGoals(project: ProjectRef) {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.goals(project),
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/goals", { params: { path: pathOf(project) }, signal }))),
  });
}

export function useFunnels(project: ProjectRef) {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.funnels(project),
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/funnels", { params: { path: pathOf(project) }, signal }))),
  });
}

export function useFunnel(project: ProjectRef, funnelId: FunnelId) {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.funnel(project, funnelId),
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/funnels/{funnel_id}", {
      params: { path: { ...pathOf(project), funnel_id: funnelId } }, signal,
    }))),
  });
}

/** `listEventNames`: suggestions for a goal or a funnel step, both environments over 7 days. */
export function useEventNames(project: ProjectRef) {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.eventNames(project),
    queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/event-names", { params: { path: pathOf(project) }, signal }))),
  });
}
