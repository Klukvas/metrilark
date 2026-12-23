// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BillingStateBanner } from "@/components/billing/billing-state-banner";
import { PaymentDetails, PAYMENT_FAILED_TEXT } from "@/components/billing/next-payment";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { billingBannerOf, MEMBER_STEP_TEXT } from "@/lib/billing/billing-banner";
import { utcDateTime } from "@/lib/billing/billing-format";
import { planHref } from "@/lib/billing/billing-routes";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { subscriptionOf, usageOf } from "../../fixtures/dto/billing";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

/**
 * B3 (UI audit, 5-04): a failed payment and a stopped intake are said on every
 * page of the organization, from what `getUsage` tells every member.
 */

type Usage = components["schemas"]["Usage"];
type Session = components["schemas"]["CurrentSession"];
const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const navigation = vi.hoisted(() => ({ pathname: "/o/any/projects" }));
vi.mock("next/navigation", () => ({ usePathname: () => navigation.pathname }));
afterEach(() => {
  cleanup();
  navigation.pathname = "/o/any/projects";
});

const withFacts = (id: string, facts: Partial<Usage["subscription"]>, stop: Partial<Usage["stop_state"]> = {}): Usage => {
  const usage = usageOf(id);
  return { ...usage, subscription: { ...usage.subscription, ...facts }, stop_state: { ...usage.stop_state, ...stop } };
};

describe("which state speaks", () => {
  it.each([
    ["usage-paid", null],
    ["usage-trial", null],
    ["usage-pending-checkout", null],
    ["usage-internal", null],
    ["usage-past-due", "payment_failed"],
    ["usage-paid-stopped", "quota_stopped"],
    ["usage-no-window", "intake_stopped"],
    ["usage-canceled", "intake_stopped"],
  ])("%s: %s", (id, kind) => {
    expect(billingBannerOf(usageOf(id))?.kind ?? null).toBe(kind);
  });

  it("a live checkout (pending) hides neither stopped intake nor, when intake runs, says anything", () => {
    expect(billingBannerOf(withFacts("usage-pending-checkout", { ingest_allowed: false }))?.title).toBe("Приём событий остановлен");
    expect(billingBannerOf(withFacts("usage-pending-checkout", { ingest_allowed: false }))?.facts).toContain("Оплата ещё не завершена");
    expect(billingBannerOf(withFacts("usage-pending-checkout", { ingest_allowed: true }))).toBeNull();
  });

  it("a used-up volume is checked before the state: past_due and pending both say intake is stopped", () => {
    const stopped = { stopped: true, trusted_stopped: false, staging_stopped: false };
    const pastDue = billingBannerOf(withFacts("usage-past-due", {}, stopped));
    expect(pastDue?.kind).toBe("quota_stopped");
    expect(pastDue?.facts).toContain("Новые события не сохраняются");
    expect(pastDue?.facts).toContain("Платёж тоже не прошёл");
    expect(pastDue?.facts).not.toContain("До этого события принимаются");
    const pending = billingBannerOf(withFacts("usage-pending-checkout", {}, stopped));
    expect(pending?.kind).toBe("quota_stopped");
    expect(pending?.facts).toContain("Оплата ещё не завершена");
    expect(pending?.actionLabel).toBe("Продолжить оплату");
  });

  it("a live checkout that masks a failed payment is told by past_due_since", () => {
    const masked = billingBannerOf(withFacts("usage-pending-checkout", { past_due_since: "2026-12-10T06:00:00Z", ingest_stops_at: "2026-12-24T06:00:00Z" }));
    expect(masked?.kind).toBe("payment_failed");
    expect(billingBannerOf(usageOf("usage-pending-checkout"))).toBeNull();
  });

  it("stopped intake: texts that are true for the state, never «no subscription» for a paid one", () => {
    const expiredTrial = billingBannerOf(usageOf("usage-no-window"));
    expect(expiredTrial?.title).toBe("Пробный период закончился, приём событий остановлен");
    const neverTried = billingBannerOf(withFacts("usage-no-window", { ingest_stops_at: null }));
    expect(neverTried?.facts).toContain("Пробного периода и подписки нет");
    for (const state of ["active", "trialing"] as const) {
      const model = billingBannerOf(withFacts("usage-paid", { state, ingest_allowed: false }));
      expect(model?.title).toBe("Приём событий остановлен");
      expect(model?.facts).not.toContain("подписки нет");
      expect(model?.actionLabel).toBe("Подробнее об оплате");
    }
  });

  it("a payment that still leaves time says when intake stops and is polite; stopped intake is urgent", () => {
    const failing = billingBannerOf(usageOf("usage-past-due"));
    expect(failing?.isUrgent).toBe(false);
    expect(failing?.facts).toContain(utcDateTime("2026-12-24T06:00:00Z"));
    const stopped = billingBannerOf(withFacts("usage-past-due", { ingest_allowed: false }));
    expect(stopped?.kind).toBe("intake_stopped");
    expect(stopped?.isUrgent).toBe(true);
    expect(stopped?.title).toBe("Платёж не прошёл, приём событий остановлен");
  });

  it("no raw codes or ids in any text", () => {
    for (const id of ["usage-past-due", "usage-paid-stopped", "usage-no-window", "usage-canceled"]) {
      const model = billingBannerOf(usageOf(id));
      expect(JSON.stringify(model)).not.toMatch(/past_due|canceled|ingest|quota_exceeded|paid_|trial\b/u);
    }
  });
});

