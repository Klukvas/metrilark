import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";

import { afterEach, expect, it, vi } from "vitest";

afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it("never probes Function while loading and parsing real mock auth/management schemas", async () => {
  // A fresh module graph catches Zod's first object-schema probe, which is
  // otherwise memoized. A caught EvalError still violates browser CSP.
  vi.resetModules();
  const constructor = vi.fn(() => { throw new EvalError("CSP forbids dynamic compilation"); });
  vi.stubGlobal("Function", new Proxy(Function, { construct: () => constructor(), apply: () => constructor() }));
  const { createMockFetch } = await import("@/mocks/transport");
  const { MOCK_CSRF_TOKEN } = await import("@/mocks/data");
  const fetchMock = createMockFetch();
  const post = (path: string, body: unknown) => fetchMock(new Request(`https://app.test/api${path}`, { method: "POST", headers: { "Content-Type": "application/json", "X-CSRF-Token": MOCK_CSRF_TOKEN }, body: JSON.stringify(body) }));
  expect((await post("/auth/login", { email: "test@example.com", password: "Test-only password phrase" })).status).toBe(200);
  expect((await post("/v1/orgs", { name: "CSP organization" })).status).toBe(201);
  expect(constructor).not.toHaveBeenCalled();
});

it("configures production validation before any schema can attempt dynamic compilation", async () => {
  vi.resetModules();
  const constructor = vi.fn(() => { throw new EvalError("CSP forbids dynamic compilation"); });
  vi.stubGlobal("Function", new Proxy(Function, { construct: () => constructor(), apply: () => constructor() }));
  const { parseOrganizationId } = await import("@/lib/url/ids");
  const { parseReportState } = await import("@/lib/url/report-state");
  const { z } = await import("@/lib/validation");
  expect(parseOrganizationId("org_01j3tw4000e00800000000005h")).not.toBeNull();
  expect(parseReportState(new URLSearchParams("from=2026-11-01&to=2026-11-07")).period.kind).toBe("custom");
  expect(z.object({ nested: z.object({ value: z.string() }) }).parse({ nested: { value: "valid" } })).toEqual({ nested: { value: "valid" } });
  expect(constructor).not.toHaveBeenCalled();
});

it("allows Zod imports only through the configured validation module in application code", () => {
  const root = path.resolve(import.meta.dirname, "../../src");
  const sources = readdirSync(root, { recursive: true, withFileTypes: true }).filter((entry) => entry.isFile() && /\.[cm]?[jt]sx?$/.test(entry.name));
  for (const entry of sources) {
    const file = path.join(entry.parentPath, entry.name);
    if (file === path.join(root, "lib/validation.ts")) continue;
    expect(readFileSync(file, "utf8"), path.relative(root, file)).not.toMatch(/["']zod(?:\/[^"']*)?["']/);
  }
});
