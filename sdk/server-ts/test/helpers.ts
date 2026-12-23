import { readFileSync, readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { contractResponse, diagnosticRequestError } from "./openapi-mock.js";
import type { Clock, Transport, WireRequest, WireResponse } from "../src/types.js";
export const DIAGNOSTIC = "mlk_prod_dt_hwx03h2yfeej0rfmmf4b0zjx34smsjtg0";
export const KEY = "mlk_prod_sk_00000000000000000000000000000000000000000002CZclj";
export function backendKey(seed: number): string {
  const alphabet = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
  const body = seed.toString().padStart(43, "0");
  let crc = 0xffffffff;
  for (const byte of Buffer.from(body)) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit += 1) crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
  }
  let value = ~crc >>> 0;
  const checksum = Array.from({ length: 6 }, () => {
    const digit = alphabet[value % 62];
    value = Math.floor(value / 62);
    return digit;
  })
    .reverse()
    .join("");
  return `mlk_prod_sk_${body}${checksum}`;
}
export function fixture<T>(name: string): T {
  return JSON.parse(
    readFileSync(
      fileURLToPath(new URL(`../../../docs/contracts/fixtures/${name}`, import.meta.url)),
      "utf8",
    ),
  ) as T;
}
export function goldenFiles(): readonly string[] {
  return readdirSync(
    fileURLToPath(new URL("../../../docs/contracts/fixtures/golden/", import.meta.url)),
  ).filter((name) => name.endsWith(".json"));
}
export const fakeClock: Clock = {
  wall: () => Date.now(),
  monotonic: () => performance.now(),
  sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
};
export function response(
  status: number,
  body: unknown = {},
  headers: Readonly<Record<string, string>> = {},
): WireResponse {
  return { status, body: JSON.stringify(body), headers };
}
export function accepted(input: WireRequest): WireResponse {
  const body = JSON.parse(input.body) as { event_id: string } | { events: { event_id: string }[] };
  const diagnosticError = diagnosticRequestError(body, input.headers["X-Metrilark-Diagnostic"]);
  if (diagnosticError) return diagnosticError;
  const events = "events" in body ? body.events : [body];
  return contractResponse(202, {
    results: events.map((event, index) => ({
      index,
      event_id: event.event_id,
      status: "accepted",
      accepted_at: "2026-11-11T10:00:00Z",
    })),
  });
}
export const acceptTransport: Transport = async (input) => accepted(input);
