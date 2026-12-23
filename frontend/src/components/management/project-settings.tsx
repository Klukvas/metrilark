"use client";

import { EnvironmentManagement } from "@/components/management/environment-view";
import { KeyManagement } from "@/components/management/key-view";
import { ProjectConfig } from "@/components/management/project-config";
import { useOrganizations } from "@/components/management/organization-queries";
import { ProjectRow } from "@/components/management/project-list";
import { QueryState } from "@/components/management/ui";
import { SettingsTabs } from "@/components/settings/settings-tabs";
import { useProjects } from "@/lib/queries";
import { useServices } from "@/lib/services";

export function ProjectSettings({ organizationId, projectId }: { readonly organizationId: string; readonly projectId: string }) {
  const { queryClient } = useServices();
  const organizations = useOrganizations();
  const role = organizations.data?.items.find((item) => item.id === organizationId)?.role;
  const canManage = role === "admin" || role === "owner";
  const projects = useProjects(organizationId);
  const project = projects.data?.items.find((item) => item.id === projectId);
  const refresh = async () => { await queryClient.invalidateQueries({ queryKey: ["org", organizationId] }); };
  return <div className="space-y-6"><h1 className="text-2xl font-semibold">Настройки проекта</h1>
    <SettingsTabs organizationId={organizationId} projectId={projectId} />
    <QueryState query={projects}>{project ? <>
      <ul><ProjectRow organizationId={organizationId} project={project} canManage={canManage} currentPage onChange={refresh} /></ul>
      {project.lifecycle_state === "active" && project.registry_hold === null && <><ProjectConfig organizationId={organizationId} projectId={projectId} canManage={canManage} /><EnvironmentManagement organizationId={organizationId} projectId={projectId} canManage={canManage} /><KeyManagement organizationId={organizationId} projectId={projectId} canManage={canManage} /></>}
    </> : <p role="alert">Проект не найден в этой организации.</p>}</QueryState>
  </div>;
}
