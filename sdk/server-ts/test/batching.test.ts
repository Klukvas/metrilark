import { describe, expect, it } from "vitest";
import { splitIntoBatches } from "../src/batching.js";
import { LIMITS } from "../src/limits.js";
import type { Event } from "../src/types.js";

const event = (index: number, padding: number): { event: Event } => ({
  event: {
    name: "purchase",
    schema_version: 1,
    event_id: `018f0000-0000-7000-8000-${String(index).padStart(12, "0")}`,
    occurred_at: "2026-11-27T10:00:00.000Z",
    properties: { note: "я".repeat(padding) },
  },
});
const bodyBytes = (batch: readonly { event: Event }[]): number =>
  Buffer.byteLength(JSON.stringify({ events: batch.map((entry) => entry.event) }));

/** The obvious packing: re-serialize the whole batch for every event. */
function naive(entries: readonly { event: Event }[]): { event: Event }[][] {
  const batches: { event: Event }[][] = [];
  let current: { event: Event }[] = [];
  for (const entry of entries) {
    const next = [...current, entry];
    if (
      current.length &&
      (next.length > LIMITS.batchEvents || bodyBytes(next) > LIMITS.batchBytes)
    ) {
      batches.push(current);
      current = [entry];
    } else current = next;
  }
  if (current.length) batches.push(current);
  return batches;
}

describe("splitIntoBatches", () => {
  it("packs exactly like full re-serialization, within both limits", () => {
    let seed = 7;
    const random = (): number => {
      seed = (seed * 1_103_515_245 + 12_345) % 2 ** 31;
      return seed / 2 ** 31;
    };
    const entries = Array.from({ length: 400 }, (_, index) =>
      event(index, Math.floor(random() * 120)),
    );
    const batches = splitIntoBatches(entries, false);
    expect(batches).toEqual(naive(entries));
    for (const batch of batches) {
      expect(batch.length).toBeLessThanOrEqual(LIMITS.batchEvents);
      expect(bodyBytes(batch)).toBeLessThanOrEqual(LIMITS.batchBytes);
    }
  });

  it("splits where the next event would pass the byte limit", () => {
    const entries = Array.from({ length: 70 }, (_, index) => event(index, 4_000));
    const batches = splitIntoBatches(entries, false);
    expect(batches).toEqual(naive(entries));
    expect(batches.length).toBeGreaterThan(1);
  });

  it("sends one event per request under a diagnostic token", () => {
    const entries = [event(1, 1), event(2, 1)];
    expect(splitIntoBatches(entries, true)).toEqual([[entries[0]], [entries[1]]]);
  });
});
