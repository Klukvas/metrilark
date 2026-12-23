import { BreakdownTable } from "@/components/reports/breakdown-table";
import { KpiGrid } from "@/components/reports/kpi-grid";
import { MetricChart } from "@/components/reports/metric-chart";
import { ReportMeta } from "@/components/reports/report-meta";
import type { Report, ReportContext } from "@/lib/reports/types";

/** The overview's blocks as the screen draws them, without its data hooks, for stories. */

export const OverviewMetrics = ({ report, context }: { readonly report: Report; readonly context?: ReportContext }) => <div className="flex flex-col gap-4">
  <ReportMeta report={report} {...(context ? { context } : {})} />
  <KpiGrid report={report} selected="pageviews" onSelect={() => undefined} goal={null} />
</div>;

export const OverviewChart = ({ report }: { readonly report: Report }) =>
  <MetricChart report={report} interval={report.data.timeseries?.interval ?? "day"} isHourAvailable onIntervalChange={() => undefined} />;

export const CompactBreakdown = ({ report }: { readonly report: Report }) =>
  report.data.breakdown === undefined ? null : <BreakdownTable breakdown={report.data.breakdown} compare={report.data.comparison !== undefined} onFilter={() => undefined} compact />;
