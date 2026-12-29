/** Overview, time series and breakdowns of one project. */
import * as z from "zod";
import { breakdown, overview, parseResponse, timeseries } from "../api/responses.js";
import * as inputs from "../inputs.js";
import { formatMetrics, formatPeriod, formatWarnings } from "../summary.js";
import { defined, reportPeriod, type Query } from "./report-request.js";
import { defineTool, type ToolDefinition } from "./tool.js";

const reportFields = {
  project_id: inputs.projectId,
  environment: inputs.environment,
  from: inputs.from,
  to: inputs.to,
  timezone: inputs.timezone,
  filter: inputs.filter,
  goal_id: inputs.goalId.optional(),
};

const getOverview = defineTool({
  name: "get_overview",
  description:
    "How a site is doing: visitors, visits, pageviews, events, views per visit, bounce rate and " +
    "visit duration for a period (default last 30 days), compared with the previous period.",
  input: z.strictObject({ ...reportFields, compare: inputs.compare("previous_period") }),
  async run(input, context) {
    const { project_id, environment, compare, timezone, filter, goal_id } = input;
    const period = await reportPeriod(input, context);
    const query = defined<Query<"getOverviewReport">>({
      environment,
      ...period,
      timezone,
      compare,
      filter,
      goal_id,
    });
    const body = await context.api.get(
      "/v1/orgs/{org_id}/projects/{project_id}/reports/overview",
      { project_id },
      query,
    );
    const report = parseResponse(overview, body);
    const summary = `Overview ${formatPeriod(report, environment)}: ${formatMetrics(report.data.metrics ?? [])}.`;
    return { summary: summary + formatWarnings(report), data: report };
  },
});

function describeSeries(report: z.infer<typeof timeseries>): string {
  const series = report.data.timeseries;
  if (series === undefined) return "no series";
  const values = series.points.flatMap((point) => (point.value === null ? [] : [point.value]));
  const parts = [`${String(series.points.length)} points`];
  // Ratios and hourly uniques do not add up.
  if (series.unit === "count" || series.unit === "visitor_days") {
    parts.push(`total ${String(values.reduce((sum, value) => sum + value, 0))}`);
  }
  if (values.length > 0) parts.push(`peak ${String(Math.max(...values))}`);
  return parts.join(", ");
}

const getTimeseries = defineTool({
  name: "get_timeseries",
  description:
    "One metric over time. interval=hour only for periods up to 31 days; conversion_rate and " +
    "goal_events need goal_id.",
  input: z.strictObject({
    ...reportFields,
    metric: inputs.metricKey.default("visitors"),
    interval: z.enum(["hour", "day", "week", "month"]).default("day"),
    compare: inputs.compare("none"),
  }),
  async run(input, context) {
    const { project_id, environment, compare, timezone, filter, goal_id, interval } = input;
    const period = await reportPeriod(input, context);
    const query = defined<Query<"getTimeseriesReport">>({
      environment,
      ...period,
      timezone,
      compare,
      filter,
      goal_id,
      metric: input.metric,
      interval,
    });
    const body = await context.api.get(
      "/v1/orgs/{org_id}/projects/{project_id}/reports/timeseries",
      { project_id },
      query,
    );
    const report = parseResponse(timeseries, body);
    const summary = `${input.metric} by ${interval} ${formatPeriod(report, environment)}: ${describeSeries(report)}.`;
    return { summary: summary + formatWarnings(report), data: report };
  },
});

const getBreakdown = defineTool({
  name: "get_breakdown",
  description:
    "Top values of a dimension: pages (path), traffic sources (referrer_source), UTM tags, " +
    "devices, events. The path dimension also returns time_on_page (average visible seconds).",
  input: z.strictObject({
    ...reportFields,
    dimension: inputs.dimension,
    limit: inputs.rowLimit,
    search: z.string().min(1).max(512).optional().describe("Substring of the value."),
    compare: inputs.compare("none"),
  }),
  async run(input, context) {
    const { project_id, dimension, environment, compare, timezone, filter, goal_id } = input;
    const period = await reportPeriod(input, context);
    const query = defined<Query<"getBreakdownReport">>({
      environment,
      ...period,
      timezone,
      compare,
      filter,
      goal_id,
      limit: input.limit,
      search: input.search,
    });
    const body = await context.api.get(
      "/v1/orgs/{org_id}/projects/{project_id}/reports/breakdown/{dimension}",
      { project_id, dimension },
      query,
    );
    const report = parseResponse(breakdown, body);
    const block = report.data.breakdown;
    const more = block?.truncated === true ? ", more values are folded into `other`" : "";
    const size = block === undefined ? "not available" : `${String(block.rows.length)} rows${more}`;
    const summary = `Breakdown by ${dimension} ${formatPeriod(report, environment)}: ${size}.`;
    return { summary: summary + formatWarnings(report), data: report };
  },
});

export const trafficTools: readonly ToolDefinition[] = [getOverview, getTimeseries, getBreakdown];
