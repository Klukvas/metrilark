/**
 * A cooldown as a person reads it (QA 4-05 m7): seconds under a minute,
 * whole minutes up to an hour, then hours and minutes — never «3600 с».
 * Minutes round up, so the wait is never shown shorter than it is.
 */

const SECONDS_PER_MINUTE = 60;
const MINUTES_PER_HOUR = 60;

export function waitText(seconds: number): string {
  if (seconds < SECONDS_PER_MINUTE) return `${seconds} с`;
  const minutes = Math.ceil(seconds / SECONDS_PER_MINUTE);
  if (minutes < MINUTES_PER_HOUR) return `${minutes} мин`;
  const hours = Math.floor(minutes / MINUTES_PER_HOUR);
  return `${hours} ч ${String(minutes % MINUTES_PER_HOUR).padStart(2, "0")} мин`;
}
