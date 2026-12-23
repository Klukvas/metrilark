import { notFound } from "next/navigation";
import type { ReactNode } from "react";

import { ProjectGate } from "@/components/shell/project-gate";
import { parseOrganizationId, parseProjectId } from "@/lib/url/ids";

export default async function ProjectLayout({
  children,
  params,
}: {
  readonly children: ReactNode;
  readonly params: Promise<{ org: string; project: string }>;
}) {
  const { org, project } = await params;
  const organizationId = parseOrganizationId(org);
  const projectId = parseProjectId(project);
  if (organizationId === null || projectId === null) {
    notFound();
  }
  return <ProjectGate organizationId={organizationId} projectId={projectId}>{children}</ProjectGate>;
}
