/**
 * A length of time as a person reads it: «42 с», «1 мин 12 с», «1 ч 5 мин».
 * Rounded to whole seconds before the split, so 119,6 с is «2 мин» and never
 * «1 мин 60 с». Non-breaking spaces keep the label on one line in a table;
 * a KPI card passes an ordinary space as `separator`, so a long value breaks
 * between its parts («1 ч 2 мин | 5 с») and never inside one.
 */

const SECONDS_PER_MINUTE = 60;
const SECONDS_PER_HOUR = 3_600;
const SPACE = "\u00a0";

const UNITS = [["ч", SECONDS_PER_HOUR], ["мин", SECONDS_PER_MINUTE], ["с", 1]] as const;

/** Not a length of time. A dash, because «0 с» would say that the page was never seen. */
export const NO_DURATION_LABEL = "—";

export function durationLabel(seconds: number | undefined, separator: string = SPACE): string {
  if (seconds === undefined || !Number.isFinite(seconds) || seconds < 0) return NO_DURATION_LABEL;
  // A report of a fraction of a second is not «0 с»: that is a page never seen.
  if (seconds > 0 && seconds < 1) return `<${SPACE}1${SPACE}с`;
  let rest = Math.round(seconds);
  const parts: string[] = [];
  for (const [unit, size] of UNITS) {
    const amount = Math.floor(rest / size);
    rest -= amount * size;
    if (amount > 0) parts.push(`${amount}${SPACE}${unit}`);
  }
  return parts.length === 0 ? `0${SPACE}с` : parts.join(separator);
}
