"use client";

import type { components } from "@/lib/api/schema.gen";
import { organizationCancelHintText } from "@/lib/deletion/deletion-cancel-rule";
import { useSession } from "@/lib/queries";
import { useNow } from "@/lib/time/use-now";

/**
 * The organization shell's banner while the organization is being deleted
 * (`OrganizationSummary.deletion` from the session; 4-05 S7). It leads to the
 * deletion panel in the organization settings, where the cancel is.
 */

type OrganizationSummary = components["schemas"]["OrganizationSummary"];

export const organizationSettingsHref = (organizationId: string): string => `/o/${organizationId}/settings`;

export function DeletionBanner({ organization, href = organizationSettingsHref(organization.id) }: { readonly organization: OrganizationSummary; readonly href?: string }) {
  const now = useNow();
  const { deletion } = organization;
  if (deletion === null || deletion === undefined) return null;
  return <div role="status" className="flex flex-col gap-1 rounded-control border border-warning bg-warning-subtle px-3 py-2 text-sm">
    <p className="font-semibold">Организация удаляется.</p>
    <p>
      {organizationCancelHintText(deletion, organization.role, now)}
      {" "}<a href={href} className="underline underline-offset-4">Подробнее об удалении</a>
    </p>
  </div>;
}

/**
 * The banner of the shell's organization (4-05 S8). The session is read again
 * after a deletion is requested or cancelled, so the banner follows it.
 */
export function OrganizationDeletionBanner({ organizationId }: { readonly organizationId: string }) {
  const organization = useSession().data?.organizations.find((item) => item.id === organizationId);
  // Nothing at all without a deletion: no empty box shifts the screen.
  if (organization?.deletion === null || organization?.deletion === undefined) return null;
  return <div className="mb-4"><DeletionBanner organization={organization} /></div>;
}
