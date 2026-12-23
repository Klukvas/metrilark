import { readFileSync } from "node:fs";
import type { EventInput, EventResult, WireResponse } from "../src/types.js";

// This is deliberately a small reader for the checked-in schema layout, not a YAML parser.
// Missing/changed markers fail loudly; mock envelopes derive allowed fields/codes from OpenAPI.
const source = readFileSync(
  new URL("../../../docs/contracts/api.openapi.yaml", import.meta.url),
  "utf8",
);
function section(start: string, end: string): string {
  const first = source.indexOf(start),
    last = source.indexOf(end, first + start.length);
  if (first < 0 || last < 0) throw new Error("OpenAPI mock schema markers changed");
  return source.slice(first, last);
}
const ingest = section("    IngestResult:", "    ReportEnvelope:");
const error = section("    Error:", "    ErrorDetails:");
const operation = section("  /v1/events:", "  /js/script.js:");
const statuses = new Set(
  [...operation.matchAll(/^ {8}'([0-9]{3})':/gm)].map((match) => Number(match[1])),
);
const resultFields = new Set([...ingest.matchAll(/^ {14}([a-z_]+):/gm)].map((match) => match[1]));
const envelopeFields = new Set([...ingest.matchAll(/^ {8}([a-z_]+):/gm)].map((match) => match[1]));
const resultStatuses =
  ingest
    .match(/enum: \[([^\]]+)\]/)?.[1]
    ?.split(",")
    .map((value) => value.trim()) ?? [];
const codes = new Set([...error.matchAll(/^ {12}- ([a-z_]+)$/gm)].map((match) => match[1]));
function object(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function requireMock(condition: boolean): void {
  if (!condition) throw new Error("Mock response violates read-only OpenAPI");
}
export function contractResponse(
  status: number,
  body: unknown,
  headers: Readonly<Record<string, string>> = {},
): WireResponse {
  requireMock(statuses.has(status));
  requireMock(object(body));
  if (!object(body)) throw new Error("Invalid mock object");
  if (status === 202) {
    requireMock(
      Object.keys(body).every((key) => envelopeFields.has(key)) && Array.isArray(body.results),
    );
    if (!Array.isArray(body.results)) throw new Error("Missing mock results");
    for (const result of body.results) {
      requireMock(object(result));
      if (!object(result)) throw new Error("Invalid mock result");
      requireMock(
        Object.keys(result).every((key) => resultFields.has(key)) &&
          Number.isInteger(result.index) &&
          typeof result.status === "string" &&
          resultStatuses.includes(result.status),
      );
      if (result.code !== undefined)
        requireMock(typeof result.code === "string" && codes.has(result.code));
    }
  } else
    requireMock(
      typeof body.code === "string" && codes.has(body.code) && typeof body.message === "string",
    );
  return { status, headers, body: JSON.stringify(body) };
}
/** G-41 normalization: Error wire body becomes the fixture's logical single-event outcome. */
export function normalizedError(
  reply: WireResponse,
  events: readonly EventInput[],
): readonly EventResult[] {
  const parsed: unknown = JSON.parse(reply.body);
  if (!object(parsed) || typeof parsed.code !== "string") throw new Error("Invalid mock Error");
  return events.map((event, index) => ({
    index,
    ...(event.event_id === undefined ? {} : { event_id: event.event_id }),
    status: reply.status === 409 ? "conflict" : "rejected",
    code: parsed.code as string,
  }));
}

/** The OpenAPI diagnostic transport forbids even a one-event batch envelope. */
export function diagnosticRequestError(
  body: unknown,
  token: string | undefined,
): WireResponse | undefined {
  requireMock(operation.includes("В запросе с токеном ровно одно событие, не пакет"));
  if (token !== undefined && object(body) && "events" in body)
    return contractResponse(400, {
      code: "diagnostic_token_invalid",
      message: "Diagnostic request must contain one raw event",
    });
  return undefined;
}
