// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { queryKeys } from "@/lib/query/keys";
import type { ReportState } from "@/lib/url/report-state";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { browserEventGoal, browserPageviewGoal, goalList, serverEventGoal } from "../../fixtures/dto/goals-list";
import { errorOf, fieldFailure, ok, ORG, setupGoals } from "./support/goals-harness";
import { expectNoAxeViolations } from "./support/axe";

/**
 * Goals CRUD and the primary goal on the goals screen (4-02 S6): the form
 * checks a condition before sending, one click sends one request, renaming
 * sends only the name, deleting the primary goal warns that it goes away, a
 * server goal cannot be primary, and a viewer sees no action at all.
 */

const BASE_STATE: ReportState = {
  environment: "production", period: { kind: "custom", from: "2026-10-12", to: "2026-11-11" }, compare: "none", filters: [], metric: "pageviews", interval: "day", goal: null,
};

vi.mock("@/components/shell/context-bar", () => ({ ContextBar: () => null }));
const url = vi.hoisted((): { state: unknown; update: (...args: unknown[]) => void } => ({ state: null, update: () => undefined }));
vi.mock("@/lib/url/use-report-state", () => ({ useReportState: () => ({ state: url.state, search: "", update: url.update }) }));
url.state = BASE_STATE;
afterEach(() => { cleanup(); url.state = BASE_STATE; url.update = () => undefined; });

const goalsRegion = () => screen.getByRole("region", { name: "Цели проекта" });
const ready = () => within(goalsRegion()).findAllByText(browserPageviewGoal.name);
const dialog = () => screen.getByRole("dialog");
const field = (label: string) => within(dialog()).getByLabelText(label);
const type = (label: string, value: string) => fireEvent.change(field(label), { target: { value } });

async function openCreate() {
  await ready();
  fireEvent.click(within(goalsRegion()).getByRole("button", { name: "Создать цель" }));
  return dialog();
}

