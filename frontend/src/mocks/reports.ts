import eventNamesFixture from "@fixtures/dto/event-names.json";
import rangeEstimateFixture from "@fixtures/dto/range-estimate.json";

import { breakdownByDimension } from "../../fixtures/dto/breakdown-dimensions";
import { dimensionList } from "../../fixtures/dto/dimensions";
import type { ErrorCase } from "../../fixtures/dto/errors";
import { eventBreakdown } from "../../fixtures/dto/event-breakdown";
import { funnelReportOf } from "../../fixtures/dto/funnels";
import { goalsReport } from "../../fixtures/dto/goals-report-empty";
import { hostileBreakdowns } from "../../fixtures/dto/hostile-reports";
import { overviewReference } from "../../fixtures/dto/overview-reference";
import { emptyPropertyKeys, propertyKeyRegistry } from "../../fixtures/dto/property-keys";
import { realtimeNoWatermark, realtimeWindow } from "../../fixtures/dto/realtime";
import { timeseries } from "../../fixtures/dto/timeseries";
import type { components } from "@/lib/api/schema.gen";
import type { Report } from "@/lib/reports/types";
import { answerOf, chosenErrorCase, OWN_ROUTE_OPERATIONS, REPORT_ERROR_COOKIE } from "./error-cases";
import { longSeries } from "./long-series";
import { withKeyStatuses } from "./property-registry";
import { referenceScenario } from "./scenario";
import { chosenServiceCase } from "./service-cases";
import { cookie, readState, response } from "./state";

/**
 * Report routes of the mock build for 4-01 (S5), called from `transport.ts`
 * before the stage-1 reference routes. It answers:
 * - `listDimensions`, `getRangeEstimate` and a breakdown by any dimension but
 *   `path` (the reference screens own that one) from the fixtures;
 * - an error case of `errors.json` (or a local one) chosen by the cookie
 *   `mlk_report_error=<case id>`, with its status, body and headers. A request
 *   for exactly the case's `allowed_period` gets data, as the real API does;
 * - a series of another metric or interval than the reference pageviews by day,
 *   from the matching case of `timeseries.json`, so the overview chart follows its KPI;
 * - the reference scenarios `error` and `zero` (`mlk_reference`) for the
 *   breakdowns it owns, so the overview's cards agree with its other blocks;
 * - hostile breakdown values with `mlk_report_data=hostile`, and a daily series
 *   as long as the period with `mlk_report_data=long-series`;
 * - `mlk_registry_hold=<project or organization id>` puts that entity on registry
 *   hold in `listProjects` and the session, as after a restore (S9): with a 409
 *   case it shows the hold screen instead of the deletion one.
 * - 4-02 (S1): the goals report (rows of the project's goals only), the report
 *   of a funnel the project has (else 404), the overview with a goal of the
 *   project (else 404, S10), a breakdown by `name`, and the
 *   registries `listEventNames` and `listPropertyKeys` (production has keys,
 *   staging none). A case of `listEventNames` or `listPropertyKeys` answers that
 *   read only (`error-cases.ts`).
 * - 4-13 (S2): the realtime report (production has a window, staging no
 *   watermark yet), the registry with the statuses approve, deny and key
 *   deletion gave, and a chosen `mlk_service_case` of either.
 * Every report request it sees is counted per operation in `sessionStorage`
 * (`mlk_report_requests`), so e2e can assert that nothing is asked before
 * `Retry-After`. Returns null for anything it leaves to the reference routes.
 */

type Schemas = components["schemas"];
type RangeEstimate = Schemas["RangeEstimate"];

export { REPORT_ERROR_COOKIE };
export const REPORT_DATA_COOKIE = "mlk_report_data";
export const REPORT_REQUESTS_KEY = "mlk_report_requests";
export const REGISTRY_HOLD_COOKIE = "mlk_registry_hold";
const HELD_AT = "2026-11-11T09:30:00Z";

export type ReportOperation =
  | "getOverviewReport" | "getTimeseriesReport" | "getBreakdownReport" | "getGoalsReport" | "getFunnelReport"
  | "getRangeEstimate" | "listDimensions" | "listEventNames" | "listPropertyKeys" | "getRealtimeReport";

export interface ReportRoute {
  readonly organizationId: string;
  readonly projectId: string;
  readonly environment: string;
  /** The path after `/projects/<id>`, e.g. `/reports/breakdown/browser`. */
  readonly rest: string;
  readonly url: URL;
}

