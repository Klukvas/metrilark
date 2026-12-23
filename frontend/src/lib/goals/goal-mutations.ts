import type { Query, QueryClient } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import type { Funnel, FunnelInput, FunnelPatch, Goal, GoalInput } from "@/lib/goals/goal-queries";
import { queryKeys, reportKeyParts, type ProjectRef } from "@/lib/query/keys";
import { refreshAfterWrite as refresh } from "@/lib/query/refresh-after-write";
import type { AppServices } from "@/lib/services";
import type { FunnelId, GoalId } from "@/lib/url/ids";

/**
 * Writes of the 4-02 definitions, for `useAction().run`: each sends one
 * request, throws the contract's `ApiError` on refusal (and then leaves the
 * cache alone), and on success refreshes exactly what the change affects.
 * A deleted goal or funnel takes its reports out of the cache in every
 * environment: asked again, they would only answer 404.
 */

type MutationServices = Pick<AppServices, "api" | "queryClient">;
type ReportMatch = (operation: unknown, params: Readonly<Record<string, unknown>>) => boolean;

const pathOf = (project: ProjectRef) => ({ org_id: project.organizationId, project_id: project.projectId });

/** Report keys of this project, every environment, that `matches` accepts. */
function projectReports(project: ProjectRef, matches: ReportMatch) {
  return {
    queryKey: queryKeys.project(project.organizationId, project.projectId),
    predicate: (query: Query) => {
      const parts = reportKeyParts(query.queryKey);
      return parts !== null && matches(parts.operation, parts.params);
    },
  };
}

const isGoalsReport: ReportMatch = (operation) => operation === "goals";
const usesGoal = (goalId: GoalId): ReportMatch => (_operation, params) => params.goal === goalId;
const isFunnelReport = (funnelId: FunnelId): ReportMatch => (operation, params) => operation === "funnel" && params.funnel === funnelId;

/** The portfolio shows each project's primary goal (`primary_goal_id`, its conversion). */
async function refreshPrimaryGoals(queryClient: QueryClient, project: ProjectRef): Promise<void> {
  await Promise.all([
    refresh(queryClient, { queryKey: queryKeys.projects(project.organizationId) }),
    refresh(queryClient, { queryKey: ["org", project.organizationId, "portfolio"] }),
  ]);
}

async function refreshGoalList(queryClient: QueryClient, project: ProjectRef): Promise<void> {
  await Promise.all([
    refresh(queryClient, { queryKey: queryKeys.goals(project) }),
    refresh(queryClient, projectReports(project, isGoalsReport)),
  ]);
}

export async function createGoal({ api, queryClient }: MutationServices, project: ProjectRef, input: GoalInput): Promise<Goal> {
  const goal = unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/goals", { params: { path: pathOf(project) }, body: input }));
  await Promise.all([refreshGoalList(queryClient, project), refreshPrimaryGoals(queryClient, project)]);
  return goal;
}

/** Only the name: the condition of a goal never changes (`updateGoal`). */
export async function renameGoal({ api, queryClient }: MutationServices, project: ProjectRef, goalId: GoalId, name: string): Promise<Goal> {
  const goal = unwrap(await api.PATCH("/v1/orgs/{org_id}/projects/{project_id}/goals/{goal_id}", { params: { path: { ...pathOf(project), goal_id: goalId } }, body: { name } }));
  await Promise.all([refreshGoalList(queryClient, project), refresh(queryClient, projectReports(project, usesGoal(goalId)))]);
  return goal;
}

/** The server also clears a deleted primary goal (`ON DELETE SET NULL`), so projects and the portfolio change. */
export async function deleteGoal({ api, queryClient }: MutationServices, project: ProjectRef, goalId: GoalId): Promise<void> {
  unwrap(await api.DELETE("/v1/orgs/{org_id}/projects/{project_id}/goals/{goal_id}", { params: { path: { ...pathOf(project), goal_id: goalId } } }));
  queryClient.removeQueries(projectReports(project, usesGoal(goalId)));
  await Promise.all([refreshGoalList(queryClient, project), refreshPrimaryGoals(queryClient, project)]);
}

/** `updateProject` with `primary_goal_id` only (admin); null takes the primary goal away. */
export async function setPrimaryGoal({ api, queryClient }: MutationServices, project: ProjectRef, goalId: GoalId | null): Promise<components["schemas"]["Project"]> {
  const updated = unwrap(await api.PATCH("/v1/orgs/{org_id}/projects/{project_id}", { params: { path: pathOf(project) }, body: { primary_goal_id: goalId } }));
  await refreshPrimaryGoals(queryClient, project);
  return updated;
}

export async function createFunnel({ api, queryClient }: MutationServices, project: ProjectRef, input: FunnelInput): Promise<Funnel> {
  const funnel = unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/funnels", { params: { path: pathOf(project) }, body: input }));
  await refresh(queryClient, { queryKey: queryKeys.funnels(project) });
  return funnel;
}

export async function updateFunnel({ api, queryClient }: MutationServices, project: ProjectRef, funnelId: FunnelId, patch: FunnelPatch): Promise<Funnel> {
  const funnel = unwrap(await api.PATCH("/v1/orgs/{org_id}/projects/{project_id}/funnels/{funnel_id}", { params: { path: { ...pathOf(project), funnel_id: funnelId } }, body: patch }));
  await Promise.all([
    refresh(queryClient, { queryKey: queryKeys.funnels(project) }),
    refresh(queryClient, { queryKey: queryKeys.funnel(project, funnelId) }),
    refresh(queryClient, projectReports(project, isFunnelReport(funnelId))),
  ]);
  return funnel;
}

export async function deleteFunnel({ api, queryClient }: MutationServices, project: ProjectRef, funnelId: FunnelId): Promise<void> {
  unwrap(await api.DELETE("/v1/orgs/{org_id}/projects/{project_id}/funnels/{funnel_id}", { params: { path: { ...pathOf(project), funnel_id: funnelId } } }));
  queryClient.removeQueries({ queryKey: queryKeys.funnel(project, funnelId), exact: true });
  queryClient.removeQueries(projectReports(project, isFunnelReport(funnelId)));
  await refresh(queryClient, { queryKey: queryKeys.funnels(project) });
}
