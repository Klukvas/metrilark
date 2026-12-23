"use client";

import { onlineManager } from "@tanstack/react-query";
import Link from "next/link";
import { useCallback, useMemo, useRef, useState, type ReactNode, type RefObject } from "react";

import { BreakdownTable } from "@/components/reports/breakdown-table";
import { DETAIL_LIMIT, DETAIL_LIMIT_ALL, NothingFound, RowLimit } from "@/components/reports/detail-rows";
import { FailureView } from "@/components/reports/failure-view";
import { FilterChips } from "@/components/reports/filter-chips";
import { LifecycleGate, useReportDeleting } from "@/components/reports/lifecycle-gate";
import { ReportSkeleton } from "@/components/reports/loading";
import { estimateBase, PeriodPicker, withPeriod } from "@/components/reports/period-picker";
import { ReportBlock } from "@/components/reports/report-block";
import { ReportMeta } from "@/components/reports/report-meta";
import { ReportSearch, type SearchHistory } from "@/components/reports/report-search";
import { ScreenPeriod } from "@/components/reports/screen-period";
import { ContextBar } from "@/components/shell/context-bar";
import { ErrorBlock } from "@/components/states";
import type { AllowedPeriod } from "@/lib/api/error-details";
import { useProjects } from "@/lib/queries";
import type { ProjectScope } from "@/lib/query/keys";
import { DIMENSION_REASON_LABELS, dimensionLabel } from "@/lib/reports/dimension-labels";
import { canonicalFilters } from "@/lib/reports/filter-groups";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import { isEmptyReport } from "@/lib/reports/report-emptiness";
import { useDimensions, useReport, type RangeEstimateParams } from "@/lib/reports/report-queries";
import type { Report, Schemas } from "@/lib/reports/types";
import { useErrorOnScreen, type ErrorOnScreen } from "@/lib/reports/use-error-on-screen";
import { useReportRange } from "@/lib/reports/use-report-range";
import { PROJECT_DEFAULT_PERIOD, serializeReportState, type PeriodPreset, type ReportState } from "@/lib/url/report-state";
import { useReportState, type ReportStateChange } from "@/lib/url/use-report-state";

/**
 * The detailed report of one dimension (`…/reports/[dimension]`): context bar
 * with the period picker, filter chips, a server-side search and the full
 * breakdown table in the shared report states. Only a dimension that
 * `listDimensions` lists and allows is requested. 100 rows first, «Показать
 * все» asks for 1000 (D17); `search` lives in the URL of this screen only (D16).
 */

export const DETAIL_DEFAULT_PERIOD: PeriodPreset = PROJECT_DEFAULT_PERIOD;

type DimensionInfo = Schemas["DimensionInfo"];

interface ScreenProps {
  readonly organizationId: string;
  readonly projectId: string;
  readonly dimension: string;
}

const failureOf = (shown: ErrorOnScreen | null) =>
  shown === null ? null : classifyReportFailure(shown.error, { receivedAt: shown.errorUpdatedAt, isOnline: onlineManager.isOnline() });

/** The period is checked for the report this screen draws: the breakdown by its dimension. */
const breakdownEstimates = (dimension: string) => (state: ReportState, timezone: string): readonly RangeEstimateParams[] =>
  [{ ...estimateBase(state, timezone), report: "breakdown", dimension }];

export function ReportDetailScreen({ organizationId, projectId, dimension }: ScreenProps) {
  const { state, search, update } = useReportState({ defaultPeriod: DETAIL_DEFAULT_PERIOD, hasSearch: true });
  const projects = useProjects(organizationId);
  const project = projects.data?.items.find((item) => item.id === projectId);
  const timezone = project?.timezone ?? null;
  const isProjectMissing = projects.isSuccess && project === undefined;
  const scope: ProjectScope = { organizationId, projectId, environment: state.environment };
  const headingRef = useRef<HTMLHeadingElement>(null);
  // The overview keeps the context but not the search; both screens open on the project default.
  const overviewQuery = serializeReportState(state, { defaultPeriod: PROJECT_DEFAULT_PERIOD }).toString();
  const estimates = useMemo(() => breakdownEstimates(dimension), [dimension]);

  return <div className="flex min-w-0 flex-col gap-5">
    <LifecycleGate organizationId={organizationId} projectId={projectId}>
      <ContextBar organizationId={organizationId} projectId={projectId} timezone={timezone} state={state} onChange={update}
        periodControl={<PeriodPicker scope={scope} timezone={timezone} state={state} onChange={update} estimates={estimates} />} />
      <div className="flex flex-col gap-1">
        <Link href={`/o/${organizationId}/p/${projectId}/overview${overviewQuery === "" ? "" : `?${overviewQuery}`}`} className="self-start text-sm underline underline-offset-4">Назад к обзору</Link>
        <p className="break-words text-xs text-text-secondary">{project?.name}</p>
        <h1 ref={headingRef} tabIndex={-1} className="text-2xl font-semibold">{dimensionLabel(dimension)}</h1>
      </div>
      {projects.isError ? <ErrorBlock error={projects.error} onRetry={() => void projects.refetch()} /> : null}
      {isProjectMissing ? <p role="alert" className="report-panel text-danger">Проект не найден в этой организации.</p> : null}
      {projects.isError || isProjectMissing ? null
        : <DetailBody scope={scope} timezone={timezone} dimension={dimension} state={state} search={search} update={update} headingRef={headingRef} />}
    </LifecycleGate>
  </div>;
}

