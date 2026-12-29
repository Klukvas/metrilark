/** Goal and funnel reports. */
import * as z from "zod";
import { funnel, goals, parseResponse } from "../api/responses.js";
import * as inputs from "../inputs.js";
import { formatPeriod, formatWarnings } from "../summary.js";
import { defined, reportPeriod, type Query } from "./report-request.js";
import { defineTool, type ToolDefinition } from "./tool.js";

const reportFields = {
  project_id: inputs.projectId,
  environment: inputs.environment,
  from: inputs.from,
  to: inputs.to,
  timezone: inputs.timezone,
  filter: inputs.filter,
};

function describeGoals(report: z.infer<typeof goals>): string {
  const rows = report.data.goals?.rows;
  if (rows === undefined) return "not available";
  const events = rows
    .flatMap((row) => row.metrics)
    .filter((item) => item.key === "goal_events")
    .reduce((sum, item) => sum + (item.value ?? 0), 0);
  return `${String(rows.length)} goals, ${String(events)} goal events`;
}

const getGoalsReport = defineTool({
  name: "get_goals_report",
  description: "Every goal of a project for a period: goal events and conversion rate.",
  input: z.strictObject({ ...reportFields, compare: inputs.compare("none") }),
  async run(input, context) {
    const { project_id, environment, compare, timezone, filter } = input;
    const period = await reportPeriod(input, context);
    const query = defined<Query<"getGoalsReport">>({
      environment,
      ...period,
      timezone,
      compare,
      filter,
    });
    const body = await context.api.get(
      "/v1/orgs/{org_id}/projects/{project_id}/reports/goals",
      { project_id },
      query,
    );
    const report = parseResponse(goals, body);
    const summary = `Goals ${formatPeriod(report, environment)}: ${describeGoals(report)}.`;
    return { summary: summary + formatWarnings(report), data: report };
  },
});

function describeFunnel(report: z.infer<typeof funnel>): string {
  const result = report.data.funnel;
  if (result === undefined || result.steps === null) return "no steps available";
  const counts = result.steps.map((step) => String(step.visitors)).join(" -> ");
  const rate =
    result.conversion_rate === null
      ? "n/a"
      : `${String(Math.round(result.conversion_rate * 10_000) / 100)}%`;
  return `visitor-days by step ${counts}, conversion ${rate}`;
}

const getFunnelReport = defineTool({
  name: "get_funnel_report",
  description: "Visitor-days reaching each step of a saved funnel.",
  input: z.strictObject({ ...reportFields, funnel_id: inputs.funnelId }),
  async run(input, context) {
    const { project_id, funnel_id, environment, timezone, filter } = input;
    const period = await reportPeriod(input, context);
    const query = defined<Query<"getFunnelReport">>({
      environment,
      ...period,
      timezone,
      filter,
    });
    const body = await context.api.get(
      "/v1/orgs/{org_id}/projects/{project_id}/reports/funnels/{funnel_id}",
      { project_id, funnel_id },
      query,
    );
    const report = parseResponse(funnel, body);
    const summary = `Funnel ${formatPeriod(report, environment)}: ${describeFunnel(report)}.`;
    return { summary: summary + formatWarnings(report), data: report };
  },
});

export const conversionTools: readonly ToolDefinition[] = [getGoalsReport, getFunnelReport];
