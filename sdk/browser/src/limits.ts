/** ADR-0001 §10, ADR-0002 §11, ADR-0010 §7. Keep contract limits together. */
export const LIMITS = Object.freeze({
  numericIdentifierWarningThreshold: 100_000_000, eventNameLength: 120, eventIdMinLength: 16, eventIdMaxLength: 64,
  batchEvents: 100, bodyBytes: 524_288, eventBytes: 16_384, beaconBytes: 60_000,
  attempts: 6, budgetMs: 15 * 60_000, baseBackoffMs: 1_000, maxBackoffMs: 60_000,
  urlBytes: 2_048, pathBytes: 512, queryBytes: 128, propertyCount: 30, propertyBytes: 4_096, propertyValueBytes: 256,
  resultFields: 50, requestTimeoutMs: 30_000, flushMs: 1_000, queueEvents: 1_000,
  // While offline, look again this often in case the `online` event was missed (council 2-04).
  offlineRecheckMs: 60_000,
  // Retry-After ceiling (ADR-0002 §11): a larger value waits this long. It is also the
  // longest queue-wide pause one answer can impose.
  retryAfterCeilingMs: 300_000,
  // Time on page (ADR-0011): the contract's ceiling of engaged_ms, the least new time
  // worth a report, and reports per pageview; the last one is kept for leaving the page.
  engagedMs: 3_600_000, reportGainMs: 1_000, pageReports: 10,
  // Preparation release budget, measured by scripts/build.mjs; not an ADR limit.
  maxGzipBytes: 12_000,
});
export const NON_RETRY_STATUSES = Object.freeze([400, 401, 403, 409, 410, 413, 415]);
/**
 * ADR-0002 §11, owner decision 2026-12-02: retried by status alone. 429 here is
 * rate_limited or an unknown code; quota_exceeded is handled before. Other 5xx are
 * dropped as server_error.
 */
export const RETRY_STATUSES = Object.freeze([408, 429, 499, 502, 503, 504]);
export const isRetryable = (status: number): boolean => RETRY_STATUSES.includes(status);
/** OpenAPI PublicId, after lowercasing; CRC is the server's (council 2-04, D2). */
export const PUBLIC_ID_PATTERN = /^mlk_(prod|stg)_pk_[0-9a-hjkmnp-tv-z]{33}$/;
/** OpenAPI DiagnosticTokenInput; sent unchanged, the server normalises it (council 2-04, D1). */
export const DIAGNOSTIC_TOKEN_PATTERN = /^[mM][lL][kK]_([pP][rR][oO][dD]|[sS][tT][gG])_[dD][tT]_[0-9a-hjkmnp-tv-zA-HJKMNP-TV-Z]{33}$/;
export const byteLength = (value: string): number => new TextEncoder().encode(value).length;
/**
 * Retry-After in ms (ADR-0002 §11): whole seconds 1–300. Anything else — a date, a
 * fraction, 0, garbage — counts as absent; above 300 waits 300. Shared vectors:
 * docs/contracts/fixtures/vectors/retry_after.json.
 */
export function retryAfterMs(retryAfter: string | null): number {
  // fetch Headers already drops edge spaces and tabs (OWS); the vectors check the rule here too.
  const value = retryAfter?.replace(/^[ \t]+|[ \t]+$/g, '') ?? null;
  if (value === null || !/^[0-9]+$/.test(value)) return 0;
  const seconds = Number(value);
  return seconds < 1 ? 0 : Math.min(seconds * 1_000, LIMITS.retryAfterCeilingMs);
}
export function retryDelay(attempt: number, retryAfter: string | null, random: number): number {
  return Math.max(retryAfterMs(retryAfter), Math.min(LIMITS.maxBackoffMs, LIMITS.baseBackoffMs * 2 ** (attempt - 1)) * Math.min(1, Math.max(0, random)));
}
