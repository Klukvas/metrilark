// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";

import { TeamView } from "@/components/management/team-view";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { CacheEpoch } from "@/lib/query/epoch";
import { ServicesContext, type AppServices } from "@/lib/services";

type Member = components["schemas"]["Member"];
type Invitation = components["schemas"]["Invitation"];
const self: Member = { user_id: "usr_self", email: "alice@example.com", name: null, user_deleted: false, role: "owner", joined_at: "2026-11-01T09:00:00Z" };
const colleague: Member = { ...self, user_id: "usr_other", email: "bob@example.com", name: "Борис" };

afterEach(cleanup);

function setup({ members = [self], invitations = [], viewer = false, patch }: { readonly members?: Member[]; readonly invitations?: Invitation[]; readonly viewer?: boolean; readonly patch?: () => Promise<Response> } = {}) {
  const fetcher = vi.fn((request: Request) => {
    if (request.method === "PATCH") return patch?.() ?? Promise.resolve(new Response(null, { status: 204 }));
    const path = new URL(request.url).pathname;
    if (path.endsWith("/session")) return Promise.resolve(Response.json({ user: { id: self.user_id } }));
    if (path.endsWith("/members")) return Promise.resolve(Response.json({ items: members }));
    if (path.endsWith("/invitations")) return Promise.resolve(Response.json({ items: invitations }));
    if (path.endsWith("/orgs")) return Promise.resolve(Response.json({ items: [{ id: "org_test", role: viewer ? "viewer" : "owner" }] }));
    throw new Error(`Unexpected request: ${request.method} ${path}`);
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider><TeamView organizationId="org_test" /></StepUpProvider></QueryClientProvider></ServicesContext>);
  return { fetcher };
}

const SOLE_OWNER_HINT = "Вы единственный владелец. Чтобы сменить роль или выйти, сначала назначьте владельцем другого участника.";

it("shows the sole owner's role as text, not a control, and explains how to continue", async () => {
  const { fetcher } = setup();
  const leave = await screen.findByRole<HTMLButtonElement>("button", { name: "Выйти из организации" });
  const table = screen.getByRole("table", { name: "Участники организации" });
  expect(within(table).queryByRole("combobox")).toBeNull();
  expect(within(table).queryByRole("button", { name: "Сохранить роль" })).toBeNull();
  expect(screen.getByText("Владелец", { selector: "p" })).toBeTruthy();
  expect(leave.disabled).toBe(true);
  // The disabled look is the neutral one; the red tokens are only the enabled base, so the pixels need not catch it.
  expect(leave.className).toContain("disabled:text-text-secondary");
  expect(leave.className).toContain("disabled:border-control-border");
  const hint = screen.getByText(SOLE_OWNER_HINT);
  expect(leave.getAttribute("aria-describedby")).toBe(hint.id);
  fireEvent.click(leave);
  expect(fetcher.mock.calls.some(([request]) => request.method !== "GET")).toBe(false);
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("a non-owner viewer sees roles as text and no sole-owner hint", async () => {
  setup({ viewer: true, members: [self, colleague] });
  const table = await screen.findByRole("table", { name: "Участники организации" });
  expect(within(table).queryByRole("combobox")).toBeNull();
  expect(screen.queryByText(SOLE_OWNER_HINT)).toBeNull();
});

it("allows role changes and leaving when another owner is present and renders a single set of controls", async () => {
  setup({ members: [self, colleague] });
  const table = await screen.findByRole("table", { name: "Участники организации" });
  const select = await screen.findByRole<HTMLSelectElement>("combobox", { name: "Роль alice@example.com" });
  expect(select.disabled).toBe(false);
  const leave = screen.getByRole<HTMLButtonElement>("button", { name: "Выйти из организации" });
  expect(leave.disabled).toBe(false);
  expect(leave.getAttribute("aria-disabled")).toBeNull();
  expect(leave.className).toContain("text-danger");
  expect(leave.className).toContain("border-danger");
  expect(screen.queryByText(SOLE_OWNER_HINT)).toBeNull();
  expect(within(table).getAllByRole("row")).toHaveLength(3);
  expect(within(table).getAllByRole("combobox")).toHaveLength(2);
  expect(within(table).getAllByRole("button", { name: "Сохранить роль" })).toHaveLength(2);
  expect(within(table).getByRole("columnheader", { name: "Дата присоединения" })).toBeTruthy();
  expect(table.querySelectorAll("time")).toHaveLength(2);
  expect(screen.getByText("Даты присоединения — в UTC.")).toBeTruthy();
});

it("keeps cards until the wide table breakpoint and avoids a nested panel around each role form", async () => {
  setup({ members: [self, colleague] });
  const select = await screen.findByRole("combobox", { name: "Роль alice@example.com" });
  const table = screen.getByRole("table", { name: "Участники организации" });
  expect(table.classList.contains("xl:table")).toBe(true);
  expect(table.querySelector("thead")?.classList.contains("xl:table-header-group")).toBe(true);
  expect(table.querySelector("thead")?.classList.contains("xl:not-sr-only")).toBe(true);
  expect(table.querySelector("tbody")?.classList.contains("xl:table-row-group")).toBe(true);
  for (const row of table.querySelectorAll("tbody tr")) {
    expect(row.classList.contains("xl:table-row")).toBe(true);
    for (const cell of row.querySelectorAll("td")) expect(cell.classList.contains("xl:table-cell")).toBe(true);
  }
  for (const label of within(table).getAllByText("Дата присоединения").filter((element) => element.tagName === "SPAN")) {
    expect(label.classList.contains("xl:hidden")).toBe(true);
  }
  expect(table.querySelector('[class*="md:"]')).toBeNull();
  const form = select.closest("form");
  if (!form) throw new Error("Missing role form");
  expect([...form.classList].some((token) => /^(?:[a-z]+:)?(?:border(?:-|$)|p[trblxy]?-)/.test(token))).toBe(false);
});

it.each([null, "", "   "])("shows an email once when the member name is %j and keeps the self marker separate", async (name) => {
  setup({ members: [{ ...self, name }] });
  const heading = await screen.findByRole("heading", { name: "alice@example.com" });
  const row = heading.closest("tr");
  if (!row) throw new Error("Missing member row");
  expect(within(row).getAllByText("alice@example.com").filter((element) => !element.closest(".sr-only"))).toHaveLength(1);
  expect(heading.textContent).toBe("alice@example.com");
  expect(await within(row).findByText("(вы)")).toBeTruthy();
});

it("uses Russian roles in member and invitation selects and the invitation list", async () => {
  const invitations: Invitation[] = ["viewer", "admin", "owner"].map((role, index) => ({ id: `inv_${index}`, email: `guest${index}@example.com`, email_display: `guest${index}@example.com`, role: role as Invitation["role"], state: "pending", delivery: "queued", created_at: self.joined_at, expires_at: "2026-12-01T09:00:00Z" }));
  setup({ invitations, members: [self, colleague] });
  const memberRole = await screen.findByRole("combobox", { name: "Роль alice@example.com" });
  const inviteRole = await screen.findByRole("combobox", { name: "Роль приглашения" });
  for (const select of [memberRole, inviteRole]) {
    expect(within(select).getAllByRole("option").map((option) => option.textContent)).toEqual(["Наблюдатель", "Администратор", "Владелец"]);
  }
  for (const label of ["Наблюдатель", "Администратор", "Владелец"]) {
    expect(await screen.findByText(`${label} · Ожидает принятия · В очереди`)).toBeTruthy();
  }
});

it("shows Russian role text when the current member cannot manage roles", async () => {
  setup({ viewer: true, members: [{ ...self, role: "viewer" }] });
  expect(await screen.findByText("Наблюдатель")).toBeTruthy();
  expect(screen.queryByRole("combobox")).toBeNull();
});

it("disambiguates role labels for members with matching names without expanding the visible label", async () => {
  setup({ members: [{ ...self, name: "Алексей" }, { ...colleague, name: "Алексей" }] });
  const first = await screen.findByRole("combobox", { name: "Роль Алексей alice@example.com" });
  expect(screen.getByRole("combobox", { name: "Роль Алексей bob@example.com" })).not.toBe(first);
  expect(first.closest("label")?.querySelector("span")?.textContent).toBe("Роль");
});

it("disables the role form during a request and still displays server last_owner conflicts", async () => {
  let finish: (response: Response) => void = () => undefined;
  const { fetcher } = setup({ members: [self, colleague], patch: () => new Promise<Response>((resolve) => { finish = resolve; }) });
  const select = await screen.findByRole<HTMLSelectElement>("combobox", { name: "Роль alice@example.com" });
  const form = select.closest("form");
  if (!form) throw new Error("Missing role form");
  fireEvent.change(select, { target: { value: "admin" } });
  fireEvent.submit(form);
  fireEvent.submit(form);
  await waitFor(() => expect(select.disabled).toBe(true));
  expect(fetcher.mock.calls.filter(([request]) => request.method === "PATCH")).toHaveLength(1);
  await act(async () => { finish(Response.json({ code: "last_owner", message: "Conflict" }, { status: 409 })); await Promise.resolve(); });
  expect((await screen.findByRole("alert")).textContent).toBe("В организации должен остаться хотя бы один владелец.");
  expect(select.disabled).toBe(false);
  expect(select.value).toBe("admin");
});
