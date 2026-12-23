"use client";

import { onlineManager } from "@tanstack/react-query";
import { useMemo, useRef, useState, type RefObject } from "react";

import { CreateGoalDialog, DeleteGoalDialog, RenameGoalDialog } from "@/components/goals/goal-form";
import { GoalList } from "@/components/goals/goal-list";
import { GoalsReport } from "@/components/goals/goals-report";
import { FilterChips } from "@/components/reports/filter-chips";
import { LifecycleGate } from "@/components/reports/lifecycle-gate";
import { estimateBase, PeriodPicker, withPeriod } from "@/components/reports/period-picker";
import { ReportBlock } from "@/components/reports/report-block";
import { ReportMeta } from "@/components/reports/report-meta";
import { ScreenPeriod } from "@/components/reports/screen-period";
import { ContextBar } from "@/components/shell/context-bar";
import { ErrorBlock } from "@/components/states";
import type { AllowedPeriod } from "@/lib/api/error-details";
import type { components } from "@/lib/api/schema.gen";
import { useEventNames, useGoals } from "@/lib/goals/goal-queries";
import { useProjects } from "@/lib/queries";
import type { ProjectRef, ProjectScope } from "@/lib/query/keys";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import { useDimensions, useReport, type RangeEstimateParams } from "@/lib/reports/report-queries";
import type { Report } from "@/lib/reports/types";
import { useErrorOnScreen } from "@/lib/reports/use-error-on-screen";
import { canManage, useOrganizationRole } from "@/lib/session/project-role";
import type { GoalId } from "@/lib/url/ids";
import { useReportRange } from "@/lib/reports/use-report-range";
import { DEFAULT_REPORT_STATE, GOAL_METRICS, PROJECT_DEFAULT_PERIOD, type ReportState } from "@/lib/url/report-state";
import { useReportState, type ReportStateChange } from "@/lib/url/use-report-state";

/**
 * «Цели» of a project (4-02 S6): the goals report for the header's period,
 * environment, comparison and filters in the shared report states, and the
 * project's goals with create, rename, delete and the primary goal for an
 * owner or admin. The report and the list fail on their own.
 */

type Goal = components["schemas"]["Goal"];
type DialogState =
  | { readonly kind: "create" }
  | { readonly kind: "rename" | "delete"; readonly goal: Goal; readonly goalId: GoalId };

const LOADING = { kind: "portfolio", label: "Загрузка целей" } as const;

interface ScreenProps {
  readonly organizationId: string;
  readonly projectId: string;
}

const goalsEstimates = (state: ReportState, timezone: string): readonly RangeEstimateParams[] => [{ ...estimateBase(state, timezone), report: "goals" }];

export function GoalsScreen({ organizationId, projectId }: ScreenProps) {
  const { state, update } = useReportState({ defaultPeriod: PROJECT_DEFAULT_PERIOD });
  const projects = useProjects(organizationId);
  const project = projects.data?.items.find((item) => item.id === projectId);
  const timezone = project?.timezone ?? null;
  const isProjectMissing = projects.isSuccess && project === undefined;
  const scope: ProjectScope = { organizationId, projectId, environment: state.environment };
  const headingRef = useRef<HTMLHeadingElement>(null);

  return <div className="flex min-w-0 flex-col gap-5">
    <LifecycleGate organizationId={organizationId} projectId={projectId}>
      <ContextBar organizationId={organizationId} projectId={projectId} timezone={timezone} state={state} onChange={update}
        periodControl={<PeriodPicker scope={scope} timezone={timezone} state={state} onChange={update} estimates={goalsEstimates} />} />
      <div className="flex flex-col gap-1">
        <p className="break-words text-xs text-text-secondary">{project?.name}</p>
        <h1 ref={headingRef} tabIndex={-1} className="text-2xl font-semibold">Цели</h1>
      </div>
      {projects.isError ? <ErrorBlock error={projects.error} onRetry={() => void projects.refetch()} /> : null}
      {isProjectMissing ? <p role="alert" className="report-panel text-danger">Проект не найден в этой организации.</p> : null}
      {projects.isError || isProjectMissing ? null
        : <GoalsBody scope={scope} timezone={timezone} primaryGoalId={project?.primary_goal_id ?? null} state={state} update={update} headingRef={headingRef} />}
    </LifecycleGate>
  </div>;
}

