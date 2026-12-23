import { errors } from "../../fixtures/dto/errors";
import { portfolio } from "../../fixtures/dto/portfolio";
import { nineProjects } from "../../fixtures/dto/portfolio-many";
import { referenceProjects } from "../../fixtures/dto/project-catalog";
import { MOCK_ORG_ID } from "../../fixtures/dto/session";
import { projectDayState } from "@/lib/reports/portfolio-period";
import type { Metric, Portfolio } from "@/lib/reports/types";
import { shiftDate, todayIn, type DateRange } from "@/lib/url/period";
import { answerOf, chosenErrorCase } from "./error-cases";
import { countRequest } from "./reports";
import { referenceScenario } from "./scenario";
import { cookie, failure, response } from "./state";

/**
 * `getPortfolioReport` of the mock build for any dates (4-02 S4), as the API
 * reads them (metrics.md «Портфель»): every project of the reference catalog
 * for the requested `from`/`to` on its own clock. A project whose today is
 * before `from` has an empty interval — zero counters, rates null with
 * `no_denominator` — and the total is summed again without it. A `from` after
 * the eastern-most project's today is 422 `period_in_future`.
 *
 * The fixture's moments move with the clock (`generated_at` becomes now), so
 * the lags between them stay as recorded. `portfolio-four-projects-compare`
 * keeps its 9 minutes behind the watermark on purpose: the portfolio's
 * watermark is its earliest project's, the shop's `processing_delayed` one, so
 * the answer is stale by the 120 s rule — the state the fixture describes, not
 * a slip (4-02 S4 decision).
 *
 * `mlk_reference=error` is a 500; `mlk_reference=zero` takes the second case;
 * `mlk_portfolio=nine` an organization of nine projects (`portfolio-many`);
 * a `getPortfolioReport` case of `mlk_report_error`, or one of the codes every
 * read of the organization shares, answers instead.
 */

type Project = Portfolio["projects"][number];

const ISO_DATE = /^\d{4}-\d{2}-\d{2}$/;
const COUNTERS: ReadonlySet<Metric["key"]> = new Set(["visitors", "pageviews", "events", "server_events"]);
/** Codes that are not about one report: the organization's queue, the service, the membership. */
const ORGANIZATION_WIDE_CODES: ReadonlySet<string> = new Set(["rate_limited", "temporarily_unavailable", "reports_restoring", "internal_error", "not_member", "organization_deleting"]);

const periodInFuture = errors.cases.find((item) => item.id === "err-portfolio-period-in-future");

function chosenPortfolioError(): Response | null {
  const item = chosenErrorCase();
  if (item === undefined) return null;
  const isOwn = item.operation === "getPortfolioReport";
  const isShared = item.operation.startsWith("get") && item.operation.endsWith("Report") && ORGANIZATION_WIDE_CODES.has(item.response.code);
  return isOwn || isShared ? answerOf(item) : null;
}

const moved = (moment: string | null, deltaMs: number): string | null =>
  moment === null ? null : new Date(Date.parse(moment) + deltaMs).toISOString().replace(".000Z", "Z");

/** The counters of an empty interval: zero now, the previous period as it was. */
function emptyMetric(metric: Metric): Metric {
  if (COUNTERS.has(metric.key)) {
    const previous = metric.previous ?? null;
    return { ...metric, value: 0, ...(previous === null || metric.change === undefined ? {} : previous > 0 ? { change: -1 } : { change: null, change_reason: "no_baseline" }) };
  }
  return { ...metric, value: null, reason: "no_denominator", numerator: 0, denominator: 0, low_sample: true, ...(metric.change === undefined ? {} : { change: null }) };
}

function summed(key: Metric["key"], projects: readonly Project[], template: Metric): Metric {
  const values = projects.map((project) => project.metrics.find((metric) => metric.key === key));
  if (COUNTERS.has(key)) {
    const value = values.reduce((sum, metric) => sum + (metric?.value ?? 0), 0);
    return { key, unit: template.unit, value, ...(template.basis ? { basis: template.basis } : {}), estimate: template.estimate, suppressed: false };
  }
  // A rate of the portfolio is Σ numerators / Σ denominators of the projects with a primary goal.
  const counted = projects.filter((project) => project.primary_goal_id !== null && project.primary_goal_id !== undefined).map((project) => project.metrics.find((metric) => metric.key === key));
  const numerator = counted.reduce((sum, metric) => sum + (metric?.numerator ?? 0), 0);
  const denominator = counted.reduce((sum, metric) => sum + (metric?.denominator ?? 0), 0);
  const value = denominator === 0 ? null : numerator / denominator;
  return { key, unit: template.unit, value, ...(value === null ? { reason: "no_denominator" as const } : {}), numerator, denominator, estimate: template.estimate, low_sample: denominator < 30, suppressed: false };
}

