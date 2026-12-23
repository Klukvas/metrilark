import { ApiError } from "@/lib/api/errors";
import { StaleEpochError } from "@/lib/query/epoch";
import { classifyReportFailure } from "@/lib/reports/report-failure";

/** The report queue of an organization: up to three automatic repeats, then «Повторить» (D5). */
export const REPORT_QUEUE_RETRY_LIMIT = 3;
/** Network failures keep the app-wide query default (`MAX_RETRIES` in services.ts). */
export const NETWORK_RETRY_LIMIT = 2;
/**
 * The queue answers with about 5 s (ADR-0004 п. 12). A longer wait is shown to the
 * user as a countdown rather than held as an invisible pending query.
 */
export const REPORT_QUEUE_MAX_WAIT_MS = 30_000;
const JITTER_MS = 100;

/** The organization's queue and the user's own report cap (ADR-0004 п. 12) both wait out `Retry-After`. */
function isReportQueueLimit(error: unknown): error is ApiError {
  return error instanceof ApiError && error.status === 429 && error.code === "rate_limited" && (error.scope === "organization" || error.scope === "user");
}

/**
 * `retry` for report queries. Only the organization's report queue is repeated
 * at this level; 503 is already repeated by the transport (`read-retry.ts`), and
 * every other API answer is final.
 */
export function reportRetry(failureCount: number, error: unknown): boolean {
  if (isReportQueueLimit(error)) return failureCount < REPORT_QUEUE_RETRY_LIMIT && error.retryAfterMs <= REPORT_QUEUE_MAX_WAIT_MS;
  if (error instanceof ApiError || error instanceof StaleEpochError) return false;
  return failureCount < NETWORK_RETRY_LIMIT;
}

/** `retryDelay` for report queries: never earlier than `Retry-After`, plus 0–100 ms of jitter. */
export function reportRetryDelay(failureCount: number, error: unknown, random: () => number = Math.random): number {
  if (isReportQueueLimit(error)) return error.retryAfterMs + Math.floor(random() * (JITTER_MS + 1));
  // react-query's own default for everything else.
  return Math.min(1_000 * 2 ** failureCount, 30_000);
}

/** What `waitsForRetryAfter` reads from react-query's `QueryState`. */
export interface CachedFailure {
  readonly status: string;
  readonly error: unknown;
  readonly errorUpdatedAt: number;
}

/**
 * A cached failure whose `Retry-After` has not passed yet. A screen mounted
 * again (Back, a link) must not ask before it (stage-4-screens.md): react-query
 * would refetch an errored query on mount, so the caller turns `retryOnMount`
 * off, and the failure's own timer asks at `retryAt`.
 */
export function waitsForRetryAfter(state: CachedFailure | undefined, now: number = Date.now()): boolean {
  if (state?.status !== "error") return false;
  const failure = classifyReportFailure(state.error, { receivedAt: state.errorUpdatedAt, isOnline: true });
  return "retryAt" in failure && failure.retryAt > now;
}
