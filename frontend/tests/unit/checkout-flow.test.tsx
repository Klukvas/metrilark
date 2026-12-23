// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CheckoutStart } from "@/components/billing/checkout-start";
import { CheckoutStatus } from "@/components/billing/checkout-status";
import { PendingOtherPlan } from "@/components/billing/pending-other-plan";
import { SubscriptionCheckout } from "@/components/billing/subscription-checkout";
import { PAYMENT_OFF_TEXT, REFUSED_TEXT } from "@/components/billing/use-checkout-leave";
import { actionErrorText } from "@/lib/actions/messages";
import { waitText } from "@/lib/actions/wait-text";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { browserNavigation, type CheckoutNavigation } from "@/lib/billing/checkout-navigation";
import { planDisplayName } from "@/lib/billing/plan-name";
import { MOCK_PROVIDER_ORIGIN } from "@/lib/billing/provider-origins";
import { queryKeys } from "@/lib/query/keys";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { HOSTILE_SCRIPT_URL } from "../../e2e-shared/hostile-strings";
import { billingCase, billingCases, checkoutOf, planCatalog, subscriptionOf } from "../../fixtures/dto/billing";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";

type Schemas = components["schemas"];
type Plan = Schemas["Plan"];
type Answer = (method: string, path: string) => Response | undefined;

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const ORIGINS = [MOCK_PROVIDER_ORIGIN];
const CREATE_PATH = `/v1/orgs/${ORG}/subscription/checkout`;
const checkoutPath = (id: string) => `/v1/orgs/${ORG}/subscription/checkouts/${id}`;
const LIVE_ID = "chk_01jfdc0000e00800000000c0a1";

beforeEach(() => { vi.spyOn(console, "warn").mockImplementation(() => undefined); });
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

const fixtureAnswer = (id: string): Response => {
  const item = billingCase(id);
  return Response.json(item.response, { status: item.status, headers: item.headers ?? {} });
};
const errorOf = (id: string): ApiError => {
  const item = billingCase(id);
  return new ApiError(item.status, (item.response as { readonly code: ApiError["code"] }).code, "");
};

function planOf(id: string): Plan {
  const plan = planCatalog.items.find((item) => item.id === id);
  const paid = planCatalog.items.find((item) => item.id === "paid_1m");
  if (paid === undefined) throw new Error("plans-catalog has no paid_1m");
  // `internal` is no catalog plan: the server refuses it (422), the screen only shows the refusal.
  return plan ?? { ...paid, id, name: id };
}

function fakeNavigation() {
  return {
    markReturn: vi.fn<CheckoutNavigation["markReturn"]>(),
    assign: vi.fn<CheckoutNavigation["assign"]>(),
    reportRefusal: vi.fn<CheckoutNavigation["reportRefusal"]>(),
  } satisfies CheckoutNavigation;
}

