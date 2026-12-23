import type { components } from "@/lib/api/schema.gen";

import { cookie } from "./state";

/** `mlk_role=viewer|admin|owner` (4-03 S7): `listOrganizations` answers with that role, so e2e sees a screen as a viewer. */
export const ROLE_COOKIE = "mlk_role";
const ROLES = ["owner", "admin", "viewer"] as const satisfies readonly components["schemas"]["Role"][];

export function withRoleOverride(organizations: readonly components["schemas"]["OrganizationSummary"][]): readonly components["schemas"]["OrganizationSummary"][] {
  const chosen = cookie(ROLE_COOKIE);
  const role = ROLES.find((item) => item === chosen);
  return role === undefined ? organizations : organizations.map((item) => ({ ...item, role }));
}
