import type { Metadata } from "next";

import { OrganizationProjects } from "@/components/deletion/organization-projects";

export const metadata: Metadata = { title: "Проекты" };

export default async function ProjectsPage({ params }: { readonly params: Promise<{ org: string }> }) {
  // The organization id is validated by the parent layout before this renders.
  const { org } = await params;
  return <OrganizationProjects organizationId={org} />;
}