interface BodyProps {
  readonly scope: ProjectScope;
  readonly timezone: string | null;
  readonly dimension: string;
  readonly state: ReportState;
  readonly search: string;
  readonly update: (next: ReportState, change?: ReportStateChange) => void;
  readonly headingRef: RefObject<HTMLHeadingElement | null>;
}

function DetailBody({ scope, timezone, dimension, state, search, update, headingRef }: BodyProps) {
  const dimensions = useDimensions(scope);
  const dimensionsFailure = failureOf(useErrorOnScreen(dimensions));
  useReportDeleting(dimensionsFailure);
  const info = dimensions.data?.items.find((item) => item.dimension === dimension);
  const [isShowingAll, setIsShowingAll] = useState(false);
  const range = useReportRange(state.period, timezone);
  const query = useReport(scope, {
    operation: "breakdown",
    params: {
      range, timezone, compare: state.compare, filters: state.filters, goal: state.goal, dimension,
      limit: isShowingAll ? DETAIL_LIMIT_ALL : DETAIL_LIMIT, ...(search === "" ? {} : { search }),
    },
  }, info?.filterable === true);
  const failure = failureOf(useErrorOnScreen(query));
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
      <BreakdownTable breakdown={breakdown} compare={state.compare === "previous_period"} onFilter={addFilter} />
      <RowLimit breakdown={breakdown} onShowAll={showAll} />
    </div>;
  };

  return <>
    <FilterChips filters={state.filters} dimensions={dimensions} onChange={(filters) => update({ ...state, filters })}
      refusedFilterIndex={failure?.kind === "filter_not_allowed" ? failure.filterIndex : null} />
    <ReportSearch search={search} onSearch={onSearch} />
    <ScreenPeriod onShowPeriod={showPeriod}>
      <section className="report-panel" aria-labelledby="detail-report-title">
        <h2 id="detail-report-title" className="report-heading">Значения</h2>
        <DimensionCheck dimensions={dimensions} failure={dimensionsFailure} info={info}>
          <ReportBlock query={query} loading={LOADING} render={render} meta={renderMeta}
            isEmpty={(report) => search === "" && isEmptyReport(report)} filters={state.filters}
            onResetFilters={() => update({ ...state, filters: [] })} onShowPeriod={showPeriod} />
        </DimensionCheck>
      </section>
    </ScreenPeriod>
  </>;
}

const LOADING = { kind: "portfolio", label: "Загрузка отчёта" } as const;

/** The period the answer was built for, whether it is closed, and how far it is processed — as on the overview. */
const renderMeta = (report: Report) => <ReportMeta report={report} />;

/** The report itself only for a dimension `listDimensions` lists as filterable; anything else explains why there is none. */
function DimensionCheck({ dimensions, failure, info, children }: {
  readonly dimensions: ReturnType<typeof useDimensions>;
  readonly failure: ReturnType<typeof failureOf>;
  readonly info: DimensionInfo | undefined;
  readonly children: ReactNode;
}) {
  if (failure !== null) return <FailureView failure={failure} onRetry={() => void dimensions.refetch()} isRetrying={dimensions.isFetching} />;
  if (dimensions.data === undefined) return <ReportSkeleton {...LOADING} />;
  if (info === undefined) return <p className="text-sm">В этом проекте нет отчёта по этому измерению.</p>;
  if (!info.filterable) return <p className="text-sm">Отчёт по этому ключу не строится{info.reason === undefined ? "" : `: ${DIMENSION_REASON_LABELS[info.reason]}`}.</p>;
  return children;
}
