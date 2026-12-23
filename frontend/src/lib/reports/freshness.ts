import type { components } from "@/lib/api/schema.gen";
import type { Report } from "@/lib/reports/types";
import { formatDateTime } from "@/lib/time/format";

/**
 * «Устарело» for a report (stage-4-screens.md, «Общие состояния»; metrics.md,
 * «Периоды и timezone»): the answer is stale when it was generated more than
 * 120 s after the watermark. The same threshold as `processing_delayed` of the
 * diagnostics (2× the p95 target); the usual 33–45 s lag never reaches it.
 */
export const STALE_AFTER_MS = 120_000;

type FreshnessInput = Pick<Report, "generated_at" | "freshness" | "period">;

type PortfolioReport = components["schemas"]["PortfolioReport"];

/** True only when both moments parse and the gap is strictly over the threshold. */
function isLagOverThreshold(generatedAtText: string, processedUntilText: string): boolean {
  const generatedAt = Date.parse(generatedAtText);
  const processedUntil = Date.parse(processedUntilText);
  // An unreadable moment says nothing about lag; the report itself is still shown.
  if (Number.isNaN(generatedAt) || Number.isNaN(processedUntil)) return false;
  return generatedAt - processedUntil > STALE_AFTER_MS;
}

export function isStale(report: Pick<Report, "generated_at" | "freshness">): boolean {
  return isLagOverThreshold(report.generated_at, report.freshness.processed_until);
}

const browserTimeZone = (): string => Intl.DateTimeFormat().resolvedOptions().timeZone;

const watermarkLabel = (processedUntil: string, timeZone: string | undefined): string =>
  formatDateTime(processedUntil, timeZone ?? browserTimeZone());

/** The watermark in the report's own timezone, as `ReportMeta` prints it. */
export function processedUntilLabel(report: FreshnessInput): string {
  return watermarkLabel(report.freshness.processed_until, report.period.timezone);
}

/** «Данные устарели · обработано до …» for `ReportBlock`, or null for a fresh report. */
export function staleMarkerText(report: FreshnessInput): string | null {
  return isStale(report) ? `Данные устарели · обработано до ${processedUntilLabel(report)}` : null;
}

/**
 * The portfolio's watermark is the earliest one of its projects, null when no
 * project has one yet: then there is nothing to lag behind, and the projects'
 * own collection states tell why.
 */
export function isPortfolioStale(report: Pick<PortfolioReport, "generated_at" | "freshness">): boolean {
  const processedUntil = report.freshness.processed_until;
  return processedUntil !== null && isLagOverThreshold(report.generated_at, processedUntil);
}

/**
 * «Данные устарели · обработано до …» for the portfolio, or null. Its projects
 * live in different timezones, so the screen names the one to print the
 * moment in (the browser's when omitted).
 */
export function portfolioStaleMarkerText(report: Pick<PortfolioReport, "generated_at" | "freshness">, timeZone?: string): string | null {
  const processedUntil = report.freshness.processed_until;
  if (processedUntil === null || !isPortfolioStale(report)) return null;
  return `Данные устарели · обработано до ${watermarkLabel(processedUntil, timeZone)}`;
}
