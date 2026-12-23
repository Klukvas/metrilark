// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { AuditDetailsList } from "@/components/audit/audit-details";
import { AuditLog } from "@/components/audit/audit-log";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { DELETED_USER_LABEL } from "@/lib/audit/actor-label";
import { AUDIT_ACTION_LABELS, AUDIT_TARGET_LABELS, type AuditDetails } from "@/lib/audit/audit-texts";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { auditCases, auditEmpty, auditFirstPage, auditLastPage } from "../../fixtures/dto/audit";
import { planCatalog } from "../../fixtures/dto/billing";
import { mockProjectsByOrg, mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";

type AuditEventPage = components["schemas"]["AuditEventPage"];
type AuditEvent = components["schemas"]["AuditEvent"];

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const AUDIT_PATH = `/v1/orgs/${ORG}/audit`;
const PROJECT_ID = auditFirstPage.items.find((event) => event.target.type === "project")?.target.id ?? "missing-fixture";
const projectTemplate = mockProjectsByOrg[ORG]?.items[0];
if (projectTemplate === undefined) throw new Error("The shared projects fixture is missing");
const [fromPlan, toPlan] = planCatalog.items;
if (fromPlan === undefined || toPlan === undefined) throw new Error("The plan catalog fixture needs two plans");

interface Sent { readonly path: string; readonly search: URLSearchParams }

/** The role, the projects (the event's project named «Магазин») and the plans answer by default; `pages` answer the journal in order. */
function setup({ role = "owner", pages = [auditFirstPage], isMember = true, failingRequests = [] }: {
  readonly role?: string; readonly pages?: readonly AuditEventPage[]; readonly isMember?: boolean; readonly failingRequests?: readonly number[];
} = {}) {
  const sent: Sent[] = [];
  const fetchImpl = vi.fn((request: Request) => Promise.resolve(answer(request)));
  function answer(request: Request): Response {
    const url = new URL(request.url);
    const path = url.pathname.replace(/^\/api/, "");
    sent.push({ path, search: url.searchParams });
    if (path === "/v1/orgs") return Response.json({ items: isMember ? [{ ...mockSession.organizations[0], role }] : [] });
    if (path === `/v1/orgs/${ORG}/projects`) return Response.json({ items: [{ ...projectTemplate, id: PROJECT_ID, name: "Магазин" }] });
    if (path === "/v1/plans") return Response.json(planCatalog);
    if (path === AUDIT_PATH) {
      const count = sent.filter((item) => item.path === AUDIT_PATH).length;
      if (failingRequests.includes(count)) return Response.json({ code: "internal_error", message: "Down" }, { status: 500 });
      return Response.json(pages[count - 1] ?? auditEmpty);
    }
    return Response.json({ code: "not_found", message: "No answer in this test" }, { status: 404 });
  }
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrap = (children: ReactNode) => <ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>;
  const view = (children: ReactNode) => render(wrap(children));
  const auditRequests = () => sent.filter((item) => item.path === AUDIT_PATH);
  return { sent, view, auditRequests };
}

const entryOf = (action: AuditEvent["action"]) => screen.getByText(AUDIT_ACTION_LABELS[action]).closest("li") as HTMLElement;

/** Every raw id a page carries: none of them may reach the DOM (R8). */
const rawIdsOf = (page: AuditEventPage): readonly string[] => page.items.flatMap((event) => [event.id, event.target.id, ...(event.actor.user_id ? [event.actor.user_id] : [])]);

afterEach(() => { cleanup(); });

describe("AuditLog: listAuditEvents cases", () => {
  it("knows every case of audit.json", () => {
    expect(auditCases.map((item) => item.id).sort()).toEqual(["audit-empty", "audit-first-page", "audit-last-page"]);
  });

  it("audit-first-page: actions, people, the project by name and the details in words", async () => {
    const { view } = setup();
    const { container } = view(<AuditLog organizationId={ORG} />);
    expect(await screen.findByText(AUDIT_ACTION_LABELS["project.settings_updated"])).toBeTruthy();
    expect(screen.getAllByRole("listitem")).toHaveLength(auditFirstPage.items.length);

    const settings = entryOf("project.settings_updated");
    await waitFor(() => { expect(settings.textContent).toContain("Проект «Магазин»"); });
    expect(settings.textContent).toContain("Анна Коваль");
    expect(settings.textContent).toContain("Режим ключей свойств");
    expect(settings.textContent).toContain("Только разрешённые ключи");
    expect(settings.textContent).toContain("Версия настроек7");
    expect(entryOf("property.deletion_requested").textContent).toContain("Ключей свойств2");
    expect(entryOf("property.deletion_requested").textContent).toContain(AUDIT_TARGET_LABELS.property_deletion);
    expect(entryOf("export.requested").textContent).toContain("Олег Литвин");
    const payment = entryOf("subscription.state_changed");
    expect(payment.textContent).toContain("Платёжный провайдер");
    expect(payment.textContent).toContain("Пробный период → Подписка активна");
    expect(payment.textContent).toContain("Уведомление платёжного провайдера");
    expect(container.querySelector("time")?.textContent).toBe("15\u00A0дек.\u00A02026, 10:05\u00A0UTC");
    expect(screen.getByRole("button", { name: "Показать ещё" })).toBeTruthy();
    for (const id of rawIdsOf(auditFirstPage)) expect(container.textContent).not.toContain(id);
    await expectNoAxeViolations(container);
  });

  it("its own h2 by default; hasHeading={false} drops it under a page h1 of the same words and keeps the section's name", async () => {
    const { view } = setup();
    const { unmount } = view(<AuditLog organizationId={ORG} />);
    expect(screen.getByRole("heading", { level: 2, name: "Журнал аудита" })).toBeTruthy();
    unmount();
    const { container } = view(<AuditLog organizationId={ORG} hasHeading={false} />);
    expect(await screen.findByText(AUDIT_ACTION_LABELS["project.settings_updated"])).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Журнал аудита" })).toBeNull();
    expect(screen.getByRole("region", { name: "Журнал аудита" })).toBeTruthy();
    await expectNoAxeViolations(container);
  });

  it("«Показать ещё» asks the next page by next_cursor and appends it; the last page has no button", async () => {
    const { view, auditRequests } = setup({ pages: [auditFirstPage, auditLastPage] });
    const { container } = view(<AuditLog organizationId={ORG} />);
    fireEvent.click(await screen.findByRole("button", { name: "Показать ещё" }));
    expect(await screen.findByText(AUDIT_ACTION_LABELS["operator.owner_assigned"])).toBeTruthy();

    expect(auditRequests().map((item) => item.search.get("cursor"))).toEqual([null, auditFirstPage.next_cursor]);
    expect(auditRequests().every((item) => item.search.get("limit") === "50")).toBe(true);
    expect(screen.getAllByRole("listitem")).toHaveLength(auditFirstPage.items.length + auditLastPage.items.length);
    expect(screen.queryByRole("button", { name: "Показать ещё" })).toBeNull();

    const roleChange = entryOf("member.role_changed");
    expect(roleChange.textContent).toContain(DELETED_USER_LABEL);
    expect(roleChange.textContent).toContain("Наблюдатель → Администратор");
    expect(roleChange.textContent).toContain(AUDIT_TARGET_LABELS.user);
    expect(entryOf("organization.auto_deletion_scheduled").textContent).toContain("Система");
    expect(entryOf("operator.owner_assigned").textContent).toContain("Оператор Metrilark");
    for (const id of rawIdsOf(auditLastPage)) expect(container.textContent).not.toContain(id);
  });

  it("audit-empty: the journal says it is empty, not an error", async () => {
    const { view } = setup({ pages: [auditEmpty] });
    view(<AuditLog organizationId={ORG} />);
    expect(await screen.findByText("Журнал пуст: в организации ещё ничего не происходило.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Показать ещё" })).toBeNull();
  });
});

