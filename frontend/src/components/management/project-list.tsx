"use client";

import { useQuery } from "@tanstack/react-query";
import { useState } from "react";

import { DeletionPanel } from "@/components/deletion/deletion-panel";
import { RequestDeletionDialog } from "@/components/deletion/request-deletion-dialog";
import { formText, useOrganizations } from "@/components/management/organization-queries";
import { ProjectTimezone } from "@/components/management/project-timezone";
import { ProjectRenameForm } from "@/components/management/project-rename";
import { ActionFeedback, destructiveButtonClass, Dialog, Field, formClass, linkButtonClass, panelClass, primaryButtonClass, QueryState } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { useProjects } from "@/lib/queries";
import { refreshAfterWrite } from "@/lib/query/refresh-after-write";
import { useServices } from "@/lib/services";
import { projectSettingsQueryOptions } from "@/lib/settings/settings-queries";

/** The connection screen of a project: where a new project goes next (4-03 S6). */
export const integrationHref = (organizationId: string, projectId: string): string => `/o/${organizationId}/p/${projectId}/integration`;

type CreatedProject = Pick<components["schemas"]["Project"], "id" | "name">;

export function ProjectManagement({ organizationId }: { readonly organizationId: string }) {
  const { api, queryClient } = useServices();
  const [created, setCreated] = useState<CreatedProject | null>(null);
  const organizations = useOrganizations();
  const role = organizations.data?.items.find((item) => item.id === organizationId)?.role;
  const canManage = role === "owner" || role === "admin";
  const projects = useProjects(organizationId);
  const action = useAction();
  const refresh = async () => { await refreshAfterWrite(queryClient, { queryKey: ["org", organizationId] }); };
  return <div className="space-y-6"><div><h1 className="text-2xl font-semibold">Управление проектами</h1><p className="mt-2 text-text-secondary">Проекты, среды и ключи для приёма событий.</p></div>
    <QueryState query={organizations}>{canManage && <form className={formClass} onSubmit={(event) => {
      event.preventDefault(); const data = new FormData(event.currentTarget); const form = event.currentTarget;
      const name = formText(data, "name"); const timezone = formText(data, "timezone"); const domain = formText(data, "domain").trim();
      setCreated(null);
      void action.run(async () => {
        const project = unwrap(await api.POST("/v1/orgs/{org_id}/projects", { params: { path: { org_id: organizationId } }, body: { name, timezone, ...(domain === "" ? {} : { domains: [domain] }) } }));
        form.reset(); setCreated({ id: project.id, name: project.name }); await refresh();
      });
    }}><h2 className="text-lg font-semibold">Новый проект</h2><Field label="Название проекта" name="name" autoComplete="off" required maxLength={100} error={action.fieldError("name")} /><ProjectTimezone error={action.fieldError("timezone")} /><p className="text-sm text-text-secondary">Часовой пояс определён по вашему браузеру. Выберите другой из подсказок или введите название IANA, например Europe/Kyiv. Первый проект запускает доступный пробный период организации.</p>
      <Field label="Домен сайта (необязательно)" name="domain" autoComplete="off" inputMode="url" spellCheck={false} maxLength={253} placeholder="example.com" error={action.fieldError("domains")} />
      <p className="text-sm text-text-secondary">Только имя сайта, без https:// и пути. С доменом проверку подключения можно открыть прямо на сайте; добавить домены можно и позже, в настройках проекта.</p>
      <ActionFeedback action={action} operation="createProject" />
      {created && <p role="status" className="text-sm">Проект «{created.name}» создан. <a className={linkButtonClass} href={integrationHref(organizationId, created.id)}>Подключить сайт</a></p>}<button className={primaryButtonClass} disabled={action.pending || action.remaining > 0}>Создать проект</button></form>}</QueryState>
    <QueryState query={projects} empty={canManage ? "Проектов пока нет. Создайте первый проект выше." : "Проектов пока нет. Попросите владельца или администратора создать проект."} isEmpty={projects.data?.items.length === 0}>
      <ul className="space-y-3">{projects.data?.items.map((project) => <ProjectRow key={project.id} organizationId={organizationId} project={project} canManage={canManage} onChange={refresh} />)}</ul>
    </QueryState>
  </div>;
}

const NAME_CLASS = "max-w-full min-w-0 [overflow-wrap:anywhere]";
/** Rename and delete sit in a row of small actions: the delete is quiet until it is chosen, the dialog asks for the rest. */
const quietDestructiveClass = "inline-flex min-h-11 items-center rounded-control px-2 text-sm text-danger underline underline-offset-4 hover:bg-danger-subtle";
const rowActionClass = "inline-flex min-h-11 items-center rounded-control border border-control-border bg-surface px-3 text-sm hover:bg-surface-raised";

