/** Goal and funnel reports. */
import * as z from "zod";
import { envelope, metric, parseResponse } from "../api/responses.js";
import type { operations } from "../api/schema.gen.js";
import * as inputs from "../inputs.js";
import { formatPeriod, formatWarnings } from "../summary.js";
import { defined, reportPeriod } from "./report-request.js";
import { defineTool, type ToolDefinition } from "./tool.js";

const reportFields = {
  project_id: inputs.projectId,
  environment: inputs.environment,
  from: inputs.from,
  to: inputs.to,
  timezone: inputs.timezone,
  filter: inputs.filter,
};

const goalsData = envelope(
  z.looseObject({
    goals: z.looseObject({ rows: z.array(z.looseObject({ metrics: z.array(metric) })) }).optional(),
  }),
);

const getGoalsReport = defineTool({
  name: "get_goals_report",
  description: "Every goal of a project for a period: goal events and conversion rate.",
  input: z.strictObject({ ...reportFields, compare: inputs.compare("none") }),
  async run(input, context) {
    const { project_id, environment, compare, timezone, filter } = input;
    const period = await reportPeriod(input, context);
    const query: NonNullable<operations["getGoalsReport"]["parameters"]["query"]> = defined({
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
    const report = parseResponse(goalsData, body);
    const rows = report.data.goals?.rows ?? [];
    const events = rows
      .flatMap((row) => row.metrics)
      .filter((item) => item.key === "goal_events")
      .reduce((sum, item) => sum + (item.value ?? 0), 0);
    const summary = `Goals ${formatPeriod(report, environment)}: ${String(rows.length)} goals, ${String(events)} goal events.`;
    return { summary: summary + formatWarnings(report), data: report };
  },
});

const funnelData = envelope(
  z.looseObject({
    funnel: z
      .looseObject({
        steps: z.array(z.looseObject({ visitors: z.number() })).nullable(),
        conversion_rate: z.number().nullable(),
      })
      .optional(),
  }),
);

function describeFunnel(report: z.infer<typeof funnelData>): string {
  const funnel = report.data.funnel;
  if (funnel === undefined || funnel.steps === null) return "no steps available";
  const counts = funnel.steps.map((step) => String(step.visitors)).join(" -> ");
  const rate =
    funnel.conversion_rate === null
      ? "n/a"
      : `${String(Math.round(funnel.conversion_rate * 10_000) / 100)}%`;
  return `visitor-days by step ${counts}, conversion ${rate}`;
}

const getFunnelReport = defineTool({
  name: "get_funnel_report",
  description: "Visitor-days reaching each step of a saved funnel.",
  input: z.strictObject({ ...reportFields, funnel_id: inputs.funnelId }),
  async run(input, context) {
    const { project_id, funnel_id, environment, timezone, filter } = input;
    const period = await reportPeriod(input, context);
    const query: NonNullable<operations["getFunnelReport"]["parameters"]["query"]> = defined({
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
    const report = parseResponse(funnelData, body);
    const summary = `Funnel ${formatPeriod(report, environment)}: ${describeFunnel(report)}.`;
    return { summary: summary + formatWarnings(report), data: report };
  },
});

export const conversionTools: readonly ToolDefinition[] = [getGoalsReport, getFunnelReport];
