"use client";

import { useRef, type RefObject } from "react";

import { GoalPicker } from "@/components/goals/goal-picker";
import { GoalsCard } from "@/components/goals/goals-card";
import { FilterChips } from "@/components/reports/filter-chips";
import { KpiGrid } from "@/components/reports/kpi-grid";
import { LifecycleGate } from "@/components/reports/lifecycle-gate";
import { PeriodPicker, withPeriod } from "@/components/reports/period-picker";
import { ReportBlock } from "@/components/reports/report-block";
import { ReportCard, type ReportCardTab } from "@/components/reports/report-card";
import { PeriodCaption } from "@/components/reports/period-caption";
import { ReportMeta } from "@/components/reports/report-meta";
import { ScreenPeriod } from "@/components/reports/screen-period";
import { HiddenWhenScreenEmpty, ScreenStates } from "@/components/reports/screen-states";
import { ContextBar } from "@/components/shell/context-bar";
import { ErrorBlock } from "@/components/states";
import type { AllowedPeriod } from "@/lib/api/error-details";
import { useUnknownGoalDrop } from "@/lib/goals/use-unknown-goal";
import { useProjects } from "@/lib/queries";
import type { ProjectScope } from "@/lib/query/keys";
import { comparisonFailed } from "@/lib/reports/comparison-base";
import { canonicalFilters } from "@/lib/reports/filter-groups";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import { useDimensions, useReport, type ReportParams } from "@/lib/reports/report-queries";
import type { Report, Schemas } from "@/lib/reports/types";
import { useReportRange } from "@/lib/reports/use-report-range";
import { todayIn } from "@/lib/url/period";
import { PROJECT_DEFAULT_PERIOD, serializeReportState, withGoal, type ReportState } from "@/lib/url/report-state";
import { formatDayRange } from "@/lib/time/format";
import { useReportState, type ReportStateChange } from "@/lib/url/use-report-state";

import { OverviewChart } from "./overview-chart";
import { OverviewEmpty } from "./overview-empty";

/**
 * The main analytics screen of a project (plan, «Основной экран аналитики»):
 * context bar with the period picker, filter chips, KPI that pick the chart's
 * metric, the chart, and compact reports in two columns (one below 768 px).
 * The goal sits in the context bar; the goals card is the last of the compact
 * reports (4-02 S10).
 * Every block is its own `ReportBlock`: a failed or partial block never hides
 * the others, and zero comes only from a successful answer. Opens on 31 days (D1).
 */

interface CardSpec {
  readonly title: string;
  readonly tabs: readonly [ReportCardTab, ...ReportCardTab[]];
}

export const OVERVIEW_CARDS: readonly CardSpec[] = [
  { title: "Источники", tabs: [{ dimension: "referrer_source", label: "Источники" }, { dimension: "utm_campaign", label: "Кампании" }, { dimension: "utm_source", label: "UTM-источники" }, { dimension: "utm_medium", label: "UTM-каналы" }] },
  { title: "Страницы", tabs: [{ dimension: "path", label: "Страницы" }, { dimension: "entry_path", label: "Входы" }, { dimension: "exit_path", label: "Выходы" }] },
  { title: "Устройства", tabs: [{ dimension: "device_type", label: "Устройства" }, { dimension: "browser", label: "Браузеры" }, { dimension: "os", label: "ОС" }] },
];

type Project = Schemas["Project"];

export function OverviewScreen({ organizationId, projectId }: { readonly organizationId: string; readonly projectId: string }) {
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
        periodControl={<PeriodPicker scope={scope} timezone={timezone} state={state} onChange={update} />}
        goalControl={<GoalPicker project={{ organizationId, projectId }} state={state} onChange={update} />} hasPeriodCaption={false} />
      <div><p className="mb-1 break-words text-xs text-text-secondary">{project?.name}</p>
        {/* On a phone the chosen period sits next to the title (the owner's correction to the mockup). */}
        <div className="flex items-baseline justify-between gap-3"><h1 ref={headingRef} tabIndex={-1} className="text-2xl font-semibold">Обзор проекта</h1>
          <PeriodCaption period={state.period} timezone={timezone} className="shrink-0" /></div></div>
      {projects.isError ? <ErrorBlock error={projects.error} onRetry={() => void projects.refetch()} /> : null}
      {isProjectMissing ? <p role="alert" className="report-panel text-danger">Проект не найден в этой организации.</p> : null}
      {projects.isError || isProjectMissing ? null : <OverviewBody scope={scope} project={project} state={state} update={update} headingRef={headingRef} />}
    </LifecycleGate>
  </div>;
}

interface BodyProps {
  readonly scope: ProjectScope;
  readonly project: Project | undefined;
  readonly state: ReportState;
  readonly update: (next: ReportState, change?: ReportStateChange) => void;
  readonly headingRef: RefObject<HTMLHeadingElement | null>;
}