const ESTIMATED_REPORTS: readonly RangeEstimate["report"][] = ["overview", "timeseries", "breakdown", "goals", "funnel"];
const REPORT_OPERATIONS: ReadonlySet<ReportOperation> = new Set(["getOverviewReport", "getTimeseriesReport", "getBreakdownReport", "getGoalsReport", "getFunnelReport"]);
const BREAKDOWN_PATH = /^\/reports\/breakdown\/([^/]+)$/;
const FUNNEL_REPORT_PATH = /^\/reports\/funnels\/([^/]+)$/;
const DIMENSION = /^(?:path|name|referrer_host|referrer_source|utm_source|utm_medium|utm_campaign|utm_term|utm_content|entry_path|exit_path|browser|os|device_type|prop:[a-z][a-z0-9_]{0,63})$/;
const VISIT_DIMENSIONS: ReadonlySet<string> = new Set(dimensionList.items.filter((item) => item.scope === "visit").map((item) => item.dimension));

const FIXED_ROUTES: Readonly<Record<string, ReportOperation>> = {
  "/reports/overview": "getOverviewReport", "/reports/timeseries": "getTimeseriesReport", "/reports/goals": "getGoalsReport",
  "/reports/range-estimate": "getRangeEstimate", "/dimensions": "listDimensions", "/event-names": "listEventNames", "/properties": "listPropertyKeys",
  "/reports/realtime": "getRealtimeReport",
};

/** `subject` is the breakdown's dimension or the funnel's id. */
function operationOf(rest: string): { readonly operation: ReportOperation; readonly subject: string | null } | null {
  const fixed = FIXED_ROUTES[rest];
  if (fixed !== undefined) return { operation: fixed, subject: null };
  const breakdown = BREAKDOWN_PATH.exec(rest)?.[1];
  if (breakdown !== undefined) return { operation: "getBreakdownReport", subject: decodeURIComponent(breakdown) };
  const funnel = FUNNEL_REPORT_PATH.exec(rest)?.[1];
  return funnel === undefined ? null : { operation: "getFunnelReport", subject: decodeURIComponent(funnel) };
}

const REPORT_RANGES_KEY = "mlk_report_request_ranges";

/** The dates each report request asked for, in order, so e2e can tell a request for new dates from a repeat. */
function recordRange(operation: ReportOperation, url: URL): void {
  if (typeof sessionStorage === "undefined") return;
  const stored: unknown = JSON.parse(sessionStorage.getItem(REPORT_RANGES_KEY) ?? "[]");
  const ranges: readonly unknown[] = Array.isArray(stored) ? (stored as unknown[]) : [];
  sessionStorage.setItem(REPORT_RANGES_KEY, JSON.stringify([...ranges, { operation, from: url.searchParams.get("from"), to: url.searchParams.get("to") }]));
}

export function countRequest(operation: ReportOperation | "getPortfolioReport" | "getDiagnostics"): void {
  if (typeof sessionStorage === "undefined") return;
  const stored: unknown = JSON.parse(sessionStorage.getItem(REPORT_REQUESTS_KEY) ?? "{}");
  const counts = typeof stored === "object" && stored !== null ? (stored as Readonly<Record<string, number>>) : {};
  sessionStorage.setItem(REPORT_REQUESTS_KEY, JSON.stringify({ ...counts, [operation]: (counts[operation] ?? 0) + 1 }));
}

/**
 * A case answers its own operation. A range-estimate case and a case of an
 * operation with its own route answer nothing else; any other case answers all
 * the reports.
 */
function appliesTo(item: ErrorCase, operation: ReportOperation): boolean {
  if (item.operation === operation) return true;
  if (item.operation === "getRangeEstimate" || OWN_ROUTE_OPERATIONS.has(item.operation)) return false;
  return REPORT_OPERATIONS.has(operation);
}

function asksForAllowedPeriod(item: ErrorCase, url: URL): boolean {
  const allowed = item.response.details?.allowed_period;
  return allowed !== undefined && url.searchParams.get("from") === allowed.from && url.searchParams.get("to") === allowed.to;
}

function chosenError(operation: ReportOperation, url: URL): Response | null {
  const item = chosenErrorCase();
  if (item === undefined || !appliesTo(item, operation) || asksForAllowedPeriod(item, url)) return null;
  return answerOf(item);
}

/** The fixture as if computed for this request: its scope and the period asked for. */
function forRequest(report: Report, route: ReportRoute): Report {
  const from = route.url.searchParams.get("from");
  const to = route.url.searchParams.get("to");
  return {
    ...report,
    scope: { organization_id: route.organizationId, project_id: route.projectId, environment: route.environment === "staging" ? "staging" : "production" },
    period: from !== null && to !== null ? { ...report.period, from, to } : report.period,
  };
}

