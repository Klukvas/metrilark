// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { KeepData } from "@/components/billing/keep-data";
import { DeletionBanner } from "@/components/deletion/deletion-banner";
import { DeletionPanel } from "@/components/deletion/deletion-panel";
import { RequestDeletionDialog } from "@/components/deletion/request-deletion-dialog";
import { DELETION_WARNING } from "@/components/management/organization-queries";
import { actionErrorText } from "@/lib/actions/messages";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { ApiError } from "@/lib/api/errors";
import { utcDate, utcDateTime } from "@/lib/billing/billing-format";
import { REQUIRED_ROLE_TEXT, type DeletionTarget } from "@/lib/deletion/deletion-target";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

import { subscriptionOf } from "../../fixtures/dto/billing";
import { DELETION_NOW, deletionCases } from "../../fixtures/dto/deletion";
import { LIFECYCLE_ORG_ID, LIFECYCLE_PROJECT_ID, organizationDeleting } from "../../fixtures/dto/lifecycle";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";
import { plain } from "./support/plain-text";

type Schemas = components["schemas"];
type Route = (method: string, path: string) => Response | undefined;

const ORGANIZATION: DeletionTarget = { type: "organization", organizationId: LIFECYCLE_ORG_ID };
const PROJECT: DeletionTarget = { type: "project", organizationId: LIFECYCLE_ORG_ID, projectId: LIFECYCLE_PROJECT_ID };
const ORG_PATH = `/v1/orgs/${LIFECYCLE_ORG_ID}`;
const ORG_DELETION = `${ORG_PATH}/deletion`;
const PROJECT_DELETION = `${ORG_PATH}/projects/${LIFECYCLE_PROJECT_ID}/deletion`;
const PASSWORD = "Test-only password phrase";

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"], now: Date.parse(DELETION_NOW) });
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(() => { cleanup(); vi.useRealTimers(); });

const refusal = (status: number, code: string, retryAfter?: number) => Response.json(
  { code, message: "Отказ сервера в тесте." },
  { status, headers: retryAfter === undefined ? {} : { "Retry-After": String(retryAfter) } },
);

