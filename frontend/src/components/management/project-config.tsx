"use client";

import { useId, useState, type FormEvent } from "react";

import { ProjectDomains } from "@/components/management/project-domains";
import { useBrowserTimezones } from "@/components/management/project-timezone";
import { ActionFeedback, Field, panelClass, primaryButtonClass, QueryState } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { useProjects } from "@/lib/queries";
import { formatDate } from "@/lib/time/format";
import { queryKeys, type ProjectRef } from "@/lib/query/keys";
import { useServices } from "@/lib/services";

/**
 * Stage-2 settings of a project (4-02 S8): its domains and its timezone, on
 * the project settings screen above the environments block that keeps the
 * hostname filter switch (S10). The timezone goes
 * through `updateProject` without `If-Match` (R11): it takes effect at the next
 * midnight of the current timezone, which `timezone_change` shows until then.
 */

type Project = components["schemas"]["Project"];

export interface ProjectConfigProps {
  readonly organizationId: string;
  readonly projectId: string;
  readonly canManage: boolean;
}

/** «12 нояб. 2026» — the day the change starts, as the current timezone counts it. */
function midnightDate(effectiveAt: string, timezone: string): string {
  const text = formatDate(effectiveAt, timezone);
  if (text !== "—") return text;
  // A zone this browser does not know: the instant itself is still right, and ISO writes it in UTC.
  const instant = new Date(effectiveAt);
  return Number.isNaN(instant.getTime()) ? text : instant.toISOString();
}

const isRestoring = (error: unknown): boolean => error instanceof ApiError && error.code === "reports_restoring";

/** What the last change did: the current timezone chosen during a scheduled change cancels it. */
type Outcome = { readonly kind: "scheduled" } | { readonly kind: "cancelled"; readonly timezone: string };

const outcomeOf = (updated: Project): Outcome => (updated.timezone_change === null || updated.timezone_change === undefined
  ? { kind: "cancelled", timezone: updated.timezone }
  : { kind: "scheduled" });

const OutcomeStatus = ({ outcome }: { readonly outcome: Outcome }) => <p role="status" className="text-sm">
  {outcome.kind === "scheduled" ? "Смена часового пояса запланирована." : `Смена часового пояса отменена: остаётся ${outcome.timezone}.`}
</p>;

function ScheduledChange({ project }: { readonly project: Project }) {
  const change = project.timezone_change;
  if (change === null || change === undefined) return null;
  return <p className="text-sm">{change.timezone} вступит в силу в полночь {midnightDate(change.effective_at, project.timezone)} по {project.timezone}.</p>;
}

function TimezoneForm({ project }: { readonly project: Project }) {
  const services = useServices();
  const action = useAction();
  const listId = useId();
  const { suggestions } = useBrowserTimezones();
  const [value, setValue] = useState("");
  const [error, setError] = useState<string | undefined>(undefined);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const target = project.timezone_change?.timezone ?? project.timezone;

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const timezone = value.trim();
    const refused = timezone === "" ? "Заполните поле." : timezone === target ? "Это уже часовой пояс проекта." : undefined;
    setError(refused);
    setOutcome(null);
    if (refused !== undefined) return;
    void action.run(async () => {
      const updated = unwrap(await services.api.PATCH("/v1/orgs/{org_id}/projects/{project_id}", {
        params: { path: { org_id: project.organization_id, project_id: project.id } }, body: { timezone },
      }));
      await services.queryClient.invalidateQueries({ queryKey: queryKeys.projects(project.organization_id) });
      setValue("");
      setOutcome(outcomeOf(updated));
    });
  };

  return <form noValidate className="flex flex-col gap-3" onSubmit={submit}>
    <Field label="Новый часовой пояс" value={value} list={listId} placeholder="Например, Europe/Kyiv" autoComplete="off" spellCheck={false}
      onChange={(event) => setValue(event.target.value)} error={error ?? action.fieldError("timezone")} />
    <datalist id={listId}>{suggestions.map((timezone) => <option key={timezone} value={timezone} />)}</datalist>
    <ActionFeedback action={action} operation="updateProject" />
    {isRestoring(action.error) ? <p className="text-sm text-text-secondary">Название и основная цель меняются как обычно.</p> : null}
    {outcome === null ? null : <OutcomeStatus outcome={outcome} />}
    <button type="submit" className={`${primaryButtonClass} self-start`} disabled={action.pending || action.remaining > 0}>Сменить часовой пояс</button>
  </form>;
}

function ProjectTimezoneSettings({ project, canManage }: { readonly project: Project; readonly canManage: boolean }) {
  const titleId = useId();
  return <section aria-labelledby={titleId} className={panelClass}>
    <h2 id={titleId} className="text-xl font-semibold">Часовой пояс</h2>
    <p className="text-sm">Сейчас: {project.timezone}.</p>
    <ScheduledChange project={project} />
    <p className="text-sm text-text-secondary">Новый часовой пояс начинает действовать в ближайшую полночь по текущему. Прошедшие дни остаются в прежнем поясе.</p>
    {canManage ? <TimezoneForm project={project} /> : <p className="text-xs text-text-secondary">Домены и часовой пояс меняют владелец и администраторы.</p>}
  </section>;
}

export function ProjectConfig({ organizationId, projectId, canManage }: ProjectConfigProps) {
  const projects = useProjects(organizationId);
  const project = projects.data?.items.find((item) => item.id === projectId);
  const ref: ProjectRef = { organizationId, projectId };
  return <div className="flex flex-col gap-6">
    <ProjectDomains project={ref} canManage={canManage} />
    <QueryState query={projects}>
      {project === undefined ? <p role="alert">Проект не найден в этой организации.</p> : <ProjectTimezoneSettings project={project} canManage={canManage} />}
    </QueryState>
  </div>;
}
