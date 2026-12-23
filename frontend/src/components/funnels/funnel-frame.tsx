"use client";

import Link from "next/link";
import type { ReactNode, RefObject } from "react";

import { linkButtonClass } from "@/components/controls";
import { LifecycleGate } from "@/components/reports/lifecycle-gate";
import { PeriodPicker } from "@/components/reports/period-picker";
import { ContextBar } from "@/components/shell/context-bar";
import { ErrorBlock } from "@/components/states";
import { useProjects } from "@/lib/queries";
import type { ProjectScope } from "@/lib/query/keys";
import type { RangeEstimateParams } from "@/lib/reports/report-queries";
import type { ReportState } from "@/lib/url/report-state";
import type { ReportStateChange } from "@/lib/url/use-report-state";

/**
 * What the three funnel screens share (4-02 S7): the project's lifecycle gate,
 * the context bar with the report period, the project's name over the heading,
 * a way back to the list, and the project's own failures. The body renders
 * once the project is known to exist in the organization.
 */

export interface FunnelFrameProps {
  readonly organizationId: string;
  readonly projectId: string;
  readonly state: ReportState;
  readonly update: (next: ReportState, change?: ReportStateChange) => void;
  /** The estimates the period picker asks before applying a period; none — the bar's own period list. */
  readonly estimates?: (state: ReportState, timezone: string) => readonly RangeEstimateParams[];
  readonly heading: ReactNode;
  readonly headingRef: RefObject<HTMLHeadingElement | null>;
  /** «Все воронки» above the heading, with the same report context; null on the list itself. */
  readonly backHref: string | null;
  readonly children: (context: { readonly scope: ProjectScope; readonly timezone: string | null }) => ReactNode;
}

export function FunnelFrame({ organizationId, projectId, state, update, estimates, heading, headingRef, backHref, children }: FunnelFrameProps) {
  const projects = useProjects(organizationId);
  const project = projects.data?.items.find((item) => item.id === projectId);
  const timezone = project?.timezone ?? null;
  const isProjectMissing = projects.isSuccess && project === undefined;
  const scope: ProjectScope = { organizationId, projectId, environment: state.environment };
  const periodControl = estimates === undefined ? undefined : <PeriodPicker scope={scope} timezone={timezone} state={state} onChange={update} estimates={estimates} />;

  return <div className="flex min-w-0 flex-col gap-5">
    <LifecycleGate organizationId={organizationId} projectId={projectId}>
      {/* A funnel's report has no comparison; the list and the editor do not read the period (it only travels on to the report), so only the report asks for it. */}
      <ContextBar organizationId={organizationId} projectId={projectId} timezone={timezone} state={state} onChange={update} periodControl={periodControl} hasCompare={false} hasPeriod={estimates !== undefined} />
      <div className="flex min-w-0 flex-col gap-1">
        {backHref === null ? null : <Link href={backHref} className={linkButtonClass}>Все воронки</Link>}
        <p className="break-words text-xs text-text-secondary">{project?.name}</p>
        <h1 ref={headingRef} tabIndex={-1} className="break-words text-2xl font-semibold [overflow-wrap:anywhere]">{heading}</h1>
      </div>
      {projects.isError ? <ErrorBlock error={projects.error} onRetry={() => void projects.refetch()} /> : null}
      {isProjectMissing ? <p role="alert" className="report-panel text-danger">Проект не найден в этой организации.</p> : null}
      {projects.isError || isProjectMissing ? null : children({ scope, timezone })}
    </LifecycleGate>
  </div>;
}
