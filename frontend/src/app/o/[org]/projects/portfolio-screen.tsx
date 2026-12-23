"use client";

import { DataBlock } from "@/components/reports/data-block";
import { CustomDates, PeriodPresets } from "@/components/reports/period-choices";
import { isNoAccessError } from "@/components/states";
import { ApiError } from "@/lib/api/errors";
import { FirstProjectForMember } from "@/components/portfolio/first-project-empty";
import { PortfolioTable } from "@/components/reports/portfolio-table";
import { portfolioStaleMarkerText } from "@/lib/reports/freshness";
import { shiftedPeriodText, type PortfolioModel } from "@/lib/reports/portfolio";
import { useBrowserTimezone, usePortfolioRange, usePortfolioReport } from "@/lib/reports/use-portfolio";
import type { Period } from "@/lib/url/report-state";
import { PROJECT_DEFAULT_PERIOD, serializeReportState } from "@/lib/url/report-state";
import { formatDayRange } from "@/lib/time/format";
import { useReportState } from "@/lib/url/use-report-state";

/**
 * The contract answers the read-budget 503 (api.openapi.yaml:2936) with the same
 * `temporarily_unavailable` as a short ClickHouse outage (`Unavailable`, :4207),
 * so the client cannot tell them apart: the summary says what may help, and keeps the retry.
 */
const PORTFOLIO_FAILURE_TITLE = "Сводка не загрузилась";
const PORTFOLIO_UNAVAILABLE_HINT = "Если период большой или включено сравнение, сводка может не уместиться в лимит чтения: выберите более короткий период или выключите сравнение с прошлым периодом.";

const selectClass = "min-h-11 rounded-control border border-control-border bg-surface px-3 text-sm text-text-primary";

/**
 * The portfolio (card 4-02): one `getPortfolioReport` for the dates of the
 * browser's calendar; every project reads them on its own clock. A preset
 * whose day has not started anywhere shows the previous day with an
 * explanation instead of an error.
 */
export function PortfolioScreen({ organizationId }: { readonly organizationId: string }) {
  const { state, update } = useReportState();
  const timezone = useBrowserTimezone();
  const portfolio = usePortfolioReport(organizationId, state);
  const current = usePortfolioRange(state.period);
  const compare = state.compare === "previous_period";
  const pick = (period: Period) => update({ ...state, period });
  // A project opens on its own default period (D1): the portfolio period is carried explicitly.
  const projectQuery = serializeReportState({ ...state, filters: [] }, { defaultPeriod: PROJECT_DEFAULT_PERIOD }).toString();
  const hrefFor = (projectId: string) => `/o/${organizationId}/p/${projectId}/overview${projectQuery ? `?${projectQuery}` : ""}`;
  // No access is permanent (a deleted organization): the title and the one calm line, without the period and environment controls of a report.
  const hasNoAccess = portfolio.isError && isNoAccessError(portfolio.error);
  // A new organization has no projects: a period and an environment filter nothing, so the first step stands alone.
  const hasNoProjects = portfolio.data !== undefined && portfolio.data.rows.length === 0;
  return <section aria-labelledby="portfolio-title" className="flex min-w-0 flex-col gap-5">
    <div><p className="mb-1 text-xs text-text-secondary">Все проекты организации</p><h1 id="portfolio-title" className="text-2xl font-semibold">Проекты</h1></div>
    {hasNoAccess || hasNoProjects ? null : <div className="flex flex-col gap-3 border-b border-border pb-4">
      <div role="group" aria-label="Период" className="flex min-w-0 flex-col gap-2">
        <PeriodPresets period={state.period} onPick={pick} />
        <p className="tabular text-xs text-text-secondary">{current === null ? "Период загружается" : `Период: ${formatDayRange(current.from, current.to)} по календарю браузера`}</p>
        <CustomDates current={current} onApply={pick} />
      </div>
      <div className="flex flex-wrap items-end gap-3">
        <label className="flex min-h-11 items-center gap-2 text-sm"><input type="checkbox" checked={compare} onChange={(event) => update({ ...state, compare: event.target.checked ? "previous_period" : "none" })} />Сравнить с прошлым периодом</label>
        <label className="flex flex-col gap-1 text-xs text-text-secondary">Среда<select className={selectClass} value={state.environment} onChange={(event) => update({ ...state, environment: event.target.value === "staging" ? "staging" : "production" })}><option value="production">Production</option><option value="staging">Staging</option></select></label>
      </div>
    </div>}
    <DataBlock<PortfolioModel>
      query={portfolio}
      loading={{ kind: "portfolio", label: "Загрузка проектов" }}
      failureTitle={PORTFOLIO_FAILURE_TITLE}
      isEmpty={(model) => model.rows.length === 0}
      empty={<FirstProjectForMember organizationId={organizationId} />}
      // Nothing to lag behind without a project: the watermark of an empty portfolio says nothing.
      staleText={(model) => model.rows.length === 0 ? null : portfolioStaleMarkerText(model.report, timezone ?? undefined)}
      meta={(model) => model.shiftedFrom === null ? null : <p role="status" className="report-panel text-sm">{shiftedPeriodText(model.range)}</p>}
      render={(model) => <PortfolioTable model={model} compare={compare} hrefFor={hrefFor} />}
    />
    {portfolio.isError && portfolio.error instanceof ApiError && portfolio.error.code === "temporarily_unavailable" ? <p className="text-sm text-text-secondary">{PORTFOLIO_UNAVAILABLE_HINT}</p> : null}
  </section>;
}
