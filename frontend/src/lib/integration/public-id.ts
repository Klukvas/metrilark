import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { queryKeys, type ProjectScope } from "@/lib/query/keys";
import type { AppServices } from "@/lib/services";

/**
 * Rotation of an environment's public id. Kept apart from
 * `integration-queries.ts`, so the project settings that rotate too do not
 * import the reads of the connection screen.
 */

export type Environment = components["schemas"]["Environment"];
export type EnvironmentList = components["schemas"]["EnvironmentList"];

/** `rotatePublicId` for the scope's environment; the answer replaces that environment in the cached list. */
export async function rotatePublicId({ api, queryClient }: Pick<AppServices, "api" | "queryClient">, scope: ProjectScope): Promise<Environment> {
  const rotated = unwrap(await api.POST("/v1/orgs/{org_id}/projects/{project_id}/environments/{environment}/rotate-public-id", {
    params: { path: { org_id: scope.organizationId, project_id: scope.projectId, environment: scope.environment } },
  }));
  queryClient.setQueryData<EnvironmentList>(queryKeys.environments(scope), (list) =>
    list === undefined ? list : { items: list.items.map((item) => (item.name === rotated.name ? rotated : item)) });
  return rotated;
}
