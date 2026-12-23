// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { keyActions } from "@/components/properties/property-actions";
import { PropertyDeletionStatus } from "@/components/properties/property-deletion-status";
import { PropertyKeyHoldBanner } from "@/components/properties/property-key-hold-banner";
import { PropertyRegistry } from "@/components/properties/property-registry";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { DELETED_USER_LABEL } from "@/lib/audit/actor-label";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";
import { PROPERTY_DELETION_POLL_MS } from "@/lib/settings/property-registry";
import { DELETION_STATE_LABELS, KEY_BLOCK_TEXT, KEY_DELETION_TEXT, KEY_HOLD_TEXT, STATUS_LABELS } from "@/lib/settings/property-texts";

import { mockSettings } from "../../fixtures/dto/auth-management";
import { allErrorCases } from "../../fixtures/dto/errors";
import { propertyDeletionCases, propertyDeletionOf } from "../../fixtures/dto/property-deletions";
import { emptyPropertyKeys, heldPropertyKeys, propertyKeyRegistry, propertyKeysOverLimit } from "../../fixtures/dto/property-keys";
import { mockSession } from "../../fixtures/dto/session";
import { expectNoAxeViolations } from "./support/axe";

const ORG = mockSession.organizations[0]?.id ?? "missing-fixture";
const PROJECT_ID = "prj_01j3tw4000e008000000000051";
const SCOPE = { organizationId: ORG, projectId: PROJECT_ID, environment: "production" } as const;
const PROJECT_PATH = `/v1/orgs/${ORG}/projects/${PROJECT_ID}`;
const created = propertyDeletionOf("property-deletion-created");

type Answer = (method: string, path: string, count: number) => Response | undefined;
interface Sent { readonly method: string; readonly path: string; readonly body: unknown }

