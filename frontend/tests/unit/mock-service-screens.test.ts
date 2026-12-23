// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import { MOCK_CSRF_TOKEN, MOCK_ORG_ID, mockProjectsByOrg } from "@/mocks/data";
import { EXPORT_READY_AFTER_POLLS } from "@/mocks/exports";
import { ROLE_COOKIE } from "@/mocks/management";
import { REPORT_ERROR_COOKIE } from "@/mocks/reports";
import { SERVICE_CASE_COOKIE, serviceCases, type ServiceCase } from "@/mocks/service-cases";
import { readState, writeState } from "@/mocks/state";
import { createMockFetch } from "@/mocks/transport";

import { auditFirstPage, auditLastPage } from "../../fixtures/dto/audit";
import { allErrorCases, type ErrorCase } from "../../fixtures/dto/errors";

type Schemas = components["schemas"];

const initial = readState();
const fetchMock = createMockFetch();
const NOW = new Date("2026-12-15T10:00:00Z");
const PROJECT = mockProjectsByOrg[MOCK_ORG_ID]?.items[0]?.id ?? "missing-fixture";
const ORG_PATH = `/v1/orgs/${MOCK_ORG_ID}`;
const PROJECT_PATH = `${ORG_PATH}/projects/${PROJECT}`;
const EXPORT_BODY = { environment: "production", from: "2026-11-01", to: "2026-11-30", datasets: ["overview"] } as const;
const SERVICE_OPERATIONS = new Set(["createExport", "listExports", "getExport", "downloadExport", "approvePropertyKey", "denyPropertyKey", "requestPropertyDeletion", "getPropertyDeletion", "listAuditEvents", "getRealtimeReport"]);

function call(method: string, path: string, body?: unknown): Promise<Response> {
  return fetchMock(new Request(`http://localhost/api${path}`, {
    method, headers: { "Content-Type": "application/json", "X-CSRF-Token": MOCK_CSRF_TOKEN }, ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  }));
}
const json = async <T>(answer: Promise<Response>): Promise<T> => (await (await answer).json()) as T;
const setCookie = (name: string, value: string) => { document.cookie = `${name}=${encodeURIComponent(value)}; path=/`; };
const clearCookie = (name: string) => { document.cookie = `${name}=; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT`; };
const createExport = (body: unknown = EXPORT_BODY) => call("POST", `${PROJECT_PATH}/exports`, body);
const getExport = (id: string) => json<Schemas["ExportJob"]>(call("GET", `${ORG_PATH}/exports/${id}`));
const registry = () => json<Schemas["PropertyKeyList"]>(call("GET", `${PROJECT_PATH}/properties?environment=production`));
const statusOf = async (key: string) => (await registry()).items.find((item) => item.key === key)?.status;
async function reauthenticate(): Promise<void> {
  const answer = await call("POST", "/auth/reauth", { password: "Test-only password phrase" });
  expect(answer.status).toBe(200);
}

beforeEach(() => { sessionStorage.clear(); writeState(initial); vi.useFakeTimers({ toFake: ["Date"] }); vi.setSystemTime(NOW); });
afterEach(() => { vi.useRealTimers(); for (const name of [SERVICE_CASE_COOKIE, REPORT_ERROR_COOKIE, ROLE_COOKIE]) clearCookie(name); });

/** The request that reaches an operation of the service screens. */
function requestOf(operation: string): Promise<Response> {
  switch (operation) {
    case "createExport": return createExport();
    case "listExports": return call("GET", `${ORG_PATH}/exports`);
    case "getExport": return call("GET", `${ORG_PATH}/exports/exp_01jfdc0000e00800000000x004`);
    case "downloadExport": return call("GET", `${ORG_PATH}/exports/exp_01jfdc0000e00800000000x004/file`);
    case "approvePropertyKey": return call("POST", `${PROJECT_PATH}/properties/referral_code/approve`);
    case "denyPropertyKey": return call("POST", `${PROJECT_PATH}/properties/plan/deny`);
    case "requestPropertyDeletion": return call("POST", `${PROJECT_PATH}/property-deletions`, { keys: ["coupon"] });
    case "getPropertyDeletion": return call("GET", `${PROJECT_PATH}/property-deletions/pdl_01j3tw4000e008000000000a01`);
    case "listAuditEvents": return call("GET", `${ORG_PATH}/audit`);
    case "getRealtimeReport": return call("GET", `${PROJECT_PATH}/reports/realtime?environment=production`);
    case "listPropertyKeys": return call("GET", `${PROJECT_PATH}/properties?environment=production`);
    default: throw new Error(`No request for ${operation}`);
  }
}

