// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { components } from "@/lib/api/schema.gen";
import { MOCK_PROVIDER_ORIGIN } from "@/lib/billing/provider-origins";
import { BILLING_CASE_COOKIE, BILLING_SEED_COOKIE, CHECKOUT_OUTCOME_COOKIE, CONFIRM_AFTER_POLLS } from "@/mocks/billing";
import { MOCK_CSRF_TOKEN, MOCK_ORG_ID, MOCK_SECOND_ORG_ID } from "@/mocks/data";
import { ROLE_COOKIE } from "@/mocks/management";
import { readState, writeState } from "@/mocks/state";
import { createMockFetch } from "@/mocks/transport";

import { billingCases, planCatalog, usageOf, type BillingCase } from "../../fixtures/dto/billing";

type Schemas = components["schemas"];

const initial = readState();
const fetchMock = createMockFetch();
const NOW = new Date("2026-12-15T10:00:00Z");
const FOREIGN = "org_01j3tw4000e008000000000099";
let keys = 0;
const newKey = () => `0b6f9a52-3c1d-4e8f-9a7b-${String(++keys).padStart(12, "0")}`;

function call(method: string, path: string, options: { readonly body?: unknown; readonly key?: string | null; readonly org?: string } = {}): Promise<Response> {
  const headers: Record<string, string> = { "Content-Type": "application/json", "X-CSRF-Token": MOCK_CSRF_TOKEN };
  if (options.key !== null && method === "POST" && !path.endsWith("keep-data")) headers["Idempotency-Key"] = options.key ?? newKey();
  const base = path.startsWith("/v1/") ? "" : `/v1/orgs/${options.org ?? MOCK_ORG_ID}`;
  return fetchMock(new Request(`http://localhost/api${base}${path}`, { method, headers, ...(options.body === undefined ? {} : { body: JSON.stringify(options.body) }) }));
}
const json = async <T>(answer: Promise<Response>): Promise<T> => (await (await answer).json()) as T;
const subscription = () => json<Schemas["Subscription"]>(call("GET", "/subscription"));
const checkout = (planId: string, key?: string) => call("POST", "/subscription/checkout", { body: { plan_id: planId }, ...(key === undefined ? {} : { key }) });
const change = (planId: string) => call("POST", "/subscription/change", { body: { plan_id: planId } });
const setCookie = (name: string, value: string) => { document.cookie = `${name}=${encodeURIComponent(value)}; path=/`; };
const clearCookie = (name: string) => { document.cookie = `${name}=; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT`; };
async function reauthenticate(): Promise<void> {
  const answer = await fetchMock(new Request("http://localhost/api/auth/reauth", {
    method: "POST", headers: { "Content-Type": "application/json", "X-CSRF-Token": MOCK_CSRF_TOKEN }, body: JSON.stringify({ password: "Test-only password phrase" }),
  }));
  expect(answer.status).toBe(200);
}

beforeEach(() => { sessionStorage.clear(); writeState(initial); vi.useFakeTimers({ toFake: ["Date"] }); vi.setSystemTime(NOW); });
afterEach(() => { vi.useRealTimers(); for (const name of [BILLING_CASE_COOKIE, BILLING_SEED_COOKIE, CHECKOUT_OUTCOME_COOKIE, ROLE_COOKIE]) clearCookie(name); });

/** The request that reaches a fixture case's operation. */
function requestOf(item: BillingCase): Promise<Response> {
  const body = item.body ?? { plan_id: "paid_1m" };
  switch (item.operation) {
    case "listPlans": return call("GET", "/v1/plans");
    case "getUsage": return call("GET", "/usage");
    case "getSubscription": return call("GET", "/subscription");
    case "getCheckout": return call("GET", "/subscription/checkouts/chk_01jfdc0000e00800000000c0a1");
    case "previewPlanChange": return call("GET", "/subscription/change-preview?plan_id=paid_5m");
    case "createCheckout": return call("POST", "/subscription/checkout", { body });
    case "changePlan": return call("POST", "/subscription/change", { body });
    default: throw new Error(`No request for ${item.operation}`);
  }
}

describe("mock billing: every 4-04 case is reachable", () => {
  it.each(billingCases.map((item) => [item.id, item] as const))("%s", async (id, item) => {
    setCookie(BILLING_CASE_COOKIE, id);
    const answer = await requestOf(item);
    expect(answer.status).toBe(item.status);
    expect(await answer.json()).toEqual(item.response);
    for (const [name, value] of Object.entries(item.headers)) expect(answer.headers.get(name)).toBe(value);
  });

  it("answers several chosen cases, each for its own operation", async () => {
    setCookie(BILLING_CASE_COOKIE, "sub-past-due,usage-past-due");
    expect((await subscription()).state).toBe("past_due");
    expect(await json(call("GET", "/usage"))).toEqual(usageOf("usage-past-due"));
  });
});

