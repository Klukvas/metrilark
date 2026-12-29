import { ToolError } from "./api/errors.js";

export const DEFAULT_PERIOD_DAYS = 30;
export const MAX_PERIOD_DAYS = 366;

const DAY_MS = 86_400_000;

export interface Period {
  readonly from: string;
  readonly to: string;
}

export function todayIn(timezone: string, now: Date): string {
  try {
    // en-CA writes dates as YYYY-MM-DD.
    return new Intl.DateTimeFormat("en-CA", { timeZone: timezone }).format(now);
  } catch (error) {
    if (error instanceof RangeError) throw new ToolError("Unknown timezone.");
    throw error;
  }
}

function shift(day: string, days: number): string {
  return new Date(Date.parse(day) + days * DAY_MS).toISOString().slice(0, 10);
}

/** Fills the missing end with today and the missing start with the default length. */
export function resolvePeriod(
  from: string | undefined,
  to: string | undefined,
  today: string,
): Period {
  const end = to ?? today;
  const start = from ?? shift(end, 1 - DEFAULT_PERIOD_DAYS);
  const days = (Date.parse(end) - Date.parse(start)) / DAY_MS + 1;
  if (days < 1) throw new ToolError("`from` must not be later than `to`.");
  if (days > MAX_PERIOD_DAYS) {
    throw new ToolError(`The period must not be longer than ${String(MAX_PERIOD_DAYS)} days.`);
  }
  return { from: start, to: end };
}
