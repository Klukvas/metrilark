"use client";

import { useParams } from "next/navigation";

import { SidebarNav } from "@/components/shell/sidebar-nav";
import { useProjects } from "@/lib/queries";
import { parseProjectId } from "@/lib/url/ids";

/**
 * The sidebar with the organization's project list as evidence (the same list
 * `ProjectGate` reads): on a «Проект не найден» page the «Текущий проект»
 * section is gone instead of pointing «Обзор» at a project that does not exist.
 * A pending or failed list judges nothing.
 */
export function ProjectAwareSidebar({ organizationId }: { readonly organizationId: string }) {
  const params = useParams<{ project?: string }>();
  const projectId = params.project === undefined ? null : parseProjectId(params.project);
  const projects = useProjects(organizationId);
  const isProjectMissing = projectId !== null && projects.isSuccess && !projects.data.items.some((project) => project.id === projectId);
  return <SidebarNav organizationId={organizationId} isProjectMissing={isProjectMissing} />;
}
