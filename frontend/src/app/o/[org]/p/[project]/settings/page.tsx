import type { Metadata } from "next";

import { ProjectSettings } from "@/components/management/project-settings";

export const metadata: Metadata = { title: "Настройки проекта" };
export default async function ProjectSettingsPage({ params }: { readonly params: Promise<{ org: string; project: string }> }) {
  const { org, project } = await params;
  return <ProjectSettings organizationId={org} projectId={project} />;
}
