// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { threeStepFunnel } from "../../fixtures/dto/funnels";
import { hostileGoals, goalList, serverEventGoal, browserPageviewGoal } from "../../fixtures/dto/goals-list";
import { expectNoAxeViolations } from "./support/axe";
import { errorOf } from "./support/goals-harness";
import { setupEditor } from "./support/funnels-harness";

/**
 * The funnel editor of 4-02 S7 (R6): 2–8 steps, order changed with «Выше» and
 * «Ниже» from the keyboard with the focus following the step, the window with
 * its explanation, a server step refused by the API at that very step, and one
 * request per double click. Changing a funnel sends only what changed.
 */

afterEach(cleanup);

const form = () => screen.getByRole("form");
const button = (name: string) => within(form()).getByRole("button", { name });
const field = (name: string) => within(form()).getByLabelText(name);
const type = (label: string, value: string) => fireEvent.change(field(label), { target: { value } });
const chooseKind = (step: number, kind: string) => fireEvent.change(field(`Условие шага ${step}`), { target: { value: kind } });
const stepCount = () => within(form()).getAllByRole("group", { name: /^Шаг \d$/ }).length;

/** A new funnel named «Покупка»: steps by path, the first three filled. */
function fillPaths(paths: readonly string[]): void {
  type("Название воронки", "Покупка");
  paths.forEach((path, index) => type(`Путь страницы шага ${index + 1}`, path));
}

describe("Funnel editor: steps", () => {
  it("starts with the two steps a funnel needs; neither can be removed", () => {
    setupEditor();
    expect(stepCount()).toBe(2);
    expect((button("Удалить шаг 1") as HTMLButtonElement).disabled).toBe(true);
    expect((button("Удалить шаг 2") as HTMLButtonElement).disabled).toBe(true);
    expect(within(form()).getByText(/От 2 до 8 шагов/)).toBeTruthy();
  });

  it("two steps are enough: the funnel is created with them and the default window", async () => {
    const { sent, onSaved } = setupEditor();
    fillPaths(["/pricing", "/signup"]);
    fireEvent.click(button("Создать воронку"));
    await waitFor(() => expect(sent("POST", "funnels")).toHaveLength(1));
    expect(sent("POST", "funnels")[0]?.body).toEqual({
      name: "Покупка", window: "visit", steps: [{ type: "pageview", path: "/pricing" }, { type: "pageview", path: "/signup" }],
    });
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1));
  });

  it("a submit with errors moves focus to the first invalid field, and a later one to the field that is still invalid", async () => {
    const { sent } = setupEditor();
    fireEvent.click(button("Создать воронку"));
    await waitFor(() => expect(document.activeElement).toBe(field("Название воронки")));
    expect(field("Название воронки").getAttribute("aria-invalid")).toBe("true");
    type("Название воронки", "Покупка");
    fireEvent.click(button("Создать воронку"));
    await waitFor(() => expect(document.activeElement).toBe(field("Путь страницы шага 1")));
    expect(sent("POST", "funnels")).toHaveLength(0);
  });

  it("«Добавить шаг» moves the focus to the new step's first field", () => {
    setupEditor();
    fireEvent.click(button("Добавить шаг"));
    expect(document.activeElement).toBe(field("Условие шага 3"));
  });

  it("eight steps at most: «Добавить шаг» stops there and all eight are sent", async () => {
    const { sent } = setupEditor();
    for (let added = 0; added < 6; added += 1) fireEvent.click(button("Добавить шаг"));
    expect(stepCount()).toBe(8);
    expect((button("Добавить шаг") as HTMLButtonElement).disabled).toBe(true);
    expect(within(form()).getByText("Не больше 8 шагов.")).toBeTruthy();
    fillPaths(Array.from({ length: 8 }, (_, index) => `/step-${index + 1}`));
    fireEvent.click(button("Создать воронку"));
    await waitFor(() => expect(sent("POST", "funnels")).toHaveLength(1));
    expect((sent("POST", "funnels")[0]?.body as { steps: unknown[] }).steps).toHaveLength(8);
  });

  it("a third step can be removed again, back to two", () => {
    setupEditor();
    fireEvent.click(button("Добавить шаг"));
    expect((button("Удалить шаг 3") as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(button("Удалить шаг 3"));
    expect(stepCount()).toBe(2);
  });

  it("an event step sends its name; browser event names are suggested, server ones are not", async () => {
    const { sent } = setupEditor();
    type("Название воронки", "Регистрация");
    type("Путь страницы шага 1", "/pricing");
    chooseKind(2, "event");
    type("Имя события шага 2", "signup");
    const suggestions = [...form().querySelectorAll("datalist option")].map((option) => option.getAttribute("value"));
    expect(suggestions).toContain("signup");
    expect(suggestions).not.toContain("invoice.paid");
    fireEvent.click(button("Создать воронку"));
    await waitFor(() => expect(sent("POST", "funnels")).toHaveLength(1));
    expect((sent("POST", "funnels")[0]?.body as { steps: unknown[] }).steps[1]).toEqual({ type: "event", name: "signup" });
  });

  it("a step from a goal takes the goal's condition", async () => {
    const { sent } = setupEditor();
    type("Название воронки", "Цели");
    chooseKind(1, "goal");
    fireEvent.change(field("Цель шага 1"), { target: { value: browserPageviewGoal.id } });
    type("Путь страницы шага 2", "/signup");
    fireEvent.click(button("Создать воронку"));
    await waitFor(() => expect(sent("POST", "funnels")).toHaveLength(1));
    expect((sent("POST", "funnels")[0]?.body as { steps: unknown[] }).steps[0]).toEqual({ type: "pageview", path: "/pricing" });
  });

  it.each([
    ["an empty name", () => type("Путь страницы шага 1", "/a"), "Название воронки", "Заполните поле."],
    ["a path without the slash", () => { type("Название воронки", "Покупка"); type("Путь страницы шага 1", "pricing"); }, "Путь страницы шага 1", "Путь начинается с «/», например /pricing."],
    ["a goal step without a goal", () => { type("Название воронки", "Покупка"); chooseKind(1, "goal"); }, "Цель шага 1", "Выберите цель."],
  ])("%s is refused at its field before any request", async (_case, fill, label, error) => {
    const { sent } = setupEditor();
    type("Путь страницы шага 2", "/b");
    fill();
    fireEvent.click(button("Создать воронку"));
    expect(await within(form()).findByText(error)).toBeTruthy();
    expect(field(label).getAttribute("aria-invalid")).toBe("true");
    expect(sent("POST", "funnels")).toHaveLength(0);
  });
});

