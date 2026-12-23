import type { Meta, StoryObj } from "@storybook/react-vite";
import { ReportBlock, type ReportBlockProps, type ReportQuery } from "@/components/reports/report-block";
import { ApiError } from "@/lib/api/errors";
import type { Report } from "@/lib/reports/types";
import { breakdownZero } from "../fixtures/dto/breakdown-reference";
import { overview } from "../fixtures/dto/overview";
import { overviewReference, overviewZero } from "../fixtures/dto/overview-reference";
import { partial_error } from "../fixtures/dto/partial-error";
import { timeseriesGaps } from "../fixtures/dto/timeseries-reference";
import { CompactBreakdown, OverviewChart, OverviewMetrics } from "./overview-parts";

const meta = { title: "Reports/Shared states", parameters: { docs: { description: { component: "ReportBlock and FailureView in every shared state of stage-4-screens.md, on DTO fixtures." } } } } satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

const metricsOf = (report: Report) => <OverviewMetrics report={report} context={overview.context} />;

function query(state: Partial<ReportQuery>): ReportQuery {
  return { data: undefined, error: null, isError: false, isFetching: false, isPlaceholderData: false, errorUpdatedAt: 0, refetch: () => Promise.resolve(), ...state };
}

function failed(status: number, error: ConstructorParameters<typeof ApiError>[1], options: ConstructorParameters<typeof ApiError>[3] = {}): ReportQuery {
  return query({ isError: true, error: new ApiError(status, error, error, options), errorUpdatedAt: Date.now() });
}

function Block(props: Partial<ReportBlockProps> & Pick<ReportBlockProps, "query">) {
  return <section className="report-panel" aria-label="Показатели"><h2 className="report-heading">Показатели</h2><ReportBlock loading={{ kind: "metrics", label: "Загрузка показателей" }} render={metricsOf} {...props} /></section>;
}

export const Loading: Story = { render: () => <Block query={query({})} /> };
export const Updating: Story = { render: () => <Block query={query({ data: overviewReference, isPlaceholderData: true, isFetching: true })} /> };
export const Empty: Story = { render: () => <Block query={query({ data: overviewZero })} /> };
export const NoResults: Story = { render: () => <Block query={query({ data: breakdownZero })} render={(report) => <CompactBreakdown report={report} />} filters={["path:is:/pricing"]} onResetFilters={() => undefined} /> };
export const PartialError: Story = { render: () => partial_error.cases[0] ? <Block query={query({ data: partial_error.cases[0].response })} /> : <></> };
/** Generated ten minutes after its watermark: past the 120 s of `freshness.ts`. */
const staleReference = { ...overviewReference, generated_at: new Date(Date.parse(overviewReference.freshness.processed_until) + 600_000).toISOString() };
export const Stale: Story = { render: () => <Block query={query({ data: staleReference })} /> };
export const DataGap: Story = { render: () => timeseriesGaps ? <Block query={query({ data: timeseriesGaps })} render={(report) => <OverviewChart report={report} />} /> : <></> };
export const Forbidden: Story = { render: () => <Block query={failed(403, "insufficient_role", { details: { required_role: "admin" } })} /> };
export const TemporarilyUnavailable: Story = { render: () => <Block query={failed(503, "temporarily_unavailable", { retryAfterMs: 20_000 })} /> };
export const Restoring: Story = { render: () => <Block query={failed(503, "reports_restoring", { retryAfterMs: 30_000 })} /> };
export const Queued: Story = { render: () => <Block query={failed(429, "rate_limited", { scope: "organization", retryAfterMs: 5_000 })} /> };
export const PeriodUnavailableWithAllowed: Story = { render: () => <Block query={failed(422, "raw_not_retained", { details: { allowed_period: { from: "2026-08-13", to: "2026-11-10", max_days: 90 } } })} onShowPeriod={() => undefined} /> };
export const PeriodUnavailableWhole: Story = { render: () => <Block query={failed(422, "history_not_retained")} /> };
export const PeriodInFuture: Story = { render: () => <Block query={failed(422, "validation_failed", { details: { fields: [{ path: "query.from", code: "period_in_future" }] } })} /> };
export const FilterNotAllowed: Story = { render: () => <Block query={failed(422, "filter_not_allowed", { details: { fields: [{ path: "query.filter[0]", code: "not_allowed" }] } })} filters={["prop:session_hash:is:abc"]} /> };
export const ServerError: Story = { render: () => <Block query={failed(500, "internal_error")} /> };
export const RefreshFailed: Story = { render: () => <Block query={{ ...failed(503, "temporarily_unavailable", { retryAfterMs: 20_000 }), data: overviewReference }} /> };
