import type { components } from "@/lib/api/schema.gen";
import { failure, readState, type MockState } from "./state";

/**
 * Resolves `/v1/orgs/<org>/projects/<project><tail>` for the mock routes of
 * project resources, with the access rules of `management.ts`: a foreign
 * organization is 403 `not_member`, an unknown project 404 `not_found`.
 */

export interface MockProjectRoute {
  readonly state: MockState;
  readonly organizationId: string;
  readonly project: components["schemas"]["Project"];
  /** The path after the project id, e.g. `/goals/<id>`; "" for the project itself. */
  readonly tail: string;
}

const PROJECT_PATH = /^\/v1\/orgs\/([^/]+)\/projects\/([^/]+)(\/.*)?$/;

/** Null when the path is not under a project; a refusal when access fails. */
export function resolveProject(path: string): MockProjectRoute | Response | null {
  const match = PROJECT_PATH.exec(path);
  if (match === null) return null;
  const [, organizationId = "", projectId = "", tail = ""] = match;
  const state = readState();
  if (!state.session.organizations.some((organization) => organization.id === organizationId)) return failure(403, "not_member");
  const project = state.projects[organizationId]?.items.find((item) => item.id === projectId);
  if (project === undefined) return failure(404, "not_found");
  return { state, organizationId, project, tail };
}
