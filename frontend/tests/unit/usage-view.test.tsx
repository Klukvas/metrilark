// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { NextPayment, PaymentDetails } from "@/components/billing/next-payment";
import { SubscriptionFacts } from "@/components/billing/subscription-facts";
import { UsageDetails, UsageView } from "@/components/billing/usage-view";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { formatCount } from "@/lib/billing/billing-format";
import { planDisplayName } from "@/lib/billing/plan-name";
import { quotaScaleOf } from "@/lib/billing/quota-scale";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { billingCase, billingCases, subscriptionOf, usageOf } from "../../fixtures/dto/billing";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";

type Usage = components["schemas"]["Usage"];

afterEach(() => { cleanup(); });

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const USAGE_CASES = billingCases.filter((item) => item.operation === "getUsage" && item.status === 200).map((item) => item.id);

/** `hold` leaves every request but `listOrganizations` unanswered. */
function services(answer: (path: string) => Response, role: string, hold = false) {
  const sent: string[] = [];
  const fetchImpl = vi.fn((request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    if (path === "/v1/orgs") return Promise.resolve(Response.json({ items: [{ ...mockSession.organizations[0], role }] }));
    sent.push(path);
    return hold ? new Promise<Response>(() => undefined) : Promise.resolve(answer(path));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const value: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={value}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { sent, wrapper };
}

const renderUsage = (usage: Usage) => render(<UsageDetails usage={usage} />);
const region = (name: string) => screen.getByRole("region", { name });

describe("every 4-04 usage case", () => {
  it("covers all ten cases, the 500 included", () => {
    expect(USAGE_CASES).toHaveLength(9);
    expect(billingCase("usage-invariant-broken").status).toBe(500);
  });

  it.each(USAGE_CASES)("%s: accepted and billable apart, staging and diagnostics apart, by project", (id) => {
    const usage = usageOf(id);
    renderUsage(usage);
    const production = region("Production");
    expect(within(production).getByText("Принято").nextSibling?.textContent).toBe(formatCount(usage.counts.accepted));
    expect(within(production).getByText("Тарифицируется").nextSibling?.textContent).toBe(formatCount(usage.counts.billable));
    const free = region("Не тарифицируется");
    expect(within(free).getByText("Staging").nextSibling?.textContent).toBe(formatCount(usage.counts.staging));
    expect(within(free).getByText("Диагностика").nextSibling?.textContent).toBe(formatCount(usage.counts.diagnostic));
    expect(within(region("По проектам")).queryAllByRole("row").length).toBe(usage.by_project.length === 0 ? 0 : usage.by_project.length + 1);
  });

  it.each(USAGE_CASES)("%s: no double period after a date (QA 4-05 m6)", (id) => {
    const { container } = renderUsage(usageOf(id));
    expect(container.textContent).not.toMatch(/г\.\./u);
  });

  it.each(USAGE_CASES)("%s: the plan and window, or why there is none", (id) => {
    const usage = usageOf(id);
    renderUsage(usage);
    if (usage.window === null) {
      expect(screen.getByText(/квота не действует, новые события не принимаются/)).toBeTruthy();
      expect(screen.queryByText("Период")).toBeNull();
    } else {
      expect(screen.getByText("Период")).toBeTruthy();
      expect(screen.getAllByText(usage.plan === null ? "" : planDisplayName(usage.plan)).length).toBeGreaterThan(0);
      expect(screen.queryByText(usage.plan?.name ?? "")).toBeNull();
    }
  });

  it.each(USAGE_CASES)("%s: the scale exactly when the plan has a quota", (id) => {
    const usage = usageOf(id);
    renderUsage(usage);
    const scale = quotaScaleOf(usage);
    const meter = screen.queryByRole("meter", { name: "Тарифицируемые события" });
    if (scale === null) {
      expect(meter).toBeNull();
      return;
    }
    expect(meter?.getAttribute("aria-valuemax")).toBe(String(scale.stopMark));
    expect(screen.getByText(`Остановка приёма (${scale.stopPercent} %)`)).toBeTruthy();
    expect(screen.queryByText("50 %") !== null).toBe(usage.window?.kind === "calendar_month");
  });
});

describe("thresholds (Q-10, A2-21)", () => {
  it("a paid plan with credits: marks with the credits, the stop point with its percent from the plan", () => {
    renderUsage(usageOf("usage-paid"));
    expect(screen.getByText("50 %").nextSibling?.textContent).toBe(formatCount(550_000));
    expect(screen.getByText("Остановка приёма (120 %)").nextSibling?.textContent).toBe(formatCount(1_250_000));
    expect(screen.getByText("Использована половина включённого объёма.").getAttribute("role")).toBe("status");
  });

  it("a trial: 80 % banner, no 50 % mark, stop at 100 %", () => {
    renderUsage(usageOf("usage-trial"));
    expect(screen.queryByText("50 %")).toBeNull();
    expect(screen.getByText("Остановка приёма (100 %)")).toBeTruthy();
    expect(screen.getByText("Использовано 80 % включённого объёма.")).toBeTruthy();
  });

  it("stop_state says stopped: the stop banners, ingestion and staging", () => {
    renderUsage(usageOf("usage-paid-stopped"));
    const alerts = screen.getAllByRole("alert").map((alert) => alert.textContent);
    expect(alerts).toHaveLength(2);
    expect(alerts[0]).toMatch(/^Приём событий остановлен/);
    expect(alerts[1]).toMatch(/^Приём staging остановлен: исчерпан лимит staging — 10\s000 событий/);
  });

  it("past the stop mark without stop_state: no stop banner, the client does not infer it", () => {
    const usage = usageOf("usage-paid-stopped");
    renderUsage({ ...usage, stop_state: { stopped: false, trusted_stopped: false, staging_stopped: false } });
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByText(/Включённый объём исчерпан\. Приём остановится на 120 %/)).toBeTruthy();
  });

  it("trusted_stopped names the server stop point of the plan (150 %)", () => {
    const usage = usageOf("usage-paid");
    renderUsage({ ...usage, stop_state: { stopped: false, trusted_stopped: true, staging_stopped: false } });
    expect(screen.getByRole("alert").textContent).toBe("Приём серверных событий остановлен: достигнута их точка остановки (150 %).");
  });

  it("internal: no scale, no stop point text", () => {
    renderUsage(usageOf("usage-internal"));
    expect(screen.queryByRole("meter")).toBeNull();
    expect(screen.queryByText("Если лимит исчерпан")).toBeNull();
    expect(screen.getByText("Без квоты")).toBeTruthy();
  });
});

describe("details", () => {
  it("the by-project table scrolls inside a named region the keyboard reaches (QA 4-05 m4)", () => {
    renderUsage(usageOf("usage-paid"));
    const scroller = within(region("По проектам")).getByRole("region", { name: "Таблица: По проектам" });
    expect(scroller.getAttribute("tabindex")).toBe("0");
    expect(within(scroller).getByRole("table")).toBeTruthy();
  });

  it("a deleted project keeps its row as «Удалённый проект»", () => {
    renderUsage(usageOf("usage-paid"));
    const rows = within(region("По проектам")).getAllByRole("row");
    expect(rows.at(-1)?.textContent).toContain("Удалённый проект");
  });

  it("the counter's time in UTC and the financial total of closed hours", () => {
    renderUsage(usageOf("usage-paid"));
    expect(screen.getByText(/Счётчик обновлён .* UTC/)).toBeTruthy();
    expect(screen.getByText(/Итог закрытых часов/).textContent).toContain(formatCount(702_000));
  });

  it("past_due: the date ingestion stops", () => {
    renderUsage(usageOf("usage-past-due"));
    expect(screen.getByText("Платёж не прошёл")).toBeTruthy();
    expect(screen.getByText(/Приём событий разрешён до 24 дек. 2026/)).toBeTruthy();
  });

  it("no window: the auto-deletion date is visible to every member", () => {
    render(<SubscriptionFacts facts={usageOf("usage-no-window").subscription} />);
    expect(screen.getByRole("status").textContent).toMatch(/удалена автоматически 1\u00A0мар.\u00A02027/);
    expect(screen.getByText(/Приём событий остановлен/)).toBeTruthy();
  });

  it("has no axe violations, stopped or not", async () => {
    const { container } = renderUsage(usageOf("usage-paid"));
    await expectNoAxeViolations(container);
    cleanup();
    const stopped = renderUsage(usageOf("usage-paid-stopped"));
    await expectNoAxeViolations(stopped.container);
  });
});

describe("UsageView states", () => {
  it("never mirrored: «данные устарели» without a time", () => {
    render(<UsageView organizationId={ORG} />, { wrapper: services(() => Response.json(usageOf("usage-never-mirrored")), "viewer").wrapper });
    return waitFor(() => expect(screen.getByText("Данные устарели · счётчик ещё не обновлялся")).toBeTruthy());
  });

  it("500: a server error and no part of the usage", async () => {
    const broken = billingCase("usage-invariant-broken");
    render(<UsageView organizationId={ORG} />, { wrapper: services(() => Response.json(broken.response, { status: broken.status }), "viewer").wrapper });
    await waitFor(() => expect(screen.getByText("Ошибка сервера")).toBeTruthy());
    // The usage screen is not a report: the failure says what did not load.
    expect(screen.getByText("Данные потребления не загружены, частичных данных нет.")).toBeTruthy();
    expect(screen.queryByText(/Отчёт/u)).toBeNull();
    expect(screen.queryByRole("region", { name: "Квота" })).toBeNull();
    expect(screen.queryByRole("meter")).toBeNull();
  });

  it("loading: the steady skeleton until the answer", () => {
    render(<UsageView organizationId={ORG} />, { wrapper: services(() => { throw new Error("unused"); }, "viewer", true).wrapper });
    expect(screen.getByRole("status", { name: "Загрузка потребления" })).toBeTruthy();
  });
});

describe("next payment: owner only (Q-8)", () => {
  it("an owner sees the date and «Цена уточняется» while the price is null (O-5)", async () => {
    const { sent, wrapper } = services(() => Response.json(subscriptionOf("sub-active")), "owner");
    render(<NextPayment organizationId={ORG} />, { wrapper });
    await waitFor(() => expect(screen.getByText("Цена уточняется")).toBeTruthy());
    expect(screen.getByText("5 янв. 2027 (UTC)")).toBeTruthy();
    expect(sent).toEqual([`/v1/orgs/${ORG}/subscription`]);
  });

  it.each(["admin", "viewer"])("an %s gets no block and sends no request", async (role) => {
    const { sent, wrapper } = services(() => Response.json(subscriptionOf("sub-active")), role);
    const { container } = render(<NextPayment organizationId={ORG} />, { wrapper });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)); });
    expect(container.textContent).toBe("");
    expect(sent).toEqual([]);
  });

  it("formats a price in the currency's minor units", () => {
    render(<PaymentDetails subscription={{ ...subscriptionOf("sub-active"), price: { amount_minor: 1_990, currency: "EUR" } }} />);
    expect(screen.getByText(/19,90\s€/)).toBeTruthy();
  });

  it("no payment after a cancellation at the period end", () => {
    render(<PaymentDetails subscription={subscriptionOf("sub-active-cancel-at-period-end")} />);
    expect(screen.getByText("Подписка не продлится: платежей больше не будет.")).toBeTruthy();
  });
});
