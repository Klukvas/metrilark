"use client";

import Link from "next/link";
import { usePathname } from "next/navigation";

import { primaryButtonClass } from "@/components/controls";
import { useUsage } from "@/lib/billing/billing-queries";
import { billingBannerOf, type BillingBannerModel } from "@/lib/billing/billing-banner";
import { billingHref, planHref } from "@/lib/billing/billing-routes";
import { useProjects, useSession } from "@/lib/queries";
import { useOrganizationRole, type OrganizationRole } from "@/lib/session/project-role";

/**
 * The organization-wide banner of the shell for a payment that failed or an
 * intake that stopped (UI audit 5-04, B3). It reads the usage every member may
 * read, the same query the billing page uses, so it adds no request of its own
 * there; a failed read shows nothing, never an error on a page that did not ask.
 * It cannot be dismissed: the intake does not come back by hiding the news.
 * The owner gets the one link; everyone else is told whom to ask; while the
 * role is unknown neither is said. The billing pages say the same themselves,
 * so the banner stays off them: one message, not three.
 */

interface BannerProps {
  readonly model: BillingBannerModel;
  readonly organizationId: string;
  readonly role: OrganizationRole | null;
}

function Banner({ model, organizationId, role }: BannerProps) {
  return <div role={model.isUrgent ? "alert" : "status"} className="mb-4 flex flex-col gap-2 rounded-control border border-danger bg-danger-subtle px-4 py-3 text-sm">
    <p className="font-semibold">{model.title}</p>
    <p>{model.facts}</p>
    {role === "owner" ? <>
      <p>{model.ownerStep}</p>
      <Link href={planHref(organizationId)} className={`${primaryButtonClass} self-start`}>{model.actionLabel}</Link>
    </> : null}
    {role !== null && role !== "owner" ? <p>{model.memberStep}</p> : null}
  </div>;
}

/** An organization without a project ingests nothing: «no trial, no subscription» is not news to it. */
function BannerOfOrganizationWithProject(props: BannerProps) {
  const projects = useProjects(props.organizationId).data?.items;
  if (projects === undefined || projects.length === 0) return null;
  return <Banner {...props} />;
}

export function BillingStateBanner({ organizationId }: { readonly organizationId: string }) {
  const pathname = usePathname() ?? "";
  const isBillingPage = pathname === billingHref(organizationId) || pathname.startsWith(`${billingHref(organizationId)}/`);
  const organization = useSession().data?.organizations.find((item) => item.id === organizationId);
  // The API answers 409 to every read of an organization in deletion or on registry hold: nothing to ask there.
  const canRead = organization !== undefined && (organization.deletion ?? null) === null && (organization.registry_hold ?? null) === null;
  const usage = useUsage(organizationId, { enabled: canRead && !isBillingPage }).data;
  // The same answer the billing screens use for the owner-only parts.
  const role = useOrganizationRole(organizationId);
  const model = usage === undefined || !canRead || isBillingPage ? null : billingBannerOf(usage);
  if (model === null) return null;
  const props = { model, organizationId, role };
  return model.needsProject ? <BannerOfOrganizationWithProject {...props} /> : <Banner {...props} />;
}
