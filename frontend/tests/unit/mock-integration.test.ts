// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import { MOCK_CSRF_TOKEN, MOCK_ORG_ID } from "@/mocks/data";
import { REPORT_ERROR_COOKIE } from "@/mocks/error-cases";
import { mockPublicId } from "@/mocks/public-id";
import { PROJECT_DOMAINS_COOKIE } from "@/mocks/settings";
import { readState, writeState } from "@/mocks/state";
import { createMockFetch } from "@/mocks/transport";
import ids from "@fixtures/vectors/ids.json";

import { diagnosticTokenValueOf } from "../../fixtures/dto/diagnostic-token";
import { tokenExpired } from "../../fixtures/dto/diagnostics-token-reasons";
import { settingsWithThreeDomains } from "../../fixtures/dto/project-settings-domains";

type Schemas = components["schemas"];

const initial = readState();
const fetchMock = createMockFetch();
const project = initial.projects[MOCK_ORG_ID]?.items[0];
if (!project) throw new Error("Shared project fixture missing");
const PROJECT_PATH = `/v1/orgs/${MOCK_ORG_ID}/projects/${project.id}`;
const NOW = new Date("2026-11-11T10:00:00Z");
const HOUR = 3_600_000;
const PUBLIC_ID = /^mlk_(prod|stg)_pk_[0-9a-hjkmnp-tv-z]{33}$/;

function request(method: string, path: string, body?: unknown, projectPath = PROJECT_PATH): Promise<Response> {
  return fetchMock(new Request(`http://localhost/api${projectPath}${path}`, {
    method, headers: { "Content-Type": "application/json", "X-CSRF-Token": MOCK_CSRF_TOKEN },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  }));
}

const issue = (environment = "production", sourceClass = "public_browser") => request("POST", "/diagnostics/token", { environment, source_class: sourceClass });
const readDiagnostics = async (environment = "production") => (await (await request("GET", `/diagnostics?environment=${environment}`)).json()) as Schemas["Diagnostics"];
const setCookie = (name: string, value: string) => { document.cookie = `${name}=${encodeURIComponent(value)}; path=/`; };
const clearCookie = (name: string) => { document.cookie = `${name}=; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT`; };

beforeEach(() => { sessionStorage.clear(); writeState(initial); vi.useFakeTimers({ toFake: ["Date"] }); vi.setSystemTime(NOW); });
afterEach(() => { vi.useRealTimers(); for (const name of [REPORT_ERROR_COOKIE, PROJECT_DOMAINS_COOKIE, "mlk_reference"]) clearCookie(name); });

describe("mockPublicId", () => {
  it.each(["pk-prod-zero", "pk-prod-ones", "pk-stg-seq"])("packs the bytes and CRC like vector %s", (id) => {
    const vector = ids.public_ids.find((item) => item.id === id);
    if (vector?.bytes_hex === undefined) throw new Error(`Missing ${id}`);
    const bytes = Uint8Array.from(vector.bytes_hex.match(/../g) ?? [], (pair) => Number.parseInt(pair, 16));
    expect(mockPublicId(vector.environment === "prod" ? "production" : "staging", bytes)).toBe(vector.normalized);
  });
});

describe("mock environments", () => {
  it("lists both environments of the project", async () => {
    const list = (await (await request("GET", "/environments")).json()) as Schemas["EnvironmentList"];
    expect(list.items.map((item) => item.name)).toEqual(["production", "staging"]);
  });

  it("a rotation keeps the previous id for 24 h, a second one ends it at once", async () => {
    const original = ((await (await request("GET", "/environments")).json()) as Schemas["EnvironmentList"]).items[0]?.public_id;
    const first = (await (await request("POST", "/environments/production/rotate-public-id")).json()) as Schemas["Environment"];
    expect(first.public_id).toMatch(PUBLIC_ID);
    expect(first.public_id.startsWith("mlk_prod_pk_")).toBe(true);
    expect(first.previous_public_id).toEqual({ public_id: original, valid_until: new Date(NOW.getTime() + 24 * HOUR).toISOString() });

    const second = (await (await request("POST", "/environments/production/rotate-public-id")).json()) as Schemas["Environment"];
    expect(second.public_id).toMatch(PUBLIC_ID);
    expect(second.public_id).not.toBe(first.public_id);
    expect(second.previous_public_id?.public_id).toBe(first.public_id);
    const listed = JSON.stringify(await (await request("GET", "/environments")).json());
    expect(listed).not.toContain(String(original));
    expect(listed).toContain(second.public_id);
  });

  it("an unknown environment is 404, a foreign project too", async () => {
    expect((await request("POST", "/environments/preview/rotate-public-id")).status).toBe(404);
    expect((await request("GET", "/environments", undefined, `/v1/orgs/${MOCK_ORG_ID}/projects/prj_01j3tw4000e00800000000zzzz`)).status).toBe(404);
  });
});