describe("AuditLog: only the owner reads the journal", () => {
  it.each(["admin", "viewer"])("an %s sees «Недостаточно прав» and sends no listAuditEvents", async (role) => {
    const { view, sent, auditRequests } = setup({ role });
    const { container } = view(<AuditLog organizationId={ORG} />);
    expect(await screen.findByText("Недостаточно прав")).toBeTruthy();
    expect(screen.getByText("Журнал видит только владелец организации.")).toBeTruthy();
    await waitFor(() => { expect(sent.some((item) => item.path === "/v1/orgs")).toBe(true); });
    expect(auditRequests()).toHaveLength(0);
    await expectNoAxeViolations(container);
  });

  it("nothing is shown or asked while the role is unknown", () => {
    const { view, auditRequests } = setup();
    view(<AuditLog organizationId={ORG} />);
    expect(screen.getByRole("status", { name: "Загрузка журнала аудита" })).toBeTruthy();
    expect(screen.queryByText("Недостаточно прав")).toBeNull();
    expect(auditRequests()).toHaveLength(0);
  });
});

describe("AuditLog: states found by the independent QA", () => {
  it("D-1: an organization the user does not belong to ends in «Нет доступа», not in a skeleton, and asks nothing", async () => {
    const { view, auditRequests } = setup({ isMember: false });
    const { container } = view(<AuditLog organizationId={ORG} />);
    expect(await screen.findByText("Нет доступа к этой организации.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Повторить" })).toBeNull();
    expect(screen.queryByRole("status", { name: "Загрузка журнала аудита" })).toBeNull();
    expect(auditRequests()).toHaveLength(0);
    await expectNoAxeViolations(container);
  });

  it("D-3: a failed second page keeps the loaded entries and retries in place", async () => {
    const { view, auditRequests } = setup({ pages: [auditFirstPage, auditFirstPage, auditLastPage], failingRequests: [2] });
    view(<AuditLog organizationId={ORG} />);
    fireEvent.click(await screen.findByRole("button", { name: "Показать ещё" }));
    expect((await screen.findByRole("alert")).textContent).toContain("Не удалось загрузить следующие записи");
    expect(screen.getAllByRole("listitem")).toHaveLength(auditFirstPage.items.length);
    expect(screen.queryByText("Журнал аудита не загрузился")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    await waitFor(() => { expect(screen.getAllByRole("listitem")).toHaveLength(auditFirstPage.items.length + auditLastPage.items.length); });
    expect(auditRequests().map((item) => item.search.get("cursor"))).toEqual([null, auditFirstPage.next_cursor, auditFirstPage.next_cursor]);
  });

  it("D-9: an action or object the contract does not know gets a neutral label, never an empty line", async () => {
    const event = { ...auditFirstPage.items[0] as AuditEvent, action: "future.action", target: { type: "future_object", id: "x_1" } } as unknown as AuditEvent;
    const { view } = setup({ pages: [{ items: [event], next_cursor: null }] });
    view(<AuditLog organizationId={ORG} />);
    expect(await screen.findByText("Другое действие")).toBeTruthy();
    expect(screen.getByText("Другой объект")).toBeTruthy();
  });

  it("D-4: a long name without spaces may wrap", async () => {
    const name = "А".repeat(150);
    const event: AuditEvent = { ...auditFirstPage.items[0] as AuditEvent, actor: { kind: "user", user_id: "usr_x", name, user_deleted: false } };
    const { view } = setup({ pages: [{ items: [event], next_cursor: null }] });
    view(<AuditLog organizationId={ORG} />);
    const nameElement = (await screen.findByText(name));
    expect(nameElement.className).toContain("overflow-wrap:anywhere");
  });
});