function comparisonOf(range: DateRange): DateRange {
  const days = Math.round((Date.parse(range.to) - Date.parse(range.from)) / 86_400_000) + 1;
  return { from: shiftDate(range.from, -days), to: shiftDate(range.from, -1) };
}

/** `mlk_portfolio=nine`: an organization of nine projects, for the table at scale (QA 4-02). */
export const PORTFOLIO_COOKIE = "mlk_portfolio";

function scenarioPortfolio(): Portfolio {
  if (cookie(PORTFOLIO_COOKIE) === "nine") return nineProjects;
  const base = portfolio.cases[referenceScenario() === "zero" ? 1 : 0]?.response;
  if (base === undefined) throw new Error("Portfolio fixture is missing");
  return base;
}

/** The projects of the organization with the catalog's identity and timezone; a foreign organization has none. */
function catalogOf(organizationId: string, base: Portfolio): readonly Project[] {
  if (organizationId !== MOCK_ORG_ID) return [];
  return base.projects.map((project) => referenceProjects.find((item) => item.project_id === project.project_id) ?? project);
}

/** Without a comparison the API sends no `comparison` block. */
function withComparison(report: Portfolio, comparison: DateRange | null): Portfolio {
  if (comparison !== null) return { ...report, comparison };
  const copy = { ...report };
  delete copy.comparison;
  return copy;
}

function portfolioFor(organizationId: string, environment: Portfolio["environment"], range: DateRange, compare: boolean, now: Date): Portfolio {
  const base = scenarioPortfolio();
  const deltaMs = now.getTime() - Date.parse(base.generated_at);
  const catalog = catalogOf(organizationId, base);
  const states = catalog.map((project) => projectDayState(project.timezone, range, now));
  const projects = catalog.map((project, index): Project => ({
    ...project,
    collection: { ...project.collection, last_accepted_at: moved(project.collection.last_accepted_at, deltaMs), processed_until: moved(project.collection.processed_until, deltaMs) },
    metrics: states[index] === "not_started" ? project.metrics.map(emptyMetric) : project.metrics,
  }));
  const isWhole = projects.length > 0 && !states.includes("not_started");
  const totals = isWhole ? base.totals : { metrics: base.totals.metrics.map((metric) => summed(metric.key, projects, metric)) };
  return withComparison({
    ...base,
    organization_id: organizationId,
    environment,
    period: { ...range, is_current_interval_incomplete: states.includes("in_progress") },
    generated_at: now.toISOString().replace(".000Z", "Z"),
    // The contract: the earliest watermark of the projects, null while there is none (an organization without projects).
    freshness: { ...base.freshness, processed_until: projects.length === 0 ? null : moved(base.freshness.processed_until, deltaMs) },
    projects,
    totals,
  }, compare ? comparisonOf(range) : null);
}

export function handlePortfolio(organizationId: string, url: URL): Response {
  countRequest("getPortfolioReport");
  const chosen = chosenPortfolioError();
  if (chosen !== null) return chosen;
  if (referenceScenario() === "error") return failure(500, "internal_error");
  const from = url.searchParams.get("from") ?? "";
  const to = url.searchParams.get("to") ?? "";
  if (!ISO_DATE.test(from) || !ISO_DATE.test(to)) return failure(422, "validation_failed", { fields: [{ path: ISO_DATE.test(from) ? "query.to" : "query.from", code: "invalid_format" }] });
  if (from > to) return failure(422, "validation_failed", { fields: [{ path: "query.from", code: "from_after_to" }] });
  const now = new Date();
  // Without projects the API counts «today» in UTC.
  const easternToday = catalogOf(organizationId, scenarioPortfolio()).map((project) => todayIn(project.timezone, now)).sort().at(-1) ?? todayIn("Etc/UTC", now);
  if (from > easternToday && periodInFuture !== undefined) return answerOf(periodInFuture);
  const environment = url.searchParams.get("environment") === "staging" ? "staging" : "production";
  return response(200, portfolioFor(organizationId, environment, { from, to }, url.searchParams.get("compare") === "previous_period", now));
}
