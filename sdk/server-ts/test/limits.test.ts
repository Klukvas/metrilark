import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  LIMITS,
  NON_RETRY_STATUSES,
  RETRY_STATUSES,
  backoffMs,
  isRetryable,
  retryAfter,
} from "../src/limits.js";

const read = (path: string): string =>
  readFileSync(new URL(`../../../${path}`, import.meta.url), "utf8");
const adr1 = read("docs/adr/0001-durable-ingestion-log.md");
const adr2 = read("docs/adr/0002-event-time-and-dedup.md");
const adr4 = read("docs/adr/0004-quota-admission-control.md");

/** The value cell of a row in the ADR-0001 §10 limits table. */
function limitRow(name: string): string {
  const row = adr1.split("\n").find((line) => line.startsWith(`| ${name} |`));
  if (!row) throw new Error(`ADR-0001 §10 has no row ${name}`);
  return row.split("|")[2] ?? "";
}

describe("limits follow the normative text", () => {
  it("batch and event sizes come from the ADR-0001 §10 table", () => {
    expect(limitRow("Тело запроса")).toContain("≤ 524 288 Б");
    expect(LIMITS.batchBytes).toBe(524_288);
    expect(limitRow("Событий в пакете")).toContain("≤ 100");
    expect(LIMITS.batchEvents).toBe(100);
    expect(limitRow("Одно событие")).toContain("≤ 16 384 Б");
    expect(LIMITS.eventBytes).toBe(16_384);
    expect(limitRow("`url`, `referrer`")).toContain("≤ 2048 Б");
    expect(LIMITS.urlBytes).toBe(2_048);
    expect(limitRow("`business_key`")).toContain("≤ 128 Б");
    expect(LIMITS.businessKeyBytes).toBe(128);
    expect(limitRow("Свойства")).toContain("≤ 4096 Б в форме JCS, значение ≤ 256 Б");
    expect(LIMITS).toMatchObject({ propertyBytes: 4_096, propertyValueBytes: 256 });
    expect(LIMITS).toMatchObject({
      eventNameLength: 120,
      eventIdMinLength: 16,
      eventIdMaxLength: 64,
    });
  });

  it("retry budget, backoff and statuses come from ADR-0002 §11", () => {
    expect(adr2).toContain("24 ч по умолчанию, настраивается до 72 ч");
    expect(LIMITS.defaultRetryMs).toBe(86_400_000);
    expect(LIMITS.maxRetryMs).toBe(259_200_000);
    expect(adr2).toContain("Экспонента от 1 с, full jitter, потолок 5 мин");
    expect(LIMITS.backoffBaseMs).toBe(1_000);
    expect(LIMITS.backoffCapMs).toBe(300_000);
    expect(adr2).toContain("| Не повторяются | 400, 401, 403, 409, 410, 413, 415");
    expect(NON_RETRY_STATUSES).toEqual([400, 401, 403, 409, 410, 413, 415]);
    expect(adr2).toContain("500 и остальные 5xx, кроме 502/503/504");
    expect(adr2).toContain(
      "| Повторяются | 408, 499 (решение только по статусу, как 408), 429 `rate_limited` и 429 с неизвестным `code`, 502, 503, 504, сетевые ошибки |",
    );
    expect(RETRY_STATUSES).toEqual([408, 429, 499, 502, 503, 504]);
  });

  it("retries exactly the statuses of the ADR-0002 §11 row, by status alone", () => {
    const retried = Array.from({ length: 500 }, (_, index) => index + 100).filter(isRetryable);
    expect(retried).toEqual([408, 429, 499, 502, 503, 504]);
  });

  it("quota wait and the Retry-After ceiling come from ADR-0004 and ADR-0002 §10", () => {
    expect(adr4).toContain("на `quota_exceeded` ждёт 300 с");
    expect(adr2).toContain("| 429 `quota_exceeded` |");
    expect(LIMITS.quotaWaitMs).toBe(300_000);
    expect(adr2).toContain("| Потолок | 300 с |");
    expect(LIMITS.retryAfterCeilingMs).toBe(300_000);
  });

  it("transport bounds have no normative number and stay as chosen", () => {
    // ADR-0001 §11 names the switch to the next address, not a figure: 1 s
    // covers the TCP connect only; TLS and the body share the request timeout.
    expect(LIMITS).toMatchObject({
      connectionTimeoutMs: 1_000,
      requestTimeoutMs: 30_000,
      responseBytes: 1_048_576,
    });
  });
});

it("full jitter stays within the exponential bound and its cap", () => {
  expect(backoffMs(0, () => 0)).toBe(0);
  expect(backoffMs(0, () => 0.999)).toBe(999);
  expect(backoffMs(100, () => 0.5)).toBe(150_000);
});

type RetryAfterVector = Readonly<{
  header: string | null;
  wait_ms: number;
  above_ceiling?: true;
  note?: string;
}>;
/** The vector set both SDKs run (ADR-0002 §11, owner decision 2026-12-02). */
const retryAfterVectors = JSON.parse(read("docs/contracts/fixtures/vectors/retry_after.json")) as {
  ceiling_ms: number;
  vectors: readonly RetryAfterVector[];
};

describe("Retry-After takes whole seconds 1–300 only", () => {
  it("the shared vector set uses the SDK ceiling", () => {
    expect(retryAfterVectors.ceiling_ms).toBe(LIMITS.retryAfterCeilingMs);
    expect(adr2).toContain("**`Retry-After`** — целые секунды 1–300");
  });
  it.each(retryAfterVectors.vectors.map((vector) => [vector.header, vector] as const))(
    "%j follows the shared vector",
    (_header, { header, wait_ms, above_ceiling }) => {
      // Above the ceiling is waited out but reported: it is outside the contract.
      expect(retryAfter(header ?? undefined)).toEqual({
        ms: wait_ms,
        outOfContract: above_ceiling === true,
      });
    },
  );
});