describe("audit texts", () => {
  it("every action and target type has its own label", () => {
    expect(Object.keys(AUDIT_ACTION_LABELS)).toHaveLength(38);
    expect(new Set(Object.values(AUDIT_ACTION_LABELS)).size).toBe(38);
    expect(new Set(Object.values(AUDIT_TARGET_LABELS)).size).toBe(Object.keys(AUDIT_TARGET_LABELS).length);
  });

  it("a user's name is data: hidden characters are shown, not applied", async () => {
    const event: AuditEvent = { ...auditFirstPage.items[0] as AuditEvent, actor: { kind: "user", user_id: "usr_x", name: "Анна‮лавок", user_deleted: false } };
    const { view } = setup({ pages: [{ items: [event], next_cursor: null }] });
    const { container } = view(<AuditLog organizationId={ORG} />);
    await screen.findByText(AUDIT_ACTION_LABELS[event.action]);
    expect(container.textContent).toContain("‹U+202E›");
  });
});

describe("AuditDetailsList: every details field in words, nothing else", () => {
  // `Required` makes a new `AuditDetails` field (an IP, a User-Agent, anything) break the typecheck here first.
  const allDetails: Required<AuditDetails> = {
    config_version: 12, property_policy: "open", from_role: "admin", to_role: "owner", reason: "account_deleted",
    fields: ["name", "timezone", "primary_goal_id", "domains", "path_templates", "property_denylist", "property_allowlist"],
    environment: "staging", scopes: ["ingest:write"], expires_at: "2027-01-31T00:00:00Z", display_suffix: "x9Qa",
    from: "active", to: "past_due", source: "reconcile", from_plan_id: fromPlan.id, to_plan_id: toPlan.id,
    window_start: "2026-12-01T00:00:00Z", events: 125000, reason_code: "ingest_outage", keys_count: 3,
  };
  const EXPECTED: Readonly<Record<keyof AuditDetails, string>> = {
    from_role: "Администратор → Владелец", to_role: "Администратор → Владелец", reason: "Удалил аккаунт",
    fields: "Название, часовой пояс, основная цель, домены, шаблоны путей, запрещённые ключи, разрешённые ключи",
    property_policy: "Принимаются все ключи", config_version: "12", environment: "Staging", scopes: "Отправка событий",
    display_suffix: "…x9Qa", expires_at: "31 янв. 2027, 00:00 UTC",
    from: "Подписка активна → Платёж не прошёл", to: "Подписка активна → Платёж не прошёл", source: "Сверка с платёжным провайдером",
    from_plan_id: `${fromPlan.name} → ${toPlan.name}`, to_plan_id: `${fromPlan.name} → ${toPlan.name}`,
    events: "125 000", window_start: "1 дек. 2026, 00:00 UTC", reason_code: "ingest_outage", keys_count: "3",
  };

  it("renders every field, never a raw key, an IP or a User-Agent", async () => {
    const { view } = setup();
    const { container } = view(<AuditDetailsList details={allDetails} />);
    await waitFor(() => { expect(container.textContent).toContain(EXPECTED.from_plan_id); });
    const values = [...container.querySelectorAll("dd")].map((item) => item.textContent.replace(/ | /g, " "));
    for (const [key, text] of Object.entries(EXPECTED)) expect(values, key).toContain(text);
    const text = container.textContent;
    for (const key of Object.keys(allDetails)) expect(text).not.toContain(key);
    expect(text).not.toMatch(/\bIP\b|User-Agent|user_agent|ip_address/i);
    await expectNoAxeViolations(container);
  });

  it("a key without an expiry says so; an action without details renders nothing", () => {
    const { view } = setup();
    view(<AuditDetailsList details={{ environment: "production", scopes: ["ingest:write"], display_suffix: "abcd", expires_at: null }} />);
    expect(screen.getByText("Бессрочно")).toBeTruthy();
    cleanup();
    const { container } = setup().view(<AuditDetailsList details={{}} />);
    expect(container.querySelector("dl")).toBeNull();
  });
});
