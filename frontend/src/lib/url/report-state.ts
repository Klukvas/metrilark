import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { STACKS, type Stack } from "@/lib/integration/snippets";
import { parseGoalId, type GoalId } from "@/lib/url/ids";
import { z } from "@/lib/validation";

/**
 * Report context kept in the URL query (plan, «Карта экранов и контекст»):
 * environment, period, comparison, chart metric and interval, goal and
 * filters. Back/Forward restore the screen because the URL is the only source
 * of this state. Nothing secret or free-form beyond validated filters ever
 * lands here.
 */

export type MetricKey = components["schemas"]["MetricKey"];

export const ENVIRONMENTS = ["production", "staging"] as const;
/** `31d` replaced `30d` (D1); an old `period=30d` link opens the screen's default period. */
export const PERIOD_PRESETS = ["today", "7d", "31d", "90d", "12mo"] as const;
export const COMPARE_MODES = ["none", "previous_period"] as const;
export const INTERVALS = ["hour", "day", "week", "month"] as const;
export const METRIC_KEYS = [
  "visitors", "visits", "pageviews", "events", "server_events", "views_per_visit", "bounce_rate", "visit_duration", "conversion_rate", "goal_events",
] as const satisfies readonly MetricKey[];
/** Conversion and goal events exist only for a chosen goal (D8). */
export const GOAL_METRICS: ReadonlySet<MetricKey> = new Set<MetricKey>(["conversion_rate", "goal_events"]);
export const MAX_FILTERS = 10;
/** `interval=hour` is offered only up to this many days (ADR-0006 п. 7). */
export const HOUR_INTERVAL_MAX_DAYS = 31;

export type Environment = (typeof ENVIRONMENTS)[number];
export type PeriodPreset = (typeof PERIOD_PRESETS)[number];
export type CompareMode = (typeof COMPARE_MODES)[number];
export type Interval = (typeof INTERVALS)[number];

/** Days in each preset, today included. */
export const PRESET_DAYS: Readonly<Record<PeriodPreset, number>> = { today: 1, "7d": 7, "31d": 31, "90d": 90, "12mo": 365 };

export type Period =
  | { readonly kind: "preset"; readonly preset: PeriodPreset }
  | { readonly kind: "custom"; readonly from: string; readonly to: string };

export interface ReportState {
  readonly environment: Environment;
  readonly period: Period;
  readonly compare: CompareMode;
  readonly metric: MetricKey;
  readonly interval: Interval;
  readonly goal: GoalId | null;
  readonly filters: readonly string[];
}

/** Screens pass their own default period: project screens `PROJECT_DEFAULT_PERIOD` (D1), the portfolio the global one. */
export interface ReportStateOptions {
  readonly defaultPeriod?: PeriodPreset;
  /** The screen keeps a `search` after the report context (detailed reports, D16); other screens drop it. */
  readonly hasSearch?: boolean;
  /** The connection screen keeps the instruction's `stack` after the report context (4-03 R9); other screens drop it. */
  readonly hasStack?: boolean;
}

export const DEFAULT_PERIOD: PeriodPreset = "7d";
/** Project screens — the overview and the detailed reports — open on 31 days (D1); the portfolio keeps `DEFAULT_PERIOD`. */
export const PROJECT_DEFAULT_PERIOD: PeriodPreset = "31d";

export const DEFAULT_REPORT_STATE: ReportState = {
  environment: "production",
  period: { kind: "preset", preset: DEFAULT_PERIOD },
  compare: "none",
  metric: "pageviews",
  interval: "day",
  goal: null,
  filters: [],
};

const DIMENSION =
  "(?:path|name|referrer_host|referrer_source|utm_source|utm_medium|utm_campaign|utm_term|utm_content|entry_path|exit_path|browser|os|device_type|prop:[a-z][a-z0-9_]{0,63})";
/** OpenAPI `FilterQuery`: `<dimension>:<op>:<value>`, value 1–512 bytes, colons allowed. */
const FILTER_PATTERN = new RegExp(`^${DIMENSION}:(?:is|is_not|contains|not_contains):(.+)$`, "s");
const MAX_FILTER_VALUE_BYTES = 512;
const MS_PER_DAY = 86_400_000;