function services(answer: Answer) {
  const posts: unknown[] = [];
  const reads: string[] = [];
  const loseAccess = vi.fn();
  const fetchImpl = vi.fn(async (request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    if (path === "/v1/orgs") return Response.json({ items: [{ ...mockSession.organizations[0], role: "owner" }] });
    if (path === "/v1/plans") return Response.json(planCatalog);
    if (request.method === "POST") posts.push(await request.clone().json());
    else reads.push(path);
    return answer(request.method, path) ?? Response.json({ code: "not_found", message: "Нет такого пути." }, { status: 404 });
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const value: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={value}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>;
  return { posts, reads, loseAccess, queryClient, wrapper };
}

const creating = (caseId: string): Answer => (method, path) => (method === "POST" && path === CREATE_PATH ? fixtureAnswer(caseId) : undefined);

function expectWait(retryAfterSeconds: number): void {
  const shown = screen.getByText(/^Осталось .+\.$/u).textContent;
  expect([retryAfterSeconds + 1, retryAfterSeconds, retryAfterSeconds - 1].map((seconds) => `Осталось ${waitText(seconds)}.`)).toContain(shown);
}

const GET_CASES = billingCases.filter((item) => item.operation === "getCheckout").map((item) => item.id);
const CREATED = billingCases.filter((item) => item.operation === "createCheckout" && item.status === 201).map((item) => item.id);

describe("every case of checkout.json", () => {
  it("has the nineteen cases", () => {
    expect(billingCases.filter((item) => item.operation === "getCheckout" || item.operation === "createCheckout")).toHaveLength(19);
    expect(GET_CASES).toHaveLength(7);
    expect(CREATED).toHaveLength(4);
  });

  it.each(CREATED)("%s: the return address gets ?checkout=, then the checked href is opened", async (id) => {
    const checkout = checkoutOf(id);
    const navigation = fakeNavigation();
    const { posts, wrapper } = services(creating(id));
    render(<CheckoutStart organizationId={ORG} origins={ORIGINS} navigation={navigation} plan={planOf("paid_1m")} />, { wrapper });
    fireEvent.click(screen.getByRole("button", { name: "Выбрать тариф 1 млн событий в месяц" }));
    await waitFor(() => { expect(navigation.assign).toHaveBeenCalledWith(checkout.url); });
    expect(navigation.markReturn).toHaveBeenCalledWith(checkout.id);
    expect(navigation.markReturn.mock.invocationCallOrder[0]).toBeLessThan(navigation.assign.mock.invocationCallOrder[0] ?? 0);
    expect(posts).toEqual([{ plan_id: "paid_1m" }]);
  });

  it.each([
    ["create-not-allowed", "internal", "Этот тариф нельзя выбрать."],
    ["create-trial-not-allowed", "trial", "Этот тариф нельзя выбрать."],
    ["create-invalid-state", "paid_5m", actionErrorText(errorOf("create-invalid-state"), "createCheckout")],
    ["create-insufficient-role", "paid_1m", "Недостаточно прав: подпиской управляет владелец организации."],
  ])("%s: the reason, nothing is opened", async (id, planId, text) => {
    const navigation = fakeNavigation();
    const { wrapper } = services(creating(id));
    render(<CheckoutStart organizationId={ORG} origins={ORIGINS} navigation={navigation} plan={planOf(planId)} />, { wrapper });
    fireEvent.click(screen.getByRole("button", { name: `Выбрать тариф ${planDisplayName(planOf(planId))}` }));
    expect(await screen.findByText(text)).toBeTruthy();
    expect(navigation.assign).not.toHaveBeenCalled();
  });

  it.each([
    ["create-billing-restoring", 120],
    ["create-rate-limited", 1260],
    ["create-provider-unavailable", 30],
  ])("%s: the reason and the button waits Retry-After", async (id, retryAfter) => {
    const navigation = fakeNavigation();
    const { posts, wrapper } = services(creating(id));
    render(<CheckoutStart organizationId={ORG} origins={ORIGINS} navigation={navigation} plan={planOf("paid_1m")} />, { wrapper });
    fireEvent.click(screen.getByRole("button", { name: "Выбрать тариф 1 млн событий в месяц" }));
    expect(await screen.findByText(actionErrorText(errorOf(id), "createCheckout"))).toBeTruthy();
    expectWait(retryAfter);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Выбрать тариф 1 млн событий в месяц" }).disabled).toBe(true);
    expect(posts).toHaveLength(1);
    expect(navigation.assign).not.toHaveBeenCalled();
  });

  it("create-not-member: the tab loses access", async () => {
    const { loseAccess, wrapper } = services(creating("create-not-member"));
    render(<CheckoutStart organizationId={ORG} origins={ORIGINS} navigation={fakeNavigation()} plan={planOf("paid_1m")} />, { wrapper });
    fireEvent.click(screen.getByRole("button", { name: "Выбрать тариф 1 млн событий в месяц" }));
    await waitFor(() => { expect(loseAccess).toHaveBeenCalledWith("not_member"); });
  });

  const renderStatus = (caseId: string, navigation = fakeNavigation(), answer?: Answer) => {
    const checkoutId = checkoutOf(caseId === "checkout-not-found" ? "checkout-pending" : caseId).id;
    const harness = services(answer ?? ((method, path) => {
      if (path === checkoutPath(checkoutId)) return fixtureAnswer(caseId);
      return method === "POST" && path === CREATE_PATH ? fixtureAnswer("create-new") : undefined;
    }));
    const view = render(<CheckoutStatus organizationId={ORG} origins={ORIGINS} navigation={navigation} checkoutId={checkoutId} />, { wrapper: harness.wrapper });
    return { ...harness, navigation, view };
  };

  it("checkout-pending: «Ждём подтверждения оплаты» and the page opens again through the check", async () => {
    const { navigation } = renderStatus("checkout-pending");
    expect((await screen.findByText("Ждём подтверждения оплаты.")).getAttribute("role")).toBe("status");
    fireEvent.click(screen.getByRole("button", { name: "Открыть страницу оплаты" }));
    expect(navigation.assign).toHaveBeenCalledWith(checkoutOf("checkout-pending").url);
  });

  it("checkout-completed: confirmed; the subscription and usage are read again", async () => {
    const { queryClient } = renderStatus("checkout-completed");
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    expect(await screen.findByText("Оплата подтверждена.")).toBeTruthy();
    await waitFor(() => {
      const keys = invalidate.mock.calls.map(([filters]) => JSON.stringify(filters?.queryKey));
      expect(keys).toEqual(expect.arrayContaining([JSON.stringify(queryKeys.subscription(ORG)), JSON.stringify(queryKeys.usage(ORG))]));
    });
  });

  it.each([
    ["checkout-failed-payment", "Оплата отклонена. Проверьте способ оплаты и попробуйте снова."],
    ["checkout-failed-provider", "Ошибка провайдера оплаты. Повторите позже."],
    ["checkout-expired", "Сессия оплаты истекла."],
    ["checkout-expired-before-timer", "Сессия оплаты истекла."],
  ])("%s: the failure by its reason, never a success; «Оплатить снова» pays the same plan", async (id, text) => {
    const { navigation, posts } = renderStatus(id);
    expect((await screen.findByText(text)).getAttribute("role")).toBe("alert");
    expect(screen.queryByText(/подтверждена/u)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Оплатить снова" }));
    await waitFor(() => { expect(navigation.assign).toHaveBeenCalledWith(checkoutOf("create-new").url); });
    expect(posts).toEqual([{ plan_id: checkoutOf(id).plan_id }]);
  });

  // QA 4-05 M2: a failed or expired checkout makes the subscription visible in its former state again.
  it.each(["checkout-failed-payment", "checkout-failed-provider", "checkout-expired", "checkout-expired-before-timer"])("%s: the subscription and usage are read again too", async (id) => {
    const { queryClient } = renderStatus(id);
    const invalidate = vi.spyOn(queryClient, "invalidateQueries");
    await screen.findByRole("button", { name: "Оплатить снова" });
    await waitFor(() => {
      const keys = invalidate.mock.calls.map(([filters]) => JSON.stringify(filters?.queryKey));
      expect(keys).toEqual(expect.arrayContaining([JSON.stringify(queryKeys.subscription(ORG)), JSON.stringify(queryKeys.usage(ORG))]));
    });
  });

  it("a decline that arrives while polling: the cached pending subscription is read again", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const live = checkoutOf("checkout-pending");
    const declined = checkoutOf("checkout-failed-payment");
    let reads = 0;
    const harness = services((_method, path) => {
      if (path === checkoutPath(live.id)) return Response.json(reads++ === 0 ? live : { ...declined, id: live.id });
      if (path === `/v1/orgs/${ORG}/subscription`) return Response.json(subscriptionOf(reads > 1 ? "sub-trialing" : "sub-pending-live-checkout"));
      return undefined;
    });
    harness.queryClient.setQueryData(queryKeys.subscription(ORG), subscriptionOf("sub-pending-live-checkout"));
    render(<CheckoutStatus organizationId={ORG} origins={ORIGINS} navigation={fakeNavigation()} checkoutId={live.id} />, { wrapper: harness.wrapper });
    expect(await screen.findByText("Ждём подтверждения оплаты.")).toBeTruthy();
    await act(async () => { await vi.advanceTimersByTimeAsync(3_500); });
    expect(await screen.findByText("Оплата отклонена. Проверьте способ оплаты и попробуйте снова.")).toBeTruthy();
    await waitFor(() => { expect(harness.queryClient.getQueryState(queryKeys.subscription(ORG))?.isInvalidated).toBe(true); });
  });

  it("still pending after 10 minutes: polling stops and the screen says so; «Проверить статус» starts it again (QA 4-05 m7)", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    renderStatus("checkout-pending");
    expect(await screen.findByText("Ждём подтверждения оплаты.")).toBeTruthy();
    expect(screen.queryByText(/Автоматическая проверка остановлена/u)).toBeNull();
    await act(async () => { await vi.advanceTimersByTimeAsync(10 * 60_000 + 1_000); });
    expect(await screen.findByText("Автоматическая проверка остановлена: прошло 10 минут. Нажмите «Проверить статус».")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Проверить статус" }));
    await waitFor(() => { expect(screen.queryByText(/Автоматическая проверка остановлена/u)).toBeNull(); });
  });

  it("checkout-not-found: «Оплата не найдена»", async () => {
    renderStatus("checkout-not-found");
    expect((await screen.findByText("Оплата не найдена.")).getAttribute("role")).toBe("alert");
  });
});

describe("the redirect only to a checked href (S-17)", () => {
  const SAME_PATH = "/checkout/fcs_01jfdc0000e00800000000r0c3";
  it.each([
    ["http:", `http://fake-provider.metrilark.localhost${SAME_PATH}`, "not_https"],
    ["a foreign host", `https://fake-provider.metrilark.localhost.evil.example${SAME_PATH}`, "foreign_origin"],
    ["user info", `https://user:secret@fake-provider.metrilark.localhost${SAME_PATH}`, "credentials"],
    ["a script URL", HOSTILE_SCRIPT_URL, "not_https"],
  ])("%s: nothing is opened, the error is visible and the reason is logged", async (_case, url, reason) => {
    const navigation = fakeNavigation();
    const { wrapper } = services((method, path) => (method === "POST" && path === CREATE_PATH ? Response.json({ ...checkoutOf("create-new"), url }, { status: 201 }) : undefined));
    render(<CheckoutStart organizationId={ORG} origins={ORIGINS} navigation={navigation} plan={planOf("paid_1m")} />, { wrapper });
    fireEvent.click(screen.getByRole("button", { name: "Выбрать тариф 1 млн событий в месяц" }));
    expect((await screen.findByText(REFUSED_TEXT)).getAttribute("role")).toBe("alert");
    expect(navigation.assign).not.toHaveBeenCalled();
    expect(navigation.markReturn).not.toHaveBeenCalled();
    expect(navigation.reportRefusal).toHaveBeenCalledWith(reason);
  });

  it("the parsed href is opened, not the raw string", async () => {
    const navigation = fakeNavigation();
    const raw = `https://FAKE-PROVIDER.metrilark.localhost:443${SAME_PATH}`;
    const { wrapper } = services((method, path) => (method === "POST" && path === CREATE_PATH ? Response.json({ ...checkoutOf("create-new"), url: raw }, { status: 201 }) : undefined));
    render(<CheckoutStart organizationId={ORG} origins={ORIGINS} navigation={navigation} plan={planOf("paid_1m")} />, { wrapper });
    fireEvent.click(screen.getByRole("button", { name: "Выбрать тариф 1 млн событий в месяц" }));
    await waitFor(() => { expect(navigation.assign).toHaveBeenCalledWith(`${MOCK_PROVIDER_ORIGIN}${SAME_PATH}`); });
  });

  it("the browser log names the reason, never the URL", () => {
    browserNavigation.reportRefusal("foreign_origin");
    expect(vi.mocked(console.warn).mock.calls).toEqual([["checkout redirect refused: foreign_origin"]]);
  });

  it("without configured origins payment is off and nothing is sent", () => {
    const { posts, wrapper } = services(creating("create-new"));
    render(<CheckoutStart organizationId={ORG} origins={null} navigation={fakeNavigation()} plan={planOf("paid_1m")} />, { wrapper });
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Выбрать тариф 1 млн событий в месяц" }).disabled).toBe(true);
    expect(screen.getByText(PAYMENT_OFF_TEXT)).toBeTruthy();
    expect(posts).toEqual([]);
  });
});

describe("one payment at a time", () => {
  it("a double click sends one createCheckout", async () => {
    const navigation = fakeNavigation();
    const { posts, wrapper } = services(creating("create-new"));
    render(<CheckoutStart organizationId={ORG} origins={ORIGINS} navigation={navigation} plan={planOf("paid_1m")} />, { wrapper });
    const button = screen.getByRole("button", { name: "Выбрать тариф 1 млн событий в месяц" });
    fireEvent.click(button);
    fireEvent.click(button);
    await waitFor(() => { expect(navigation.assign).toHaveBeenCalledOnce(); });
    expect(posts).toHaveLength(1);
  });

  it("a live payment of another plan: continue it or pay the chosen one", async () => {
    const navigation = fakeNavigation();
    const { posts, wrapper } = services((method, path) => (method === "POST" && path === CREATE_PATH ? fixtureAnswer(posts.length === 1 ? "create-same-plan-live" : "create-replaces-other-plan") : undefined));
    render(<PendingOtherPlan organizationId={ORG} origins={ORIGINS} navigation={navigation} plan={planOf("paid_5m")} pendingPlanId="paid_1m" pendingPlanName="1 млн событий в месяц" />, { wrapper });
    expect(screen.getByText("Оплата другого тарифа не завершена: 1 млн событий в месяц.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Продолжить оплату" }));
    await waitFor(() => { expect(navigation.assign).toHaveBeenCalledWith(checkoutOf("create-same-plan-live").url); });
    fireEvent.click(screen.getByRole("button", { name: "Оплатить выбранный: 5 млн событий в месяц" }));
    await waitFor(() => { expect(navigation.assign).toHaveBeenCalledTimes(2); });
    expect(posts).toEqual([{ plan_id: "paid_1m" }, { plan_id: "paid_5m" }]);
  });
});

describe("the return with ?checkout=", () => {
  it("pending is polled until the backend confirms it", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let reads = 0;
    const live = checkoutOf("checkout-pending");
    renderStatus2(live.id, () => (reads++ === 0 ? Response.json(live) : Response.json({ ...live, state: "completed", url: null })));
    expect(await screen.findByText("Ждём подтверждения оплаты.")).toBeTruthy();
    await act(async () => { await vi.advanceTimersByTimeAsync(3_100); });
    expect(await screen.findByText("Оплата подтверждена.")).toBeTruthy();
    expect(reads).toBe(2);
  });

  it("«Проверить статус» asks once even when clicked twice", async () => {
    const live = checkoutOf("checkout-pending");
    const { reads } = renderStatus2(live.id, () => Response.json(live));
    await screen.findByText("Ждём подтверждения оплаты.");
    const button = screen.getByRole("button", { name: "Проверить статус" });
    fireEvent.click(button);
    fireEvent.click(button);
    await waitFor(() => { expect(reads.length).toBe(2); });
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(reads.length).toBe(2);
  });

  function renderStatus2(checkoutId: string, read: () => Response) {
    const harness = services((_method, path) => (path === checkoutPath(checkoutId) ? read() : undefined));
    render(<CheckoutStatus organizationId={ORG} origins={ORIGINS} navigation={fakeNavigation()} checkoutId={checkoutId} />, { wrapper: harness.wrapper });
    return harness;
  }
});