describe("Funnel editor: order from the keyboard", () => {
  it("«Ниже» moves the step, the focus stays on it and the new place is announced; the body keeps the new order", async () => {
    const { sent } = setupEditor();
    fireEvent.click(button("Добавить шаг"));
    fillPaths(["/a", "/b", "/c"]);
    const down = button("Ниже — шаг 1");
    down.focus();
    fireEvent.click(down);
    expect((field("Путь страницы шага 2") as HTMLInputElement).value).toBe("/a");
    expect(document.activeElement).toBe(button("Ниже — шаг 2"));
    expect(within(form()).getByRole("status").textContent).toBe("Шаг перемещён на место 2 из 3.");
    fireEvent.click(button("Создать воронку"));
    await waitFor(() => expect(sent("POST", "funnels")).toHaveLength(1));
    expect((sent("POST", "funnels")[0]?.body as { steps: unknown[] }).steps).toEqual([
      { type: "pageview", path: "/b" }, { type: "pageview", path: "/a" }, { type: "pageview", path: "/c" },
    ]);
  });

  it("at the edge the focus moves to the other button of the same step", () => {
    setupEditor();
    fireEvent.click(button("Добавить шаг"));
    fillPaths(["/a", "/b", "/c"]);
    const up = button("Выше — шаг 2");
    up.focus();
    fireEvent.click(up);
    expect((field("Путь страницы шага 1") as HTMLInputElement).value).toBe("/b");
    expect((button("Выше — шаг 1") as HTMLButtonElement).disabled).toBe(true);
    expect(document.activeElement).toBe(button("Ниже — шаг 1"));
    expect((button("Ниже — шаг 3") as HTMLButtonElement).disabled).toBe(true);
  });
});

describe("Funnel editor: window", () => {
  it("every window is explained; the chosen one is sent", async () => {
    const { sent } = setupEditor();
    const windows = within(form()).getByRole("group", { name: "Окно воронки" });
    expect(within(windows).getByRole<HTMLInputElement>("radio", { name: "Визит" }).checked).toBe(true);
    expect(within(windows).getByText("Последний шаг — не позже чем через час после первого.")).toBeTruthy();
    expect(within(windows).getByRole("radio", { name: "1 час" }).getAttribute("aria-describedby")).toBeTruthy();
    fireEvent.click(within(windows).getByRole("radio", { name: "6 часов" }));
    fillPaths(["/a", "/b"]);
    fireEvent.click(button("Создать воронку"));
    await waitFor(() => expect(sent("POST", "funnels")).toHaveLength(1));
    expect((sent("POST", "funnels")[0]?.body as { window: string }).window).toBe("6h");
  });
});

