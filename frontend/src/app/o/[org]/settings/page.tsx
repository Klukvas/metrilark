import type { Metadata } from "next";

import { OrganizationDeletionGate } from "@/components/deletion/organization-deletion-gate";
import { OrganizationSettingsDeleting } from "@/components/deletion/organization-settings-deleting";
import { OrganizationSettings } from "@/components/management/organization-settings";

export const metadata: Metadata = { title: "Настройки организации" };
export default async function OrganizationSettingsPage({ params }: { readonly params: Promise<{ org: string }> }) {
  const { org } = await params;
  return <OrganizationDeletionGate organizationId={org} title="Настройки организации" loadingLabel="Загрузка настроек" whenDeleting={<OrganizationSettingsDeleting organizationId={org} />}><OrganizationSettings organizationId={org} /></OrganizationDeletionGate>;
}