describe("SubscriptionCheckout: the live checkout of a pending subscription", () => {
  const answer = (checkout: Schemas["Checkout"] | null): Answer => (_method, path) => {
    if (path === `/v1/orgs/${ORG}/subscription`) return Response.json(subscriptionOf("sub-pending-live-checkout"));
    if (checkout !== null && path === checkoutPath(checkout.id)) return Response.json(checkout);
    return undefined;
  };

  it("with ?checkout= of the live checkout: its status inside the pending view, «Оплатить выбранный» for other plans", async () => {
    const { wrapper } = services(answer(checkoutOf("checkout-pending")));
    const { container } = render(<SubscriptionCheckout organizationId={ORG} origins={ORIGINS} navigation={fakeNavigation()} checkoutId={LIVE_ID} />, { wrapper });
    expect(await screen.findByText("Ждём подтверждения оплаты.")).toBeTruthy();
    expect(await screen.findByText((_text, node) => node?.tagName === "P" && node.textContent === "Оплата тарифа «1 млн событий в месяц» не завершена.")).toBeTruthy();
    const card = await screen.findByRole("listitem", { name: "5 млн событий в месяц" });
    expect(within(card).getByRole("button", { name: "Оплатить выбранный: 5 млн событий в месяц" })).toBeTruthy();
    expect(within(await screen.findByRole("listitem", { name: "1 млн событий в месяц" })).getByRole("button", { name: "Выбрать тариф 1 млн событий в месяц" })).toBeTruthy();
    await expectNoAxeViolations(container);
  });

  // QA 4-05 M1: without ?checkout= the screen cannot tell a live checkout from a stored payment, so it never says the payment was accepted.
  it("without ?checkout=: the payment is not finished, «Продолжить оплату» asks for the same plan and opens the live checkout", async () => {
    const navigation = fakeNavigation();
    const live = checkoutOf("create-same-plan-live");
    const { posts, wrapper } = services((method, path) => answer(null)(method, path) ?? creating("create-same-plan-live")(method, path));
    render(<SubscriptionCheckout organizationId={ORG} origins={ORIGINS} navigation={navigation} checkoutId={null} />, { wrapper });
    expect(await screen.findByText((_text, node) => node?.tagName === "P" && node.textContent === "Оплата тарифа «1 млн событий в месяц» не завершена.")).toBeTruthy();
    expect(screen.queryByText(/Оплата принята/u)).toBeNull();
    expect(await screen.findAllByText("Недоступно, пока не завершена оплата тарифа «1 млн событий в месяц»")).toHaveLength(3);
    expect(screen.queryByRole("button", { name: /Оплатить|Выбрать тариф/u })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Продолжить оплату" }));
    await waitFor(() => { expect(navigation.assign).toHaveBeenCalledWith(live.url); });
    expect(navigation.markReturn).toHaveBeenCalledWith(live.id);
    expect(posts).toEqual([{ plan_id: "paid_1m" }]);
  });

  it("without ?checkout=: a live checkout at a foreign address is refused and not opened", async () => {
    const navigation = fakeNavigation();
    const foreign = { ...checkoutOf("create-same-plan-live"), url: "https://payments.example.org/checkout/1" };
    const { wrapper } = services((method, path) => answer(null)(method, path) ?? (method === "POST" && path === CREATE_PATH ? Response.json(foreign, { status: 201 }) : undefined));
    render(<SubscriptionCheckout organizationId={ORG} origins={ORIGINS} navigation={navigation} checkoutId={null} />, { wrapper });
    fireEvent.click(await screen.findByRole("button", { name: "Продолжить оплату" }));
    expect(await screen.findByText(REFUSED_TEXT)).toBeTruthy();
    expect(navigation.assign).not.toHaveBeenCalled();
  });

  it("without ?checkout=: a payment the provider already took answers 409, and the screen says so instead of opening anything", async () => {
    const navigation = fakeNavigation();
    const { wrapper } = services((method, path) => answer(null)(method, path) ?? creating("create-invalid-state")(method, path));
    render(<SubscriptionCheckout organizationId={ORG} origins={ORIGINS} navigation={navigation} checkoutId={null} />, { wrapper });
    fireEvent.click(await screen.findByRole("button", { name: "Продолжить оплату" }));
    expect(await screen.findByText(actionErrorText(errorOf("create-invalid-state"), "createCheckout"))).toBeTruthy();
    expect(navigation.assign).not.toHaveBeenCalled();
  });
});
