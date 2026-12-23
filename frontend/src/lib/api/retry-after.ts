/** Retry-After is either whole seconds or an HTTP date. Invalid values use 1s. */
export function retryAfterMs(value: string | null, now = Date.now()): number {
  if (value === null) return 1_000;
  const trimmed = value.trim();
  if (/^\d+$/.test(trimmed)) {
    const seconds = Number(trimmed);
    return Number.isFinite(seconds) ? seconds * 1_000 : 1_000;
  }
  // Date.parse accepts bare numbers/fractions as dates, which are not HTTP-date.
  if (!/^[A-Za-z]{3}, \d{2} [A-Za-z]{3} \d{4} \d{2}:\d{2}:\d{2} GMT$/.test(trimmed)) return 1_000;
  const timestamp = Date.parse(trimmed);
  return Number.isFinite(timestamp) ? Math.max(0, timestamp - now) : 1_000;
}
