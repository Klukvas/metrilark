"use client";

import { onlineManager } from "@tanstack/react-query";
import { useRouter } from "next/navigation";
import { useRef, useState, type RefObject } from "react";

import { destructiveButtonClass, secondaryButtonClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { DeleteFunnelDialog, FunnelEditor } from "@/components/funnels/funnel-editor";
import { FunnelFrame } from "@/components/funnels/funnel-frame";
import { FunnelReport } from "@/components/funnels/funnel-report";
import { FilterChips } from "@/components/reports/filter-chips";
import { estimateBase, withPeriod } from "@/components/reports/period-picker";
import { ReportBlock } from "@/components/reports/report-block";
import { ReportMeta } from "@/components/reports/report-meta";
import { ScreenPeriod } from "@/components/reports/screen-period";
import { ErrorBlock } from "@/components/states";
import { ApiError } from "@/lib/api/errors";
import type { AllowedPeriod } from "@/lib/api/error-details";
import type { Funnel } from "@/lib/funnels/funnel-draft";
import { funnelListHref } from "@/lib/funnels/funnel-links";
import { useEventNames, useFunnel, useGoals } from "@/lib/goals/goal-queries";
import type { ProjectRef, ProjectScope } from "@/lib/query/keys";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import { useDimensions, useReport, type RangeEstimateParams } from "@/lib/reports/report-queries";
import type { Report } from "@/lib/reports/types";
import { useErrorOnScreen } from "@/lib/reports/use-error-on-screen";
import { canManage, useOrganizationRole } from "@/lib/session/project-role";
import type { FunnelId } from "@/lib/url/ids";
import { useReportRange } from "@/lib/reports/use-report-range";
import { PROJECT_DEFAULT_PERIOD, type ReportState } from "@/lib/url/report-state";
import { useReportState, type ReportStateChange } from "@/lib/url/use-report-state";

/**
 * One funnel (4-02 S7): its report for the header's period, environment and
 * filters — a funnel has no comparison — in the shared report states, and for
 * an owner or admin «Изменить» (the editor in place, R6) and «Удалить». An
 * unknown funnel is said so and asks for no report.
 */

interface ScreenProps {
  readonly organizationId: string;
  readonly projectId: string;
  readonly funnelId: FunnelId;
}

const LOADING = { kind: "metrics", label: "Загрузка воронки" } as const;

/** The funnel report takes neither a comparison nor a goal. */
const funnelEstimates = (state: ReportState, timezone: string): readonly RangeEstimateParams[] =>
  [{ ...estimateBase(state, timezone), compare: "none", goal: null, report: "funnel" }];

const isNotFound = (error: unknown): boolean => error instanceof ApiError && error.code === "not_found";

const FunnelGone = () => <p role="alert" className="report-panel text-sm">Воронка не найдена: возможно, её удалили.</p>;

export function FunnelScreen({ organizationId, projectId, funnelId }: ScreenProps) {
  const { state, update } = useReportState({ defaultPeriod: PROJECT_DEFAULT_PERIOD });
  const project: ProjectRef = { organizationId, projectId };
  const funnel = useFunnel(project, funnelId);
  const headingRef = useRef<HTMLHeadingElement>(null);
  const heading = funnel.data === undefined ? "Воронка" : <DataText value={funnel.data.name} />;
  return <FunnelFrame organizationId={organizationId} projectId={projectId} state={state} update={update} estimates={funnelEstimates}
    heading={heading} headingRef={headingRef} backHref={funnelListHref(project, state)}>
    {({ scope, timezone }) => {
      if (funnel.isError) {
        return isNotFound(funnel.error)
          ? <FunnelGone />
          : <ErrorBlock error={funnel.error} onRetry={() => void funnel.refetch()} />;
      }
      if (funnel.data === undefined) return <p role="status" className="report-panel text-sm text-text-secondary">Загрузка воронки…</p>;
      return <FunnelBody funnel={funnel.data} funnelId={funnelId} scope={scope} timezone={timezone} state={state} update={update} headingRef={headingRef} />;
    }}
  </FunnelFrame>;
}

interface BodyProps {
  readonly funnel: Funnel;
  readonly funnelId: FunnelId;
  readonly scope: ProjectScope;
  readonly timezone: string | null;
  readonly state: ReportState;
  readonly update: (next: ReportState, change?: ReportStateChange) => void;
  readonly headingRef: RefObject<HTMLHeadingElement | null>;
}

function FunnelBody({ funnel, funnelId, scope, timezone, state, update, headingRef }: BodyProps) {
  const router = useRouter();
  const project: ProjectRef = { organizationId: scope.organizationId, projectId: scope.projectId };
  const isManager = canManage(useOrganizationRole(scope.organizationId));
  const dimensions = useDimensions(scope);
  const [mode, setMode] = useState<"report" | "edit" | "delete">("report");
  const range = useReportRange(state.period, timezone);
  const query = useReport(scope, { operation: "funnel", params: { range, timezone, filters: state.filters, funnelId } });
  const shown = useErrorOnScreen(query);
  const failure = shown === null ? null : classifyReportFailure(shown.error, { receivedAt: shown.errorUpdatedAt, isOnline: onlineManager.isOnline() });
  // The frame has already found the project, so a 404 of the report is the funnel's, deleted meanwhile.
  const isFunnelGone = shown !== null && isNotFound(shown.error);
  const showPeriod = (period: AllowedPeriod) => {
    update(withPeriod(state, { kind: "custom", from: period.from, to: period.to }));
    headingRef.current?.focus();
  };
  const closeEditor = () => {
    setMode("report");
    headingRef.current?.focus();
  };
  const render = (report: Report) => (report.data.funnel === undefined ? null : <FunnelReport result={report.data.funnel} />);

  return <>
    {isManager && mode !== "edit" ? <div className="flex flex-wrap gap-2">
      <button type="button" className={secondaryButtonClass} onClick={() => setMode("edit")}>Изменить</button>
      <button type="button" className={destructiveButtonClass} onClick={() => setMode("delete")}>Удалить</button>
    </div> : null}
    {mode === "edit" ? <FunnelEditing project={project} funnel={funnel} funnelId={funnelId} onDone={closeEditor} /> : null}
    <FilterChips filters={state.filters} dimensions={dimensions} onChange={(filters) => update({ ...state, filters })}
      refusedFilterIndex={failure?.kind === "filter_not_allowed" ? failure.filterIndex : null} />
    <ScreenPeriod onShowPeriod={showPeriod}>
      <section className="report-panel" aria-labelledby="funnel-report-title">
        <h2 id="funnel-report-title" className="report-heading">Отчёт воронки</h2>
        {isFunnelGone ? <FunnelGone /> : <ReportBlock query={query} loading={LOADING} render={render} meta={renderMeta} isEmpty={() => false}
          filters={state.filters} onResetFilters={() => update({ ...state, filters: [] })} onShowPeriod={showPeriod} />}
      </section>
    </ScreenPeriod>
    {mode === "delete"
      ? <DeleteFunnelDialog project={project} funnel={funnel} funnelId={funnelId} onClose={() => setMode("report")} onDeleted={() => router.push(funnelListHref(project, state))} />
      : null}
  </>;
}

/** The editor in place: the goals and event names it offers load only when it opens. */
function FunnelEditing({ project, funnel, funnelId, onDone }: { readonly project: ProjectRef; readonly funnel: Funnel; readonly funnelId: FunnelId; readonly onDone: () => void }) {
  const goals = useGoals(project);
  const eventNames = useEventNames(project);
  return <FunnelEditor project={project} target={{ funnel, funnelId }} goals={goals.data?.items ?? []} eventNames={eventNames.data?.items ?? []}
    onSaved={onDone} onCancel={onDone} />;
}

/** The period the answer was built for, whether it is closed, and how far it is processed — as on the overview. */
const renderMeta = (report: Report) => <ReportMeta report={report} />;
