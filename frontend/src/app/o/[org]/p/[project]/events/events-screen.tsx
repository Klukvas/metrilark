"use client";

import { onlineManager } from "@tanstack/react-query";
import { useCallback, useMemo, useRef, useState, type RefObject } from "react";

import { AllowedProperties } from "@/components/events/allowed-properties";
import { EventTable } from "@/components/events/event-table";
import { DETAIL_LIMIT, DETAIL_LIMIT_ALL, NothingFound, RowLimit } from "@/components/reports/detail-rows";
import { FilterChips } from "@/components/reports/filter-chips";
import { LifecycleGate } from "@/components/reports/lifecycle-gate";
import { estimateBase, PeriodPicker, withPeriod } from "@/components/reports/period-picker";
import { ReportBlock } from "@/components/reports/report-block";
import { ReportMeta } from "@/components/reports/report-meta";
import { ReportSearch, type SearchHistory } from "@/components/reports/report-search";
import { ScreenPeriod } from "@/components/reports/screen-period";
import { ContextBar } from "@/components/shell/context-bar";
import { ErrorBlock } from "@/components/states";
import type { AllowedPeriod } from "@/lib/api/error-details";
import { useEventNames, useGoals } from "@/lib/goals/goal-queries";
import { useProjects } from "@/lib/queries";
import type { ProjectScope } from "@/lib/query/keys";
import { canonicalFilters } from "@/lib/reports/filter-groups";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import { isEmptyReport } from "@/lib/reports/report-emptiness";
import { useDimensions, useReport, type RangeEstimateParams } from "@/lib/reports/report-queries";
import type { Report } from "@/lib/reports/types";
import { useErrorOnScreen } from "@/lib/reports/use-error-on-screen";
import { useReportRange } from "@/lib/reports/use-report-range";
import { PROJECT_DEFAULT_PERIOD, type ReportState } from "@/lib/url/report-state";
import { useReportState, type ReportStateChange } from "@/lib/url/use-report-state";

/**
 * «События» of a project (4-02 S5): the breakdown by `name` for the header's
 * period and environment in the shared report states, each name with its
 * source and related goals, and the project's property keys. No individual
 * log: values of properties open only in the detailed report of 4-01 (R8).
 * 100 rows first, «Показать все» asks for 1000; `search` lives in this
 * screen's URL as on the detailed report.
 */

const EVENT_DIMENSION = "name";
const LOADING = { kind: "portfolio", label: "Загрузка событий" } as const;

interface ScreenProps {
  readonly organizationId: string;
  readonly projectId: string;
}

/** The period is checked for the report this screen draws: the breakdown by name. */
const eventEstimates = (state: ReportState, timezone: string): readonly RangeEstimateParams[] =>
  [{ ...estimateBase(state, timezone), report: "breakdown", dimension: EVENT_DIMENSION }];

export function EventsScreen({ organizationId, projectId }: ScreenProps) {
  const { state, search, update } = useReportState({ defaultPeriod: PROJECT_DEFAULT_PERIOD, hasSearch: true });
  const projects = useProjects(organizationId);
  const project = projects.data?.items.find((item) => item.id === projectId);
  const timezone = project?.timezone ?? null;
  const isProjectMissing = projects.isSuccess && project === undefined;
  const scope: ProjectScope = { organizationId, projectId, environment: state.environment };
  const headingRef = useRef<HTMLHeadingElement>(null);

  return <div className="flex min-w-0 flex-col gap-5">
    <LifecycleGate organizationId={organizationId} projectId={projectId}>
      <ContextBar organizationId={organizationId} projectId={projectId} timezone={timezone} state={state} onChange={update}
        periodControl={<PeriodPicker scope={scope} timezone={timezone} state={state} onChange={update} estimates={eventEstimates} />} />
      <div className="flex flex-col gap-1">
        <p className="break-words text-xs text-text-secondary">{project?.name}</p>
        <h1 ref={headingRef} tabIndex={-1} className="text-2xl font-semibold">События</h1>
      </div>
      {projects.isError ? <ErrorBlock error={projects.error} onRetry={() => void projects.refetch()} /> : null}
      {isProjectMissing ? <p role="alert" className="report-panel text-danger">Проект не найден в этой организации.</p> : null}
      {projects.isError || isProjectMissing ? null
        : <EventsBody scope={scope} timezone={timezone} state={state} search={search} update={update} headingRef={headingRef} />}
    </LifecycleGate>
  </div>;
}

