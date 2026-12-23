import type { components } from "@/lib/api/schema.gen";

import { mockProjectsByOrg, mockSession, MOCK_ORG_ID } from "./session";

type Schemas = components["schemas"];

/**
 * Projects and organizations under registry hold or in `deleting.*` (4-01 S0, G6):
 * the contract corpus has only `active` entities, so these are typed local copies
 * of `projects.json` / `session.json`. A held entity stays `active` with no deletion
 * resource — only `registry_hold` tells it apart, and its API answers are the same
 * 409 as during deletion.
 */

const HELD_AT = "2026-11-11T09:30:00Z";
const DELETION: Schemas["DeletionSummary"] = { state: "deleting.scheduled", requested_at: "2026-11-11T08:00:00Z", purge_after: "2026-11-18T08:00:00Z" };

const baseProjects = mockProjectsByOrg[MOCK_ORG_ID]?.items ?? [];
const [firstProject] = baseProjects;
const [firstOrganization] = mockSession.organizations;
if (!firstProject || !firstOrganization) throw new Error("The shared project and organization fixtures are missing");

export const LIFECYCLE_ORG_ID = firstOrganization.id;
export const LIFECYCLE_PROJECT_ID = firstProject.id;

export const projectOnHold: Schemas["Project"] = { ...firstProject, registry_hold: { held_at: HELD_AT } };
export const projectDeleting: Schemas["Project"] = { ...firstProject, lifecycle_state: "deleting.scheduled", deletion: DELETION };

/** `listProjects` of the organization with the first project replaced. */
export function projectListWith(project: Schemas["Project"]): Schemas["ProjectList"] {
  return { items: baseProjects.map((item) => (item.id === project.id ? project : item)) };
}

export const organizationOnHold: Schemas["OrganizationSummary"] = { ...firstOrganization, registry_hold: { held_at: HELD_AT } };
export const organizationDeleting: Schemas["OrganizationSummary"] = { ...firstOrganization, lifecycle_state: "deleting.scheduled", deletion: DELETION };

/** `getSession` with the first organization replaced. */
export function sessionWith(organization: Schemas["OrganizationSummary"]): Schemas["CurrentSession"] {
  return { ...mockSession, organizations: mockSession.organizations.map((item) => (item.id === organization.id ? organization : item)) };
}