const IsoDate = z.iso.date();
const DIMENSION_PATTERN = new RegExp(`^${DIMENSION}$`);
/** OpenAPI `search` of `getBreakdownReport`: 1–512 bytes. */
export const MAX_SEARCH_BYTES = 512;

const utf8Length = (value: string): number => new TextEncoder().encode(value).length;

/** A dimension of the API (`Dimension`, `prop:<key>` included), or null for anything else. */
export function parseDimension(raw: string): string | null {
  return DIMENSION_PATTERN.test(raw) ? raw : null;
}

/** The `search` of a detailed report, or "" when it is absent or out of the API bounds. */
export function parseSearch(params: URLSearchParams): string {
  const raw = params.get("search") ?? "";
  return utf8Length(raw) <= MAX_SEARCH_BYTES ? raw : "";
}

function isValidFilter(raw: string): boolean {
  const match = FILTER_PATTERN.exec(raw);
  if (match === null) {
    return false;
  }
  return utf8Length(match[1] ?? "") <= MAX_FILTER_VALUE_BYTES;
}

function pickEnum<T extends string>(values: readonly T[], raw: string | null, fallback: T): T {
  return values.find((value) => value === raw) ?? fallback;
}

function parsePeriod(params: URLSearchParams, defaultPeriod: PeriodPreset): Period {
  const from = params.get("from");
  const to = params.get("to");
  if (from !== null && to !== null && IsoDate.safeParse(from).success && IsoDate.safeParse(to).success && from <= to) {
    return { kind: "custom", from, to };
  }
  return {
    kind: "preset",
    preset: pickEnum(PERIOD_PRESETS, params.get("period"), defaultPeriod),
  };
}

/** Days the period covers, both ends included. */
export function periodDays(period: Period): number {
  if (period.kind === "preset") return PRESET_DAYS[period.preset];
  return Math.round((Date.parse(period.to) - Date.parse(period.from)) / MS_PER_DAY) + 1;
}

/** `hour` is not offered for a period longer than 31 days; such a link falls back to `day`. */
function parseInterval(raw: string | null, period: Period): Interval {
  const interval = pickEnum(INTERVALS, raw, DEFAULT_REPORT_STATE.interval);
  return interval === "hour" && periodDays(period) > HOUR_INTERVAL_MAX_DAYS ? DEFAULT_REPORT_STATE.interval : interval;
}

/** A goal metric without a goal has nothing to count, so it falls back to the default metric. */
function parseMetric(raw: string | null, goal: GoalId | null): MetricKey {
  const metric = pickEnum(METRIC_KEYS, raw, DEFAULT_REPORT_STATE.metric);
  return goal === null && GOAL_METRICS.has(metric) ? DEFAULT_REPORT_STATE.metric : metric;
}

/** Sorted: the API combines filters as sets, so order must not split URLs or cache entries. */
function parseFilters(params: URLSearchParams): readonly string[] {
  const unique = [...new Set(params.getAll("filter"))];
  return unique.filter(isValidFilter).slice(0, MAX_FILTERS).sort();
}

/** Lenient parse: anything invalid falls back to its default, never throws. */
export function parseReportState(params: URLSearchParams, options: ReportStateOptions = {}): ReportState {
  const period = parsePeriod(params, options.defaultPeriod ?? DEFAULT_PERIOD);
  const rawGoal = params.get("goal");
  const goal = rawGoal === null ? null : parseGoalId(rawGoal);
  return {
    environment: pickEnum(ENVIRONMENTS, params.get("env"), DEFAULT_REPORT_STATE.environment),
    period,
    compare: pickEnum(COMPARE_MODES, params.get("compare"), DEFAULT_REPORT_STATE.compare),
    metric: parseMetric(params.get("metric"), goal),
    interval: parseInterval(params.get("interval"), period),
    goal,
    filters: parseFilters(params),
  };
}

