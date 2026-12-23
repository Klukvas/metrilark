/**
 * The one way the product writes dates and times (UI audit row 20).
 *
 * Styles, with 2026-11-01 as the example day:
 *  - date            «1 нояб. 2026»
 *  - date + time     «1 нояб. 2026, 14:30»  (+ « UTC» when the zone is stated)
 *  - short date      «1 нояб.»  for chart ticks and the folded line on a phone
 *  - range           «1–7 нояб. 2026», «28 окт. – 3 нояб. 2026», «28 дек. 2026 – 3 янв. 2027»
 *                    (an en dash; spaced between whole dates, the space before it is non-breaking)
 *  - clock           «14:30»
 *
 * One rule for zones. A report speaks in its project's time zone and names it
 * once per screen (the report meta line), so its values carry no zone. Events
 * of the account, the billing and the audit log are shown in UTC and say so
 * with `zoneLabel`. A calendar day (`YYYY-MM-DD`) has no zone and never moves.
 * Nothing here wraps inside a date: the parts are joined with U+00A0, so a
 * line can only break after the comma that separates the date from the clock, or after a range dash. Missing or invalid
 * input prints «—» and never throws while a screen renders.
 * Machine-readable values stay in `<time datetime>`; this module only writes
 * what a person reads.
 */

const LOCALE = "ru-RU";
const UTC_ZONE = "UTC";
const NBSP = "\u00A0";
const PLACEHOLDER = "—";
const RANGE_DASH = "–";
const SPACED_DASH = `${NBSP}– `;

export type DateStyle = "date" | "short";

interface Fields {
  readonly day: string;
  readonly month: string;
  readonly year: string;
  readonly hour: string;
  readonly minute: string;
}

type Input = string | null | undefined;

const formatters = new Map<string, Intl.DateTimeFormat>();