interface BodyProps {
  readonly scope: ProjectScope;
  readonly timezone: string | null;
  readonly state: ReportState;
  readonly search: string;
  readonly update: (next: ReportState, change?: ReportStateChange) => void;
  readonly headingRef: RefObject<HTMLHeadingElement | null>;
}

function EventsBody({ scope, timezone, state, search, update, headingRef }: BodyProps) {
  const project = useMemo(() => ({ organizationId: scope.organizationId, projectId: scope.projectId }), [scope.organizationId, scope.projectId]);
  const dimensions = useDimensions(scope);
  const names = useEventNames(project);
  const goals = useGoals(project);
  const [isShowingAll, setIsShowingAll] = useState(false);
  const range = useReportRange(state.period, timezone);
  const query = useReport(scope, {
    operation: "breakdown",
    params: {
      range, timezone, compare: state.compare, filters: state.filters, goal: state.goal, dimension: EVENT_DIMENSION,
      limit: isShowingAll ? DETAIL_LIMIT_ALL : DETAIL_LIMIT, ...(search === "" ? {} : { search }),
    },
  });
  const shown = useErrorOnScreen(query);
  const failure = shown === null ? null : classifyReportFailure(shown.error, { receivedAt: shown.errorUpdatedAt, isOnline: onlineManager.isOnline() });
  const onSearch = useCallback((value: string, history: SearchHistory) => update(state, { search: value, history }), [update, state]);
  const focusHeading = () => headingRef.current?.focus();
  const showPeriod = (period: AllowedPeriod) => {
    update(withPeriod(state, { kind: "custom", from: period.from, to: period.to }));
    focusHeading();
  };
  const showAll = () => { setIsShowingAll(true); focusHeading(); };
  const addFilter = (expression: string) => update({ ...state, filters: canonicalFilters([...state.filters, expression]) });

  const render = (report: Report) => {
    const breakdown = report.data.breakdown;
    if (breakdown === undefined) return null;
    if (breakdown.rows.length === 0 && breakdown.other === null) return <NothingFound search={search} onClear={() => update(state, { search: "" })} />;
    return <div className="flex min-w-0 flex-col gap-3">
      <EventTable breakdown={breakdown} compare={state.compare === "previous_period"} onFilter={addFilter} names={names} goals={goals} />
      <RowLimit breakdown={breakdown} onShowAll={showAll} />
    </div>;
  };

  return <>
    <FilterChips filters={state.filters} dimensions={dimensions} onChange={(filters) => update({ ...state, filters })}
      refusedFilterIndex={failure?.kind === "filter_not_allowed" ? failure.filterIndex : null} />
    <ReportSearch search={search} onSearch={onSearch} />
    <ScreenPeriod onShowPeriod={showPeriod}>
      <section className="report-panel" aria-labelledby="events-report-title">
        <h2 id="events-report-title" className="report-heading">Имена событий</h2>
        <ReportBlock query={query} loading={LOADING} render={render} meta={renderMeta}
          isEmpty={(report) => search === "" && isEmptyReport(report)}
          filters={state.filters} onResetFilters={() => update({ ...state, filters: [] })} onShowPeriod={showPeriod} />
      </section>
    </ScreenPeriod>
    <AllowedProperties scope={scope} state={state} />
  </>;
}

/** The period the answer was built for, whether it is closed, and how far it is processed — as on the overview. */
const renderMeta = (report: Report) => <ReportMeta report={report} />;