function view(options: { readonly usage: () => Response; readonly role?: string; readonly roleIsLoading?: boolean; readonly projects?: number; readonly organization?: Partial<Session["organizations"][number]> }) {
  const paths: string[] = [];
  const organization = { ...mockSession.organizations[0], role: options.role ?? "owner", ...options.organization } as Session["organizations"][number];
  const session = { ...mockSession, organizations: [organization] };
  const fetchImpl = vi.fn((request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    paths.push(path);
    if (path === "/session") return Promise.resolve(Response.json(session));
    if (path === "/v1/orgs") return options.roleIsLoading ? new Promise<Response>(() => undefined) : Promise.resolve(Response.json({ items: [organization] }));
    if (path.endsWith("/usage")) return Promise.resolve(options.usage());
    if (path.endsWith("/projects")) return Promise.resolve(Response.json({ items: Array.from({ length: options.projects ?? 1 }, (_, index) => ({ id: `prj_${index}`, name: "Сайт" })) }));
    return Promise.resolve(Response.json({}));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const value: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={value}><QueryClientProvider client={queryClient}>{children}</QueryClientProvider></ServicesContext>;
  return { paths, ...render(<BillingStateBanner organizationId={ORG} />, { wrapper }) };
}

const answer = (id: string, facts: Partial<Usage["subscription"]> = {}) => () => Response.json(withFacts(id, facts));

describe("the banner in the shell", () => {
  it("failed payment, owner: what, until when, one link to the plan page", async () => {
    const { container } = view({ usage: answer("usage-past-due") });
    expect(await screen.findByText("Платёж не прошёл")).toBeTruthy();
    expect(screen.getByText(new RegExp(plain(utcDateTime("2026-12-24T06:00:00Z")), "u"))).toBeTruthy();
    expect(screen.getByRole("link", { name: "Подробнее об оплате" }).getAttribute("href")).toBe(planHref(ORG));
    expect(screen.getByRole("status")).toBeTruthy();
    await expectNoAxeViolations(container);
  });

  it("stopped intake: an alert, no dismiss control", async () => {
    view({ usage: answer("usage-canceled") });
    const banner = await screen.findByRole("alert");
    expect(banner.textContent).toContain("Подписка закончилась, приём событий остановлен");
    expect(screen.queryByRole("button")).toBeNull();
    expect(screen.getByRole("link", { name: "Выбрать тариф" }).getAttribute("href")).toBe(planHref(ORG));
  });

  it.each(["admin", "viewer"])("%s: told whom to ask, no payment link", async (role) => {
    view({ usage: answer("usage-past-due"), role });
    expect(await screen.findByText(MEMBER_STEP_TEXT)).toBeTruthy();
    expect(screen.queryByRole("link")).toBeNull();
  });

  it("while the role is unknown: neither the button nor «tell the owner»", async () => {
    view({ usage: answer("usage-past-due"), roleIsLoading: true });
    expect(await screen.findByText("Платёж не прошёл")).toBeTruthy();
    expect(screen.queryByRole("link")).toBeNull();
    expect(screen.queryByText(MEMBER_STEP_TEXT)).toBeNull();
  });

  it("a live checkout over stopped intake: the alert, with the plan link", async () => {
    view({ usage: answer("usage-pending-checkout", { ingest_allowed: false }) });
    expect((await screen.findByRole("alert")).textContent).toContain("Оплата ещё не завершена");
    expect(screen.getByRole("link", { name: "Продолжить оплату" })).toBeTruthy();
  });

  it("the billing pages say it themselves: no banner and no usage request there", async () => {
    navigation.pathname = `/o/${ORG}/billing/plan`;
    const { paths } = view({ usage: answer("usage-past-due") });
    await waitFor(() => expect(paths).toContain("/session"));
    expect(screen.queryByRole("status")).toBeNull();
    expect(paths.some((path) => path.endsWith("/usage"))).toBe(false);
  });

  it("no trial and no subscription in an organization without projects is not news: nothing is shown", async () => {
    const { paths } = view({ usage: answer("usage-no-window"), projects: 0 });
    await waitFor(() => expect(paths.some((path) => path.endsWith("/projects"))).toBe(true));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("the same state with a project: intake stopped", async () => {
    view({ usage: answer("usage-no-window"), projects: 1 });
    expect((await screen.findByRole("alert")).textContent).toContain("Пробный период закончился, приём событий остановлен");
  });

  it("a healthy organization shows nothing", async () => {
    const { paths } = view({ usage: answer("usage-paid") });
    await waitFor(() => expect(paths.some((path) => path.endsWith("/usage"))).toBe(true));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("a refused read (403) shows no banner and no error", async () => {
    const { paths } = view({ usage: () => Response.json({ code: "insufficient_role", message: "x" }, { status: 403 }) });
    await waitFor(() => expect(paths.some((path) => path.endsWith("/usage"))).toBe(true));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("an organization in deletion is not asked: the API answers 409 to every read", async () => {
    const { paths } = view({ usage: answer("usage-past-due"), organization: { deletion: { state: "deleting.scheduled" } as never } });
    await waitFor(() => expect(paths).toContain("/session"));
    expect(paths.some((path) => path.endsWith("/usage"))).toBe(false);
  });
});

describe("the billing page does not contradict a failed payment", () => {
  it("past_due without a next payment: the failure and the way to pay, not «Платёж не запланирован»", () => {
    const subscription = { ...subscriptionOf("sub-past-due"), next_payment_at: null };
    render(<PaymentDetails subscription={subscription} />);
    expect(screen.getByText(PAYMENT_FAILED_TEXT)).toBeTruthy();
    expect(screen.queryByText("Платёж не запланирован.")).toBeNull();
    expect(screen.queryByRole("link")).toBeNull();
  });

  it("a state with nothing failed still says «Платёж не запланирован»", () => {
    render(<PaymentDetails subscription={{ ...subscriptionOf("sub-active"), next_payment_at: null }} />);
    expect(screen.getByText("Платёж не запланирован.")).toBeTruthy();
  });
});