function errorAnswer(id: string): Response {
  const found = allErrorCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The error fixture ${id} is missing`);
  return Response.json(found.response, { status: found.status, headers: found.headers });
}

/** The registry, settings in `policy` mode and the role answer by default; `answer` decides everything else first. */
function setup({ answer = () => undefined, role = "admin", policy = "open", registry = propertyKeyRegistry }: {
  readonly answer?: Answer; readonly role?: string; readonly policy?: "open" | "allowlist"; readonly registry?: unknown;
} = {}) {
  const sent: Sent[] = [];
  const fetchImpl = vi.fn(async (request: Request) => {
    const url = new URL(request.url);
    const path = url.pathname.replace(/^\/api/, "");
    const text = request.method === "GET" ? "" : await request.text();
    sent.push({ method: request.method, path, body: text === "" ? undefined : JSON.parse(text) as unknown });
    const count = sent.filter((item) => item.method === request.method && item.path === path).length;
    const chosen = answer(request.method, path, count);
    if (chosen !== undefined) return chosen;
    if (path === "/v1/orgs") return Response.json({ items: [{ ...mockSession.organizations[0], role }] });
    if (path === `${PROJECT_PATH}/properties`) return Response.json(registry);
    if (path === `${PROJECT_PATH}/settings` || path.endsWith("/approve") || path.endsWith("/deny")) {
      return Response.json({ ...mockSettings, property_policy: policy }, { headers: { ETag: `"${mockSettings.config_version}"` } });
    }
    if (path === "/auth/reauth") return Response.json({ reauth_at: "2026-12-15T09:40:00Z", valid_until: "2026-12-15T09:50:00Z" });
    return Response.json({ code: "not_found", message: "No answer in this test" }, { status: 404 });
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetchImpl, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const view = (children: ReactNode) => render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>{children}</StepUpProvider></QueryClientProvider></ServicesContext>);
  return { sent, view };
}

const rowOf = async (key: string) => (await screen.findByRole("rowheader", { name: key })).closest("tr") as HTMLElement;
const posts = (sent: readonly Sent[]) => sent.filter((item) => item.method === "POST");

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
  window.history.replaceState(null, "", "/o/org/p/prj/settings/properties");
});
afterEach(() => { cleanup(); vi.useRealTimers(); });

describe("texts of lifecycle.md, word for word", () => {
  const lifecycle = readFileSync(resolve(import.meta.dirname, "../../../docs/contracts/lifecycle.md"), "utf8");

  it.each([["the deletion dialog", KEY_BLOCK_TEXT], ["the deletion consequences", KEY_DELETION_TEXT], ["the key hold", KEY_HOLD_TEXT]])("%s", (_name, text) => {
    expect(lifecycle).toContain(`«${text}»`);
  });

  it("the hold banner names no key and says nothing of deletion", () => {
    const { container } = render(<PropertyKeyHoldBanner />);
    expect(container.textContent).toBe(`${KEY_HOLD_TEXT}.`);
    expect(container.textContent).not.toMatch(/удал/iu);
    for (const item of propertyKeyRegistry.items) expect(container.textContent).not.toContain(item.key);
  });
});

describe("PropertyRegistry", () => {
  it("shows every status of the shared registry with its facts", async () => {
    const { view } = setup();
    const { container } = view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    for (const item of propertyKeyRegistry.items) expect(within(await rowOf(item.key)).getByText(STATUS_LABELS[item.status])).toBeTruthy();
    expect(new Set(propertyKeyRegistry.items.map((item) => item.status))).toEqual(new Set(Object.keys(STATUS_LABELS)));
    expect(screen.getByText("Открытый режим: новые ключи попадают в отчёты сразу; ненужные можно запретить.")).toBeTruthy();
    // QA D-14: the abbreviation «ПД» is written out.
    expect(screen.getByRole("columnheader", { name: "Заменено правилами защиты персональных данных за 7 дней" })).toBeTruthy();
    expect(screen.queryByText(/ПД/u)).toBeNull();
    await expectNoAxeViolations(container);
  });

  it("its own h2 by default; hasHeading={false} drops it under a page h1 of the same words and keeps the section's name", async () => {
    const { view } = setup();
    const { unmount } = view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    expect(screen.getByRole("heading", { level: 2, name: "Ключи свойств" })).toBeTruthy();
    unmount();
    const { container } = view(<PropertyRegistry scope={SCOPE} deletionId={null} hasHeading={false} />);
    await rowOf(propertyKeyRegistry.items[0]?.key ?? "missing-fixture");
    expect(screen.queryByRole("heading", { name: "Ключи свойств" })).toBeNull();
    expect(screen.getByRole("region", { name: "Ключи свойств" })).toBeTruthy();
    await expectNoAxeViolations(container);
  });

  it("an empty registry says so", async () => {
    const { view } = setup({ registry: emptyPropertyKeys });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    expect(await screen.findByText("Ключей свойств пока нет: события со свойствами в эту среду ещё не приходили.")).toBeTruthy();
  });

  it("over the project limit: the warning and the removed key names without values", async () => {
    const { view } = setup({ registry: { ...propertyKeysOverLimit, registry_updated_at: null } });
    const { container } = view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    expect(await screen.findByText(/В проекте больше 100 ключей/u)).toBeTruthy();
    expect(container.textContent).toContain("email — 14, phone — 3, другие — 2");
    expect(screen.getByText("Время обновления реестра неизвестно.")).toBeTruthy();
  });

  it("a held key: the banner over the list", async () => {
    const { view } = setup({ registry: heldPropertyKeys });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    expect(await screen.findByRole("note", { name: "Ключ свойства на проверке" })).toBeTruthy();
  });

  it("allowlist mode: «Одобрить» a waiting key, «Снять запрет» a denied one, nothing for a deleted one", async () => {
    const { view } = setup({ policy: "allowlist" });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    expect(await screen.findByText(/Режим разрешённого списка/u)).toBeTruthy();
    expect(within(await rowOf("referral_code")).getByRole("button", { name: "Одобрить: referral_code" })).toBeTruthy();
    expect(within(await rowOf("coupon")).getByRole("button", { name: "Снять запрет: coupon" })).toBeTruthy();
    const deleted = await rowOf("customer_email");
    expect(within(deleted).queryAllByRole("button")).toEqual([]);
    expect(within(deleted).queryByRole("checkbox")).toBeNull();
  });

  it("open mode has no «Одобрить» for a waiting key", () => {
    const waiting = propertyKeyRegistry.items.find((item) => item.status === "pending_approval");
    if (waiting === undefined) throw new Error("The registry fixture lacks a waiting key");
    expect(keyActions(waiting, "open").map((item) => item.label)).toEqual(["Запретить"]);
    expect(keyActions(waiting, "allowlist").map((item) => item.label)).toEqual(["Одобрить", "Запретить"]);
  });

  it("a viewer reads without any action", async () => {
    const { view } = setup({ role: "viewer" });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    await rowOf("plan");
    await waitFor(() => expect(screen.queryAllByRole("button")).toEqual([]));
    expect(screen.queryAllByRole("checkbox")).toEqual([]);
  });

  it("deny goes out at once, without a password prompt, and the registry is read again", async () => {
    const { sent, view } = setup();
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    fireEvent.click(within(await rowOf("plan")).getByRole("button", { name: "Запретить: plan" }));
    await waitFor(() => expect(posts(sent)).toEqual([{ method: "POST", path: `${PROJECT_PATH}/properties/plan/deny`, body: undefined }]));
    await waitFor(() => expect(sent.filter((item) => item.path === `${PROJECT_PATH}/properties`)).toHaveLength(2));
    expect(screen.queryByLabelText("Пароль")).toBeNull();
  });

  it("approve of a deleted key: the refusal in words", async () => {
    const { view } = setup({ answer: (method, path) => (path.endsWith("/approve") ? errorAnswer("err-property-approve-deleted") : undefined) });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    fireEvent.click(within(await rowOf("coupon")).getByRole("button", { name: "Снять запрет: coupon" }));
    expect((await screen.findByRole("alert")).textContent).toBe("Этот ключ уже удалён или его статус изменился. Обновите список ключей.");
  });
});

describe("deletion of keys' data", () => {
  const deletionAnswer = (refusal: Response | null): Answer => (method, path, count) => {
    if (method === "POST" && path === `${PROJECT_PATH}/property-deletions`) return count === 1 && refusal !== null ? refusal : Response.json(created, { status: 202 });
    if (method === "GET" && path === `${PROJECT_PATH}/property-deletions/${created.id}`) return Response.json(created);
    return undefined;
  };

  async function openDialog(): Promise<HTMLElement> {
    fireEvent.click(within(await rowOf("coupon")).getByRole("checkbox", { name: "Выбрать для удаления: coupon" }));
    fireEvent.click(within(await rowOf("plan")).getByRole("checkbox", { name: "Выбрать для удаления: plan" }));
    fireEvent.click(screen.getByRole("button", { name: "Удалить данные ключей (2)…" }));
    return screen.findByRole("dialog", { name: "Удалить данные ключей?" });
  }

  it("asks for the password, repeats, then follows the operation by ?deletion=", async () => {
    const { sent, view } = setup({ answer: deletionAnswer(errorAnswer("err-property-deletion-reauth")) });
    const { container } = view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const dialog = await openDialog();
    expect(within(dialog).getByText(`${KEY_BLOCK_TEXT}.`)).toBeTruthy();
    expect(within(dialog).getByText(`${KEY_DELETION_TEXT}.`)).toBeTruthy();
    await expectNoAxeViolations(container);
    fireEvent.click(within(dialog).getByRole("button", { name: "Удалить данные навсегда" }));
    fireEvent.change(await screen.findByLabelText("Пароль"), { target: { value: "a valid current password" } });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
    fireEvent.click(await screen.findByRole("button", { name: "Повторить" }));
    expect(await screen.findByText(DELETION_STATE_LABELS.hidden)).toBeTruthy();
    expect(new URL(window.location.href).searchParams.get("deletion")).toBe(created.id);
    const deletions = posts(sent).filter((item) => item.path.endsWith("/property-deletions"));
    expect(deletions.map((item) => item.body)).toEqual([{ keys: ["coupon", "plan"] }, { keys: ["coupon", "plan"] }]);
    expect(screen.queryByRole("dialog", { name: "Удалить данные ключей?" })).toBeNull();
  });

  it("429 deletion_rate_limited: the daily limit and a locked button", async () => {
    const { view } = setup({ answer: deletionAnswer(errorAnswer("err-property-deletion-rate-limited")) });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const dialog = await openDialog();
    fireEvent.click(within(dialog).getByRole("button", { name: "Удалить данные навсегда" }));
    expect((await within(dialog).findByRole("alert")).textContent).toBe("Лимит удалений ключей: 10 в сутки на проект. Повторите позже.");
    expect(within(dialog).getByRole("button", { name: "Удалить данные навсегда" }).getAttribute("aria-disabled")).toBe("true");
  });

  it("selects at most 20 keys", async () => {
    const items = Array.from({ length: 21 }, (_, index) => ({ ...propertyKeyRegistry.items[0], key: `key_${index}`, status: "allowed" }));
    const { view } = setup({ registry: { ...propertyKeyRegistry, items } });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    await rowOf("key_20");
    // One role query for the whole table: twenty per-row role queries ran past the 5 s timeout under CI load.
    const boxes = new Map(screen.getAllByRole("checkbox").map((box) => [box.getAttribute("aria-label"), box]));
    const boxOf = (key: string) => {
      const box = boxes.get(`Выбрать для удаления: ${key}`);
      if (box === undefined) throw new Error(`No checkbox for ${key}`);
      return box;
    };
    for (let index = 0; index < 20; index += 1) fireEvent.click(boxOf(`key_${index}`));
    expect(boxOf("key_20").hasAttribute("disabled")).toBe(true);
  });
});

describe("PropertyDeletionStatus", () => {
  it.each(propertyDeletionCases.map((item) => [item.id, item.response] as const))("%s", async (_id, deletion) => {
    const { view } = setup({ answer: (_method, path) => (path.endsWith(deletion.id) ? Response.json(deletion) : undefined) });
    const { container } = view(<PropertyDeletionStatus project={SCOPE} deletionId={deletion.id} />);
    const current = await screen.findByText(DELETION_STATE_LABELS[deletion.state], { exact: false, selector: "li" });
    expect(current.closest("li")?.getAttribute("aria-current")).toBe("step");
    expect(container.textContent).toContain(deletion.keys.join(", "));
    if (deletion.backups_expire_by) expect(container.textContent).toContain("Резервные копии истекут");
    else expect(container.textContent).not.toContain("Резервные копии");
    expect(screen.queryByText("Удалено из рабочих хранилищ", { selector: "dt" }) !== null).toBe(deletion.state === "completed");
  });

  it("a deleted requester is «Удалённый пользователь»", async () => {
    const deletion = { ...created, requested_by: { kind: "user" as const, user_id: null, name: null, user_deleted: true } };
    const { view } = setup({ answer: (_method, path) => (path.endsWith(deletion.id) ? Response.json(deletion) : undefined) });
    view(<PropertyDeletionStatus project={SCOPE} deletionId={deletion.id} />);
    expect(await screen.findByText(new RegExp(DELETED_USER_LABEL, "u"))).toBeTruthy();
  });

  it("polls from hidden to completed and then stops", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const steps = ["property-deletion-created", "property-deletion-purging", "property-deletion-verifying", "property-deletion-completed"]
      .map((id) => ({ ...propertyDeletionOf(id), id: created.id }));
    const { sent, view } = setup({ answer: (_method, path, count) => (path.endsWith(created.id) ? Response.json(steps[Math.min(count, steps.length) - 1]) : undefined) });
    view(<PropertyDeletionStatus project={SCOPE} deletionId={created.id} />);
    await screen.findByText(DELETION_STATE_LABELS.hidden, { exact: false, selector: "li" });
    await act(async () => { await vi.advanceTimersByTimeAsync(PROPERTY_DELETION_POLL_MS * 3); });
    await waitFor(() => expect(screen.getByText("Удалено из рабочих хранилищ", { selector: "dt" })).toBeTruthy());
    const polls = sent.filter((item) => item.path.endsWith(created.id)).length;
    await act(async () => { await vi.advanceTimersByTimeAsync(PROPERTY_DELETION_POLL_MS * 3); });
    expect(sent.filter((item) => item.path.endsWith(created.id))).toHaveLength(polls);
  });
});

describe("states found by the independent QA", () => {
  const withPlanDenied = { ...propertyKeyRegistry, items: propertyKeyRegistry.items.map((item) => (item.key === "plan" ? { ...item, status: "denied" as const } : item)) };

  it("D-2: a deny is announced in a region that was already there, and focus stays in the key's row", async () => {
    const { view } = setup({ answer: (_method, path, count) => (path === `${PROJECT_PATH}/properties` && count > 1 ? Response.json(withPlanDenied) : undefined) });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const row = await rowOf("plan");
    const region = within(row).getByRole("status");
    expect(region.textContent).toBe("");
    const button = within(row).getByRole("button", { name: "Запретить: plan" });
    button.focus();
    fireEvent.click(button);
    expect(button.getAttribute("aria-disabled")).toBe("true");
    expect(document.activeElement).toBe(button);
    await waitFor(() => expect(region.textContent).toBe("Ключ запрещён: plan."));
    const undo = await within(row).findByRole("button", { name: "Снять запрет: plan" });
    await waitFor(() => expect(document.activeElement).toBe(undo));
  });

  it("round 2: two clicks in one tick on different buttons of a row send one request and keep the first one's result", async () => {
    const { sent, view } = setup({ policy: "allowlist" });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const row = await rowOf("referral_code");
    const approve = within(row).getByRole("button", { name: "Одобрить: referral_code" });
    const deny = within(row).getByRole("button", { name: "Запретить: referral_code" });
    act(() => { approve.click(); deny.click(); });
    await waitFor(() => expect(within(row).getByRole("status").textContent).toBe("Ключ одобрен: referral_code."));
    expect(posts(sent)).toEqual([{ method: "POST", path: `${PROJECT_PATH}/properties/referral_code/approve`, body: undefined }]);
    expect(within(row).queryByRole("alert")).toBeNull();
  });

  it("round 2: a key that ends with no action leaves focus on its row, not on the page", async () => {
    const excluded = { ...propertyKeyRegistry, items: propertyKeyRegistry.items.map((item) => (item.key === "plan" ? { ...item, status: "excluded" as const } : item)) };
    const { view } = setup({ answer: (_method, path, count) => (path === `${PROJECT_PATH}/properties` && count > 1 ? Response.json(excluded) : undefined) });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const row = await rowOf("plan");
    const button = within(row).getByRole("button", { name: "Запретить: plan" });
    button.focus();
    fireEvent.click(button);
    await waitFor(() => expect(within(row).queryByRole("button", { name: /plan/ })).toBeNull());
    await waitFor(() => expect(document.activeElement).toBe(row));
    expect(within(row).getByRole("status").textContent).toBe("Ключ запрещён: plan.");
  });

  async function denyThroughStepUp(registryAfter: unknown) {
    // jsdom has no inert: emulate a modal dialog that refuses focus for everything outside it.
    // eslint-disable-next-line @typescript-eslint/unbound-method -- called with the right `this` below
    const realFocus = HTMLElement.prototype.focus;
    vi.spyOn(HTMLElement.prototype, "focus").mockImplementation(function focusUnlessBehindDialog(this: HTMLElement, options?: FocusOptions) {
      const dialog = document.querySelector("dialog[open]");
      if (dialog === null || dialog.contains(this)) realFocus.call(this, options);
    });
    const reauth = Response.json({ code: "reauth_required", message: "reauth" }, { status: 403 });
    const { view } = setup({ answer: (_method, path, count) => {
      if (path.endsWith("/deny")) return count === 1 ? reauth : undefined;
      return path === `${PROJECT_PATH}/properties` && count > 1 ? Response.json(registryAfter) : undefined;
    } });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const row = await rowOf("plan");
    const button = within(row).getByRole("button", { name: "Запретить: plan" });
    button.focus();
    fireEvent.click(button);
    await screen.findByRole("dialog");
    fireEvent.change(screen.getByLabelText("Пароль"), { target: { value: "a valid current password" } });
    fireEvent.click(screen.getByRole("button", { name: "Подтвердить" }));
    await screen.findByText("Пароль подтверждён. Повторите исходное действие.");
    fireEvent.click(screen.getByRole("button", { name: "Повторить" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    return row;
  }

  it("N-3: a deny through the step-up dialog that leaves the key with no action ends on its row, not on the page", async () => {
    const excluded = { ...propertyKeyRegistry, items: propertyKeyRegistry.items.map((item) => (item.key === "plan" ? { ...item, status: "excluded" as const } : item)) };
    const row = await denyThroughStepUp(excluded);
    await waitFor(() => expect(document.activeElement).toBe(row));
    expect(row.className).toContain("focus:outline-focus");
  });

  it("N-3: when the opener still exists the dialog gives focus back to it", async () => {
    const row = await denyThroughStepUp(propertyKeyRegistry);
    await waitFor(() => expect(document.activeElement).toBe(within(row).getByRole("button", { name: "Запретить: plan" })));
  });

  const pause = (ms: number) => new Promise<void>((resolve) => { setTimeout(resolve, ms); });

  it("round 5: focus the user moved elsewhere during the wait is left alone", async () => {
    const { view } = setup();
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const row = await rowOf("plan");
    const button = within(row).getByRole("button", { name: "Запретить: plan" });
    button.focus();
    fireEvent.click(button);
    await waitFor(() => expect(within(row).getByRole("status").textContent).toBe("Ключ запрещён: plan."));
    const other = within(await rowOf("coupon")).getAllByRole("button")[0];
    if (other === undefined) throw new Error("The other row has no button");
    other.focus();
    await act(async () => { await pause(150); });
    expect(document.activeElement).toBe(other);
  });

  it("round 5: lost focus (on the page) goes back to the row's first button", async () => {
    const { view } = setup();
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const row = await rowOf("plan");
    const button = within(row).getByRole("button", { name: "Запретить: plan" });
    button.focus();
    fireEvent.click(button);
    await waitFor(() => expect(within(row).getByRole("status").textContent).toBe("Ключ запрещён: plan."));
    button.blur();
    await waitFor(() => expect(document.activeElement).toBe(button));
  });

  it("round 5: unmounting during the wait stops the focus loop", async () => {
    const { view } = setup();
    const { unmount } = view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const row = await rowOf("plan");
    const button = within(row).getByRole("button", { name: "Запретить: plan" });
    fireEvent.click(button);
    await waitFor(() => expect(within(row).getByRole("status").textContent).toBe("Ключ запрещён: plan."));
    const focus = vi.spyOn(HTMLElement.prototype, "focus");
    unmount();
    await act(async () => { await pause(150); });
    expect(focus).not.toHaveBeenCalled();
  });

  it("round 5: a new action cancels the previous focus loop", async () => {
    const { view } = setup({ policy: "allowlist" });
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const row = await rowOf("referral_code");
    const ids: number[] = [];
    const realRequest = window.requestAnimationFrame.bind(window);
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => { const id = realRequest(callback); ids.push(id); return id; });
    const cancel = vi.spyOn(window, "cancelAnimationFrame");
    fireEvent.click(within(row).getByRole("button", { name: "Запретить: referral_code" }));
    await waitFor(() => expect(within(row).getByRole("status").textContent).toBe("Ключ запрещён: referral_code."));
    const pendingLoop = ids.at(-1);
    cancel.mockClear();
    fireEvent.click(within(row).getByRole("button", { name: "Запретить: referral_code" }));
    expect(cancel).toHaveBeenCalledWith(pendingLoop);
  });

  it("N-1: the live region of a key's actions has a positioned parent inside the scrolling table region", async () => {
    const { view } = setup();
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const region = within(await rowOf("plan")).getByRole("status");
    expect(region.parentElement?.classList.contains("relative")).toBe(true);
    expect(region.closest("[role='region']")).not.toBeNull();
  });

  it("N-2: the row that takes fallback focus shows the ring on plain :focus", async () => {
    const { view } = setup();
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    expect((await rowOf("plan")).className).toContain("focus:outline-focus");
  });

  it("D-2b: the scrollable table is a focusable, named region (a viewer has no other focus stop in it)", async () => {
    const { view } = setup({ role: "viewer" });
    const { container } = view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const region = await screen.findByRole("region", { name: "Таблица: ключи свойств" });
    expect(region.getAttribute("tabindex")).toBe("0");
    expect(region.querySelector("table")).not.toBeNull();
    await expectNoAxeViolations(container);
  });

  it("the «Типы значений» column is left out while no key has value types, and comes back with the first one", async () => {
    const empty = setup({ role: "viewer" });
    empty.view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    await rowOf("plan");
    expect(screen.queryByRole("columnheader", { name: "Типы значений" })).toBeNull();
    cleanup();
    const [first, ...rest] = propertyKeyRegistry.items;
    if (first === undefined) throw new Error("The registry fixture has no keys");
    const typed = setup({ role: "viewer", registry: { ...propertyKeyRegistry, items: [{ ...first, value_types: ["string", "number"] }, ...rest] } });
    typed.view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    expect(await screen.findByRole("columnheader", { name: "Типы значений" })).toBeTruthy();
    expect(within(await rowOf(first.key)).getByText("строка, число")).toBeTruthy();
  });

  it("a tap beside the small checkbox selects the key too (a 44 px target around a 13 px box)", async () => {
    const { view } = setup();
    view(<PropertyRegistry scope={SCOPE} deletionId={null} />);
    const row = await rowOf("plan");
    const checkbox = within(row).getByRole<HTMLInputElement>("checkbox");
    const area = checkbox.parentElement?.querySelector("[aria-hidden=\"true\"]");
    if (!area) throw new Error("The hit area is missing");
    fireEvent.click(area);
    expect(checkbox.checked).toBe(true);
    expect(within(row).getByRole("checkbox", { name: "Выбрать для удаления: plan" })).toBe(checkbox);
  });

  it("D-6: an unknown deletion id is «Операция удаления не найдена», not a missing project", async () => {
    const { view } = setup();
    view(<PropertyDeletionStatus project={SCOPE} deletionId="pdl_00000000000000000000000000" />);
    expect(await screen.findByText("Операция удаления не найдена.")).toBeTruthy();
    expect(screen.queryByText(/Проект не найден/)).toBeNull();
  });
});
