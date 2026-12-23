// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ApiError } from "@/lib/api/errors";
import { createApiClient } from "@/lib/api/client";
import { changePlan, createCheckout, createPaymentIntents, isRepeatable, keepOrganizationData } from "@/lib/billing/billing-actions";
import { CHECKOUT_POLL_MS, CHECKOUT_POLL_WINDOW_MS, useCheckoutStatus, useSubscription, useUsage } from "@/lib/billing/billing-queries";
import { CacheEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { createServices, ServicesContext, type AppServices } from "@/lib/services";
import type * as AccessLoss from "@/lib/session/access-loss";

import { billingErrorOf, checkoutOf, subscriptionOf, usageOf } from "../../fixtures/dto/billing";
import { mockSession } from "../../fixtures/dto/session";

const navigation = vi.hoisted(() => vi.fn());
vi.mock("@/lib/session/access-loss", async (importOriginal) => {
  const actual = await importOriginal<typeof AccessLoss>();
  return { ...actual, handleAccessLoss: (reason: Parameters<typeof actual.handleAccessLoss>[0], deps: Parameters<typeof actual.handleAccessLoss>[1], options: Parameters<typeof actual.handleAccessLoss>[2]) => actual.handleAccessLoss(reason, { ...deps, navigate: navigation }, options) };
});

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

interface Sent { readonly method: string; readonly path: string; readonly key: string | null }

/** `answer` decides per request; `/v1/orgs` answers with `role` for ORG. */
function setup(answer: (path: string, count: number) => Response, role: string | null = "owner") {
  const sent: Sent[] = [];
  const fetchImpl = vi.fn((request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    if (path === "/v1/orgs") {
      return role === null ? new Promise<Response>(() => undefined) : Promise.resolve(Response.json({ items: [{ ...mockSession.organizations[0], role }] }));
    }
    sent.push({ method: request.method, path, key: request.headers.get("Idempotency-Key") });
    return Promise.resolve(answer(path, sent.filter((item) => item.path === path).length));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={services}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { sent, services, queryClient, wrapper };
}

const asJson = (body: unknown, status = 200, headers: Record<string, string> = {}) => Response.json(body, { status, headers });

afterEach(() => { cleanup(); vi.useRealTimers(); navigation.mockClear(); vi.unstubAllGlobals(); });

describe("useSubscription: owner only (Q-8)", () => {
  it("an owner reads the subscription once", async () => {
    const { sent, wrapper } = setup(() => asJson(subscriptionOf("sub-active")));
    const { result } = renderHook(() => useSubscription(ORG), { wrapper });
    await waitFor(() => expect(result.current.query.data?.state).toBe("active"));
    expect(result.current.isOwner).toBe(true);
    expect(sent.filter((item) => item.path.endsWith("/subscription"))).toHaveLength(1);
  });

  it.each(["admin", "viewer"])("an %s sends no request at all", async (role) => {
    const { sent, wrapper } = setup(() => asJson(subscriptionOf("sub-active")), role);
    const { result } = renderHook(() => useSubscription(ORG), { wrapper });
    await waitFor(() => expect(result.current.isOwner).toBe(false));
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
    expect(sent).toEqual([]);
    expect(result.current.query.fetchStatus).toBe("idle");
  });

  it("nothing is read while the role is still unknown", async () => {
    const { sent, wrapper } = setup(() => asJson(subscriptionOf("sub-active")), null);
    const { result } = renderHook(() => useSubscription(ORG), { wrapper });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
    expect(result.current.isOwner).toBeNull();
    expect(sent).toEqual([]);
  });
});

describe("billing reads and a revoked membership", () => {
  class SilentChannel { onmessage = null; postMessage() { /* other tabs are not part of this test */ } close() { /* nothing to release */ } }
  beforeEach(() => { vi.stubGlobal("BroadcastChannel", SilentChannel); });

  function Usage() {
    useUsage(ORG);
    return null;
  }

  it("403 not_member drops the organization's billing data and leaves for the organization picker", async () => {
    const services = createServices(() => Promise.resolve(asJson(billingErrorOf("change-not-member"), 403)), "https://app.test/api");
    services.queryClient.setQueryData(["session"], mockSession);
    services.queryClient.setQueryData(queryKeys.subscription(ORG), subscriptionOf("sub-active"));
    render(<ServicesContext value={services}><QueryClientProvider client={services.queryClient}><Usage /></QueryClientProvider></ServicesContext>);
    await waitFor(() => expect(navigation).toHaveBeenCalledWith("/"));
    expect(services.queryClient.getQueryData(queryKeys.subscription(ORG))).toBeUndefined();
    expect(services.queryClient.getQueryData(queryKeys.usage(ORG))).toBeUndefined();
    services.queryClient.clear();
  });
});

describe("payment intents and Idempotency-Key", () => {
  const unavailable = new ApiError(503, "billing_restoring", "restoring", { retryAfterMs: 120_000 });

  it.each([
    ["a network failure", new TypeError("fetch failed"), true],
    ["503", unavailable, true],
    ["429", new ApiError(429, "rate_limited", "later"), true],
    ["403 reauth_required", new ApiError(403, "reauth_required", "password"), true],
    ["409 invalid_state", new ApiError(409, "invalid_state", "state"), false],
    ["422", new ApiError(422, "validation_failed", "plan"), false],
    ["403 insufficient_role", new ApiError(403, "insufficient_role", "role"), false],
  ])("%s repeatable: %s", (_name, error, expected) => {
    expect(isRepeatable(error)).toBe(expected);
  });

  it("keeps one key per intent until it settles", () => {
    let next = 0;
    const intents = createPaymentIntents(() => `key-${++next}`);
    expect(intents.keyFor("checkout:paid_1m")).toBe("key-1");
    intents.settle("checkout:paid_1m", unavailable);
    expect(intents.keyFor("checkout:paid_1m")).toBe("key-1");
    expect(intents.keyFor("checkout:paid_5m")).toBe("key-2");
    intents.settle("checkout:paid_5m");
    expect(intents.keyFor("checkout:paid_5m")).toBe("key-3");
    intents.settle("checkout:paid_5m", new ApiError(409, "invalid_state", "state"));
    expect(intents.keyFor("checkout:paid_5m")).toBe("key-4");
  });

  it("createCheckout repeats a 503 with the same UUID and stores the checkout", async () => {
    const created = checkoutOf("create-new");
    const { sent, services, queryClient } = setup((_path, count) => (count === 1 ? asJson(billingErrorOf("create-billing-restoring"), 503, { "Retry-After": "1" }) : asJson(created, 201)));
    const intents = createPaymentIntents();
    await expect(createCheckout(services, intents, ORG, "paid_1m")).rejects.toMatchObject({ code: "billing_restoring" });
    await expect(createCheckout(services, intents, ORG, "paid_1m")).resolves.toEqual(created);
    const posts = sent.filter((item) => item.method === "POST");
    expect(posts).toHaveLength(2);
    expect(posts[0]?.key).toMatch(UUID);
    expect(posts[1]?.key).toBe(posts[0]?.key);
    expect(queryClient.getQueryData(queryKeys.checkout(ORG, created.id))).toEqual(created);
    await createCheckout(services, intents, ORG, "paid_1m");
    expect(sent.at(-1)?.key).not.toBe(posts[0]?.key);
  });

  it("changePlan stores the subscription it answers with and reads usage again", async () => {
    const accepted = subscriptionOf("change-keep-current-plan");
    const { sent, services, queryClient } = setup(() => asJson(accepted, 202));
    queryClient.setQueryData(queryKeys.usage(ORG), usageOf("usage-paid"));
    await expect(changePlan(services, createPaymentIntents(), ORG, "paid_5m")).resolves.toEqual(accepted);
    expect(sent[0]).toMatchObject({ method: "POST", path: `/v1/orgs/${ORG}/subscription/change` });
    expect(sent[0]?.key).toMatch(UUID);
    expect(queryClient.getQueryData(queryKeys.subscription(ORG))).toEqual(accepted);
    expect(queryClient.getQueryState(queryKeys.usage(ORG))?.isInvalidated).toBe(true);
  });

  it("keepOrganizationData is not a payment: no key", async () => {
    const kept = subscriptionOf("sub-none-trial-expired-kept");
    const { sent, services, queryClient } = setup(() => asJson(kept));
    await keepOrganizationData(services, ORG);
    expect(sent).toEqual([{ method: "POST", path: `/v1/orgs/${ORG}/keep-data`, key: null }]);
    expect(queryClient.getQueryData(queryKeys.subscription(ORG))).toEqual(kept);
  });
});

describe("useCheckoutStatus", () => {
  const pending = checkoutOf("checkout-pending");
  const completed = { ...pending, state: "completed" as const, url: null };
  const polls = (sent: readonly Sent[]) => sent.filter((item) => item.path.includes("/checkouts/")).length;

  beforeEach(() => { vi.useFakeTimers({ shouldAdvanceTime: true }); });

  it("polls a pending checkout every 3 s and stops when the backend settles it", async () => {
    const { sent, wrapper } = setup((_path, count) => asJson(count < 3 ? pending : completed));
    const { result } = renderHook(() => useCheckoutStatus(ORG, pending.id), { wrapper });
    await waitFor(() => expect(result.current.query.data?.state).toBe("pending"));
    await act(async () => { await vi.advanceTimersByTimeAsync(CHECKOUT_POLL_MS * 2); });
    await waitFor(() => expect(result.current.query.data?.state).toBe("completed"));
    const settled = polls(sent);
    await act(async () => { await vi.advanceTimersByTimeAsync(CHECKOUT_POLL_MS * 5); });
    expect(polls(sent)).toBe(settled);
    expect(result.current.stopped).toBe(false);
  });

  it("stops after 10 minutes of pending and restarts on request", async () => {
    const { sent, wrapper } = setup(() => asJson(pending));
    const { result } = renderHook(() => useCheckoutStatus(ORG, pending.id), { wrapper });
    await waitFor(() => expect(result.current.query.data?.state).toBe("pending"));
    await act(async () => { await vi.advanceTimersByTimeAsync(CHECKOUT_POLL_WINDOW_MS + CHECKOUT_POLL_MS); });
    expect(result.current.stopped).toBe(true);
    const stoppedAt = polls(sent);
    await act(async () => { await vi.advanceTimersByTimeAsync(CHECKOUT_POLL_MS * 5); });
    expect(polls(sent)).toBe(stoppedAt);
    act(() => { result.current.restart(); });
    await waitFor(() => expect(polls(sent)).toBe(stoppedAt + 1));
    expect(result.current.stopped).toBe(false);
  });

  it("asks nothing without a checkout id", async () => {
    const { sent, wrapper } = setup(() => asJson(pending));
    renderHook(() => useCheckoutStatus(ORG, null), { wrapper });
    await act(async () => { await vi.advanceTimersByTimeAsync(CHECKOUT_POLL_MS * 2); });
    expect(sent).toEqual([]);
  });
});
