import type { Metadata } from "next";

import { OrganizationDeletionGate } from "@/components/deletion/organization-deletion-gate";
import { ProjectManagement } from "@/components/management/project-list";

export const metadata: Metadata = { title: "Управление проектами" };
export default async function ProjectManagementPage({ params }: { readonly params: Promise<{ org: string }> }) {
  const { org } = await params;
  return <OrganizationDeletionGate organizationId={org} title="Управление проектами" loadingLabel="Загрузка проектов"><ProjectManagement organizationId={org} /></OrganizationDeletionGate>;
}
