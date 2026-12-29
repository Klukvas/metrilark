/** What is happening now, and all projects at once. */
import * as z from "zod";
import { parseResponse, portfolio, realtime } from "../api/responses.js";
import * as inputs from "../inputs.js";
import { resolvePeriod } from "../period.js";
import { formatMetrics, formatPeriod } from "../summary.js";
import { defined, type Query } from "./report-request.js";
import { defineTool, type ToolDefinition } from "./tool.js";

/** An unknown count must never read as zero. */
function describeRealtime(report: z.infer<typeof realtime>): string {
  const gaps = report.data_gaps.length > 0 ? " Warning: the window has data gaps." : "";
  if (report.minutes.length === 0) return `no data yet.${gaps}`;
  const known = report.minutes.flatMap(({ pageviews }) => (pageviews === null ? [] : [pageviews]));
  const window = `from ${report.window.from} to ${report.window.to}`;
  if (known.length === 0) return `pageviews unavailable ${window}.${gaps}`;
  const total = String(known.reduce((sum, value) => sum + value, 0));
  const unknown = report.minutes.length - known.length;
  const partial =
    unknown === 0
      ? ""
      : ` (partial: ${String(unknown)} of ${String(report.minutes.length)} minutes unavailable)`;
  return `${total} pageviews ${window}${partial}.${gaps}`;
}

/** Gaps are declared per project; totals cover all of them, listed or not. */
function portfolioWarning(projects: readonly { readonly data_gaps: readonly unknown[] }[]): string {
  const gapped = projects.filter((project) => project.data_gaps.length > 0).length;
  if (gapped === 0) return "";
  return ` Warning: ${String(gapped)} of ${String(projects.length)} projects have data gaps, totals are incomplete.`;
}

const getRealtime = defineTool({
  name: "get_realtime",
  description: "Pageviews of the last 30 minutes per minute, with top pages and sources.",
  input: z.strictObject({ project_id: inputs.projectId, environment: inputs.environment }),
  async run({ project_id, environment }, { api }) {
    const body = await api.get(
      "/v1/orgs/{org_id}/projects/{project_id}/reports/realtime",
      { project_id },
      defined<Query<"getRealtimeReport">>({ environment }),
    );
    const report = parseResponse(realtime, body);
    return { summary: `Realtime (${environment}): ${describeRealtime(report)}`, data: report };
  },
});

const getPortfolio = defineTool({
  name: "get_portfolio",
  description:
    "All projects of the organization for a period (default last 30 days): totals, per-project " +
    "metrics and whether each site is still sending data.",
  input: z.strictObject({
    environment: inputs.environment,
    from: inputs.from,
    to: inputs.to,
    compare: inputs.compare("previous_period"),
    limit: inputs.rowLimit,
  }),
  async run({ environment, compare, limit, ...input }, context) {
    const period = resolvePeriod(input.from, input.to, input.to ?? (await context.today()));
    const query = defined<Query<"getPortfolioReport">>({
      environment,
      ...period,
      compare,
    });
    const body = await context.api.get("/v1/orgs/{org_id}/reports/portfolio", {}, query);
    const report = parseResponse(portfolio, body);
    const total = report.projects.length;
    const projects = report.projects.slice(0, limit);
    const summary =
      `Portfolio ${formatPeriod(report, environment)}: ${String(total)} projects` +
      (projects.length < total ? ` (${String(projects.length)} listed)` : "") +
      `; totals: ${formatMetrics(report.totals.metrics)}.`;
    return {
      summary: summary + portfolioWarning(report.projects),
      data: { ...report, projects, projects_truncated: projects.length < total },
    };
  },
});

export const activityTools: readonly ToolDefinition[] = [getRealtime, getPortfolio];
