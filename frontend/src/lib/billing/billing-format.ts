import type { components } from "@/lib/api/schema.gen";
import { dayOfInstant, formatDate, formatDateTime, formatDateTimeRange, formatDayRange, lastDayOfWindow } from "@/lib/time/format";

/**
 * How the billing screens write numbers, money and times. Quota windows are
 * calendar months and hours in UTC (metering.md, «Окно квоты»), so every
 * billing time is shown in UTC and says so; a local time would move a month
 * boundary for half of the world.
 */

type Schemas = components["schemas"];
type UsageWindow = NonNullable<Schemas["Usage"]["window"]>;

const integer = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 0 });
const UTC = "UTC";

export const formatCount = (value: number): string => integer.format(value);
/** A day in UTC with its label, e.g. «1 янв. 2027 (UTC)» (QA 4-05 m5). */
export const utcDate = (value: string): string => `${formatDate(value, UTC)}\u00A0(UTC)`;
export const utcDateTime = (value: string): string => formatDateTime(value, UTC, { withZone: true });

/** A calendar month by its days, a trial window to the minute: it ends at the hour it started. */
export function windowText(window: UsageWindow): string {
  if (window.kind === "trial") return formatDateTimeRange(window.start, window.end, UTC, { withZone: true });
  return `${formatDayRange(dayOfInstant(window.start, UTC), lastDayOfWindow(window.start, window.end, UTC))}\u00A0(UTC)`;
}

/** `amount_minor` in the currency's own minor units (ISO 4217). */
export function formatMoney(money: Schemas["Money"]): string {
  const format = new Intl.NumberFormat("ru-RU", { style: "currency", currency: money.currency });
  const digits = format.resolvedOptions().maximumFractionDigits ?? 2;
  return format.format(money.amount_minor / 10 ** digits);
}