/** A dimension without a fixture has no data in the demo project: an honest empty answer. */
function emptyBreakdown(dimension: string): Report {
  const template = breakdownByDimension.get("browser");
  if (template === undefined) throw new Error("The shared browser breakdown fixture is missing");
  return {
    ...template,
    data: { breakdown: { dimension, scope: VISIT_DIMENSIONS.has(dimension) ? "visit" : "event", limit: 10, truncated: false, daily_tail_folded: false, rows: [], other: null } },
  };
}

/** `search` (case-insensitive, named values only) and `limit`, as the API applies them. */
function applyRowOptions(report: Report, url: URL): Report {
  const result = report.data.breakdown;
  if (result === undefined) return report;
  const search = url.searchParams.get("search")?.toLocaleLowerCase();
  const limit = Number(url.searchParams.get("limit") ?? result.limit);
  const matching = search ? result.rows.filter((row) => row.value !== null && row.value.toLocaleLowerCase().includes(search)) : result.rows;
  const rows = matching.slice(0, limit);
  return { ...report, data: { ...report.data, breakdown: { ...result, limit, rows, truncated: result.truncated || rows.length < matching.length } } };
}

function breakdownAnswer(dimension: string, route: ReportRoute): Response | null {
  if (!DIMENSION.test(dimension)) return response(404, { code: "not_found", message: "Unknown dimension" });
  const isHostile = cookie(REPORT_DATA_COOKIE) === "hostile";
  const hostile = isHostile ? hostileBreakdowns.get(dimension) : undefined;
  if (hostile !== undefined) return response(200, applyRowOptions(forRequest(hostile, route), route.url));
  // `path` stays with the reference routes, whose scenarios draw the overview screenshots.
  if (dimension === "path") return null;
  const scenario = referenceScenario();
  if (scenario === "error") return response(503, { code: "temporarily_unavailable", message: "Unavailable" });
  if (scenario === "zero") return response(200, forRequest(emptyBreakdown(dimension), route));
  const report = (dimension === "name" ? eventBreakdown : breakdownByDimension.get(dimension)) ?? emptyBreakdown(dimension);
  return response(200, applyRowOptions(forRequest(report, route), route.url));
}

/** Pageviews by day are the reference series; any other metric or interval comes from its contract case. */
function timeseriesAnswer(route: ReportRoute): Response | null {
  const metric = route.url.searchParams.get("metric") ?? "pageviews";
  const interval = route.url.searchParams.get("interval") ?? "day";
  const from = route.url.searchParams.get("from");
  const to = route.url.searchParams.get("to");
  if (cookie(REPORT_DATA_COOKIE) === "long-series" && interval === "day" && from !== null && to !== null) {
    const reference = timeseries.cases.find((item) => item.status === 200 && item.request.metric === metric && (item.request.interval ?? "day") === "day");
    return reference === undefined ? null : response(200, forRequest(longSeries(reference.response, from, to), route));
  }
  if (metric === "pageviews" && interval === "day") return null;
  const found = timeseries.cases.find((item) => item.status === 200 && item.request.metric === metric && (item.request.interval ?? "day") === interval);
  return found === undefined ? null : response(200, forRequest(found.response, route));
}

function rangeEstimateAnswer(url: URL): Response {
  const report = url.searchParams.get("report");
  const found = rangeEstimateFixture.cases.find((item) =>
    item.request.report === report && item.request.from === url.searchParams.get("from") && item.request.to === url.searchParams.get("to"));
  if (found !== undefined) return response(200, found.response);
  const allowed: RangeEstimate = { report: ESTIMATED_REPORTS.find((kind) => kind === report) ?? "overview", route: "aggregates", allowed: true };
  return response(200, allowed);
}

type GoalReportRow = NonNullable<Report["data"]["goals"]>["rows"][number];
type ReportMetric = GoalReportRow["metrics"][number];

/**
 * A goal the fixture does not know reached nothing in the period: zero events,
 * zero conversion of the same visitor-days. In a period without visits
 * (`hasVisits` false) the conversion has no denominator, so no value.
 */
function zeroGoalRow(goal: Schemas["Goal"], hasVisits = true): GoalReportRow {
  const sourceClass = goal.match.type === "event" && goal.match.source_class === "trusted_server" ? "trusted_server" : "public_browser";
  const template = goalsReport.data.goals?.rows.find((row) => row.source_class === sourceClass);
  if (template === undefined) throw new Error("The shared goals report fixture lacks a row of this source");
  const zero = (metric: ReportMetric): ReportMetric => {
    const base = { key: metric.key, unit: metric.unit, estimate: metric.estimate, suppressed: false, ...(metric.change_kind === undefined ? {} : { change_kind: metric.change_kind }) };
    if (metric.value === null) return { ...base, value: null, ...(metric.reason === undefined ? {} : { reason: metric.reason }) };
    if (metric.denominator !== undefined && !hasVisits) return { ...base, value: null, reason: "no_denominator" };
    return metric.denominator === undefined ? { ...base, value: 0 } : { ...base, value: 0, numerator: 0, denominator: metric.denominator };
  };
  return { goal_id: goal.id, name: goal.name, source_class: sourceClass, metrics: template.metrics.map(zero) };
}