function OverviewBody({ scope, project, state, update, headingRef }: BodyProps) {
  const timezone = project?.timezone ?? null;
  const dimensions = useDimensions(scope);
  const range = useReportRange(state.period, timezone);
  const params: ReportParams = { range, timezone, compare: state.compare, filters: state.filters, goal: state.goal };
  const overview = useReport(scope, { operation: "overview", params });
  const series = useReport(scope, { operation: "timeseries", params: { ...params, metric: state.metric, interval: state.interval } });
  const overviewFailure = overview.isError ? classifyReportFailure(overview.error, { receivedAt: overview.errorUpdatedAt, isOnline: true }) : null;
  const compare = state.compare === "previous_period";
  const isComparisonFailed = compare && overview.data !== undefined && comparisonFailed(overview.data);
  // The body renders only for a project the list has, so a loaded project is one the list returned.
  useUnknownGoalDrop({ state, update, error: overview.error, isProjectLoaded: project !== undefined });
  const context = project === undefined ? undefined : { project_timezone: project.timezone, first_analytic_date: todayIn(project.timezone, new Date(project.created_at)) };

  const focusHeading = () => headingRef.current?.focus();
  const showPeriod = (period: AllowedPeriod) => { update(withPeriod(state, { kind: "custom", from: period.from, to: period.to })); focusHeading(); };
  const resetFilters = () => update({ ...state, filters: [] });
  const addFilter = (expression: string) => update({ ...state, filters: canonicalFilters([...state.filters, expression]) });
  const detailQuery = serializeReportState(state, { defaultPeriod: PROJECT_DEFAULT_PERIOD }).toString();
  const goalsHref = `/o/${scope.organizationId}/p/${scope.projectId}/goals${detailQuery === "" ? "" : `?${detailQuery}`}`;
  const detailHref = (dimension: string) => `/o/${scope.organizationId}/p/${scope.projectId}/reports/${encodeURIComponent(dimension)}${detailQuery === "" ? "" : `?${detailQuery}`}`;
  const blockProps = { filters: state.filters, onResetFilters: resetFilters, onShowPeriod: showPeriod };

  const renderMeta = (report: Report) => <ReportMeta report={report} />;
  const renderMetrics = (report: Report) => <KpiGrid report={report} selected={state.metric} onSelect={(metric) => update({ ...state, metric })} goal={state.goal} isCompareOn={compare}
    {...(context ? { context } : {})} />;

  return <>
    <FilterChips filters={state.filters} dimensions={dimensions} onChange={(filters) => update({ ...state, filters })}
      refusedFilterIndex={overviewFailure?.kind === "filter_not_allowed" ? overviewFailure.filterIndex : null} />
    <ScreenPeriod onShowPeriod={showPeriod}>
      <ScreenStates failureTitle="Отчёты не загрузились" timezone={timezone} emptyState={<OverviewEmpty period={state.period} rangeText={`период ${formatDayRange(range.from, range.to)}`}
        integrationHref={`/o/${scope.organizationId}/p/${scope.projectId}/integration`} onShowPreset={(preset) => { update(withPeriod(state, { kind: "preset", preset })); focusHeading(); }} />}>
      <HiddenWhenScreenEmpty>
      <section className="report-panel" aria-labelledby="metrics-title" aria-busy={overview.isFetching}>
        <h2 id="metrics-title" className="report-heading">Показатели</h2>
        <ReportBlock query={overview} loading={{ kind: "metrics", label: "Загрузка показателей" }} render={renderMetrics} meta={renderMeta} {...blockProps} />
      </section>
      <section className="report-panel" aria-labelledby="chart-title" aria-busy={series.isFetching}>
        <h2 id="chart-title" className="report-heading">Динамика</h2>
        <OverviewChart scope={scope} timezone={timezone} state={state} onChange={update} query={series} blockProps={blockProps} onPeriodShown={focusHeading} isComparisonFailed={isComparisonFailed} />
      </section>
      </HiddenWhenScreenEmpty>
      <div className="grid min-w-0 grid-cols-1 gap-5 md:grid-cols-2">
        {OVERVIEW_CARDS.map((card) => <HiddenWhenScreenEmpty key={card.title}><ReportCard title={card.title} tabs={card.tabs} scope={scope} params={params} compare={compare}
          onFilter={addFilter} detailHref={detailHref} {...blockProps} /></HiddenWhenScreenEmpty>)}
        <GoalsCard scope={scope} params={params} compare={compare} selectedGoal={state.goal} onSelectGoal={(goal) => update(withGoal(state, goal))}
          goalsHref={goalsHref} {...blockProps} />
      </div>
      </ScreenStates>
    </ScreenPeriod>
  </>;
}
