"use client";

import { useOrganizations } from "@/components/management/organization-queries";
import type { components } from "@/lib/api/schema.gen";

/**
 * The user's role in an organization for the screens that manage what reports
 * read (goals, funnels, the primary goal, project settings). It comes from the
 * same `listOrganizations` answer as the project settings screen, so both agree.
 * The server still checks every change: a hidden button is a courtesy, and a
 * 403 `insufficient_role` is shown as «Недостаточно прав», never as «Пусто».
 */

export type OrganizationRole = components["schemas"]["Role"];

/** Owner and admin change the project; a viewer and an unknown role only read. */
export const canManage = (role: OrganizationRole | null): boolean => role === "owner" || role === "admin";

/** Null while the list loads, when it failed and when the organization is not in it. */
export function useOrganizationRole(organizationId: string): OrganizationRole | null {
  const organizations = useOrganizations();
  return organizations.data?.items.find((item) => item.id === organizationId)?.role ?? null;
}