function services(route: Route, { role = "owner", organization = mockSession.organizations[0] }: { readonly role?: Schemas["Role"]; readonly organization?: Schemas["OrganizationSummary"] | undefined } = {}) {
  const sent: string[] = [];
  const fetchImpl = vi.fn((request: Request) => {
    const path = new URL(request.url).pathname.replace(/^\/api/, "");
    if (path === "/v1/orgs") return Promise.resolve(Response.json({ items: [{ ...organization, role }] }));
    sent.push(`${request.method} ${path}`);
    return Promise.resolve(route(request.method, path) ?? refusal(404, "not_found"));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const value: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const wrapper = ({ children }: { readonly children: ReactNode }) => <ServicesContext value={value}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>;
  return { sent, wrapper };
}

const answering = (deletion: Schemas["Deletion"], path = ORG_DELETION): Route => (method, requested) => (method === "GET" && requested === path ? Response.json(deletion) : undefined);

describe("DeletionPanel", () => {
  it("scheduled: the cancel date and «Отменить удаление»; a cancel shows that it is cancelled", async () => {
    const read = answering(deletionCases.organizationScheduled);
    const { sent, wrapper } = services((method, path) => (method === "DELETE" ? Response.json({ ...deletionCases.organizationScheduled, state: "active" }) : read(method, path)));
    render(<DeletionPanel target={ORGANIZATION} />, { wrapper });
    expect(await screen.findByText(plain(`Отмена доступна до ${utcDateTime(deletionCases.organizationScheduled.purge_after)}.`))).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: "Отменить удаление" }));
    expect((await screen.findByRole("status")).textContent).toBe("Удаление отменено.");
    expect(sent).toContain(`DELETE ${ORG_DELETION}`);
  });

  it("a cancel answered 503: «Отмена не завершена», the postponed deletion read again and a wait before the repeat", async () => {
    let cancelled = false;
    const { wrapper } = services((method, path) => {
      if (method === "DELETE") { cancelled = true; return refusal(503, "temporarily_unavailable", 30); }
      return answering(cancelled ? deletionCases.organizationCancelPending : deletionCases.organizationScheduled)(method, path);
    });
    render(<DeletionPanel target={ORGANIZATION} />, { wrapper });
    fireEvent.click(await screen.findByRole("button", { name: "Отменить удаление" }));
    const pending = deletionCases.organizationCancelPending;
    expect(await screen.findByText(plain(`Отмена не завершена (${utcDateTime(pending.cancel_pending_at)}): удаление отложено. Повторите отмену.`))).toBeTruthy();
    expect(await screen.findByText(actionErrorText(new ApiError(503, "temporarily_unavailable", ""), "cancelOrganizationDeletion"))).toBeTruthy();
    expect(screen.getByText(plain(`Отмена доступна до ${utcDateTime(pending.purge_after)}.`))).toBeTruthy();
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Отменить удаление" }).disabled).toBe(true);
  });

  it("fenced: no cancel; the data leaves the working systems by live_purge_deadline", async () => {
    const { wrapper } = services(answering(deletionCases.projectFenced, PROJECT_DELETION));
    render(<DeletionPanel target={PROJECT} />, { wrapper });
    expect((await screen.findByText(/^Удаление идёт/u)).textContent).toBe(`Удаление идёт, отменить его уже нельзя. Данные будут удалены из рабочих систем не позже ${utcDateTime(deletionCases.projectFenced.live_purge_deadline)}.`);
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("verifying: the date the last backup expires", async () => {
    const { wrapper } = services(answering(deletionCases.organizationVerifying));
    render(<DeletionPanel target={ORGANIZATION} />, { wrapper });
    expect((await screen.findByText(/^Удаление идёт/u)).textContent).toBe(`Удаление идёт, отменить его уже нельзя. Резервные копии истекут не позже ${utcDateTime(deletionCases.organizationVerifying.backups_expire_by)}.`);
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("past purge_after: no cancel even in deleting.scheduled", async () => {
    vi.setSystemTime(Date.parse(deletionCases.organizationScheduled.purge_after));
    const { wrapper } = services(answering(deletionCases.organizationScheduled));
    render(<DeletionPanel target={ORGANIZATION} />, { wrapper });
    expect((await screen.findByText(/^Удаление идёт/u)).textContent).toBe("Удаление идёт, отменить его уже нельзя.");
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("system: the automatic deletion of an unpaid organization is cancelled by «Сохранить данные»", async () => {
    const read = answering(deletionCases.organizationSystem);
    const { wrapper } = services((method, path) => (method === "DELETE" ? Response.json({ ...deletionCases.organizationSystem, state: "active" }) : read(method, path)));
    render(<DeletionPanel target={ORGANIZATION} />, { wrapper });
    expect(await screen.findByText("Автоудаление неоплаченной организации")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Отменить удаление" })).toBeNull();
    fireEvent.click(await screen.findByRole("button", { name: "Сохранить данные" }));
    expect((await screen.findByRole("status")).textContent).toBe("Данные сохранены: удаление отменено, отсчёт автоудаления начат заново.");
  });

  it.each([
    ["viewer", ORGANIZATION, ORG_DELETION, deletionCases.organizationScheduled],
    ["admin", ORGANIZATION, ORG_DELETION, deletionCases.organizationScheduled],
    ["viewer", PROJECT, PROJECT_DELETION, deletionCases.projectScheduled],
  ] as const)("%s of the %o: the date without a cancel button", async (role, target, path, deletion) => {
    const { wrapper } = services(answering(deletion, path), { role });
    render(<DeletionPanel target={target} />, { wrapper });
    expect(await screen.findByText(REQUIRED_ROLE_TEXT[target.type])).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("an admin cancels a project's deletion", async () => {
    const { wrapper } = services(answering(deletionCases.projectScheduled, PROJECT_DELETION), { role: "admin" });
    render(<DeletionPanel target={PROJECT} />, { wrapper });
    expect(await screen.findByRole("button", { name: "Отменить удаление" })).toBeTruthy();
  });

  it("a deletion record that is not there never says «не найден» under the heading «удаляется»", async () => {
    const { sent, wrapper } = services(() => undefined);
    render(<DeletionPanel target={PROJECT} />, { wrapper });
    expect(await screen.findByText("Сроки удаления пока недоступны.")).toBeTruthy();
    expect(screen.queryByText(/не найден/)).toBeNull();
    const before = sent.filter((item) => item === `GET ${PROJECT_DELETION}`).length;
    fireEvent.click(screen.getByRole("button", { name: "Обновить" }));
    await waitFor(() => expect(sent.filter((item) => item === `GET ${PROJECT_DELETION}`).length).toBe(before + 1));
  });

  it("has no axe violations, cancellable or not", async () => {
    const { wrapper } = services(answering(deletionCases.organizationCancelPending));
    const { container } = render(<DeletionPanel target={ORGANIZATION} />, { wrapper });
    await screen.findByRole("button", { name: "Отменить удаление" });
    await expectNoAxeViolations(container);
  });
});

describe("RequestDeletionDialog", () => {
  it("says the lifecycle.md text word for word", async () => {
    const lifecycle = readFileSync(resolve(import.meta.dirname, "../../../docs/contracts/lifecycle.md"), "utf8");
    expect(lifecycle).toContain(`«${DELETION_WARNING}»`);
    const { wrapper } = services(() => undefined);
    render(<RequestDeletionDialog target={PROJECT} title="Удалить проект?" onClose={vi.fn()} />, { wrapper });
    expect(await screen.findByText(DELETION_WARNING)).toBeTruthy();
  });

  it("says the consequences in a few lines, keeps the long text behind «Подробнее», and focuses «Отмена»", async () => {
    const { wrapper } = services(() => undefined, { role: "admin" });
    const { container } = render(<RequestDeletionDialog target={ORGANIZATION} title="Удалить организацию?" confirmName="Кофейня" onClose={vi.fn()} />, { wrapper });
    expect(await screen.findByText("Организация и все её проекты станут недоступны сразу.")).toBeTruthy();
    expect(screen.getByText("Подписка не продлится, а когда пройдут 7 дней, она будет отменена сразу.")).toBeTruthy();
    expect(screen.getByText("Ранее скачанные экспорты отозвать нельзя.")).toBeTruthy();
    expect(screen.getByText("Подробнее: сроки, копии и экспорты").closest("details")?.contains(screen.getByText(DELETION_WARNING))).toBe(true);
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Отмена" }));
    await expectNoAxeViolations(container);
  });

  it("the organization's delete button waits for its typed name; «Отмена» closes without a request", async () => {
    const onClose = vi.fn();
    const { sent, wrapper } = services((method, path) => (method === "POST" && path === ORG_DELETION ? Response.json(deletionCases.organizationScheduled, { status: 202 }) : undefined), { role: "admin" });
    render(<RequestDeletionDialog target={ORGANIZATION} title="Удалить организацию?" confirmName="Кофейня" onClose={onClose} />, { wrapper });
    const confirm = await screen.findByRole<HTMLButtonElement>("button", { name: "Подтвердить удаление организации" });
    expect(confirm.disabled).toBe(true);
    const field = screen.getByRole("textbox", { name: /введите название организации: «Кофейня»/u });
    fireEvent.change(field, { target: { value: "Кофейн" } });
    expect(confirm.disabled).toBe(true);
    fireEvent.change(field, { target: { value: "  Кофейня " } });
    expect(confirm.disabled).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Отмена" }));
    expect(onClose).toHaveBeenCalledOnce();
    expect(sent.filter((item) => item.startsWith("POST"))).toHaveLength(0);
  });

  it("a project's dialog asks for no typed name", async () => {
    const { wrapper } = services(() => undefined);
    render(<RequestDeletionDialog target={PROJECT} title="Удалить проект?" onClose={vi.fn()} />, { wrapper });
    expect(screen.queryByRole("textbox")).toBeNull();
    expect((await screen.findByRole<HTMLButtonElement>("button", { name: "Подтвердить удаление проекта" })).disabled).toBe(false);
  });

  it("an owner sees that the next charge will not happen", async () => {
    const subscription = subscriptionOf("sub-active");
    const { wrapper } = services((method, path) => (path === `${ORG_PATH}/subscription` ? Response.json(subscription) : undefined));
    render(<RequestDeletionDialog target={ORGANIZATION} title="Удалить организацию?" onClose={vi.fn()} />, { wrapper });
    expect(await screen.findByText(plain(`Подписка не продлится: следующего списания ${utcDate(subscription.next_payment_at ?? "")} не будет.`))).toBeTruthy();
  });

  it("an admin's dialog sends no getSubscription", async () => {
    const { sent, wrapper } = services(() => undefined, { role: "admin" });
    render(<RequestDeletionDialog target={ORGANIZATION} title="Удалить организацию?" onClose={vi.fn()} />, { wrapper });
    await screen.findByText(DELETION_WARNING);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(sent).toEqual([]);
    expect(screen.queryByText(/следующего списания/u)).toBeNull();
  });

  it("asks for the password on 403 reauth_required and repeats the same request", async () => {
    let requests = 0;
    const onRequested = vi.fn(() => Promise.resolve());
    const onClose = vi.fn();
    const { sent, wrapper } = services((method, path) => {
      if (path === "/auth/reauth") return Response.json({ reauth_at: DELETION_NOW, valid_until: DELETION_NOW });
      if (method === "POST" && path === PROJECT_DELETION) return requests++ === 0 ? refusal(403, "reauth_required") : Response.json(deletionCases.projectScheduled, { status: 202 });
      return undefined;
    });
    render(<RequestDeletionDialog target={PROJECT} title="Удалить проект?" onClose={onClose} onRequested={onRequested} />, { wrapper });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить удаление проекта" }));
    fireEvent.change(await screen.findByLabelText("Пароль"), { target: { value: PASSWORD } });
    fireEvent.submit(screen.getByLabelText("Пароль").closest("form") ?? document.body);
    fireEvent.click(await screen.findByRole("button", { name: "Повторить" }));
    await waitFor(() => { expect(onClose).toHaveBeenCalledOnce(); });
    expect(onRequested).toHaveBeenCalledOnce();
    expect(sent.filter((item) => item === `POST ${PROJECT_DELETION}`)).toHaveLength(2);
  });

  it("429 deletion_rate_limited: the reason and a wait for Retry-After", async () => {
    const { wrapper } = services((method) => (method === "POST" ? refusal(429, "deletion_rate_limited", 3600) : undefined));
    render(<RequestDeletionDialog target={PROJECT} title="Удалить проект?" onClose={vi.fn()} />, { wrapper });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить удаление проекта" }));
    expect(await screen.findByText("Слишком много удалений за сутки. Повторите позже.")).toBeTruthy();
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Подтвердить удаление проекта" }).disabled).toBe(true);
    // An hour is written as hours and minutes, not 3600 s (QA 4-05 m7).
    expect(screen.getByText(/^Осталось .+\.$/u).textContent).toBe("Осталось 1 ч 00 мин.");
  });
});

describe("DeletionBanner", () => {
  it("nothing while the organization is not being deleted", () => {
    const organization = mockSession.organizations[0];
    if (organization === undefined) throw new Error("session fixture has no organization");
    const { container } = render(<DeletionBanner organization={organization} />);
    expect(container.textContent).toBe("");
  });

  it("the cancel date, a cancel to repeat and a link to the deletion panel", () => {
    const deletion = { ...deletionCases.organizationCancelPending, state: "deleting.scheduled" as const };
    render(<DeletionBanner organization={{ ...organizationDeleting, deletion }} />);
    expect(screen.getByRole("status").textContent).toBe(`Организация удаляется.Отменить удаление можно до ${utcDateTime(deletion.purge_after)}. Предыдущая отмена не завершена — повторите её. Подробнее об удалении`);
    expect(screen.getByRole("link", { name: "Подробнее об удалении" }).getAttribute("href")).toBe(`/o/${LIFECYCLE_ORG_ID}/settings`);
  });

  it.each([
    ["already past purge_after", 1000],
    ["exactly at purge_after", 0],
  ])("scheduled, %s: the cancel is closed and no date or retry text is shown", (_name, pastMs) => {
    const deletion = { ...deletionCases.organizationScheduled, state: "deleting.scheduled" as const, cancel_pending_at: null };
    vi.setSystemTime(Date.parse(deletion.purge_after) + pastMs);
    render(<DeletionBanner organization={{ ...organizationDeleting, deletion }} />);
    expect(screen.getByRole("status").textContent).toContain("Отменить удаление уже нельзя.");
    expect(screen.queryByText(/Отменить удаление можно до/u)).toBeNull();
    expect(screen.queryByText(/Предыдущая отмена/u)).toBeNull();
  });

  it("past the window: no cancel offered", () => {
    render(<DeletionBanner organization={{ ...organizationDeleting, deletion: { ...deletionCases.organizationVerifying, cancel_pending_at: null } }} />);
    expect(screen.getByText(/Отменить удаление уже нельзя\./u)).toBeTruthy();
  });
});

describe("KeepData", () => {
  const kept = subscriptionOf("sub-none-trial-expired-kept");

  it("an owner of an unpaid organization restarts the countdown; the answer replaces the cached subscription", async () => {
    const answer = { ...kept, data_kept_at: DELETION_NOW };
    const { sent, wrapper } = services((method, path) => {
      if (path === `${ORG_PATH}/subscription`) return Response.json(kept);
      return method === "POST" && path === `${ORG_PATH}/keep-data` ? Response.json(answer) : undefined;
    });
    render(<KeepData organizationId={LIFECYCLE_ORG_ID} />, { wrapper });
    expect(await screen.findByText(plain(`Без оплаты организация будет удалена автоматически не раньше ${utcDateTime(kept.auto_deletion_at ?? "")}.`))).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Сохранить данные" }));
    expect((await screen.findByRole("status")).textContent).toBe(`Данные сохранены ${utcDateTime(DELETION_NOW)}: отсчёт автоудаления начат заново.`);
    expect(sent).toContain(`POST ${ORG_PATH}/keep-data`);
  });

  it.each([
    ["a subscription without auto_deletion_at", subscriptionOf("sub-active"), "owner", undefined],
    ["an organization already being deleted", kept, "owner", organizationDeleting],
    ["an admin", kept, "admin", undefined],
  ] as const)("hidden for %s", async (_case, subscription, role, organization) => {
    const { sent, wrapper } = services(() => Response.json(subscription), { role, organization });
    const { container } = render(<KeepData organizationId={LIFECYCLE_ORG_ID} />, { wrapper });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(container.textContent).toBe("");
    if (role === "admin") expect(sent).toEqual([]);
  });
});