/**
 * Every goal the project has is a row, as in the API: the fixture's numbers
 * for a goal it knows (under the goal's current name), zero for a new one; a
 * deleted goal leaves the report, another project has none.
 */
function goalRowOf(goal: Schemas["Goal"]): GoalReportRow {
  const known = goalsReport.data.goals?.rows.find((row) => row.goal_id === goal.id);
  return known === undefined ? zeroGoalRow(goal) : { ...known, name: goal.name };
}

function goalsAnswer(route: ReportRoute): Response {
  // The reference scenarios draw the overview screenshots: the goals card agrees with the other blocks.
  const scenario = referenceScenario();
  if (scenario === "error") return response(503, { code: "temporarily_unavailable", message: "Unavailable" });
  const goals = readState().goals[route.projectId]?.items ?? [];
  const rows = scenario === "zero" ? goals.map((goal) => zeroGoalRow(goal, false)) : goals.map(goalRowOf);
  return response(200, forRequest({ ...goalsReport, data: { ...goalsReport.data, goals: { rows } } }, route));
}

/**
 * The overview with `goal_id` (4-02 S10): the reference overview plus the
 * goal's metrics from its row of the goals report; a goal the project does not
 * have is 404 `not_found`, as the API answers (R10). Without a goal the
 * reference routes answer.
 */
function overviewGoalAnswer(goalId: string, route: ReportRoute): Response {
  const goal = readState().goals[route.projectId]?.items.find((item) => item.id === goalId);
  if (goal === undefined) return response(404, { code: "not_found", message: "Goal not found" });
  const metrics = [...(overviewReference.data.metrics ?? []), ...goalRowOf(goal).metrics];
  return response(200, forRequest({ ...overviewReference, data: { ...overviewReference.data, metrics } }, route));
}

function funnelAnswer(funnelId: string, route: ReportRoute): Response {
  const funnel = readState().funnels[route.projectId]?.items.find((item) => item.id === funnelId);
  return funnel === undefined ? response(404, { code: "not_found", message: "Funnel not found" }) : response(200, forRequest(funnelReportOf(funnel), route));
}

const eventNames = eventNamesFixture.cases.find((item) => item.id === "event-names-top")?.response;

/** The entity chosen by `mlk_registry_hold` gets `registry_hold`; the rest are returned unchanged. */
export function withRegistryHold<T extends { readonly id: string; readonly registry_hold: Schemas["RegistryHoldInfo"] | null }>(items: readonly T[]): T[] {
  const held = cookie(REGISTRY_HOLD_COOKIE);
  if (held === undefined) return [...items];
  return items.map((item) => (item.id === decodeURIComponent(held) ? { ...item, registry_hold: { held_at: HELD_AT } } : item));
}

export function handleReports(route: ReportRoute): Response | null {
  const match = operationOf(route.rest);
  if (match === null) return null;
  countRequest(match.operation);
  recordRange(match.operation, route.url);
  const failed = chosenError(match.operation, route.url) ?? chosenServiceCase(match.operation);
  if (failed !== null) return failed;
  switch (match.operation) {
    case "listDimensions":
      return response(200, dimensionList);
    case "getRangeEstimate":
      return rangeEstimateAnswer(route.url);
    case "listEventNames":
      return response(200, eventNames ?? { items: [] });
    case "listPropertyKeys":
      return response(200, withKeyStatuses(route.environment === "staging" ? emptyPropertyKeys : propertyKeyRegistry, readState(), route.projectId));
    case "getRealtimeReport": {
      const report = route.environment === "staging" ? realtimeNoWatermark : realtimeWindow;
      return response(200, { ...report, scope: { organization_id: route.organizationId, project_id: route.projectId, environment: route.environment === "staging" ? "staging" : "production" } });
    }
    case "getBreakdownReport":
      return breakdownAnswer(match.subject ?? "", route);
    case "getGoalsReport":
      return goalsAnswer(route);
    case "getFunnelReport":
      return funnelAnswer(match.subject ?? "", route);
    case "getTimeseriesReport":
      return timeseriesAnswer(route);
    case "getOverviewReport": {
      const goalId = route.url.searchParams.get("goal_id");
      return goalId === null ? null : overviewGoalAnswer(goalId, route);
    }
  }
}
