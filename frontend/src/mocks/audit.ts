import type { components } from "@/lib/api/schema.gen";

import { auditFirstPage, auditLastPage } from "../../fixtures/dto/audit";
import { chosenErrorOf } from "./error-cases";
import { withRoleOverride } from "./roles";
import { chosenServiceCase } from "./service-cases";
import { failure, readState, response } from "./state";

/**
 * `listAuditEvents` of the mock build (4-13 S2): owner only, as the API
 * (`x-required-role: owner`). The first page carries a cursor to the last
 * one; an unknown cursor is 400 `invalid_query`. `mlk_service_case=audit-empty`
 * shows an empty journal; error cases come through `mlk_report_error`.
 */

const ROUTE = /^\/v1\/orgs\/([^/]+)\/audit$/;

function page(cursor: string | null): Response {
  if (cursor === null) return response(200, auditFirstPage);
  return cursor === auditFirstPage.next_cursor ? response(200, auditLastPage) : failure(400, "invalid_query");
}

export function handleAudit(request: Request, path: string): Response | null {
  const match = ROUTE.exec(path);
  if (match === null) return null;
  if (request.method !== "GET") return failure(405, "method_not_allowed");
  const organizationId = match[1] ?? "";
  const organization = withRoleOverride(readState().session.organizations).find((item) => item.id === organizationId);
  if (organization === undefined) return failure(403, "not_member");
  const fixed = chosenErrorOf("listAuditEvents") ?? chosenServiceCase("listAuditEvents");
  if (fixed !== null) return fixed;
  if (organization.role !== "owner") return failure(403, "insufficient_role", { required_role: "owner" satisfies components["schemas"]["Role"] });
  return page(new URL(request.url).searchParams.get("cursor"));
}