describe("mock billing: access", () => {
  it("refuses a foreign organization with not_member", async () => {
    expect((await call("GET", "/usage", { org: FOREIGN })).status).toBe(403);
    expect(await json(call("GET", "/subscription", { org: FOREIGN }))).toMatchObject({ code: "not_member" });
  });

  it("gives a viewer the usage but not the subscription", async () => {
    const usage = await call("GET", "/usage", { org: MOCK_SECOND_ORG_ID });
    expect(usage.status).toBe(200);
    const denied = await call("GET", "/subscription", { org: MOCK_SECOND_ORG_ID });
    expect(denied.status).toBe(403);
    expect(await denied.json()).toMatchObject({ code: "insufficient_role", details: { required_role: "owner" } });
  });

  it("follows the role cookie", async () => {
    setCookie(ROLE_COOKIE, "admin");
    expect((await call("GET", "/subscription")).status).toBe(403);
    expect((await checkout("paid_1m")).status).toBe(403);
  });

  it("serves the plan catalog to any signed-in user", async () => {
    expect(await json(call("GET", "/v1/plans"))).toEqual(planCatalog);
  });
});

describe("mock billing: checkout", () => {
  it("starts a pending checkout on the fake provider and confirms it on a later poll", async () => {
    const created = await json<Schemas["Checkout"]>(checkout("paid_1m"));
    expect(created).toMatchObject({ state: "pending", plan_id: "paid_1m", error_code: null });
    expect(created.url?.startsWith(`${MOCK_PROVIDER_ORIGIN}/checkout/`)).toBe(true);
    expect(await subscription()).toMatchObject({ state: "pending", plan_id: "paid_1m" });
    expect(await json(call("GET", "/usage"))).toEqual(usageOf("usage-pending-checkout"));

    const states: string[] = [];
    for (let poll = 0; poll < CONFIRM_AFTER_POLLS + 1; poll += 1) states.push((await json<Schemas["Checkout"]>(call("GET", `/subscription/checkouts/${created.id}`))).state);
    expect(states).toEqual([...Array<string>(CONFIRM_AFTER_POLLS - 1).fill("pending"), "completed", "completed"]);
    expect(await subscription()).toMatchObject({ state: "active", plan_id: "paid_1m" });
    expect(await json(call("GET", "/usage"))).toEqual(usageOf("usage-paid"));
  });

  it("replays the first answer to the same key and refuses the same key with another body", async () => {
    const key = newKey();
    const first = await json<Schemas["Checkout"]>(checkout("paid_1m", key));
    expect(await json(checkout("paid_1m", key))).toEqual(first);
    const reused = await checkout("paid_5m", key);
    expect(reused.status).toBe(422);
    expect(await reused.json()).toMatchObject({ details: { fields: [{ path: "header.Idempotency-Key", code: "reused" }] } });
  });

  it.each([[null, "required"], ["not-a-uuid", "invalid_format"]] as const)("refuses the key %s", async (key, code) => {
    const answer = await call("POST", "/subscription/checkout", { body: { plan_id: "paid_1m" }, key });
    expect(answer.status).toBe(422);
    expect(await answer.json()).toMatchObject({ details: { fields: [{ path: "header.Idempotency-Key", code }] } });
  });

  it("returns the live checkout for the same plan and expires it for another (A2-5, A2-13)", async () => {
    const first = await json<Schemas["Checkout"]>(checkout("paid_1m"));
    expect(await json(checkout("paid_1m"))).toEqual(first);
    const second = await json<Schemas["Checkout"]>(checkout("paid_100k"));
    expect(second.id).not.toBe(first.id);
    expect(await json(call("GET", `/subscription/checkouts/${first.id}`))).toMatchObject({ state: "expired", url: null });
    expect(await subscription()).toMatchObject({ state: "pending", plan_id: "paid_100k" });
  });

  it("starts from the live checkout of a seeded pending subscription", async () => {
    setCookie(BILLING_SEED_COOKIE, "sub-pending-live-checkout");
    expect(await json(checkout("paid_1m"))).toMatchObject({ id: "chk_01jfdc0000e00800000000c0a1", state: "pending" });
  });

  it.each([["trial", "create-not-allowed"], ["internal", "create-not-allowed"], ["paid_1m", "create-invalid-state"]])("refuses %s as %s", async (planId, id) => {
    if (id === "create-invalid-state") setCookie(BILLING_SEED_COOKIE, "sub-active");
    const expected = billingCases.find((item) => item.id === id);
    const answer = await checkout(planId);
    expect(answer.status).toBe(expected?.status);
    expect(await answer.json()).toEqual(expected?.response);
  });

  it.each([
    ["payment_failed", { state: "failed", error_code: "payment_failed" }],
    ["provider_error", { state: "failed", error_code: "provider_error" }],
    ["expired", { state: "expired", error_code: null }],
  ] as const)("`mlk_checkout_outcome=%s`: the checkout settles so, and the subscription is back in its former state (QA 4-05 M2)", async (outcome, settled) => {
    setCookie(CHECKOUT_OUTCOME_COOKIE, outcome);
    const before = await subscription();
    const created = await json<Schemas["Checkout"]>(checkout("paid_1m"));
    expect(await subscription()).toMatchObject({ state: "pending", plan_id: "paid_1m" });
    for (let poll = 0; poll < CONFIRM_AFTER_POLLS; poll += 1) await call("GET", `/subscription/checkouts/${created.id}`);
    expect(await json(call("GET", `/subscription/checkouts/${created.id}`))).toMatchObject({ ...settled, url: null });
    expect(await subscription()).toEqual(before);
    expect((await checkout("paid_1m")).status).toBe(201);
  });

  it("a declined live checkout of a seeded pending subscription leaves the trial it was paid from", async () => {
    setCookie(BILLING_SEED_COOKIE, "sub-pending-live-checkout");
    setCookie(CHECKOUT_OUTCOME_COOKIE, "payment_failed");
    for (let poll = 0; poll < CONFIRM_AFTER_POLLS; poll += 1) await call("GET", "/subscription/checkouts/chk_01jfdc0000e00800000000c0a1");
    expect(await subscription()).toMatchObject({ state: "trialing", plan_id: "trial" });
  });

  it("answers an unknown checkout with not_found", async () => {
    expect((await call("GET", "/subscription/checkouts/chk_01jfdc0000e00800000000zzzz")).status).toBe(404);
  });
});