describe("Funnel editor: the API's answers", () => {
  it("a server step is refused at that step, not at the others", async () => {
    setupEditor({ answer: (request) => (request.method === "POST" ? errorOf("err-create-funnel-server-step") : undefined) });
    type("Название воронки", "Покупка");
    type("Путь страницы шага 1", "/pricing");
    chooseKind(2, "goal");
    fireEvent.change(field("Цель шага 2"), { target: { value: serverEventGoal.id } });
    fireEvent.click(button("Создать воронку"));
    expect(await within(form()).findByText("Шаг воронки не может быть серверным событием.")).toBeTruthy();
    expect(field("Цель шага 2").getAttribute("aria-invalid")).toBe("true");
    expect(field("Путь страницы шага 1").getAttribute("aria-invalid")).toBeNull();
  });

  it("the step's error follows the step when it is moved", async () => {
    setupEditor({ answer: (request) => (request.method === "POST" ? errorOf("err-create-funnel-server-step") : undefined) });
    type("Название воронки", "Покупка");
    type("Путь страницы шага 1", "/pricing");
    chooseKind(2, "goal");
    fireEvent.change(field("Цель шага 2"), { target: { value: serverEventGoal.id } });
    fireEvent.click(button("Создать воронку"));
    await within(form()).findByText("Шаг воронки не может быть серверным событием.");
    fireEvent.click(button("Выше — шаг 2"));
    expect(field("Цель шага 1").getAttribute("aria-invalid")).toBe("true");
    expect(field("Путь страницы шага 2").getAttribute("aria-invalid")).toBeNull();
  });

  it("the funnel limit is explained and the editor keeps what was typed", async () => {
    const { onSaved } = setupEditor({ answer: (request) => (request.method === "POST" ? errorOf("err-create-funnel-limit") : undefined) });
    fillPaths(["/a", "/b"]);
    fireEvent.click(button("Создать воронку"));
    expect(await within(form()).findByText("В проекте уже 50 воронок. Удалите ненужную воронку, чтобы создать новую.")).toBeTruthy();
    expect((field("Название воронки") as HTMLInputElement).value).toBe("Покупка");
    expect(onSaved).not.toHaveBeenCalled();
  });

  it("a double click sends one request", async () => {
    const { sent } = setupEditor({ answer: (request) => (request.method === "POST" ? "pending" : undefined) });
    fillPaths(["/a", "/b"]);
    const submit = button("Создать воронку");
    fireEvent.click(submit);
    fireEvent.click(submit);
    await waitFor(() => expect(sent("POST", "funnels")).toHaveLength(1));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(sent("POST", "funnels")).toHaveLength(1);
  });
});

describe("Funnel editor: changing a funnel", () => {
  it("opens with the funnel's name, steps and window", () => {
    setupEditor({ funnel: threeStepFunnel });
    expect((field("Название воронки") as HTMLInputElement).value).toBe(threeStepFunnel.name);
    expect(stepCount()).toBe(3);
    expect((field("Имя события шага 3") as HTMLInputElement).value).toBe("checkout.start");
    expect(within(form()).getByRole<HTMLInputElement>("radio", { name: "1 час" }).checked).toBe(true);
  });

  it("sends only the window when only the window changed", async () => {
    const { sent, onSaved } = setupEditor({ funnel: threeStepFunnel });
    fireEvent.click(within(form()).getByRole("radio", { name: "День" }));
    fireEvent.click(button("Сохранить воронку"));
    await waitFor(() => expect(sent("PATCH", `funnels/${threeStepFunnel.id}`)).toHaveLength(1));
    expect(sent("PATCH", `funnels/${threeStepFunnel.id}`)[0]?.body).toEqual({ window: "day" });
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1));
  });

  it("sends the steps in their new order when they were moved", async () => {
    const { sent } = setupEditor({ funnel: threeStepFunnel });
    fireEvent.click(button("Ниже — шаг 1"));
    fireEvent.click(button("Сохранить воронку"));
    await waitFor(() => expect(sent("PATCH", `funnels/${threeStepFunnel.id}`)).toHaveLength(1));
    expect(sent("PATCH", `funnels/${threeStepFunnel.id}`)[0]?.body).toEqual({
      steps: [{ type: "event", name: "signup" }, { type: "pageview", path: "/pricing" }, { type: "event", name: "checkout.start" }],
    });
  });

  it("nothing changed — nothing is sent, the editor just closes", async () => {
    const { requests, onCancel } = setupEditor({ funnel: threeStepFunnel });
    const before = requests.length;
    fireEvent.click(button("Сохранить воронку"));
    await waitFor(() => expect(onCancel).toHaveBeenCalledTimes(1));
    expect(requests.filter((request) => request.method !== "GET")).toHaveLength(0);
    expect(requests.length).toBe(before);
  });
});

describe("Funnel editor: data and accessibility", () => {
  it("goal names in the step choice are text, never markup", () => {
    setupEditor({ goals: [...goalList.items, ...hostileGoals] });
    chooseKind(1, "goal");
    const options = [...(field("Цель шага 1") as HTMLSelectElement).options].map((option) => option.textContent);
    for (const hostile of HOSTILE_STRINGS) expect(options.some((text) => text?.startsWith(hostile.visible))).toBe(true);
    expect(form().querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
  });

  it("server goals are offered but marked as such", () => {
    setupEditor();
    chooseKind(1, "goal");
    const options = [...(field("Цель шага 1") as HTMLSelectElement).options].map((option) => option.textContent);
    expect(options).toContain(`${serverEventGoal.name} · сервер`);
  });

  it("has no accessibility violations with three steps, one from a goal", async () => {
    const { view } = setupEditor();
    fireEvent.click(button("Добавить шаг"));
    chooseKind(3, "goal");
    await expectNoAxeViolations(view.container);
  });
});
