// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { KEEP_CURRENT_LABEL, KeepCurrentPlanDialog } from "@/components/billing/keep-current-plan";
import { changeOfferOf, PlanChangeButton } from "@/components/billing/plan-change-button";
import { PlanChangeDialog } from "@/components/billing/plan-change-dialog";
import { actionErrorText } from "@/lib/actions/messages";
import { waitText } from "@/lib/actions/wait-text";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { planActionOf } from "@/lib/billing/plan-action";
import { CONFIRM_LABEL, CONSEQUENCE_TEXT, effectiveText, KIND_TITLE, retentionTermsText, retentionText } from "@/lib/billing/plan-change-text";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { billingCase, billingCases, planCatalog, previewOf, subscriptionOf } from "../../fixtures/dto/billing";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const PREVIEW_PATH = `/v1/orgs/${ORG}/subscription/change-preview`;
const CHANGE_PATH = `/v1/orgs/${ORG}/subscription/change`;
const PASSWORD = "Test-only password phrase";

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(cleanup);

const fixtureAnswer = (id: string): Response => {
  const item = billingCase(id);
  return Response.json(item.response, { status: item.status, headers: item.headers ?? {} });
};

interface Sent { readonly method: string; readonly path: string; readonly key: string | null; readonly body: unknown }