describe("mock billing: plan changes", () => {
  beforeEach(() => { setCookie(BILLING_SEED_COOKIE, "sub-active"); });

  it.each([["paid_10m", "upgrade"], ["paid_100k", "downgrade"], ["cancel", "cancel"]])("previews %s as %s", async (planId, kind) => {
    expect(await json(call("GET", `/subscription/change-preview?plan_id=${planId}`))).toMatchObject({ plan_id: planId, kind });
  });

  it("refuses a resume without a pending cancellation and a plan outside the catalog", async () => {
    expect((await call("GET", "/subscription/change-preview?plan_id=resume")).status).toBe(409);
    expect((await call("GET", "/subscription/change-preview?plan_id=internal")).status).toBe(422);
  });

  it("asks for the password on an upgrade, answers with the old plan, then the provider confirms", async () => {
    expect(await json(change("paid_10m"))).toMatchObject({ code: "reauth_required" });
    await reauthenticate();
    expect(await json(change("paid_10m"))).toMatchObject({ plan_id: "paid_1m" });
    expect(await subscription()).toMatchObject({ plan_id: "paid_10m" });
  });

  it("cancels with step-up and resumes without it", async () => {
    expect((await change("cancel")).status).toBe(403);
    await reauthenticate();
    expect(await json(change("cancel"))).toMatchObject({ cancel_at_period_end: true, next_payment_at: null });
    writeState({ ...readState(), reauthenticated: false });
    expect(await json(change("resume"))).toMatchObject({ cancel_at_period_end: false });
  });

  it("keeps the current plan after a scheduled downgrade without the password (A2-14)", async () => {
    setCookie(BILLING_SEED_COOKIE, "sub-active-scheduled-downgrade");
    expect(await json(call("GET", "/subscription/change-preview?plan_id=paid_5m"))).toMatchObject({ kind: "resume", plan_id: "paid_5m" });
    const kept = await change("paid_5m");
    expect(kept.status).toBe(202);
    expect(await kept.json()).toMatchObject({ plan_id: "paid_5m", scheduled_plan_id: null });
  });

  it("refuses a change of a trial with invalid_state", async () => {
    setCookie(BILLING_SEED_COOKIE, "sub-trialing");
    expect(await json(change("paid_1m"))).toMatchObject({ code: "invalid_state" });
  });
});

describe("mock billing: keep data", () => {
  it("restarts the count without a key", async () => {
    setCookie(BILLING_SEED_COOKIE, "sub-canceled");
    expect(await json(call("POST", "/keep-data"))).toMatchObject({ state: "canceled", data_kept_at: NOW.toISOString() });
  });
});
