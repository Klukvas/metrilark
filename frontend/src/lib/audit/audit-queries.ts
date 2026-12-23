"use client";

import { useInfiniteQuery } from "@tanstack/react-query";

import { useOrganizations } from "@/components/management/organization-queries";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import { useOrganizationRole } from "@/lib/session/project-role";

/**
 * The organization's audit journal (4-13 S2, `listAuditEvents`). Only the
 * owner may read it, so an admin or a viewer sends no request at all and the
 * screen says why instead of showing an empty journal; nothing is asked
 * while the role is unknown. Newest first, one page per `next_cursor`.
 */

export type AuditEventPage = components["schemas"]["AuditEventPage"];
export const AUDIT_PAGE_LIMIT = 50;

export function useAuditEvents(organizationId: string) {
  const { api, epoch } = useServices();
  const role = useOrganizationRole(organizationId);
  const organizations = useOrganizations();
  const query = useInfiniteQuery({
    queryKey: queryKeys.auditEvents(organizationId),
    enabled: role === "owner",
    initialPageParam: null as string | null,
    queryFn: ({ signal, pageParam }) => guardEpoch(epoch, async (guarded): Promise<AuditEventPage> => unwrap(await api.GET("/v1/orgs/{org_id}/audit", {
      params: { path: { org_id: organizationId }, query: { limit: AUDIT_PAGE_LIMIT, ...(pageParam === null ? {} : { cursor: pageParam }) } }, signal: guarded,
    })))({ signal }),
    getNextPageParam: (lastPage) => lastPage.next_cursor,
  });
  /** Null while the role is unknown. */
  const isOwner = role === null ? null : role === "owner";
  /** The list answered and the organization is not in it: a foreign and a missing one look the same. */
  const isOrganizationUnavailable = organizations.isSuccess && role === null;
  return { isOwner, isOrganizationUnavailable, organizations, query };
}