/** `changes` answers the n-th `changePlan` with the n-th case (the last repeats). */
function services(previewId: string, changes: readonly string[] = ["change-upgrade-accepted"]) {
  const sent: Sent[] = [];
  const loseAccess = vi.fn();
  const fetchImpl = vi.fn(async (request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    const body: unknown = request.method === "POST" ? await request.clone().json().catch(() => null) : null;
    sent.push({ method: request.method, path, key: request.headers.get("Idempotency-Key"), body });
    if (path === "/auth/reauth") return Response.json({ reauth_at: "2026-12-15T10:00:00Z", valid_until: "2026-12-15T10:10:00Z" });
    if (path === PREVIEW_PATH) return fixtureAnswer(previewId);
    if (path === CHANGE_PATH) return fixtureAnswer(changes[Math.min(sent.filter((item) => item.path === CHANGE_PATH).length - 1, changes.length - 1)] ?? "");
    return Response.json({ code: "not_found", message: "Нет такого пути." }, { status: 404 });
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const value: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={value}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>;
  return { sent, wrapper, loseAccess, changes: () => sent.filter((item) => item.path === CHANGE_PATH), previews: () => sent.filter((item) => item.path === PREVIEW_PATH) };
}

function openDialog(previewId: string, planId: string, changes?: readonly string[]) {
  const harness = services(previewId, changes);
  const onClose = vi.fn();
  const view = render(<PlanChangeDialog organizationId={ORG} planId={planId} title="Смена тарифа" onClose={onClose} />, { wrapper: harness.wrapper });
  return { ...harness, onClose, view };
}

const errorOf = (id: string): ApiError => {
  const item = billingCase(id);
  const body = item.response as { readonly code: ApiError["code"] };
  return new ApiError(item.status, body.code, "");
};

const PREVIEW_OK = billingCases.filter((item) => item.operation === "previewPlanChange" && item.status === 200).map((item) => item.id);
const PREVIEW_FAILED = billingCases.filter((item) => item.operation === "previewPlanChange" && item.status !== 200).map((item) => item.id);

describe("preview: every case of plan-change-preview.json", () => {
  it("has the eleven cases", () => {
    expect([...PREVIEW_OK, ...PREVIEW_FAILED]).toHaveLength(11);
  });

  it.each(PREVIEW_OK)("%s: kind, price, when, consequences and history before the confirmation", async (id) => {
    const preview = previewOf(id);
    openDialog(id, preview.plan_id);
    expect(await screen.findByText(KIND_TITLE[preview.kind])).toBeTruthy();
    expect(screen.getByText("Цена уточняется")).toBeTruthy();
    expect(screen.getByText(plain(effectiveText(preview)))).toBeTruthy();
    for (const code of preview.consequences) expect(screen.getByText(CONSEQUENCE_TEXT[code])).toBeTruthy();
    expect(screen.getByText(plain(retentionText(preview.retention)))).toBeTruthy();
    expect(screen.getByRole("button", { name: CONFIRM_LABEL[preview.kind] })).toBeTruthy();
  });

  it.each(PREVIEW_FAILED)("%s: the reason, no confirmation", async (id) => {
    openDialog(id, "paid_5m");
    expect((await screen.findByRole("alert")).textContent).toBe(actionErrorText(errorOf(id), "previewPlanChange"));
    expect(screen.queryByRole("button", { name: /Повысить|Понизить|Отменить|Возобновить/u })).toBeNull();
  });

  it("cancel: the history shrinks to the terms without a subscription from changes_at", async () => {
    openDialog("preview-cancel", "cancel");
    expect(await screen.findByText("История: сводные данные 25 месяцев, подробные 13 месяцев → 92 дня с 4 февр. 2027 (UTC)")).toBeTruthy();
  });

  it.each([
    [1, "day", "1 день"], [3, "day", "3 дня"], [11, "day", "11 дней"], [21, "month", "21 месяц"], [92, "day", "92 дня"], [25, "month", "25 месяцев"],
  ] as const)("terms: %i %s → «%s»", (value, unit, text) => {
    expect(retentionTermsText({ kind: "paid", aggregates: { value, unit }, raw: { value, unit } })).toBe(text);
  });

  it("provider unavailable for the preview: says so, «Повторить» reads it again", async () => {
    const { previews } = openDialog("preview-provider-unavailable", "paid_5m");
    expect((await screen.findByRole("alert")).textContent).toBe("Провайдер оплаты временно недоступен: цену сейчас не получить. Повторите позже.");
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    await waitFor(() => { expect(previews()).toHaveLength(2); });
  });
});

/** The wait shown after a refusal: the whole Retry-After, give or take the second being rounded up. */
function expectWait(retryAfterSeconds: number): void {
  const shown = screen.getByText(/^Осталось .+\.$/u).textContent;
  expect([retryAfterSeconds + 1, retryAfterSeconds, retryAfterSeconds - 1].map((seconds) => `Осталось ${waitText(seconds)}.`)).toContain(shown);
}

const confirmUpgrade = async () => fireEvent.click(await screen.findByRole("button", { name: CONFIRM_LABEL.upgrade }));

describe("changePlan: the change-* cases of subscription.json", () => {
  it.each([
    ["change-upgrade-accepted", "preview-upgrade", "paid_5m"],
    ["change-cancel-repeated", "preview-cancel", "cancel"],
    ["change-downgrade-repeated", "preview-downgrade", "paid_1m"],
    ["change-keep-current-plan", "preview-keep-current-plan", "paid_5m"],
  ])("%s: 202 — waiting for the provider", async (changeId, previewId, planId) => {
    const { changes } = openDialog(previewId, planId, [changeId]);
    fireEvent.click(await screen.findByRole("button", { name: CONFIRM_LABEL[previewOf(previewId).kind] }));
    expect((await screen.findByRole("status")).textContent).toBe("Ждём подтверждения провайдера: изменение вступит в силу после него.");
    expect(changes().map((item) => item.body)).toEqual([{ plan_id: planId }]);
  });

  it.each([
    ["change-upgrade-reauth-required", "change-upgrade-accepted", "preview-upgrade", "paid_5m"],
    ["change-cancel-reauth-required", "change-cancel-repeated", "preview-cancel", "cancel"],
  ])("%s: the password, then the same request with the same Idempotency-Key", async (refusal, accepted, previewId, planId) => {
    const { changes } = openDialog(previewId, planId, [refusal, accepted]);
    fireEvent.click(await screen.findByRole("button", { name: CONFIRM_LABEL[previewOf(previewId).kind] }));
    fireEvent.change(await screen.findByLabelText("Пароль"), { target: { value: PASSWORD } });
    fireEvent.submit(screen.getByLabelText("Пароль").closest("form") ?? document.body);
    fireEvent.click(await screen.findByRole("button", { name: "Повторить" }));
    expect(await screen.findByText("Ждём подтверждения провайдера: изменение вступит в силу после него.")).toBeTruthy();
    const [first, second] = changes();
    expect(changes()).toHaveLength(2);
    expect(second?.key).toBe(first?.key);
    expect(second?.body).toEqual({ plan_id: planId });
  });

  it.each(["change-invalid-state-past-due", "change-invalid-state-no-subscription", "change-invalid-state-resume"])("%s: the reason and «Обновить», which reads the preview again", async (id) => {
    const { previews } = openDialog("preview-upgrade", "paid_5m", [id]);
    await confirmUpgrade();
    expect(await screen.findByText(actionErrorText(errorOf(id), "changePlan"))).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Обновить" }));
    await waitFor(() => { expect(previews()).toHaveLength(2); });
  });

  it("change-not-allowed: the plan cannot be chosen", async () => {
    openDialog("preview-upgrade", "internal", ["change-not-allowed"]);
    await confirmUpgrade();
    expect(await screen.findByText("Этот тариф нельзя выбрать.")).toBeTruthy();
  });

  it("change-billing-restoring: explained, no repeat, the button waits the whole Retry-After", async () => {
    const { changes } = openDialog("preview-upgrade", "paid_5m", ["change-billing-restoring"]);
    await confirmUpgrade();
    expect(await screen.findByText(actionErrorText(errorOf("change-billing-restoring"), "changePlan"))).toBeTruthy();
    expectWait(120);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: CONFIRM_LABEL.upgrade }).disabled).toBe(true);
    expect(changes()).toHaveLength(1);
  });

  it.each([
    ["change-provider-unavailable", 30],
    ["change-rate-limited", 1800],
  ])("%s: the reason and a wait before the repeat", async (id, retryAfter) => {
    openDialog("preview-upgrade", "paid_5m", [id]);
    await confirmUpgrade();
    expect(await screen.findByText(actionErrorText(errorOf(id), "changePlan"))).toBeTruthy();
    expectWait(retryAfter);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: CONFIRM_LABEL.upgrade }).disabled).toBe(true);
  });

  it("change-insufficient-role: only the owner manages the subscription", async () => {
    openDialog("preview-upgrade", "paid_5m", ["change-insufficient-role"]);
    await confirmUpgrade();
    expect(await screen.findByText("Недостаточно прав: подпиской управляет владелец организации.")).toBeTruthy();
  });

  it("change-not-member: the tab loses access to the organization", async () => {
    const { loseAccess } = openDialog("preview-upgrade", "paid_5m", ["change-not-member"]);
    await confirmUpgrade();
    await waitFor(() => { expect(loseAccess).toHaveBeenCalledWith("not_member"); });
  });

  it("a double click sends one request", async () => {
    const { changes } = openDialog("preview-upgrade", "paid_5m");
    const button = await screen.findByRole("button", { name: CONFIRM_LABEL.upgrade });
    fireEvent.click(button);
    fireEvent.click(button);
    await screen.findByText("Ждём подтверждения провайдера: изменение вступит в силу после него.");
    expect(changes()).toHaveLength(1);
  });

  it("has no axe violations", async () => {
    const { view } = openDialog("preview-cancel", "cancel");
    await screen.findByText(KIND_TITLE.cancel);
    await expectNoAxeViolations(view.container);
  });
});