function formatterFor(zone: string): Intl.DateTimeFormat {
  const cached = formatters.get(zone);
  if (cached) return cached;
  const created = new Intl.DateTimeFormat(LOCALE, { timeZone: zone, day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  formatters.set(zone, created);
  return created;
}

/** The fields of an instant in `zone`, or null for a missing or invalid instant or an unknown zone. */
function fieldsOf(instant: Date | null, zone: string): Fields | null {
  if (instant === null || Number.isNaN(instant.getTime())) return null;
  try {
    const found: Record<string, string> = {};
    for (const part of formatterFor(zone).formatToParts(instant)) found[part.type] = part.value;
    return { day: found.day ?? "", month: found.month ?? "", year: found.year ?? "", hour: found.hour ?? "", minute: found.minute ?? "" };
  } catch {
    return null;
  }
}

const parseInstant = (value: Input): Date | null => (value ? new Date(value) : null);
const parseDay = (day: Input): Date | null => (day ? new Date(`${day}T00:00:00Z`) : null);

/** «UTC» for any spelling of the universal zone, else the zone's own name. */
export const zoneLabel = (zone: string): string => (zone === UTC_ZONE || zone === "Etc/UTC" ? "UTC" : zone);

const dateText = (fields: Fields): string => [fields.day, fields.month, fields.year].join(NBSP);
const shortText = (fields: Fields): string => [fields.day, fields.month].join(NBSP);
const clockText = (fields: Fields): string => `${fields.hour}:${fields.minute}`;
const withZoneLabel = (text: string, zone: string): string => `${text}${NBSP}${zoneLabel(zone)}`;

const dayFields = (day: Input): Fields | null => fieldsOf(parseDay(day), UTC_ZONE);
const instantFields = (instant: Input, zone: string): Fields | null => fieldsOf(parseInstant(instant), zone);

/** A calendar day of a period or a registry: «1 нояб. 2026». */
export function formatDay(day: Input): string {
  const fields = dayFields(day);
  return fields ? dateText(fields) : PLACEHOLDER;
}

/** A calendar day, short: «1 нояб.». */
export function formatShortDay(day: Input): string {
  const fields = dayFields(day);
  return fields ? shortText(fields) : PLACEHOLDER;
}

/** The calendar day an instant falls on in `zone`, as `YYYY-MM-DD` (en-CA writes it so); empty when it cannot be told. */
export function dayOfInstant(instant: string, zone: string): string {
  const parsed = parseInstant(instant);
  if (parsed === null || Number.isNaN(parsed.getTime())) return "";
  try {
    return new Intl.DateTimeFormat("en-CA", { timeZone: zone, year: "numeric", month: "2-digit", day: "2-digit" }).format(parsed);
  } catch {
    return "";
  }
}

/** An instant's date in `zone`: «1 нояб. 2026». */
export function formatDate(instant: Input, zone: string): string {
  const fields = instantFields(instant, zone);
  return fields ? dateText(fields) : PLACEHOLDER;
}

/** An instant's date in `zone`, short: «1 нояб.». */
export function formatShortDate(instant: Input, zone: string): string {
  const fields = instantFields(instant, zone);
  return fields ? shortText(fields) : PLACEHOLDER;
}

/** An instant's wall clock in `zone`: «14:30». */
export function formatClock(instant: Input, zone: string): string {
  const fields = instantFields(instant, zone);
  return fields ? clockText(fields) : PLACEHOLDER;
}

/** «1 нояб. 2026, 14:30»; `withZone` adds the zone once at the end: «… 14:30 UTC». */
export function formatDateTime(instant: Input, zone: string, options: { readonly withZone?: boolean } = {}): string {
  const fields = instantFields(instant, zone);
  if (!fields) return PLACEHOLDER;
  const text = `${dateText(fields)}, ${clockText(fields)}`;
  return options.withZone ? withZoneLabel(text, zone) : text;
}

/** «1 нояб., 14:30» for the points of an hourly chart. */
export function formatShortDateTime(instant: Input, zone: string): string {
  const fields = instantFields(instant, zone);
  return fields ? `${shortText(fields)}, ${clockText(fields)}` : PLACEHOLDER;
}

/** Two instants with one zone label at the end: «1 нояб. 2026, 10:00 – 1 дек. 2026, 10:00 UTC». */
export function formatDateTimeRange(from: Input, to: Input, zone: string, options: { readonly withZone?: boolean } = {}): string {
  const text = `${formatDateTime(from, zone)}${SPACED_DASH}${formatDateTime(to, zone)}`;
  return options.withZone ? withZoneLabel(text, zone) : text;
}

function rangeFields(from: Input, to: Input): { readonly first: Fields; readonly last: Fields } | null {
  const first = dayFields(from);
  const last = dayFields(to);
  return first && last ? { first, last } : null;
}

/**
 * A period of calendar days. One day is written once; days of one month share
 * the month and the year («1–7 нояб. 2026»); across months the year is shared
 * («28 окт. – 3 нояб. 2026»); across years both dates are whole.
 */
export function formatDayRange(from: Input, to: Input): string {
  if (from === to) return formatDay(from);
  const fields = rangeFields(from, to);
  if (!fields) return `${formatDay(from)}${SPACED_DASH}${formatDay(to)}`;
  const { first, last } = fields;
  if (first.year !== last.year) return `${dateText(first)}${SPACED_DASH}${dateText(last)}`;
  if (first.month !== last.month) return `${shortText(first)}${SPACED_DASH}${dateText(last)}`;
  return `${first.day}${RANGE_DASH}${last.day}${NBSP}${last.month}${NBSP}${last.year}`;
}

/** The same without the year, for tight places; a range across years keeps both years. */
export function formatShortDayRange(from: Input, to: Input): string {
  if (from === to) return formatShortDay(from);
  const fields = rangeFields(from, to);
  if (!fields) return formatDayRange(from, to);
  const { first, last } = fields;
  if (first.year !== last.year) return formatDayRange(from, to);
  if (first.month !== last.month) return `${shortText(first)}${SPACED_DASH}${shortText(last)}`;
  return `${first.day}${RANGE_DASH}${last.day}${NBSP}${last.month}`;
}

/** The last day inside a window whose `end` is exclusive, in `zone`. */
export function lastDayOfWindow(start: string, end: string, zone: string): string {
  const last = new Date(Math.max(Date.parse(start), Date.parse(end) - 1));
  return Number.isNaN(last.getTime()) ? "" : dayOfInstant(last.toISOString(), zone);
}