describe("Goal form: create", () => {
  it("a pageview goal sends its path; the dialog closes after success", async () => {
    const { sent } = setupGoals();
    await openCreate();
    type("Название", "Открыл цены");
    fireEvent.click(within(dialog()).getByRole("radio", { name: "Просмотр страницы" }));
    type("Путь страницы", "/pricing");
    fireEvent.click(within(dialog()).getByRole("button", { name: "Создать цель" }));
    await waitFor(() => expect(sent("POST", "goals")).toHaveLength(1));
    expect(sent("POST", "goals")[0]?.body).toEqual({ name: "Открыл цены", match: { type: "pageview", path: "/pricing" } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("an event goal sends the name and the source; names of the registry are suggested", async () => {
    const { sent } = setupGoals();
    await openCreate();
    type("Название", "Оплата");
    fireEvent.click(within(dialog()).getByRole("radio", { name: "Событие" }));
    await waitFor(() => expect(dialog().querySelectorAll("datalist option")).toHaveLength(5));
    type("Имя события", "invoice.paid");
    fireEvent.click(within(dialog()).getByRole("radio", { name: "Сервер" }));
    expect(within(dialog()).getByText(/не может быть основной/)).toBeTruthy();
    fireEvent.click(within(dialog()).getByRole("button", { name: "Создать цель" }));
    await waitFor(() => expect(sent("POST", "goals")).toHaveLength(1));
    expect(sent("POST", "goals")[0]?.body).toEqual({ name: "Оплата", match: { type: "event", name: "invoice.paid", source_class: "trusted_server" } });
  });

  it.each([
    ["an empty name", "", "Просмотр страницы", "/pricing", "Название", "Заполните поле."],
    ["a name over 100 characters", "ц".repeat(101), "Просмотр страницы", "/pricing", "Название", "Название — не длиннее 100 символов."],
    ["a path without the leading slash", "Цены", "Просмотр страницы", "pricing", "Путь страницы", "Путь начинается с «/», например /pricing."],
    ["a path over 512 bytes", "Цены", "Просмотр страницы", `/${"я".repeat(256)}`, "Путь страницы", "Путь — не длиннее 512 байт."],
    ["the reserved pageview", "Просмотры", "Событие", "pageview", "Имя события", "pageview — зарезервированное имя. Для просмотров выберите «Просмотр страницы»."],
    ["a name with other characters", "Клик", "Событие", "клик по кнопке", "Имя события", "Имя события — латинские буквы, цифры и символы _ . : -, до 120 знаков."],
  ])("%s is refused before any request", async (_case, name, kind, value, label, error) => {
    const { sent } = setupGoals();
    await openCreate();
    type("Название", name);
    fireEvent.click(within(dialog()).getByRole("radio", { name: kind }));
    type(kind === "Событие" ? "Имя события" : "Путь страницы", value);
    fireEvent.click(within(dialog()).getByRole("button", { name: "Создать цель" }));
    expect(await within(dialog()).findByText(error)).toBeTruthy();
    expect(field(label).getAttribute("aria-invalid")).toBe("true");
    expect(sent("POST", "goals")).toHaveLength(0);
  });

  it.each([
    ["already_exists", { status: 409, body: { code: "already_exists", message: "Есть." } }, "Цель с таким условием уже есть. Выберите её в списке или задайте другое условие."],
    ["limit_exceeded", { status: 409, body: { code: "limit_exceeded", message: "Лимит." } }, "В проекте уже 100 целей. Удалите ненужную цель, чтобы создать новую."],
  ] as const)("%s is explained in the dialog, which stays open", async (_code, answer, text) => {
    setupGoals({ answer: (request) => (request.method === "POST" && request.route === "goals" ? answer : undefined) });
    await openCreate();
    type("Название", "Цены");
    fireEvent.click(within(dialog()).getByRole("radio", { name: "Просмотр страницы" }));
    type("Путь страницы", "/pricing");
    fireEvent.click(within(dialog()).getByRole("button", { name: "Создать цель" }));
    expect(await within(dialog()).findByText(text)).toBeTruthy();
  });

  it("a field error of the server lands at its field", async () => {
    setupGoals({ answer: (request) => (request.method === "POST" && request.route === "goals" ? fieldFailure([{ path: "/match/path", code: "too_long" }]) : undefined) });
    await openCreate();
    type("Название", "Цены");
    fireEvent.click(within(dialog()).getByRole("radio", { name: "Просмотр страницы" }));
    type("Путь страницы", "/pricing");
    fireEvent.click(within(dialog()).getByRole("button", { name: "Создать цель" }));
    expect(await within(dialog()).findByText("Значение слишком длинное.")).toBeTruthy();
    expect(field("Путь страницы").getAttribute("aria-invalid")).toBe("true");
  });

  it("a double click sends one request", async () => {
    const { sent } = setupGoals({ answer: (request) => (request.method === "POST" ? "pending" : undefined) });
    await openCreate();
    type("Название", "Цены");
    fireEvent.click(within(dialog()).getByRole("radio", { name: "Просмотр страницы" }));
    type("Путь страницы", "/pricing");
    const submit = within(dialog()).getByRole("button", { name: "Создать цель" });
    fireEvent.click(submit);
    fireEvent.click(submit);
    await waitFor(() => expect(sent("POST", "goals")).toHaveLength(1));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(sent("POST", "goals")).toHaveLength(1);
  });

  it("403 insufficient_role says «Недостаточно прав» and keeps the cache", async () => {
    const { queryClient } = setupGoals({ answer: (request) => (request.method === "POST" ? errorOf("err-insufficient-role-primary-goal") : undefined) });
    await openCreate();
    type("Название", "Цены");
    fireEvent.click(within(dialog()).getByRole("radio", { name: "Просмотр страницы" }));
    type("Путь страницы", "/pricing");
    fireEvent.click(within(dialog()).getByRole("button", { name: "Создать цель" }));
    expect(await within(dialog()).findByText("Недостаточно прав")).toBeTruthy();
    expect(queryClient.getQueryData(queryKeys.projects(ORG))).toBeDefined();
  });

  it("the create dialog has no accessibility violations", async () => {
    setupGoals();
    await openCreate();
    fireEvent.click(within(dialog()).getByRole("radio", { name: "Событие" }));
    await expectNoAxeViolations(dialog());
  });
});

describe("Goal form: rename and delete", () => {
  it("renaming sends only the name and says the condition does not change", async () => {
    const { sent } = setupGoals();
    await ready();
    fireEvent.click(within(goalsRegion()).getByRole("button", { name: `Переименовать цель ${browserEventGoal.name}` }));
    expect(within(dialog()).getByText("Условие цели не меняется. Чтобы изменить его, удалите цель и создайте новую.")).toBeTruthy();
    expect((field("Название") as HTMLInputElement).value).toBe(browserEventGoal.name);
    type("Название", "Регистрация на сайте");
    fireEvent.click(within(dialog()).getByRole("button", { name: "Сохранить название" }));
    await waitFor(() => expect(sent("PATCH", `goals/${browserEventGoal.id}`)).toHaveLength(1));
    expect(sent("PATCH", `goals/${browserEventGoal.id}`)[0]?.body).toEqual({ name: "Регистрация на сайте" });
  });

  it("deleting the primary goal warns that the project loses it, and asks once", async () => {
    const { sent } = setupGoals({ primaryGoalId: browserEventGoal.id });
    await ready();
    fireEvent.click(within(goalsRegion()).getByRole("button", { name: `Удалить цель ${browserEventGoal.name}` }));
    expect(within(dialog()).getByText("Это основная цель проекта: основная цель будет снята.")).toBeTruthy();
    const confirm = within(dialog()).getByRole("button", { name: "Удалить цель" });
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(sent("DELETE", `goals/${browserEventGoal.id}`)).toHaveLength(1);
  });

  it("deleting another goal says nothing about the primary goal", async () => {
    setupGoals({ primaryGoalId: browserEventGoal.id });
    await ready();
    fireEvent.click(within(goalsRegion()).getByRole("button", { name: `Удалить цель ${browserPageviewGoal.name}` }));
    expect(within(dialog()).queryByText(/основная цель будет снята/)).toBeNull();
  });

  it("deleting the goal of the URL takes it out of the URL", async () => {
    const update = vi.fn();
    url.update = update;
    url.state = { ...BASE_STATE, goal: browserEventGoal.id, metric: "conversion_rate" };
    setupGoals();
    await ready();
    fireEvent.click(within(goalsRegion()).getByRole("button", { name: `Удалить цель ${browserEventGoal.name}` }));
    fireEvent.click(within(dialog()).getByRole("button", { name: "Удалить цель" }));
    await waitFor(() => expect(update).toHaveBeenCalledWith({ ...BASE_STATE, goal: null, metric: "pageviews" }, { history: "replace" }));
  });
});

describe("Primary goal", () => {
  it("a browser goal can be made primary; a server goal cannot", async () => {
    const { sent } = setupGoals();
    await ready();
    expect(within(goalsRegion()).queryByRole("button", { name: `Сделать основной цель ${serverEventGoal.name}` })).toBeNull();
    expect(within(goalsRegion()).getByText("Серверная цель не может быть основной.")).toBeTruthy();
    fireEvent.click(within(goalsRegion()).getByRole("button", { name: `Сделать основной цель ${browserPageviewGoal.name}` }));
    await waitFor(() => expect(sent("PATCH", "project")).toHaveLength(1));
    expect(sent("PATCH", "project")[0]?.body).toEqual({ primary_goal_id: browserPageviewGoal.id });
  });

  it("the primary goal is marked and can be taken away", async () => {
    const { sent } = setupGoals({ primaryGoalId: browserEventGoal.id });
    await ready();
    const item = within(goalsRegion()).getAllByRole("listitem").find((element) => element.textContent?.startsWith(browserEventGoal.name));
    if (!item) throw new Error("No primary goal item");
    expect(within(item).getByText("Основная цель")).toBeTruthy();
    fireEvent.click(within(item).getByRole("button", { name: `Снять основную цель ${browserEventGoal.name}` }));
    await waitFor(() => expect(sent("PATCH", "project")).toHaveLength(1));
    expect(sent("PATCH", "project")[0]?.body).toEqual({ primary_goal_id: null });
  });

  it.each([
    ["no_visitor_identity", "Серверная цель не может быть основной: у неё нет посетителей для конверсии."],
    ["not_found", "Цель не найдена: возможно, её уже удалили. Обновите список целей."],
  ])("422 %s is shown as the field's error", async (code, text) => {
    setupGoals({ answer: (request) => (request.method === "PATCH" && request.route === "project" ? fieldFailure([{ path: "/primary_goal_id", code }]) : undefined) });
    await ready();
    fireEvent.click(within(goalsRegion()).getByRole("button", { name: `Сделать основной цель ${browserPageviewGoal.name}` }));
    expect(await within(goalsRegion()).findByText(text)).toBeTruthy();
  });
});

describe("Roles and data", () => {
  it("a viewer sees the goals without any action", async () => {
    setupGoals({ role: "viewer", primaryGoalId: browserEventGoal.id });
    await ready();
    expect(within(goalsRegion()).queryAllByRole("button")).toEqual([]);
    expect(within(goalsRegion()).getByText("Цели и основную цель меняют владелец и администраторы.")).toBeTruthy();
    expect(within(goalsRegion()).getByText("Основная цель")).toBeTruthy();
  });

  it("goal names and conditions are text, never markup", async () => {
    const hostile = HOSTILE_STRINGS[0];
    if (!hostile) throw new Error("Missing hostile string");
    const goals = { items: [{ ...browserPageviewGoal, name: hostile.value, match: { type: "pageview" as const, path: `/${hostile.value}` } }, ...goalList.items.slice(0, 1)] };
    const { view } = setupGoals({ answer: (request) => (request.method === "GET" && request.route === "goals" ? ok(goals) : undefined) });
    await within(goalsRegion()).findAllByText(browserEventGoal.name);
    expect(within(goalsRegion()).getAllByRole("listitem")[0]?.textContent).toContain(hostile.visible);
    expect(view.container.querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
  });

  it("the goal list fails on its own with a retry", async () => {
    setupGoals({ answer: (request) => (request.method === "GET" && request.route === "goals" ? errorOf("err-goals-unavailable", { "Retry-After": "60" }) : undefined) });
    expect(await within(goalsRegion()).findByText("Временно недоступно")).toBeTruthy();
  });
});
