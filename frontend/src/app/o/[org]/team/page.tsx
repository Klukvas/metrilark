import type { Metadata } from "next";

import { OrganizationDeletionGate } from "@/components/deletion/organization-deletion-gate";
import { TeamView } from "@/components/management/team-view";

export const metadata: Metadata = { title: "Команда" };
export default async function TeamPage({ params }: { readonly params: Promise<{ org: string }> }) {
  const { org } = await params;
  return <OrganizationDeletionGate organizationId={org} title="Команда" loadingLabel="Загрузка команды"><TeamView organizationId={org} /></OrganizationDeletionGate>;
}