interface BodyProps {
  readonly scope: ProjectScope;
  readonly timezone: string | null;
  readonly primaryGoalId: string | null;
  readonly state: ReportState;
  readonly update: (next: ReportState, change?: ReportStateChange) => void;
  readonly headingRef: RefObject<HTMLHeadingElement | null>;
}

/** The URL keeps no goal that is gone, nor a metric that needs one (R10). */
const withoutGoal = (state: ReportState): ReportState =>
  ({ ...state, goal: null, metric: GOAL_METRICS.has(state.metric) ? DEFAULT_REPORT_STATE.metric : state.metric });

function GoalsBody({ scope, timezone, primaryGoalId, state, update, headingRef }: BodyProps) {
  const project: ProjectRef = useMemo(() => ({ organizationId: scope.organizationId, projectId: scope.projectId }), [scope.organizationId, scope.projectId]);
  const isManager = canManage(useOrganizationRole(scope.organizationId));
  const dimensions = useDimensions(scope);
  const goals = useGoals(project);
  const eventNames = useEventNames(project);
  const [dialog, setDialog] = useState<DialogState | null>(null);
  const range = useReportRange(state.period, timezone);
  const query = useReport(scope, { operation: "goals", params: { range, timezone, compare: state.compare, filters: state.filters } });
  const shown = useErrorOnScreen(query);
  const failure = shown === null ? null : classifyReportFailure(shown.error, { receivedAt: shown.errorUpdatedAt, isOnline: onlineManager.isOnline() });
  const goalsById = useMemo(() => new Map((goals.data?.items ?? []).map((goal) => [goal.id, goal])), [goals.data]);
  const openCreate = () => setDialog({ kind: "create" });
  const close = () => setDialog(null);
  const showPeriod = (period: AllowedPeriod) => {
    update(withPeriod(state, { kind: "custom", from: period.from, to: period.to }));
    headingRef.current?.focus();
  };
  const onDeleted = (goalId: GoalId) => { if (state.goal === goalId) update(withoutGoal(state), { history: "replace" }); };

  const render = (report: Report) => {
    const result = report.data.goals;
    return result === undefined ? null
      : <GoalsReport result={result} goals={goalsById} compare={state.compare === "previous_period"} onCreate={isManager ? openCreate : null} />;
  };

  return <>
    <FilterChips filters={state.filters} dimensions={dimensions} onChange={(filters) => update({ ...state, filters })}
      refusedFilterIndex={failure?.kind === "filter_not_allowed" ? failure.filterIndex : null} />
    <ScreenPeriod onShowPeriod={showPeriod}>
      <section className="report-panel" aria-labelledby="goals-report-title">
        <h2 id="goals-report-title" className="report-heading">Отчёт по целям</h2>
        <ReportBlock query={query} loading={LOADING} render={render} meta={renderMeta} isEmpty={() => false}
          filters={state.filters} onResetFilters={() => update({ ...state, filters: [] })} onShowPeriod={showPeriod} />
      </section>
    </ScreenPeriod>
    <GoalList project={project} goals={goals} primaryGoalId={primaryGoalId} canManage={isManager} onCreate={openCreate}
      onRename={(goal, goalId) => setDialog({ kind: "rename", goal, goalId })} onDelete={(goal, goalId) => setDialog({ kind: "delete", goal, goalId })} />
    {dialog?.kind === "create" ? <CreateGoalDialog project={project} eventNames={eventNames.data?.items ?? []} onClose={close} /> : null}
    {dialog?.kind === "rename" ? <RenameGoalDialog project={project} goal={dialog.goal} goalId={dialog.goalId} onClose={close} /> : null}
    {dialog?.kind === "delete"
      ? <DeleteGoalDialog project={project} goal={dialog.goal} goalId={dialog.goalId} isPrimary={dialog.goal.id === primaryGoalId} onClose={close} onDeleted={() => onDeleted(dialog.goalId)} />
      : null}
  </>;
}

/** The period the answer was built for, whether it is closed, and how far it is processed — as on the overview. */
const renderMeta = (report: Report) => <ReportMeta report={report} />;
