import type { Metadata } from "next";

import { PlanScreen } from "@/components/billing/plan-screen";
import { OrganizationDeletionGate } from "@/components/deletion/organization-deletion-gate";
import { PLAN_TITLE } from "@/lib/billing/billing-routes";
import { configuredProviderOrigins } from "@/lib/billing/provider-origins";
import { parseCheckoutId } from "@/lib/url/ids";

export const metadata: Metadata = { title: PLAN_TITLE };

export default async function PlanPage({ params, searchParams }: {
  readonly params: Promise<{ org: string }>;
  readonly searchParams: Promise<Readonly<Record<string, string | readonly string[] | undefined>>>;
}) {
  const { org } = await params;
  const { checkout } = await searchParams;
  // Read per request on the server (4-05 R2); METRILARK_MOCK_API is the build-time constant of next.config.ts.
  const origins = configuredProviderOrigins({ METRILARK_BILLING_PROVIDER_ORIGINS: process.env.METRILARK_BILLING_PROVIDER_ORIGINS, METRILARK_MOCK_API: process.env.METRILARK_MOCK_API });
  // A malformed `?checkout=` names no checkout: the screen shows the subscription as is.
  const checkoutId = typeof checkout === "string" ? parseCheckoutId(checkout) : null;
  return <OrganizationDeletionGate organizationId={org} title={PLAN_TITLE} loadingLabel="Загрузка тарифа"><PlanScreen organizationId={org} origins={origins} checkoutId={checkoutId} /></OrganizationDeletionGate>;
}
