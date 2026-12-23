import { LIMITS } from "./limits.js";
import type { Event, EventResult, FieldError, IngestResult } from "./types.js";
import { validInstant } from "./validation.js";
const statuses = ["accepted", "duplicate", "conflict", "rejected"];
const rejectedCodes = [
  "invalid_payload",
  "payload_too_large",
  "invalid_occurred_at",
  "event_too_old",
  "hostname_not_allowed",
  "event_name_blocked",
];
const ruleCodes = [
  "browser_source",
  "length",
  "charset",
  "jwt",
  "e164",
  "opaque_url",
  "unsupported",
  "required",
  "too_long",
  "invalid_format",
  "not_allowed",
  "type",
  "min_length",
  "max_length",
  "pattern",
  "unsupported_schema_version",
];
export const ERROR_CODES: readonly string[] = [
  ...rejectedCodes,
  "event_conflict",
  "business_key_duplicate",
  "unauthorized",
  "wrong_key_type",
  "project_unavailable",
  "rate_limited",
  "quota_exceeded",
  "temporarily_unavailable",
  "request_timeout",
  "https_required",
  "not_found",
  "unsupported_media_type",
  "diagnostic_token_invalid",
];
function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}
function parseDetails(value: unknown): EventResult["details"] {
  if (!record(value)) return undefined;
  if (value.fields === undefined) return {};
  if (!Array.isArray(value.fields) || value.fields.length > LIMITS.responseDetailFields)
    return undefined;
  const fields: FieldError[] = [];
  for (const field of value.fields) {
    if (
      !record(field) ||
      typeof field.path !== "string" ||
      !/^(?:\/(?:[^~/]|~[01])*)+$/.test(field.path) ||
      typeof field.code !== "string"
    )
      return undefined;
    // The rule code set is open (OpenAPI): a new code keeps the ACK valid,
    // only its untrusted text is left out, as for unknown rejection codes.
    fields.push(
      ruleCodes.includes(field.code)
        ? { path: field.path, code: field.code }
        : { path: field.path },
    );
  }
  return { fields };
}
/** Status, code and event_id agree as the ACK schema requires. */
function statusAgreesWithCode(
  value: Record<string, unknown>,
  expectedId: string | undefined,
): boolean {
  const { status, code, event_id: eventId } = value;
  if (code !== undefined && typeof code !== "string") return false;
  if (eventId !== undefined && (typeof eventId !== "string" || eventId !== expectedId))
    return false;
  const rejected = status === "rejected";
  // Only a rejection for a malformed or oversized event may lack its event_id.
  if (
    eventId === undefined &&
    !(
      rejected &&
      typeof code === "string" &&
      ["invalid_payload", "payload_too_large"].includes(code)
    )
  )
    return false;
  if (status === "accepted") return code === undefined;
  if (status === "duplicate") return code === undefined || code === "business_key_duplicate";
  if (status === "conflict") return code === "event_conflict";
  return typeof code === "string";
}

/** accepted_at and original_event_id appear only where the schema allows them. */
function metadataAllowed(value: Record<string, unknown>): boolean {
  const { status, code, accepted_at: acceptedAt, original_event_id: originalId } = value;
  if (
    acceptedAt !== undefined &&
    (!(status === "accepted" || status === "duplicate") || !validInstant(acceptedAt))
  )
    return false;
  const keyDuplicate = status === "duplicate" && code === "business_key_duplicate";
  if (originalId === undefined) return !keyDuplicate;
  return (
    keyDuplicate &&
    typeof originalId === "string" &&
    originalId.length >= LIMITS.eventIdMinLength &&
    originalId.length <= LIMITS.eventIdMaxLength &&
    !/[^A-Za-z0-9_-]/.test(originalId)
  );
}

/** One per-event result, projected to the known fields; undefined when invalid. */
function parseResult(
  value: unknown,
  index: number,
  expectedId: string | undefined,
): EventResult | undefined {
  if (
    !record(value) ||
    value.index !== index ||
    typeof value.status !== "string" ||
    !statuses.includes(value.status) ||
    !statusAgreesWithCode(value, expectedId) ||
    !metadataAllowed(value)
  )
    return undefined;
  const isRejected = value.status === "rejected";
  const unknownRejected =
    isRejected && typeof value.code === "string" && !rejectedCodes.includes(value.code);
  // Future rejection codes are terminal, but their code/details are untrusted output.
  const details =
    value.details !== undefined && !unknownRejected ? parseDetails(value.details) : undefined;
  if (
    value.details !== undefined &&
    !unknownRejected &&
    (!(isRejected && value.code === "invalid_payload") || details === undefined)
  )
    return undefined;
  return {
    index,
    status: value.status as EventResult["status"],
    ...(typeof value.event_id === "string" ? { event_id: value.event_id } : {}),
    ...(typeof value.code === "string" && !unknownRejected ? { code: value.code } : {}),
    ...(details !== undefined ? { details } : {}),
    ...(typeof value.accepted_at === "string" ? { accepted_at: value.accepted_at } : {}),
    ...(typeof value.original_event_id === "string"
      ? { original_event_id: value.original_event_id }
      : {}),
  };
}

/** Project expand-compatible fields and validate every mapping before acknowledging delivery. */
export function parseIngestResult(
  raw: unknown,
  events: readonly Pick<Event, "event_id">[],
  batchId?: string,
): IngestResult | undefined {
  if (
    !record(raw) ||
    !Array.isArray(raw.results) ||
    raw.results.length !== events.length ||
    (raw.batch_id !== undefined &&
      (typeof raw.batch_id !== "string" || raw.batch_id !== batchId)) ||
    (batchId !== undefined && raw.batch_id !== batchId)
  )
    return undefined;
  const parsed: EventResult[] = [];
  for (const [index, value] of raw.results.entries()) {
    const result = parseResult(value, index, events[index]?.event_id);
    // One invalid result means the whole ACK confirms nothing.
    if (!result) return undefined;
    parsed.push(result);
  }
  return {
    ...(typeof raw.batch_id === "string" ? { batch_id: raw.batch_id } : {}),
    results: parsed,
  };
}
export function responseJson(body: string): unknown {
  try {
    return JSON.parse(body);
  } catch {
    return undefined;
  }
}
export function errorCode(raw: unknown): string | undefined {
  return record(raw) && typeof raw.code === "string" && ERROR_CODES.includes(raw.code)
    ? raw.code
    : undefined;
}
