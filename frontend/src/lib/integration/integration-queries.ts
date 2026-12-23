"use client";

import { useQuery } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys, type ProjectRef, type ProjectScope } from "@/lib/query/keys";
import { refreshAfterWrite } from "@/lib/query/refresh-after-write";
import { useServices, type AppServices } from "@/lib/services";
import { projectSettingsQueryOptions } from "@/lib/settings/settings-queries";

/**
 * What the connection screen (4-03) reads and writes besides the diagnostics
 * (`useDiagnostics`). A diagnostic token is a one-time secret (4-03 R11): it is
 * returned to the caller — `useAction().run` keeps it out of react-query — and
 * never stored in a cache entry.
 */

type Schemas = components["schemas"];
export type { Environment, EnvironmentList } from "./public-id";
export { rotatePublicId } from "./public-id";
export type DiagnosticToken = Schemas["DiagnosticToken"];
export type DiagnosticSourceClass = Schemas["DiagnosticTokenRequest"]["source_class"];

type MutationServices = Pick<AppServices, "api" | "queryClient">;

const pathOf = (project: ProjectRef) => ({ org_id: project.organizationId, project_id: project.projectId });

/** `listEnvironments`: both environments of the project, under one project key. */
export function useEnvironments(project: ProjectRef) {
  const { api, epoch } = useServices();
  return useQuery({
    queryKey: queryKeys.environments(project),
    queryFn: guardEpoch(epoch, async (signal) =>
      unwrap(await api.GET("/v1/orgs/{org_id}/projects/{project_id}/environments", { params: { path: pathOf(project) }, signal }))),
  });
}

/** The project's domains for the `#mlk_diag` link and «нет доменов»: the settings entry of 4-02, not a second copy. */
export function useProjectDomains(project: ProjectRef) {
  return useQuery({ ...projectSettingsQueryOptions(useServices(), project), select: (versioned) => versioned.settings.domains });
}

/**
 * `createDiagnosticToken` for the scope's environment. On success the
 * diagnostics of that environment are asked again: the new token shows up in
 * `active_checks`, which makes the screen poll every 5 s. A refusal throws the
 * contract's `ApiError` and refreshes nothing.
 */
export async function issueDiagnosticToken({ api, queryClient }: MutationServices, scope: ProjectScope, sourceClass: DiagnosticSourceClass): Promise<DiagnosticToken> {
  const token = unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/diagnostics/token", {
    params: { path: pathOf(scope) }, body: { environment: scope.environment, source_class: sourceClass },
  }));
  // Not awaited: the token is shown at once, the status catches up by itself.
  void refreshAfterWrite(queryClient, { queryKey: queryKeys.diagnostics(scope), exact: true });
  return token;
}