/**
 * Canonical query: fixed key order, defaults omitted, so equal states give
 * equal URLs. Keys added after stage 1 come after `compare` and only when they
 * differ from their default, so every earlier URL keeps its exact form.
 */
export function serializeReportState(state: ReportState, options: ReportStateOptions = {}): URLSearchParams {
  const params = new URLSearchParams();
  if (state.environment !== DEFAULT_REPORT_STATE.environment) {
    params.set("env", state.environment);
  }
  if (state.period.kind === "custom") {
    params.set("from", state.period.from);
    params.set("to", state.period.to);
  } else if (state.period.preset !== (options.defaultPeriod ?? DEFAULT_PERIOD)) {
    params.set("period", state.period.preset);
  }
  if (state.compare !== DEFAULT_REPORT_STATE.compare) {
    params.set("compare", state.compare);
  }
  if (state.metric !== DEFAULT_REPORT_STATE.metric) {
    params.set("metric", state.metric);
  }
  if (state.interval !== DEFAULT_REPORT_STATE.interval) {
    params.set("interval", state.interval);
  }
  if (state.goal !== null) {
    params.set("goal", state.goal);
  }
  for (const filter of state.filters) {
    params.append("filter", filter);
  }
  return params;
}

/**
 * The canonical query of a screen: the report context, then the screen's own
 * `search` and `stack` when it keeps them; a default value is left out.
 */
export function screenQuery(state: ReportState, search: string, options: ReportStateOptions = {}, stack: Stack = DEFAULT_STACK): URLSearchParams {
  const params = serializeReportState(state, options);
  if (options.hasSearch === true && search !== "") params.set("search", search);
  if (options.hasStack === true && stack !== DEFAULT_STACK) params.set("stack", stack);
  return params;
}

/** The stack of the connection instruction, `js` unless the URL names another one (4-03 R9). */
export const DEFAULT_STACK: Stack = "js";

export function parseStack(params: URLSearchParams): Stack {
  return pickEnum(STACKS, params.get("stack"), DEFAULT_STACK);
}

/** True when the URL already is the canonical form of what it parses to. */
export function isCanonical(params: URLSearchParams, options: ReportStateOptions = {}): boolean {
  return screenQuery(parseReportState(params, options), parseSearch(params), options, parseStack(params)).toString() === params.toString();
}

/**
 * Moving to another project keeps environment, period, comparison, metric and
 * interval; the goal and filters on project-specific properties are dropped
 * (both belong to the old project) and the caller tells the user about the
 * filters.
 */
export function carryOverToProject(state: ReportState): {
  readonly state: ReportState;
  readonly droppedFilters: readonly string[];
} {
  const isProjectSpecific = (filter: string): boolean => filter.startsWith("prop:");
  const metric = GOAL_METRICS.has(state.metric) ? DEFAULT_REPORT_STATE.metric : state.metric;
  return {
    state: { ...state, metric, goal: null, filters: state.filters.filter((filter) => !isProjectSpecific(filter)) },
    droppedFilters: state.filters.filter(isProjectSpecific),
  };
}

/** What the screen tells the user after `dropUnknownGoal` took the goal out of the URL (R10). */
export const UNKNOWN_GOAL_NOTICE = "Цель не найдена — показан отчёт без цели.";

/**
 * A report asked with a deleted or foreign `goal` answers 404 `not_found`
 * (`GoalQuery`). Then the screen replaces the URL with this state — the same
 * report without the goal and without a metric that needs one — and shows
 * `UNKNOWN_GOAL_NOTICE`, instead of staying on the error. Null when the
 * failure is anything else or there is no goal to drop.
 */
export function dropUnknownGoal(state: ReportState, error: unknown): ReportState | null {
  if (state.goal === null || !(error instanceof ApiError) || error.status !== 404 || error.code !== "not_found") return null;
  return withGoal(state, null);
}

/** The state with this goal; without one, a goal metric falls back to the default metric as it does when parsed. */
export function withGoal(state: ReportState, goal: GoalId | null): ReportState {
  return { ...state, goal, metric: parseMetric(state.metric, goal) };
}
