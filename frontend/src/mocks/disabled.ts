import type { BaseFetch } from "@/lib/api/csrf-fetch";

/**
 * Stands in for `@/mocks/transport` in a normal build (next.config.ts,
 * `resolveAlias`), so neither the mock router nor the fixtures enter the
 * module graph. Reaching it means the build flags disagree.
 */
export function createMockFetch(): BaseFetch {
  throw new Error("The mock API is not part of this build");
}

export function referencePortfolio(): never {
  throw new Error("Reference fixtures are not part of this build");
}
