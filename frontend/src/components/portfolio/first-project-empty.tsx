"use client";

import { primaryButtonClass } from "@/components/controls";
import { canManage, useOrganizationRole, type OrganizationRole } from "@/lib/session/project-role";

/**
 * What a new organization sees on «Проекты»: what a project is and the one
 * next step. Creating a project is a form on the project management page, so
 * the action leads there. Only an owner or an admin may create (the server
 * checks it too); the others are told whom to ask. While the role is unknown
 * no action is promised.
 */

export const FIRST_PROJECT_TITLE = "Создайте первый проект";
export const NO_PROJECTS_TITLE = "Проектов пока нет";
export const FIRST_PROJECT_TEXT = "Проект — это один сайт или приложение, события которого вы хотите измерять. После создания вы получите ключ и инструкцию по подключению.";
export const CREATE_PROJECT_LABEL = "Создать проект";
export const ASK_TO_CREATE_PROJECT_TEXT = "Создать проект могут владелец и администратор организации. Попросите кого‑то из них.";

export const manageProjectsHref = (organizationId: string): string => `/o/${organizationId}/manage-projects`;

export function FirstProjectEmpty({ organizationId, role }: { readonly organizationId: string; readonly role: OrganizationRole | null }) {
  const cannotCreate = role !== null && !canManage(role);
  return <section aria-labelledby="first-project-title" className="report-panel flex flex-col gap-3">
    <h2 id="first-project-title" className="text-lg font-semibold">{cannotCreate ? NO_PROJECTS_TITLE : FIRST_PROJECT_TITLE}</h2>
    <p className="text-sm">{FIRST_PROJECT_TEXT}</p>
    {canManage(role) ? <a href={manageProjectsHref(organizationId)} className={`${primaryButtonClass} self-start`}>{CREATE_PROJECT_LABEL}</a> : null}
    {cannotCreate ? <p className="text-sm text-text-secondary">{ASK_TO_CREATE_PROJECT_TEXT}</p> : null}
  </section>;
}

/** The role comes from the organization list the project screens already read (the same answer as «Управление проектами»). */
export function FirstProjectForMember({ organizationId }: { readonly organizationId: string }) {
  const role = useOrganizationRole(organizationId);
  return <FirstProjectEmpty organizationId={organizationId} role={role} />;
}
