import type { Metadata } from "next";

import { BillingScreen } from "@/components/billing/billing-screen";
import { OrganizationDeletionGate } from "@/components/deletion/organization-deletion-gate";
import { BILLING_TITLE } from "@/lib/billing/billing-routes";

export const metadata: Metadata = { title: BILLING_TITLE };

export default async function BillingPage({ params }: { readonly params: Promise<{ org: string }> }) {
  const { org } = await params;
  return <OrganizationDeletionGate organizationId={org} title={BILLING_TITLE} loadingLabel="Загрузка подписки"><BillingScreen organizationId={org} /></OrganizationDeletionGate>;
}