export function ProjectRow({ organizationId, project, canManage, onChange, currentPage = false }: { readonly currentPage?: boolean; readonly organizationId: string; readonly project: components["schemas"]["Project"]; readonly canManage: boolean; readonly onChange: () => Promise<void> }) {
  const [confirming, setConfirming] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const active = project.lifecycle_state === "active" && project.registry_hold === null;
  const deletion = confirming && <RequestDeletionDialog target={{ type: "project", organizationId, projectId: project.id }} title={`Удалить проект «${project.name}»?`} onClose={() => setConfirming(false)} onRequested={onChange} />;
  if (currentPage) {
    // The project's own page: one project, so its form stays in the page.
    return <li className={panelClass}><div><h2 className={`text-lg font-semibold ${NAME_CLASS}`}>{project.name}</h2><p className="text-sm text-text-secondary">{project.timezone}</p></div>
      {active ? <>
        {canManage && <ProjectRenameForm organizationId={organizationId} project={project} onChange={onChange} />}
        {canManage && <button className={`${destructiveButtonClass} self-start`} onClick={() => setConfirming(true)}>Удалить проект</button>}
      </> : <InactiveProject organizationId={organizationId} project={project} />}
      {deletion}
    </li>;
  }
  return <li className="flex flex-col gap-3 rounded-card border border-border bg-surface px-4 py-3">
    <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-2">
      <div className="min-w-0"><h2 className={`text-base font-semibold ${NAME_CLASS}`}>{project.name}</h2><ProjectMeta organizationId={organizationId} project={project} withDomain={canManage && active} /></div>
      {active ? <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
        <a className={linkButtonClass} href={`/o/${organizationId}/p/${project.id}/settings`}>Настройки проекта</a>
        <a className={linkButtonClass} href={integrationHref(organizationId, project.id)}>Подключение</a>
        {canManage && <button type="button" className={rowActionClass} aria-label={`Переименовать проект «${project.name}»`} onClick={() => setRenaming(true)}>Переименовать</button>}
        {canManage && <button type="button" className={quietDestructiveClass} aria-label={`Удалить проект «${project.name}»`} onClick={() => setConfirming(true)}>Удалить</button>}
      </div> : null}
    </div>
    {active ? null : <InactiveProject organizationId={organizationId} project={project} />}
    {renaming && <Dialog title={`Переименовать проект «${project.name}»`} onClose={() => setRenaming(false)}>
      <ProjectRenameForm organizationId={organizationId} project={project} onChange={onChange} onCancel={() => setRenaming(false)} onDone={() => setRenaming(false)} />
    </Dialog>}
    {deletion}
  </li>;
}

/** «example.com и ещё 2» from the project's settings, or null while they load, fail or list no domain. */
export function domainsText(domains: readonly string[] | undefined): string | null {
  const [first, ...rest] = domains ?? [];
  if (first === undefined) return null;
  return rest.length === 0 ? first : `${first} и ещё ${rest.length}`;
}

/**
 * The line under a project's name: its domains, read with the settings screen's
 * own `getProjectSettings` (the list items carry none), then the time zone. Only
 * an owner or admin reads the settings; everyone else, and every row while the
 * settings load or fail, sees the time zone alone.
 */
function ProjectMeta({ organizationId, project, withDomain }: { readonly organizationId: string; readonly project: components["schemas"]["Project"]; readonly withDomain: boolean }) {
  const settings = useQuery({
    ...projectSettingsQueryOptions(useServices(), { organizationId, projectId: project.id }),
    enabled: withDomain,
    select: (versioned) => versioned.settings.domains,
  });
  const domains = withDomain ? domainsText(settings.data) : null;
  return <p className="text-sm text-text-secondary [overflow-wrap:anywhere]">{domains === null ? project.timezone : `${domains} · ${project.timezone}`}</p>;
}

function InactiveProject({ organizationId, project }: { readonly organizationId: string; readonly project: components["schemas"]["Project"] }) {
  return <>
    <p>{project.registry_hold ? "Доступ временно ограничен после восстановления системы." : "Проект удаляется."}</p>
    {project.registry_hold === null && project.lifecycle_state !== "active" ? <DeletionPanel target={{ type: "project", organizationId, projectId: project.id }} /> : null}
  </>;
}
