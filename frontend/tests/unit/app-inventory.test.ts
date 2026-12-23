import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

import { createMockFetch } from "@/mocks/transport";

/**
 * Structural guarantees that lint alone could miss (ADR-0003 п. 2, ADR-0009):
 * Next never serves `/api`, no Route Handler mutates, no Server Action exists.
 */

const appDir = path.resolve(import.meta.dirname, "../../src/app");

function filesUnder(directory: string): string[] {
  return readdirSync(directory, { withFileTypes: true, recursive: true })
    .filter((entry) => entry.isFile())
    .map((entry) => path.join(entry.parentPath, entry.name));
}

describe("app directory", () => {
  const files = filesUnder(appDir);

  it("has no routes under /api: Caddy routes /api to Rust", () => {
    const apiFiles = files.filter((file) => path.relative(appDir, file).split(path.sep)[0] === "api");
    expect(apiFiles).toEqual([]);
  });

  it("has no mutating Route Handlers", () => {
    const handlers = files.filter((file) => /^route\.(ts|tsx|js)$/.test(path.basename(file)));
    for (const file of handlers) {
      expect(readFileSync(file, "utf8"), file).not.toMatch(/export\s+(async\s+)?(function|const)\s+(POST|PUT|PATCH|DELETE)\b/);
    }
  });

  it("declares no Server Actions", () => {
    for (const file of files) {
      expect(readFileSync(file, "utf8"), file).not.toMatch(/["']use server["']/);
    }
  });
});

describe("mock transport", () => {
  const mockFetch = createMockFetch();
  const get = (pathname: string) => mockFetch(new Request(`https://app.test${pathname}`));

  it("answers 403 not_member for an organization the user does not belong to", async () => {
    const response = await get("/api/v1/orgs/org_01j3tw4000e0080000000000zz/projects");
    expect(response.status).toBe(403);
    expect(await response.json()).toMatchObject({ code: "not_member" });
  });

  it("answers 404 for a foreign project inside the user's organization", async () => {
    const response = await get(
      "/api/v1/orgs/org_01j3tw4000e00800000000005h/projects/prj_01j3tw4000e0080000000000zz/reports/timeseries?environment=production",
    );
    expect(response.status).toBe(404);
  });

  it("rejects an unsafe method without the CSRF token", async () => {
    const response = await mockFetch(new Request("https://app.test/api/v1/orgs", { method: "POST", body: "{}" }));
    expect(response.status).toBe(403);
    expect(await response.json()).toMatchObject({ code: "csrf_invalid" });
  });

  it("answers the reads of the four 4-13 service screens for the demo project", async () => {
    const org = "/api/v1/orgs/org_01j3tw4000e00800000000005h";
    const project = `${org}/projects/prj_01j3tw4000e008000000000051`;
    for (const pathname of [`${project}/reports/realtime?environment=production`, `${project}/properties?environment=production`, `${org}/exports`, `${org}/audit`]) {
      expect((await get(pathname)).status, pathname).toBe(200);
    }
  });

  it("scopes a report fixture to the requested project", async () => {
    const response = await get(
      "/api/v1/orgs/org_01j3tw4000e00800000000005h/projects/prj_01j3tw4000e008000000000053/reports/timeseries?environment=staging",
    );
    expect(await response.json()).toMatchObject({
      scope: { project_id: "prj_01j3tw4000e008000000000053", environment: "staging" },
    });
  });
});
