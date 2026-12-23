import { LIMITS } from "./limits.js";
import type { Event } from "./types.js";

type Batchable = Readonly<{ event: Event }>;

/** `{"events":[` and `]}` around the comma-joined events. */
const ENVELOPE_BYTES = Buffer.byteLength(JSON.stringify({ events: [] }));

/**
 * Packs entries in order into requests within the batch limits of
 * ADR-0001 §10. A diagnostic token admits exactly one event per request.
 */
export function splitIntoBatches<T extends Batchable>(
  entries: readonly T[],
  oneEventPerRequest: boolean,
): readonly (readonly T[])[] {
  if (oneEventPerRequest) return entries.map((entry) => [entry]);
  const batches: T[][] = [];
  let current: T[] = [];
  let bytes = ENVELOPE_BYTES;
  for (const entry of entries) {
    const eventBytes = Buffer.byteLength(JSON.stringify(entry.event));
    const separator = current.length > 0 ? 1 : 0;
    const fits =
      current.length < LIMITS.batchEvents && bytes + separator + eventBytes <= LIMITS.batchBytes;
    if (current.length > 0 && !fits) {
      batches.push(current);
      current = [];
      bytes = ENVELOPE_BYTES;
    }
    bytes += (current.length > 0 ? 1 : 0) + eventBytes;
    current.push(entry);
  }
  if (current.length > 0) batches.push(current);
  return batches;
}
