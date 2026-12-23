// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import { BILLING_SEED_COOKIE } from "@/mocks/billing";
import { MOCK_CSRF_TOKEN, MOCK_ORG_ID } from "@/mocks/data";
import { DELETION_CASE_COOKIE } from "@/mocks/deletion";
import { ROLE_COOKIE } from "@/mocks/management";
import { readState, writeState } from "@/mocks/state";
import { createMockFetch } from "@/mocks/transport";

type Schemas = components["schemas"];

const initial = readState();
const fetchMock = createMockFetch();
const NOW = Date.parse("2026-12-15T10:00:00Z");
const HOUR_MS = 3_600_000;
const project = initial.projects[MOCK_ORG_ID]?.items[0];
if (!project) throw new Error("Shared project fixture missing");
const ORG_DELETION = `/v1/orgs/${MOCK_ORG_ID}/deletion`;
const PROJECT_DELETION = `/v1/orgs/${MOCK_ORG_ID}/projects/${project.id}/deletion`;

function call(method: string, path: string, body?: unknown): Promise<Response> {
  return fetchMock(new Request(`http://localhost/api${path}`, {
    method, headers: { "Content-Type": "application/json", "X-CSRF-Token": MOCK_CSRF_TOKEN }, ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  }));
}
const json = async <T>(answer: Promise<Response>): Promise<T> => (await (await answer).json()) as T;
const setCookie = (name: string, value: string) => { document.cookie = `${name}=${encodeURIComponent(value)}; path=/`; };
const clearCookie = (name: string) => { document.cookie = `${name}=; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT`; };
async function reauthenticate(): Promise<void> {
  expect((await call("POST", "/auth/reauth", { password: "Test-only password phrase" })).status).toBe(200);
}
const organizationOf = async () => (await json<Schemas["CurrentSession"]>(call("GET", "/session"))).organizations.find((item) => item.id === MOCK_ORG_ID);
const projectOf = async () => (await json<Schemas["ProjectList"]>(call("GET", `/v1/orgs/${MOCK_ORG_ID}/projects`))).items.find((item) => item.id === project.id);

beforeEach(() => { sessionStorage.clear(); writeState(initial); vi.useFakeTimers({ toFake: ["Date"] }); vi.setSystemTime(NOW); });
afterEach(() => { vi.useRealTimers(); for (const name of [DELETION_CASE_COOKIE, ROLE_COOKIE, BILLING_SEED_COOKIE]) clearCookie(name); });

