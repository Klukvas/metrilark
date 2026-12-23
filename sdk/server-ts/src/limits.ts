/** ADR-0001 §10; ADR-0002 §11–12; ADR-0004 §13. Contract checks pin these to ADR text. */
export const LIMITS = Object.freeze({
  // privacy.md: SDK warns about integer property values with nine or more digits.
  numericIdentifierWarningThreshold: 100_000_000,
  eventNameLength: 120,
  eventIdMinLength: 16,
  eventIdMaxLength: 64,
  batchBytes: 524_288,
  batchEvents: 100,
  eventBytes: 16_384,
  requestBytes: 524_288,
  urlBytes: 2_048,
  propertyBytes: 4_096,
  propertyValueBytes: 256,
  pathBytes: 512,
  queryValueBytes: 128,
  propertyCount: 30,
  businessKeyBytes: 128,
  defaultRetryMs: 24 * 60 * 60 * 1_000,
  maxRetryMs: 72 * 60 * 60 * 1_000,
  backoffBaseMs: 1_000,
  backoffCapMs: 5 * 60 * 1_000,
  quotaWaitMs: 300 * 1_000,
  retryAfterCeilingMs: 300 * 1_000,
  requestTimeoutMs: 30 * 1_000,
  connectionTimeoutMs: 1_000,
  responseBytes: 1_048_576,
  fingerprintBytes: 16,
  responseDetailFields: 50,
});
export const NON_RETRY_STATUSES: readonly number[] = [400, 401, 403, 409, 410, 413, 415];
/**
 * ADR-0002 §11, owner decision 2026-12-02: one retry rule for both SDKs. 500
 * and the other 5xx outside 502/503/504 are server errors, not transient
 * refusals, and are discarded; a steady 500 must not hold the queue for 24 h.
 */
export const RETRY_STATUSES: readonly number[] = [408, 429, 499, 502, 503, 504];
export const isRetryable = (status: number): boolean => RETRY_STATUSES.includes(status);
/**
 * Sent as `sdk=node/<version>` (operations, «Версии SDK»). A constant, not a
 * read of package.json at import time, so a bundled application still knows
 * it; test/version.test.ts keeps it equal to package.json.
 */
export const SDK_VERSION = "0.1.0";
export function backoffMs(attempt: number, random: () => number): number {
  const sample = random();
  if (!Number.isFinite(sample) || sample < 0 || sample >= 1)
    throw new Error("Invalid random source");
  return sample * Math.min(LIMITS.backoffCapMs, LIMITS.backoffBaseMs * 2 ** Math.min(attempt, 20));
}
export type RetryAfter = Readonly<{ ms: number; outOfContract: boolean }>;
/** Drops the optional whitespace (spaces, tabs) around a header field value. */
export const trimOws = (value: string): string => value.replace(/^[ \t]+|[ \t]+$/g, "");
/**
 * Contract `Retry-After`: whole seconds 1–300 (ADR-0002 §11, OpenAPI
 * `IngestRetryableError`). Anything else is treated as if the header were
 * absent, and a value above the ceiling waits the ceiling (consilium 2-05):
 * one bad header from a proxy must not discard a day of buffered events.
 */
export function retryAfter(value: string | undefined): RetryAfter {
  // Edge spaces and tabs are OWS, not part of the value (RFC 9110 §5.5).
  const trimmed = value === undefined ? undefined : trimOws(value);
  if (trimmed === undefined || !/^[0-9]+$/.test(trimmed)) return { ms: 0, outOfContract: false };
  const seconds = Number(trimmed);
  if (seconds < 1) return { ms: 0, outOfContract: false };
  const ceilingSeconds = LIMITS.retryAfterCeilingMs / 1_000;
  return seconds > ceilingSeconds
    ? { ms: LIMITS.retryAfterCeilingMs, outOfContract: true }
    : { ms: seconds * 1_000, outOfContract: false };
}
