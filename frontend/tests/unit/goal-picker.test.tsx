// @vitest-environment jsdom
import { cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { GoalPicker } from "@/components/goals/goal-picker";
import { NoticeProvider } from "@/components/shell/notice";
import { ApiError } from "@/lib/api/errors";
import { useUnknownGoalDrop } from "@/lib/goals/use-unknown-goal";
import { UNKNOWN_GOAL_NOTICE, type ReportState } from "@/lib/url/report-state";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { browserEventGoal, goalList, hostileGoals, serverEventGoal } from "../../fixtures/dto/goals-list";
import { expectNoAxeViolations } from "./support/axe";
import { errorOf, ok, ORG, PROJECT, recordingServices, type Answer, type RecordedRequest } from "./support/goals-harness";

/**
 * The goal of the overview (4-02 S9, closes D8 of 4-01): a «Цель» select in
 * the context row with the project's goals and «Без цели», writing `goal` to
 * the URL; and R10 — a report's 404 for the goal of the URL takes it out of
 * the URL with a notice, but only once the project itself has loaded.
 */

afterEach(cleanup);

const BASE_STATE: ReportState = {
  environment: "production", period: { kind: "preset", preset: "31d" }, compare: "none", filters: [], metric: "visitors", interval: "day", goal: null,
};

function setup(state: ReportState = BASE_STATE, answer: (request: RecordedRequest) => Answer | undefined = () => undefined) {
  const recording = recordingServices((request) => answer(request) ?? (request.route === "goals" ? ok(goalList) : { status: 404, body: { code: "not_found", message: "Нет." } }));
  const onChange = vi.fn();
  render(<GoalPicker project={{ organizationId: ORG, projectId: PROJECT }} state={state} onChange={onChange} />, { wrapper: recording.wrapper });
  return { ...recording, onChange };
}

const select = () => screen.getByLabelText<HTMLSelectElement>("Цель");
const optionTexts = () => [...select().options].map((option) => option.textContent);

describe("GoalPicker", () => {
  it("offers «Без цели» and every goal of the project; a server goal is marked", async () => {
    setup();
    await waitFor(() => expect(select().disabled).toBe(false));
    expect(optionTexts()).toEqual(["Без цели", ...goalList.items.map((goal) => (goal.id === serverEventGoal.id ? `${goal.name} · сервер` : goal.name))]);
    expect(select().value).toBe("");
  });

  it("choosing a goal writes it to the URL", async () => {
    const { onChange } = setup();
    await waitFor(() => expect(select().disabled).toBe(false));
    fireEvent.change(select(), { target: { value: browserEventGoal.id } });
    expect(onChange).toHaveBeenCalledWith({ ...BASE_STATE, goal: browserEventGoal.id });
  });

  it("«Без цели» takes the goal away, and a goal metric with it", async () => {
    const { onChange } = setup({ ...BASE_STATE, goal: browserEventGoal.id, metric: "conversion_rate" } as ReportState);
    await waitFor(() => expect(select().value).toBe(browserEventGoal.id));
    fireEvent.change(select(), { target: { value: "" } });
    expect(onChange).toHaveBeenCalledWith({ ...BASE_STATE, goal: null, metric: "pageviews" });
  });

  it("is disabled while the goals load, with the URL's choice kept", () => {
    setup({ ...BASE_STATE, goal: browserEventGoal.id } as ReportState, (request) => (request.route === "goals" ? "pending" : undefined));
    expect(select().disabled).toBe(true);
    expect(select().getAttribute("aria-busy")).toBe("true");
  });

  it("a goal of the URL missing from the list stays selected as «Цель не найдена» until the report says so", async () => {
    setup({ ...BASE_STATE, goal: "goal_01j3tw4000e0080000000000zz" } as ReportState);
    await waitFor(() => expect(select().disabled).toBe(false));
    expect(select().selectedOptions[0]?.textContent).toBe("Цель не найдена");
  });

  it("a project without goals: only «Без цели», and a hint where goals are made", async () => {
    setup(BASE_STATE, (request) => (request.route === "goals" ? ok({ items: [] }) : undefined));
    expect(await screen.findByText("Целей пока нет — их создают на экране «Цели».")).toBeTruthy();
    expect(optionTexts()).toEqual(["Без цели"]);
  });

  it("a failed list says so with a retry and keeps «Без цели»", async () => {
    setup(BASE_STATE, (request) => (request.route === "goals" ? errorOf("err-internal-error") : undefined));
    expect(await screen.findByRole("button", { name: "Повторить загрузку целей" })).toBeTruthy();
    expect(optionTexts()).toEqual(["Без цели"]);
  });

  it("goal names are text, never markup", async () => {
    setup(BASE_STATE, (request) => (request.route === "goals" ? ok({ items: [...goalList.items, ...hostileGoals] }) : undefined));
    await waitFor(() => expect(select().disabled).toBe(false));
    for (const hostile of HOSTILE_STRINGS) expect(optionTexts()).toContain(hostile.visible);
    expect(document.querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
  });

  it("has no accessibility violations", async () => {
    setup();
    await waitFor(() => expect(select().disabled).toBe(false));
    await expectNoAxeViolations(document.body);
  });
});

describe("useUnknownGoalDrop (R10)", () => {
  const withGoal = { ...BASE_STATE, goal: browserEventGoal.id, metric: "goal_events" } as ReportState;
  const notFound = new ApiError(404, "not_found", "Цель не найдена.");
  const wrapper = ({ children }: { readonly children: ReactNode }) => <NoticeProvider>{children}</NoticeProvider>;

  it("a 404 of the report takes the goal out of the URL with replace, and tells why", async () => {
    const update = vi.fn();
    renderHook(() => useUnknownGoalDrop({ state: withGoal, update, error: notFound, isProjectLoaded: true }), { wrapper });
    expect(update).toHaveBeenCalledWith({ ...withGoal, goal: null, metric: "pageviews" }, { history: "replace" });
    expect(await within(document.body).findByText(UNKNOWN_GOAL_NOTICE)).toBeTruthy();
  });

  it("waits for the project: before it loads a 404 may be the project's own", () => {
    const update = vi.fn();
    const { rerender } = renderHook(({ isProjectLoaded }) => useUnknownGoalDrop({ state: withGoal, update, error: notFound, isProjectLoaded }), { wrapper, initialProps: { isProjectLoaded: false } });
    expect(update).not.toHaveBeenCalled();
    rerender({ isProjectLoaded: true });
    expect(update).toHaveBeenCalledTimes(1);
  });

  it("leaves other failures and a URL without a goal alone", () => {
    const update = vi.fn();
    const serverError = new ApiError(500, "internal_error", "Сбой.");
    renderHook(() => useUnknownGoalDrop({ state: withGoal, update, error: serverError, isProjectLoaded: true }), { wrapper });
    renderHook(() => useUnknownGoalDrop({ state: BASE_STATE, update, error: notFound, isProjectLoaded: true }), { wrapper });
    renderHook(() => useUnknownGoalDrop({ state: withGoal, update, error: null, isProjectLoaded: true }), { wrapper });
    expect(update).not.toHaveBeenCalled();
  });
});
