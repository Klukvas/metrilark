/** What is happening now, and all projects at once. */
import * as z from "zod";
import { parseResponse, portfolio, realtime } from "../api/responses.js";
import type { operations } from "../api/schema.gen.js";
import * as inputs from "../inputs.js";
import { resolvePeriod } from "../period.js";
import { formatMetrics, formatPeriod, formatWarnings } from "../summary.js";
import { defined } from "./report-request.js";
import { defineTool, type ToolDefinition } from "./tool.js";

const getRealtime = defineTool({
  name: "get_realtime",
  description: "Pageviews of the last 30 minutes per minute, with top pages and sources.",
  input: z.strictObject({ project_id: inputs.projectId, environment: inputs.environment }),
  async run({ project_id, environment }, { api }) {
    const body = await api.get(
      "/v1/orgs/{org_id}/projects/{project_id}/reports/realtime",
      { project_id },
      { environment },
    );
    const report = parseResponse(realtime, body);
    const views = report.minutes.reduce((sum, minute) => sum + (minute.pageviews ?? 0), 0);
    const summary = `Realtime (${environment}): ${String(views)} pageviews from ${report.window.from} to ${report.window.to}.`;
    return { summary, data: report };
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
    const query: NonNullable<operations["getPortfolioReport"]["parameters"]["query"]> = defined({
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
      summary: summary + formatWarnings(report),
      data: { ...report, projects, projects_truncated: projects.length < total },
    };
  },
});

export const activityTools: readonly ToolDefinition[] = [getRealtime, getPortfolio];
