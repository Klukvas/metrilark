import type { Metadata } from "next";

import { AUDIT_TITLE } from "@/lib/settings/settings-routes";

import { AuditScreen } from "./audit-screen";

export const metadata: Metadata = { title: AUDIT_TITLE };

export default async function AuditPage({ params }: { readonly params: Promise<{ org: string }> }) {
  const { org } = await params;
  return <AuditScreen organizationId={org} />;
}
