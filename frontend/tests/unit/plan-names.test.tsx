// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { PlanCatalog, pricesNoteOf, PRICES_PENDING_TEXT, SOME_PRICES_PENDING_TEXT } from "@/components/billing/plan-catalog";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { formatCount } from "@/lib/billing/billing-format";
import { compactEventCount, planDisplayName, planNameById, UNKNOWN_PLAN_NAME } from "@/lib/billing/plan-name";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { planCatalog, subscriptionOf } from "../../fixtures/dto/billing";

/**
 * B1 (UI audit, 5-04): a customer never reads a raw plan id. The name comes
 * from the plan's own allowance; prices are one calm note until the API has
 * them, and a price the API returns is shown formatted.
 */

type Plan = components["schemas"]["Plan"];
afterEach(cleanup);

describe("planDisplayName", () => {
  it.each([
    ["paid_100k", 100_000, "100 тыс. событий в месяц"],
    ["paid_1m", 1_000_000, "1 млн событий в месяц"],
    ["paid_5m", 5_000_000, "5 млн событий в месяц"],
    ["paid_10m", 10_000_000, "10 млн событий в месяц"],
    ["paid_2500k", 2_500_000, "2,5 млн событий в месяц"],
    ["paid_odd", 123_456, `${formatCount(123_456)} событий в месяц`],
  ])("%s: the allowance, never the id", (id, included, text) => {
    expect(planDisplayName({ id, included_events: included })).toBe(text);
  });

  it("the trial and the operator's plan have their own words", () => {
    expect(planDisplayName({ id: "trial", included_events: 100_000 })).toBe("Пробный период");
    expect(planDisplayName({ id: "internal", included_events: null })).toBe("Служебный тариф");
  });

  it("an unknown plan without an allowance is «Тариф», not its id", () => {
    expect(planDisplayName({ id: "enterprise_custom" })).toBe(UNKNOWN_PLAN_NAME);
    expect(planDisplayName({ id: "enterprise_custom", included_events: null })).not.toContain("enterprise_custom");
  });

  it("a plan known only by its id takes the catalog's allowance, else the id's own meaning", () => {
    const plans = [{ id: "paid_1m", included_events: 1_000_000 }];
    expect(planNameById(plans, "paid_1m")).toBe("1 млн событий в месяц");
    expect(planNameById(plans, "trial")).toBe("Пробный период");
    expect(planNameById(undefined, "paid_5m")).toBe(UNKNOWN_PLAN_NAME);
  });

  it("compactEventCount keeps what does not round in full", () => {
    expect(compactEventCount(999)).toBe("999");
    expect(compactEventCount(1_050_000)).toBe(formatCount(1_050_000));
  });
});

function view(plans: readonly Plan[]) {
  const fetchImpl = vi.fn(() => Promise.resolve(Response.json({ items: plans })));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const value: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={value}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return render(<PlanCatalog subscription={subscriptionOf("sub-trialing")} />, { wrapper });
}

const [first, second] = planCatalog.items.filter((plan) => plan.id.startsWith("paid_"));
if (first === undefined || second === undefined) throw new Error("The plan fixture has fewer than two paid plans");

describe("the plan catalog prices", () => {
  it("no price anywhere: one note over the list, none in the cards", async () => {
    view([{ ...first, price: null }, { ...second, price: null }]);
    expect(await screen.findByText(PRICES_PENDING_TEXT)).toBeTruthy();
    expect(screen.getAllByText(/уточня/u)).toHaveLength(1);
  });

  it("a price from the API is shown formatted in its card; the note covers the others", async () => {
    view([{ ...first, price: { amount_minor: 99_000, currency: "RUB" } }, { ...second, price: null }]);
    const card = await screen.findByRole("listitem", { name: planDisplayName(first) });
    expect(within(card).getByText(/990,00\s?₽ в месяц/u)).toBeTruthy();
    expect(screen.getByText(SOME_PRICES_PENDING_TEXT)).toBeTruthy();
    expect(within(await screen.findByRole("listitem", { name: planDisplayName(second) })).queryByText(/уточня/u)).toBeNull();
  });

  it("every plan priced: no note", () => {
    expect(pricesNoteOf([{ ...first, price: { amount_minor: 1, currency: "USD" } }])).toBeNull();
  });

  it("no card title is a raw plan id", async () => {
    view(planCatalog.items);
    await screen.findAllByRole("listitem");
    for (const heading of screen.getAllByRole("heading", { level: 3 })) expect(heading.textContent).not.toMatch(/paid_|trial|internal/u);
  });
});