describe("mock service screens: every 4-13 case is reachable", () => {
  it.each(serviceCases.map((item) => [item.id, item] as const))("%s", async (id: string, item: ServiceCase) => {
    setCookie(SERVICE_CASE_COOKIE, id);
    const answer = await requestOf(item.operation);
    expect(answer.status).toBe(item.status);
    expect(await answer.json()).toEqual(item.response);
  });

  const errorCases = allErrorCases.filter((item) => SERVICE_OPERATIONS.has(item.operation));
  it("covers every error case of the service operations", () => { expect(errorCases.length).toBeGreaterThanOrEqual(13); });
  it.each(errorCases.map((item) => [item.id, item] as const))("%s", async (id: string, item: ErrorCase) => {
    setCookie(REPORT_ERROR_COOKIE, id);
    const answer = await requestOf(item.operation);
    expect(answer.status).toBe(item.status);
    expect(await answer.json()).toEqual(item.response);
    for (const [name, value] of Object.entries(item.headers)) expect(answer.headers.get(name)).toBe(value);
  });

  it("a realtime error case leaves the other reports alone", async () => {
    setCookie(REPORT_ERROR_COOKIE, "err-realtime-restoring");
    expect((await call("GET", `${PROJECT_PATH}/dimensions?environment=production`)).status).toBe(200);
  });
});

describe("mock exports", () => {
  it("moves a new job queued → running → ready, one step per poll", async () => {
    const created = await createExport();
    expect(created.status).toBe(202);
    const job = (await created.json()) as Schemas["ExportJob"];
    expect(job).toMatchObject({ state: "queued", project_id: PROJECT, request: EXPORT_BODY, finished_at: null });
    expect(job.request.timezone).toBe(mockProjectsByOrg[MOCK_ORG_ID]?.items[0]?.timezone);
    expect((await getExport(job.id)).state).toBe("running");
    const ready = await getExport(job.id);
    expect(EXPORT_READY_AFTER_POLLS).toBe(2);
    expect(ready).toMatchObject({ state: "ready", finished_at: NOW.toISOString(), expires_at: "2026-12-22T10:00:00.000Z" });
    expect(ready.size_bytes).toBeGreaterThan(0);
    expect(await getExport(job.id)).toEqual(ready);
  });

  it("returns the running job for the same parameters and refuses a third running one", async () => {
    const first = await json<Schemas["ExportJob"]>(createExport());
    expect((await json<Schemas["ExportJob"]>(createExport())).id).toBe(first.id);
    expect((await createExport({ ...EXPORT_BODY, datasets: ["goals"] })).status).toBe(202);
    const third = await createExport({ ...EXPORT_BODY, datasets: ["breakdowns"] });
    expect(third.status).toBe(429);
    expect(third.headers.get("Retry-After")).toBe("60");
    expect(await third.json()).toMatchObject({ code: "rate_limited", scope: "organization" });
  });

  it("refuses an invalid request field by field", async () => {
    const answer = await createExport({ ...EXPORT_BODY, datasets: [] });
    expect(answer.status).toBe(422);
    expect(await answer.json()).toMatchObject({ code: "validation_failed" });
  });

  it("pages the organization's jobs newest first by cursor", async () => {
    const created = await json<Schemas["ExportJob"]>(createExport());
    const first = await json<Schemas["ExportJobPage"]>(call("GET", `${ORG_PATH}/exports?limit=2`));
    expect(first.items[0]?.id).toBe(created.id);
    expect(first.next_cursor).not.toBeNull();
    const second = await json<Schemas["ExportJobPage"]>(call("GET", `${ORG_PATH}/exports?limit=2&cursor=${first.next_cursor ?? ""}`));
    expect(second.items.map((item) => item.id)).not.toContain(created.id);
    expect((await call("GET", `${ORG_PATH}/exports?cursor=forged`)).status).toBe(400);
  });

  it("downloads nothing before ready or after expiry", async () => {
    const job = await json<Schemas["ExportJob"]>(createExport());
    expect(await json(call("GET", `${ORG_PATH}/exports/${job.id}/file`))).toMatchObject({ code: "export_not_ready" });
    expect((await call("GET", `${ORG_PATH}/exports/exp_01jfdc0000e00800000000x001/file`)).status).toBe(410);
    expect((await call("GET", `${ORG_PATH}/exports/exp_missing/file`)).status).toBe(404);
  });

  it("refuses a foreign organization", async () => {
    expect(await json(call("GET", "/v1/orgs/org_01j3tw4000e008000000000099/exports"))).toMatchObject({ code: "not_member" });
  });
});

