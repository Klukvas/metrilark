import type { Metadata } from "next";

import { OrganizationDeletionGate } from "@/components/deletion/organization-deletion-gate";
import { ReadTokenView } from "@/components/read-tokens/read-token-view";

export const metadata: Metadata = { title: "Ключи чтения" };
export default async function ReadTokensPage({ params }: { readonly params: Promise<{ org: string }> }) {
  const { org } = await params;
  return <OrganizationDeletionGate organizationId={org} title="Ключи чтения" loadingLabel="Загрузка ключей чтения"><ReadTokenView organizationId={org} /></OrganizationDeletionGate>;
}
