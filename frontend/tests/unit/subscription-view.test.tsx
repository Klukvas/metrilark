// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { SubscriptionView, type SubscriptionActionSlots } from "@/components/billing/subscription-view";
import { createApiClient } from "@/lib/api/client";
import { formatCount, utcDate, utcDateTime } from "@/lib/billing/billing-format";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { billingCases, planCatalog, subscriptionOf, usageOf } from "../../fixtures/dto/billing";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

afterEach(() => { cleanup(); });

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const SUBSCRIPTION_CASES = billingCases.filter((item) => item.operation === "getSubscription" && item.status === 200).map((item) => item.id);

function services(caseId: string, role = "owner", usage: () => Response = () => Response.json(usageOf("usage-paid"))) {
  const sent: string[] = [];
  const fetchImpl = vi.fn((request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    if (path === "/v1/orgs") return Promise.resolve(Response.json({ items: [{ ...mockSession.organizations[0], role }] }));
    sent.push(path);
    if (path.endsWith("/usage")) return Promise.resolve(usage());
    return Promise.resolve(Response.json(path === "/v1/plans" ? planCatalog : subscriptionOf(caseId)));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const value: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={value}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { sent, wrapper };
}

async function renderCase(caseId: string, slots: SubscriptionActionSlots = {}, usage?: () => Response) {
  const { wrapper, sent } = services(caseId, "owner", usage);
  const view = render(<SubscriptionView organizationId={ORG} {...slots} />, { wrapper });
  await screen.findByText(/Тарифы|Служебная организация оператора/u);
  return { ...view, sent };
}

const catalogNames = () => within(screen.getByRole("region", { name: "Тарифы" })).getAllByRole("heading", { level: 3 }).map((heading) => heading.textContent);
const PLAN_NAMES: Readonly<Record<string, string>> = { paid_100k: "100 тыс. событий в месяц", paid_1m: "1 млн событий в месяц", paid_5m: "5 млн событий в месяц", paid_10m: "10 млн событий в месяц" };
const card = (id: string) => screen.getByRole("listitem", { name: PLAN_NAMES[id] ?? id });
/** A sentence whose plan name is its own element (`DataText`). */
const paragraph = (text: string) => screen.findByText((_, node) => node?.tagName === "P" && node.textContent === text);

describe("every 4-04 subscription case", () => {
  it("covers the eleven sub-* cases", () => {
    expect(SUBSCRIPTION_CASES).toHaveLength(11);
  });

  it("sub-none-not-started: the trial starts with the first project; the catalog has no trial", async () => {
    await renderCase("sub-none-not-started");
    expect(screen.getByText("Нет подписки")).toBeTruthy();
    expect(screen.getByText(/Пробный период на 30 дней начнётся с созданием первого проекта/u)).toBeTruthy();
    expect(await screen.findAllByRole("listitem")).toHaveLength(4);
    expect(catalogNames()).toEqual(["100 тыс. событий в месяц", "1 млн событий в месяц", "5 млн событий в месяц", "10 млн событий в месяц"]);
  });

  it("sub-none-trial-expired-kept: the trial end, the kept data and the deletion date", async () => {
    const subscription = subscriptionOf("sub-none-trial-expired-kept");
    await renderCase("sub-none-trial-expired-kept");
    expect(screen.getByText(new RegExp(plain(`Пробный период закончился ${utcDateTime(subscription.trial_ends_at ?? "")}`), "u"))).toBeTruthy();
    expect(screen.getByText(plain(`Данные сохранены по вашему запросу ${utcDateTime(subscription.data_kept_at ?? "")}.`))).toBeTruthy();
    expect(screen.getByText(new RegExp(plain(`удалена автоматически ${utcDateTime(subscription.auto_deletion_at ?? "")}`), "u"))).toBeTruthy();
  });

  it("sub-trialing: the trial lasts until trial_ends_at", async () => {
    await renderCase("sub-trialing");
    expect(screen.getByText(new RegExp(plain(`Пробный период до ${utcDateTime(subscriptionOf("sub-trialing").trial_ends_at ?? "")}`), "u"))).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("sub-pending-live-checkout: the payment is in progress and the checkout slot is shown", async () => {
    await renderCase("sub-pending-live-checkout", { liveCheckout: <p>слот оплаты</p> });
    expect(await paragraph("Оплата тарифа «1 млн событий в месяц» не завершена.")).toBeTruthy();
    expect(screen.getByText("слот оплаты")).toBeTruthy();
    expect(screen.queryByText(/Оплата принята/u)).toBeNull();
  });

  it("sub-pending-stored: the payment is not finished, «Продолжить оплату» is the caller's; other plans say what they wait for (QA 4-05 M1)", async () => {
    const renderContinuePayment = vi.fn((planId: string) => <button type="button">Продолжить оплату {planId}</button>);
    await renderCase("sub-pending-stored", { renderContinuePayment });
    expect(await paragraph("Оплата тарифа «100 тыс. событий в месяц» не завершена.")).toBeTruthy();
    expect(await paragraph("Если вы уже оплатили, тариф начнёт действовать после подтверждения провайдера.")).toBeTruthy();
    expect(screen.queryByText(/Оплата принята/u)).toBeNull();
    expect(screen.getByRole("button", { name: "Продолжить оплату paid_100k" })).toBeTruthy();
    expect(within(await screen.findByRole("listitem", { name: "100 тыс. событий в месяц" })).getByText("Оплата этого тарифа не завершена")).toBeTruthy();
    expect(await screen.findAllByText("Недоступно, пока не завершена оплата тарифа «100 тыс. событий в месяц»")).toHaveLength(3);
  });

  it("sub-active: the plan, the next payment, «Цена уточняется» and the cancel button", async () => {
    const onCancel = vi.fn();
    await renderCase("sub-active", { onCancel });
    expect(screen.getByText("Подписка активна")).toBeTruthy();
    expect(screen.getByText(plain(utcDate(subscriptionOf("sub-active").next_payment_at ?? "")))).toBeTruthy();
    expect(within(await screen.findByRole("listitem", { name: "1 млн событий в месяц" })).getByText("Текущий тариф")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Отменить подписку" }));
    expect(onCancel).toHaveBeenCalledOnce();
  });

  it("sub-active-cancel-at-period-end: access until the period end and «Возобновить»", async () => {
    const onResume = vi.fn();
    await renderCase("sub-active-cancel-at-period-end", { onResume });
    expect(screen.getByText(plain(`Подписка отменена. Доступ до ${utcDate(subscriptionOf("sub-active-cancel-at-period-end").current_period_end ?? "")}.`))).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Отменить подписку" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Возобновить" }));
    expect(onResume).toHaveBeenCalledOnce();
  });

  // QA 4-05 M3: a downgrade starts with the next quota window (previewPlanChange), the end of the current one — not the provider's period end.
  it("sub-active-scheduled-downgrade: «С <начало следующего окна> — <тариф>» and «Оставить текущий тариф»", async () => {
    const onKeepCurrent = vi.fn();
    const nextWindow = usageOf("usage-paid").window?.end ?? "";
    expect(nextWindow).not.toBe(subscriptionOf("sub-active-scheduled-downgrade").current_period_end);
    await renderCase("sub-active-scheduled-downgrade", { onKeepCurrent });
    expect(await screen.findByText((_, node) => node?.tagName === "P" && node.textContent === `С ${utcDate(nextWindow)} — тариф «1 млн событий в месяц».`)).toBeTruthy();
    expect(within(card("paid_1m")).getByText(plain(`С ${utcDate(nextWindow)}`))).toBeTruthy();
    expect(within(card("paid_5m")).getByText(plain(`Текущий тариф до ${utcDate(nextWindow)}`))).toBeTruthy();
    // The provider's period end stays the next payment's date only.
    const periodEnd = utcDate(subscriptionOf("sub-active-scheduled-downgrade").current_period_end ?? "");
    expect(screen.queryAllByText((_, node) => node?.children.length === 0 && (node.textContent ?? "").includes(`С ${periodEnd}`) || (node?.textContent ?? "") === `Текущий тариф до ${periodEnd}`)).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Оставить текущий тариф" }));
    expect(onKeepCurrent).toHaveBeenCalledOnce();
  });

  it("sub-active-scheduled-downgrade without the usage: the next quota window is named, no provider date stands in", async () => {
    await renderCase("sub-active-scheduled-downgrade", {}, () => Response.json({ code: "internal_error", message: "x" }, { status: 500 }));
    expect(await screen.findByText((_, node) => node?.tagName === "P" && node.textContent === "С начала следующего месяца (UTC) — тариф «1 млн событий в месяц».")).toBeTruthy();
    expect(within(card("paid_1m")).getByText("С начала следующего месяца (UTC)")).toBeTruthy();
  });

  it("sub-past-due: the date ingestion stops; cancel only, no plan change", async () => {
    await renderCase("sub-past-due", { onCancel: vi.fn() });
    expect(screen.getByText(new RegExp(plain(`не поступит до ${utcDateTime(subscriptionOf("sub-past-due").ingest_stops_at ?? "")}`), "u"))).toBeTruthy();
    expect(screen.getByRole("button", { name: "Отменить подписку" })).toBeTruthy();
    expect(await screen.findAllByText("Недоступно до оплаты")).toHaveLength(3);
  });

  it("sub-canceled: the history retention shrinks and the organization is deleted without payment", async () => {
    const subscription = subscriptionOf("sub-canceled");
    await renderCase("sub-canceled");
    expect(screen.getByText(plain(`С ${utcDateTime(subscription.retention_reduces_at ?? "")} сроки хранения истории станут как у пробного периода.`))).toBeTruthy();
    expect(screen.getByText(new RegExp(plain(`удалена автоматически ${utcDateTime(subscription.auto_deletion_at ?? "")}`), "u"))).toBeTruthy();
  });

  it("sub-internal: no payment and no catalog", async () => {
    const { sent } = await renderCase("sub-internal");
    expect(screen.getByText("Служебная организация")).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Тарифы" })).toBeNull();
    expect(sent).not.toContain("/v1/plans");
  });
});

// QA 4-05 m6: a date that ends with «г.» never meets the sentence's own period.
describe("no double period after a date", () => {
  it.each(SUBSCRIPTION_CASES)("%s", async (id) => {
    const { container } = await renderCase(id, { onResume: vi.fn(), onKeepCurrent: vi.fn(), onCancel: vi.fn(), renderContinuePayment: () => null });
    await screen.findAllByRole("listitem").catch(() => []);
    expect(container.textContent).not.toMatch(/г\.\./u);
  });
});

describe("actions are the caller's", () => {
  it("without handlers no button is shown, so the view never sends a payment request", async () => {
    const { sent } = await renderCase("sub-active-scheduled-downgrade");
    expect(screen.queryByRole("button")).toBeNull();
    // Reads only: the plans, the subscription and, for the date of a scheduled downgrade, the usage window.
    expect(sent.every((path) => path === "/v1/plans" || path.endsWith("/subscription") || path.endsWith("/usage"))).toBe(true);
  });

  it("an action in flight disables the buttons", async () => {
    await renderCase("sub-active-cancel-at-period-end", { onResume: vi.fn(), isBusy: true });
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Возобновить" }).disabled).toBe(true);
  });

  it("each plan gets the action of planActionOf", async () => {
    await renderCase("sub-active", { renderPlanAction: (plan, action) => <span>{`${plan.id}:${action.kind}`}</span> });
    await screen.findByText("paid_5m:change");
    expect(within(card("paid_1m")).getByText("paid_1m:current")).toBeTruthy();
    expect(within(card("paid_100k")).getByText("paid_100k:change")).toBeTruthy();
  });

  it("a plan shows its stop point; while no price is set one note stands over the list, not a line in every card (O-5)", async () => {
    await renderCase("sub-trialing");
    const plan = await screen.findByRole("listitem", { name: "1 млн событий в месяц" });
    expect(plan.textContent).toContain(`Остановка приёма (120 %)${formatCount(1_200_000)}`);
    expect(within(plan).queryByText("Цена уточняется")).toBeNull();
    expect(screen.getByText("Цены тарифов уточняются.")).toBeTruthy();
  });
});

describe("owner only", () => {
  it.each(["admin", "viewer"])("%s: «Недостаточно прав» and no getSubscription", async (role) => {
    const { wrapper, sent } = services("sub-active", role);
    render(<SubscriptionView organizationId={ORG} />, { wrapper });
    expect(await screen.findByText("Недостаточно прав")).toBeTruthy();
    expect(screen.queryByRole("status", { name: "Загрузка подписки" })).toBeNull();
    expect(sent).toEqual([]);
  });

  it("has no axe violations, owner or not", async () => {
    const owner = await renderCase("sub-active-scheduled-downgrade", { onKeepCurrent: vi.fn(), onCancel: vi.fn() });
    await screen.findAllByRole("listitem");
    await expectNoAxeViolations(owner.container);
    cleanup();
    const { wrapper } = services("sub-active", "admin");
    const other = render(<SubscriptionView organizationId={ORG} />, { wrapper });
    await screen.findByText("Недостаточно прав");
    await expectNoAxeViolations(other.container);
  });
});
