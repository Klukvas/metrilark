"use client";

import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { useCallback, useMemo, type ReactNode } from "react";

import { HoldNotice, LifecycleGate } from "@/components/reports/lifecycle-gate";
import { SettingsTabs } from "@/components/settings/settings-tabs";
import { ContextBar } from "@/components/shell/context-bar";
import { ErrorBlock, LoadingBlock } from "@/components/states";
import type { components } from "@/lib/api/schema.gen";
import { useProjects, useSession } from "@/lib/queries";
import type { ProjectScope } from "@/lib/query/keys";
import type { DeletingEntity } from "@/lib/reports/report-failure";
import { parseReportState, PROJECT_DEFAULT_PERIOD, screenQuery, type ReportState } from "@/lib/url/report-state";

/**
 * The frame of a 4-13 project screen (S7): the context bar with the
 * environment, the project's name and the title, the settings tabs where
 * they belong, and the project's own states. A project or an organization on
 * registry hold shows the hold screen at once — no data, no word about
 * deletion — and a 409 of a block inside still closes the `LifecycleGate`.
 * The query is read as is and not rewritten: `?deletion=` (R7) must survive
 * a reload, and the report context the sidebar carries goes on with the user.
 */

type Project = components["schemas"]["Project"];

export interface ServiceScreenContext {
  readonly scope: ProjectScope;
  readonly project: Project;
  readonly state: ReportState;
}

interface ProjectServiceFrameProps {
  readonly organizationId: string;
  readonly projectId: string;
  readonly title: string;
  readonly hasTabs?: boolean;
  readonly children: (context: ServiceScreenContext) => ReactNode;
}

const SCREEN = { defaultPeriod: PROJECT_DEFAULT_PERIOD } as const;

function useServiceState(): { readonly state: ReportState; readonly update: (next: ReportState) => void } {
  const router = useRouter();
  const pathname = usePathname();
  const raw = useSearchParams().toString();
  const state = useMemo(() => parseReportState(new URLSearchParams(raw), SCREEN), [raw]);
  const update = useCallback((next: ReportState) => {
    const query = screenQuery(next, "", SCREEN).toString();
    router.push(query === "" ? pathname : `${pathname}?${query}`, { scroll: false });
  }, [router, pathname]);
  return { state, update };
}

/**
 * What is on registry hold: the organization's hold covers its projects.
 * `pending` until the session is read, so no screen asks for data of an
 * organization that turns out to be held.
 */
function useHeldEntity(organizationId: string, project: Project | undefined): DeletingEntity | null | "pending" {
  const session = useSession();
  if (session.isPending) return "pending";
  const organization = session.data?.organizations.find((item) => item.id === organizationId);
  if (organization?.registry_hold) return "organization";
  return project?.registry_hold ? "project" : null;
}

function ProjectBody({ project, context, children }: {
  readonly project: Project; readonly context: ServiceScreenContext; readonly children: ProjectServiceFrameProps["children"];
}) {
  if (project.lifecycle_state !== "active") return <p role="status" className="report-panel">Проект удаляется: этот раздел недоступен.</p>;
  return <>{children(context)}</>;
}

export function ProjectServiceFrame({ organizationId, projectId, title, hasTabs = false, children }: ProjectServiceFrameProps) {
  const { state, update } = useServiceState();
  const projects = useProjects(organizationId);
  const project = projects.data?.items.find((item) => item.id === projectId);
  const heldEntity = useHeldEntity(organizationId, project);
  const heading = <h1 className="text-2xl font-semibold">{title}</h1>;
  if (heldEntity === "pending") return <div className="flex min-w-0 flex-col gap-5">{heading}<LoadingBlock label="Загрузка проекта" /></div>;
  if (heldEntity !== null) return <div className="flex min-w-0 flex-col gap-5">{heading}<HoldNotice entity={heldEntity} /></div>;
  const scope: ProjectScope = { organizationId, projectId, environment: state.environment };
  const isProjectMissing = projects.isSuccess && project === undefined;
  return <div className="flex min-w-0 flex-col gap-5">
    <LifecycleGate organizationId={organizationId} projectId={projectId}>
      <ContextBar organizationId={organizationId} projectId={projectId} timezone={project?.timezone ?? null} state={state} onChange={update}
        hasPeriod={false} hasCompare={false} />
      <div><p className="mb-1 break-words text-xs text-text-secondary">{project?.name}</p>{heading}</div>
      {hasTabs ? <SettingsTabs organizationId={organizationId} projectId={projectId} /> : null}
      {projects.isError ? <ErrorBlock error={projects.error} onRetry={() => void projects.refetch()} /> : null}
      {isProjectMissing ? <p role="alert" className="report-panel text-danger">Проект не найден в этой организации.</p> : null}
      {projects.isPending ? <LoadingBlock label="Загрузка проекта" /> : null}
      {project === undefined ? null : <ProjectBody project={project} context={{ scope, project, state }}>{children}</ProjectBody>}
    </LifecycleGate>
  </div>;
}