describe("mock deletion routes", () => {
  it("no deletion: GET is 404 and a cancel is 409 invalid_lifecycle_state", async () => {
    expect((await call("GET", ORG_DELETION)).status).toBe(404);
    expect(await json(call("DELETE", ORG_DELETION))).toMatchObject({ code: "invalid_lifecycle_state" });
  });

  it("a request needs the password, repeats too; it schedules for 7 days and the session follows", async () => {
    expect(await json(call("POST", ORG_DELETION))).toMatchObject({ code: "reauth_required" });
    await reauthenticate();
    const created = await call("POST", ORG_DELETION);
    expect(created.status).toBe(202);
    const deletion = await created.json() as Schemas["Deletion"];
    expect(deletion).toMatchObject({ state: "deleting.scheduled", requested_by: { kind: "user" }, target: { type: "organization", id: MOCK_ORG_ID } });
    expect(Date.parse(deletion.purge_after) - NOW).toBe(7 * 24 * HOUR_MS);
    expect(await organizationOf()).toMatchObject({ lifecycle_state: "deleting.scheduled", deletion: { purge_after: deletion.purge_after } });
    const repeated = await call("POST", ORG_DELETION);
    expect(repeated.status).toBe(200);
    expect(await repeated.json()).toEqual(deletion);
  });

  it("roles: an organization needs its owner, a project an owner or admin", async () => {
    await reauthenticate();
    setCookie(ROLE_COOKIE, "admin");
    expect(await json(call("POST", ORG_DELETION))).toMatchObject({ code: "insufficient_role", details: { required_role: "owner" } });
    expect((await call("POST", PROJECT_DELETION)).status).toBe(202);
    setCookie(ROLE_COOKIE, "viewer");
    expect(await json(call("DELETE", PROJECT_DELETION))).toMatchObject({ code: "insufficient_role", details: { required_role: "admin" } });
  });

  it("a cancel restores the project; its deletion is gone", async () => {
    await reauthenticate();
    await call("POST", PROJECT_DELETION);
    expect(await projectOf()).toMatchObject({ lifecycle_state: "deleting.scheduled" });
    const cancelled = await call("DELETE", PROJECT_DELETION);
    expect(cancelled.status).toBe(200);
    expect(await cancelled.json()).toMatchObject({ state: "active" });
    expect(await projectOf()).toMatchObject({ lifecycle_state: "active", deletion: null });
    expect((await call("GET", PROJECT_DELETION)).status).toBe(404);
  });

  it("cancel-unavailable: 503 with Retry-After, the deletion postponed by 72 h with cancel_pending_at", async () => {
    await reauthenticate();
    await call("POST", ORG_DELETION);
    setCookie(DELETION_CASE_COOKIE, "cancel-unavailable");
    vi.setSystemTime(NOW + HOUR_MS);
    const refused = await call("DELETE", ORG_DELETION);
    expect(refused.status).toBe(503);
    expect(refused.headers.get("Retry-After")).toBe("30");
    const read = await json<Schemas["Deletion"]>(call("GET", ORG_DELETION));
    expect(read).toMatchObject({ state: "deleting.scheduled", cancel_pending_at: new Date(NOW + HOUR_MS).toISOString() });
    expect(Date.parse(read.purge_after)).toBe(NOW + 7 * 24 * HOUR_MS);
    vi.setSystemTime(NOW + 6 * 24 * HOUR_MS);
    await call("DELETE", ORG_DELETION);
    expect(Date.parse((await json<Schemas["Deletion"]>(call("GET", ORG_DELETION))).purge_after)).toBe(NOW + 9 * 24 * HOUR_MS);
    expect((await organizationOf())?.deletion?.cancel_pending_at).toBe(new Date(NOW + 6 * 24 * HOUR_MS).toISOString());
  });

  it("rate-limited: a new project deletion is 429 deletion_rate_limited with Retry-After", async () => {
    await reauthenticate();
    setCookie(DELETION_CASE_COOKIE, "rate-limited");
    const refused = await call("POST", PROJECT_DELETION);
    expect(refused.status).toBe(429);
    expect(refused.headers.get("Retry-After")).toBe("3600");
    expect(await refused.json()).toMatchObject({ code: "deletion_rate_limited" });
    expect(await projectOf()).toMatchObject({ lifecycle_state: "active" });
  });

  it("system: the automatic deletion; its cancel keeps the data (data_kept_at)", async () => {
    setCookie(BILLING_SEED_COOKIE, "sub-none-trial-expired-kept");
    setCookie(DELETION_CASE_COOKIE, "system");
    await reauthenticate();
    expect(await json(call("POST", ORG_DELETION))).toMatchObject({ requested_by: { kind: "system" } });
    vi.setSystemTime(NOW + HOUR_MS);
    expect((await call("DELETE", ORG_DELETION)).status).toBe(200);
    expect(await organizationOf()).toMatchObject({ lifecycle_state: "active", deletion: null });
    const subscription = await json<Schemas["Subscription"]>(call("GET", `/v1/orgs/${MOCK_ORG_ID}/subscription`));
    expect(subscription.data_kept_at).toBe(new Date(NOW + HOUR_MS).toISOString());
  });

  it.each([
    ["fenced", { state: "deleting.fenced", backups_expire_by: null }],
    ["verifying", { state: "deleting.verifying", backups_expire_by: new Date(NOW + (7 * 24 + 48 + 35 * 24) * HOUR_MS).toISOString() }],
  ] as const)("%s: read past the fence, and the cancel is 409 deletion_not_cancellable", async (id, expected) => {
    await reauthenticate();
    await call("POST", PROJECT_DELETION);
    setCookie(DELETION_CASE_COOKIE, id);
    const read = await json<Schemas["Deletion"]>(call("GET", PROJECT_DELETION));
    expect(read).toMatchObject({ ...expected, fenced_at: new Date(NOW + 7 * 24 * HOUR_MS).toISOString(), live_purge_deadline: new Date(NOW + (7 * 24 + 48) * HOUR_MS).toISOString() });
    expect(await json(call("DELETE", PROJECT_DELETION))).toMatchObject({ code: "deletion_not_cancellable" });
  });
});