describe("mock property registry", () => {
  it("deny and approve change the key's status and the settings' lists", async () => {
    const denied = await call("POST", `${PROJECT_PATH}/properties/plan/deny`);
    expect(denied.status).toBe(200);
    const settings = (await denied.json()) as Schemas["ProjectSettings"];
    expect(settings.property_denylist).toContain("plan");
    expect(denied.headers.get("ETag")).toBe(`"${settings.config_version}"`);
    expect(await statusOf("plan")).toBe("denied");
    const approved = await json<Schemas["ProjectSettings"]>(call("POST", `${PROJECT_PATH}/properties/plan/approve`));
    expect(approved.property_denylist).not.toContain("plan");
    expect(approved.config_version).toBe(settings.config_version + 1);
    expect(await statusOf("plan")).toBe("allowed");
  });

  it("refuses a deleted key, an unknown key and a viewer", async () => {
    expect(await json(call("POST", `${PROJECT_PATH}/properties/customer_email/approve`))).toMatchObject({ code: "invalid_state" });
    expect((await call("POST", `${PROJECT_PATH}/properties/unknown_key/deny`)).status).toBe(404);
    setCookie(ROLE_COOKIE, "viewer");
    expect(await json(call("POST", `${PROJECT_PATH}/properties/plan/deny`))).toMatchObject({ code: "insufficient_role", details: { required_role: "admin" } });
  });

  it("a deletion asks for the password, hides the keys and moves hidden → purging → verifying → completed", async () => {
    const path = `${PROJECT_PATH}/property-deletions`;
    expect(await json(call("POST", path, { keys: ["coupon"] }))).toMatchObject({ code: "reauth_required" });
    await reauthenticate();
    const created = await call("POST", path, { keys: ["coupon"] });
    expect(created.status).toBe(202);
    const deletion = (await created.json()) as Schemas["PropertyDeletion"];
    expect(deletion).toMatchObject({ state: "hidden", keys: ["coupon"], requested_at: NOW.toISOString(), live_purge_deadline: "2026-12-17T10:00:00.000Z", backups_expire_by: null });
    expect(await statusOf("coupon")).toBe("deleted");
    const read = () => json<Schemas["PropertyDeletion"]>(call("GET", `${path}/${deletion.id}`));
    expect((await read()).state).toBe("purging");
    const verifying = await read();
    expect(verifying.state).toBe("verifying");
    expect(Date.parse(verifying.backups_expire_by ?? "")).toBeGreaterThan(NOW.getTime() + 35 * 86_400_000);
    const completed = await read();
    expect(completed).toMatchObject({ state: "completed", completed_at: NOW.toISOString() });
    expect(await read()).toEqual(completed);
  });

  it("allows 10 deletions a day per project", async () => {
    await reauthenticate();
    for (let index = 0; index < 10; index += 1) expect((await call("POST", `${PROJECT_PATH}/property-deletions`, { keys: ["coupon"] })).status).toBe(202);
    const refused = await call("POST", `${PROJECT_PATH}/property-deletions`, { keys: ["coupon"] });
    expect(refused.status).toBe(429);
    expect(await refused.json()).toMatchObject({ code: "deletion_rate_limited" });
  });
});

describe("mock audit", () => {
  it("an owner pages from the first page to the last", async () => {
    expect(await json(call("GET", `${ORG_PATH}/audit`))).toEqual(auditFirstPage);
    expect(await json(call("GET", `${ORG_PATH}/audit?cursor=${auditFirstPage.next_cursor ?? ""}`))).toEqual(auditLastPage);
    expect((await call("GET", `${ORG_PATH}/audit?cursor=forged`)).status).toBe(400);
  });

  it.each(["admin", "viewer"])("an %s is refused", async (role) => {
    setCookie(ROLE_COOKIE, role);
    expect(await json(call("GET", `${ORG_PATH}/audit`))).toMatchObject({ code: "insufficient_role", details: { required_role: "owner" } });
  });
});

describe("mock realtime", () => {
  it("answers in the scope asked for", async () => {
    const staging = await json<Schemas["RealtimeReport"]>(call("GET", `${PROJECT_PATH}/reports/realtime?environment=staging`));
    expect(staging.scope).toEqual({ organization_id: MOCK_ORG_ID, project_id: PROJECT, environment: "staging" });
  });
});