describe("mock diagnostic token", () => {
  it("issues the environment's token for 15 minutes, not to be cached", async () => {
    const answer = await issue("staging", "trusted_server");
    expect(answer.status).toBe(201);
    expect(answer.headers.get("Cache-Control")).toBe("no-store");
    expect(await answer.json()).toEqual({
      token: diagnosticTokenValueOf("staging"), environment: "staging", source_class: "trusted_server",
      expires_at: "2026-11-11T10:15:00.000Z", max_events: 10,
    } satisfies Schemas["DiagnosticToken"]);
  });

  it("refuses a body outside the contract with 422", async () => {
    const answer = await request("POST", "/diagnostics/token", { environment: "production", source_class: "browser" });
    expect(answer.status).toBe(422);
    expect(((await answer.json()) as Schemas["Error"]).details?.fields).toEqual([{ path: "/source_class", code: "invalid_format" }]);
  });

  it("the 21st token within an hour is 429 for the project until the oldest one leaves the window", async () => {
    for (let index = 0; index < 20; index += 1) {
      expect((await issue(index % 2 === 0 ? "production" : "staging")).status).toBe(201);
      vi.setSystemTime(NOW.getTime() + (index + 1) * 60_000);
    }
    const limited = await issue();
    expect(limited.status).toBe(429);
    // The oldest was issued at 10:00, the clock says 10:20: it leaves the window in 40 minutes.
    expect(limited.headers.get("Retry-After")).toBe("2400");
    expect(await limited.json()).toMatchObject({ code: "rate_limited", scope: "project" });
    vi.setSystemTime(NOW.getTime() + HOUR);
    expect((await issue()).status).toBe(201);
  });

  it("an issued token is an active check of its environment until it expires", async () => {
    await issue("production", "trusted_server");
    expect((await readDiagnostics()).active_checks).toContainEqual({ source_class: "trusted_server", expires_at: "2026-11-11T10:15:00.000Z" });
    expect((await readDiagnostics("staging")).active_checks).not.toContainEqual(expect.objectContaining({ expires_at: "2026-11-11T10:15:00.000Z" }));
    vi.setSystemTime(NOW.getTime() + 15 * 60_000);
    expect((await readDiagnostics()).active_checks).not.toContainEqual(expect.objectContaining({ expires_at: "2026-11-11T10:15:00.000Z" }));
  });

  it("a new token of the same source class replaces the active one", async () => {
    await issue();
    vi.setSystemTime(NOW.getTime() + 60_000);
    await issue();
    const browserChecks = (await readDiagnostics()).active_checks.filter((check) => check.source_class === "public_browser");
    expect(browserChecks).toEqual([{ source_class: "public_browser", expires_at: "2026-11-11T10:16:00.000Z" }]);
  });
});

describe("mock diagnostics", () => {
  it("answers the status of mlk_reference, or the contract case it names", async () => {
    setCookie("mlk_reference", "no_traffic");
    expect((await readDiagnostics()).status).toBe("no_traffic");
    setCookie("mlk_reference", "diag-rejected-token-expired");
    expect(await readDiagnostics()).toEqual(tokenExpired);
    setCookie("mlk_reference", "error");
    expect((await request("GET", "/diagnostics?environment=production")).status).toBe(503);
  });

  it("an error case of a diagnostics operation answers that operation only", async () => {
    setCookie(REPORT_ERROR_COOKIE, "err-diagnostics-restoring");
    const restoring = await request("GET", "/diagnostics?environment=production");
    expect(restoring.status).toBe(503);
    expect(restoring.headers.get("Retry-After")).toBe("1");
    expect((await issue()).status).toBe(201);
    expect((await request("GET", "/reports/overview?environment=production&from=2026-11-01&to=2026-11-07")).status).toBe(200);

    setCookie(REPORT_ERROR_COOKIE, "err-diag-token-insufficient-role");
    expect((await issue()).status).toBe(403);
    expect((await request("GET", "/diagnostics?environment=production")).status).toBe(200);
  });
});

describe("mock project domains", () => {
  it("mlk_project_domains chooses the settings by domain count until the project saves its own", async () => {
    setCookie(PROJECT_DOMAINS_COOKIE, "3");
    const answer = await request("GET", "/settings");
    expect(await answer.json()).toEqual(settingsWithThreeDomains);
    expect(answer.headers.get("ETag")).toBe("\"3\"");
    setCookie(PROJECT_DOMAINS_COOKIE, "0");
    expect(((await (await request("GET", "/settings")).json()) as Schemas["ProjectSettings"]).domains).toEqual([]);
  });
});
