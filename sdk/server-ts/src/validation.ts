import { LIMITS } from "./limits.js";
import { jcs } from "./canonical.js";
import { uuidv7 } from "./ids.js";
export { uuidv7 } from "./ids.js";
import type { Event, EventInput } from "./types.js";

export function businessKeyErrors(value: string): readonly string[] {
  return [
    ...(Buffer.byteLength(value) < 1 || Buffer.byteLength(value) > LIMITS.businessKeyBytes
      ? ["length"]
      : []),
    ...(/[^\x21-\x3f\x41-\x7e]/.test(value) ? ["charset"] : []),
    ...(/eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*/.test(value) ? ["jwt"] : []),
    ...(/^\+[0-9]{8,15}$/.test(value) ? ["e164"] : []),
  ];
}
export function validInstant(value: unknown): value is string {
  if (
    typeof value !== "string" ||
    value.length > 35 ||
    !/^(?:20[2-9][0-9]|2[1-9][0-9]{2}|[3-9][0-9]{3})-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])T(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.[0-9]{1,9})?(?:Z|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])$/.test(
      value,
    ) ||
    value.endsWith("-00:00")
  )
    return false;
  const year = Number(value.slice(0, 4)),
    month = Number(value.slice(5, 7)),
    day = Number(value.slice(8, 10));
  return (
    day <= new Date(Date.UTC(year, month, 0)).getUTCDate() && Number.isFinite(Date.parse(value))
  );
}
const EVENT_FIELDS = [
  "name",
  "event_id",
  "occurred_at",
  "schema_version",
  "url",
  "referrer",
  "properties",
  "business_key",
];

function checkShape(input: EventInput): void {
  if (
    !input ||
    typeof input !== "object" ||
    Object.keys(input).some((key) => !EVENT_FIELDS.includes(key))
  )
    throw new Error("Invalid event fields");
  if (
    typeof input.name !== "string" ||
    !input.name.length ||
    input.name.length > LIMITS.eventNameLength ||
    /[^A-Za-z0-9_.:-]/.test(input.name)
  )
    throw new Error("Invalid event name");
  if (input.schema_version !== undefined && input.schema_version !== 1)
    throw new Error("Invalid schema version");
  if (
    input.business_key !== undefined &&
    (typeof input.business_key !== "string" || businessKeyErrors(input.business_key).length)
  )
    throw new Error("Invalid business_key format");
}

function checkIdentity(eventId: unknown, occurredAt: unknown): void {
  if (
    typeof eventId !== "string" ||
    eventId.length < LIMITS.eventIdMinLength ||
    eventId.length > LIMITS.eventIdMaxLength ||
    /[^A-Za-z0-9_-]/.test(eventId)
  )
    throw new Error("Invalid event id");
  if (!validInstant(occurredAt)) throw new Error("Invalid event time");
}

/**
 * `url` and `referrer` are strings. The 2048-byte limit binds what goes on the
 * wire (ADR-0001 §10): raw application input may be longer, because stage one
 * and the 2-20 transport shorten it or drop `url` with a notice.
 */
function checkUrls(input: EventInput, limitBytes: boolean): void {
  for (const field of ["url", "referrer"] as const) {
    const value = input[field];
    if (value === undefined) continue;
    if (typeof value !== "string") throw new Error("Invalid URL field");
    if (limitBytes && Buffer.byteLength(value) > LIMITS.urlBytes)
      throw new Error("Invalid URL field");
  }
}

function checkProperties(properties: EventInput["properties"]): void {
  if (properties === undefined) return;
  if (!properties || typeof properties !== "object" || Array.isArray(properties))
    throw new Error("Invalid properties");
  const entries = Object.entries(properties);
  if (
    entries.length > LIMITS.propertyCount ||
    Buffer.byteLength(jcs(properties)) > LIMITS.propertyBytes ||
    entries.some(
      ([key, value]) =>
        !/^[a-z][a-z0-9_]{0,63}$/.test(key) ||
        !["string", "number", "boolean"].includes(typeof value) ||
        (typeof value === "number" && !Number.isFinite(value)) ||
        (typeof value === "string" && Buffer.byteLength(value) > LIMITS.propertyValueBytes),
    )
  )
    throw new Error("Invalid properties");
}

function buildEvent(
  input: EventInput,
  now: number,
  entropy: ((size: number) => Uint8Array) | undefined,
  limitUrlBytes: boolean,
): Event {
  checkShape(input);
  const eventId = input.event_id === undefined ? uuidv7(now, entropy) : input.event_id;
  const occurredAt =
    input.occurred_at === undefined ? new Date(now).toISOString() : input.occurred_at;
  checkIdentity(eventId, occurredAt);
  checkUrls(input, limitUrlBytes);
  checkProperties(input.properties);
  const event = JSON.parse(
    JSON.stringify({ ...input, schema_version: 1, event_id: eventId, occurred_at: occurredAt }),
  ) as Event;
  if (Buffer.byteLength(JSON.stringify(event)) > LIMITS.eventBytes)
    throw new Error("Event exceeds byte limit");
  return Object.freeze(event);
}

/** Validates application input; `url` and `referrer` are not yet cleaned or shortened. */
export function prepareInput(
  input: EventInput,
  now: number,
  entropy?: (size: number) => Uint8Array,
): Event {
  return buildEvent(input, now, entropy, false);
}

/** Validates an event as ingestion receives it, with every byte limit of ADR-0001 §10. */
export function prepareEvent(
  input: EventInput,
  now: number,
  entropy?: (size: number) => Uint8Array,
): Event {
  return buildEvent(input, now, entropy, true);
}
export function endpoint(value: string): URL {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    throw new Error("Invalid endpoint");
  }
  const local = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  if (
    (url.protocol !== "https:" && !(url.protocol === "http:" && local)) ||
    url.username ||
    url.password ||
    url.search ||
    url.hash ||
    url.pathname !== "/v1/events"
  )
    throw new Error("Endpoint must use HTTPS and /v1/events; HTTP is allowed only on localhost");
  return url;
}

/** DiagnosticTokenInput accepts ASCII case variants; backend credentials remain case-sensitive. */
export function normalizeDiagnosticToken(value: string | undefined): string | undefined {
  if (value === undefined) return undefined;
  if (typeof value !== "string" || /[^\x00-\x7f]/.test(value))
    throw new Error("Invalid diagnostic token format");
  const normalized = value.toLowerCase();
  const matched = normalized.match(/^mlk_(prod|stg)_dt_[0-9a-hjkmnp-tv-z]{33}$/)?.[0];
  if (matched !== normalized) throw new Error("Invalid diagnostic token format");
  return normalized;
}