describe("«Оставить текущий тариф»", () => {
  it("the current plan's preview and changePlan with it, without a password", async () => {
    const { wrapper, changes } = services("preview-keep-current-plan", ["change-keep-current-plan"]);
    render(<KeepCurrentPlanDialog organizationId={ORG} currentPlanId="paid_5m" onClose={vi.fn()} />, { wrapper });
    expect(await screen.findByText(KIND_TITLE.resume)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: KEEP_CURRENT_LABEL }));
    expect(await screen.findByText("Ждём подтверждения провайдера: изменение вступит в силу после него.")).toBeTruthy();
    expect(screen.queryByLabelText("Пароль")).toBeNull();
    expect(changes().map((item) => item.body)).toEqual([{ plan_id: "paid_5m" }]);
  });
});

describe("the catalog's change button follows planActionOf", () => {
  const planOf = (id: string) => {
    const plan = planCatalog.items.find((item) => item.id === id);
    if (plan === undefined) throw new Error(`plans-catalog has no plan ${id}`);
    return plan;
  };
  const offerFor = (caseId: string, planId: string) => {
    const action = planActionOf(subscriptionOf(caseId), planOf(planId), { plans: planCatalog.items, hasLiveCheckout: false });
    return changeOfferOf(planOf(planId), action)?.planId ?? null;
  };

  it.each([
    ["sub-active", "paid_5m", "paid_5m"],
    ["sub-active", "paid_100k", "paid_100k"],
    ["sub-active", "paid_1m", null],
    ["sub-active-cancel-at-period-end", "paid_1m", "resume"],
    ["sub-active-scheduled-downgrade", "paid_5m", "paid_5m"],
    ["sub-active-scheduled-downgrade", "paid_1m", null],
    ["sub-past-due", "paid_5m", null],
    ["sub-trialing", "paid_1m", null],
  ] as const)("%s, %s → changePlan %s", (caseId, planId, expected) => {
    expect(offerFor(caseId, planId)).toBe(expected);
  });

  it("names the change it offers and asks nothing by itself", () => {
    const { previews, wrapper } = services("preview-upgrade");
    const onChoose = vi.fn();
    render(<PlanChangeButton plan={planOf("paid_5m")} action={{ kind: "change", direction: "upgrade" }} onChoose={onChoose} />, { wrapper });
    fireEvent.click(screen.getByRole("button", { name: "Повысить до этого тарифа: 5 млн событий в месяц" }));
    expect(onChoose).toHaveBeenCalledWith({ planId: "paid_5m", title: "Повысить до этого тарифа: 5 млн событий в месяц" });
    expect(previews()).toEqual([]);
  });

  it("keeping the current plan confirms with its own words", () => {
    const onChoose = vi.fn();
    render(<PlanChangeButton plan={planOf("paid_5m")} action={{ kind: "keep" }} onChoose={onChoose} />, { wrapper: services("preview-keep-current-plan").wrapper });
    fireEvent.click(screen.getByRole("button", { name: "Оставить текущий тариф: 5 млн событий в месяц" }));
    expect(onChoose).toHaveBeenCalledWith({ planId: "paid_5m", title: "Оставить текущий тариф: 5 млн событий в месяц", confirmLabel: "Оставить текущий тариф" });
  });
});
