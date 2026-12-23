import type { BaseFetch } from "@/lib/api/csrf-fetch";

/**
 * Network layer under the API client.
 *
 * A normal build talks to `/api` on its own origin (Caddy routes it to Rust,
 * ADR-0009). A mock build (`METRILARK_MOCK_API=1` at build time; council of
 * 1-07, Q3) answers from contract fixtures instead. In a normal build
 * `@/mocks/transport` resolves to a stub (next.config.ts), so no mock code is
 * shipped.
 */
let mockFetch: Promise<BaseFetch> | null = null;

async function loadMockFetch(): Promise<BaseFetch> {
  const { createMockFetch } = await import("@/mocks/transport");
  return createMockFetch();
}

export const baseFetch: BaseFetch = async (request) => {
  if (process.env.METRILARK_MOCK_API === "1") {
    mockFetch ??= loadMockFetch();
    return (await mockFetch)(request);
  }
  return fetch(request);
};
