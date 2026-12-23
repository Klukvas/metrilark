// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { BillingScreen } from "@/components/billing/billing-screen";
import { PlanScreen } from "@/components/billing/plan-screen";
import { OrganizationDeletionBanner } from "@/components/deletion/deletion-banner";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { PLAN_TITLE } from "@/lib/billing/billing-routes";
import { MOCK_PROVIDER_ORIGIN } from "@/lib/billing/provider-origins";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import { parseCheckoutId } from "@/lib/url/ids";

import { planCatalog, previewOf, subscriptionOf, usageOf } from "../../fixtures/dto/billing";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";

type Role = components["schemas"]["Role"];
type Deletion = NonNullable<components["schemas"]["OrganizationSummary"]["deletion"]>;

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(cleanup);

function services({ role = "owner", subscription = "sub-active", deletion = null }: { readonly role?: Role; readonly subscription?: string; readonly deletion?: Deletion | null } = {}) {
  const sent: string[] = [];
  const organization = { ...mockSession.organizations[0], role, deletion };
  const answer = (request: Request): Response => {
    const url = new URL(request.url);
    const path = url.pathname.replace(/^\/api/, "");
    sent.push(path);
    if (path === "/session") return Response.json({ ...mockSession, organizations: [organization] });
    if (path === "/v1/orgs") return Response.json({ items: [organization] });
    if (path === "/v1/plans") return Response.json(planCatalog);
    if (path === `/v1/orgs/${ORG}/usage`) return Response.json(usageOf("usage-paid"));
    if (path === `/v1/orgs/${ORG}/subscription`) return Response.json(subscriptionOf(subscription));
    if (path === `/v1/orgs/${ORG}/subscription/change-preview`) return Response.json(previewOf(`preview-${url.searchParams.get("plan_id") ?? ""}`));
    return Response.json({ code: "not_found", message: "Нет такого пути." }, { status: 404 });
  };
  const fetchImpl = vi.fn((request: Request) => Promise.resolve(answer(request)));
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const value: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={value}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>;
  return { sent, wrapper };
}

describe("«Потребление и подписка»", () => {
  it("an owner sees the usage, the payment and the way to «Тариф и оплата»", async () => {
    const { container } = render(<BillingScreen organizationId={ORG} />, { wrapper: services().wrapper });
    expect(screen.getByRole("heading", { level: 1, name: "Потребление и подписка" })).toBeTruthy();
    expect((await screen.findByRole("link", { name: PLAN_TITLE })).getAttribute("href")).toBe(`/o/${ORG}/billing/plan`);
    expect(await screen.findByRole("region", { name: "Оплата" })).toBeTruthy();
    expect(await screen.findByRole("region", { name: "Квота" })).toBeTruthy();
    await expectNoAxeViolations(container);
  });

  it("a viewer sees the usage only and never asks for the subscription", async () => {
    const { sent, wrapper } = services({ role: "viewer" });
    render(<BillingScreen organizationId={ORG} />, { wrapper });
    expect(await screen.findByRole("region", { name: "Квота" })).toBeTruthy();
    expect(screen.queryByRole("link", { name: PLAN_TITLE })).toBeNull();
    expect(screen.queryByRole("region", { name: "Оплата" })).toBeNull();
    expect(sent).not.toContain(`/v1/orgs/${ORG}/subscription`);
  });
});

describe("«Тариф и оплата»", () => {
  const renderPlan = (subscription: string) => render(<PlanScreen organizationId={ORG} origins={[MOCK_PROVIDER_ORIGIN]} checkoutId={null} />, { wrapper: services({ subscription }).wrapper });

  it("the catalog of an active subscription offers the plan changes", async () => {
    const { container } = renderPlan("sub-active");
    expect(await screen.findByRole("button", { name: "Повысить до этого тарифа: 5 млн событий в месяц" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Перейти на этот тариф: 100 тыс. событий в месяц" })).toBeTruthy();
    expect(screen.getByRole("link", { name: "Потребление и подписка" }).getAttribute("href")).toBe(`/o/${ORG}/billing`);
    await expectNoAxeViolations(container);
  });

  it("a trial pays for a plan through the checkout", async () => {
    renderPlan("sub-trialing");
    const card = await screen.findByRole("listitem", { name: "1 млн событий в месяц" });
    expect(within(card).getByRole("button", { name: "Выбрать тариф 1 млн событий в месяц" })).toBeTruthy();
  });

  it.each([
    ["sub-active", "Отменить подписку", "Отмена подписки"],
    ["sub-active-cancel-at-period-end", "Возобновить", "Возобновление подписки"],
    ["sub-active-scheduled-downgrade", "Оставить текущий тариф", "Оставить текущий тариф?"],
  ])("%s: «%s» of the subscription opens «%s»", async (subscription, button, title) => {
    renderPlan(subscription);
    const section = await screen.findByRole("region", { name: "Подписка" });
    fireEvent.click(await within(section).findByRole("button", { name: button }));
    expect(await screen.findByRole("dialog", { name: title })).toBeTruthy();
  });
});

describe("the shell's deletion banner", () => {
  const deletion: Deletion = { state: "deleting.scheduled", requested_at: "2026-12-15T10:00:00Z", purge_after: "2099-12-22T10:00:00Z", cancel_pending_at: null };

  it("shows the deletion of the shell's organization", async () => {
    render(<OrganizationDeletionBanner organizationId={ORG} />, { wrapper: services({ deletion }).wrapper });
    expect(await screen.findByText("Организация удаляется.")).toBeTruthy();
    expect(screen.getByRole("link", { name: "Подробнее об удалении" }).getAttribute("href")).toBe(`/o/${ORG}/settings`);
  });

  it("renders nothing at all without a deletion", async () => {
    const { sent, wrapper } = services();
    const { container } = render(<OrganizationDeletionBanner organizationId={ORG} />, { wrapper });
    await vi.waitFor(() => expect(sent).toContain("/session"));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(container.innerHTML).toBe("");
  });
});

describe("?checkout= of the return", () => {
  it("takes a checkout id and nothing else", () => {
    expect(parseCheckoutId("chk_01jfdc0000e00800000000c0a1")).toBe("chk_01jfdc0000e00800000000c0a1");
    for (const value of ["", "chk_01JFDC0000E00800000000C0A1", "prj_01jfdc0000e00800000000c0a1", "chk_81jfdc0000e00800000000c0a1", "chk_01jfdc0000e00800000000c0a1/../x"]) {
      expect(parseCheckoutId(value)).toBeNull();
    }
  });
});
