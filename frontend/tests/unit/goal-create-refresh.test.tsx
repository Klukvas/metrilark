// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import type { ReportState } from "@/lib/url/report-state";

import { goalList } from "../../fixtures/dto/goals-list";
import { goalsReport, goalsReportEmpty } from "../../fixtures/dto/goals-report-empty";
import { ok, setupGoals, type RecordedRequest } from "./support/goals-harness";

/** Н-8 on the real screen: «В проекте пока нет целей.» does not outlive the creation of a goal. */

const BASE_STATE: ReportState = {
  environment: "production", period: { kind: "custom", from: "2026-10-12", to: "2026-11-11" }, compare: "none", filters: [], metric: "pageviews", interval: "day", goal: null,
};

vi.mock("@/components/shell/context-bar", () => ({ ContextBar: () => null }));
const url = vi.hoisted((): { state: unknown; update: (...args: unknown[]) => void } => ({ state: null, update: () => undefined }));
vi.mock("@/lib/url/use-report-state", () => ({ useReportState: () => ({ state: url.state, search: "", update: url.update }) }));
url.state = BASE_STATE;
afterEach(() => { cleanup(); url.state = BASE_STATE; url.update = () => undefined; });

const reportRegion = () => screen.getByRole("region", { name: "Отчёт по целям" });

describe("GoalsScreen: after «Создать цель»", () => {
  it("the report is asked again and the empty state is replaced by the new goal", async () => {
    const state = { created: false };
    const answer = (request: RecordedRequest) => {
      if (request.method === "POST" && request.route === "goals") state.created = true;
      if (request.route === "reports/goals") return ok(state.created ? goalsReport : goalsReportEmpty);
      if (request.route === "goals" && request.method === "GET") return ok(state.created ? goalList : { items: [] });
      return undefined;
    };
    const { sent } = setupGoals({ answer });
    expect(await within(reportRegion()).findByText("В проекте пока нет целей.")).toBeTruthy();
    expect(sent("GET", "reports/goals")).toHaveLength(1);
    fireEvent.click(within(reportRegion()).getByRole("button", { name: "Создать цель" }));
    const dialog = screen.getByRole("dialog");
    fireEvent.change(within(dialog).getByLabelText("Название"), { target: { value: "Открыл цены" } });
    fireEvent.click(within(dialog).getByRole("radio", { name: "Просмотр страницы" }));
    fireEvent.change(within(dialog).getByLabelText("Путь страницы"), { target: { value: "/pricing" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Создать цель" }));
    await waitFor(() => { expect(sent("POST", "goals")).toHaveLength(1); });
    await waitFor(() => { expect(sent("GET", "reports/goals")).toHaveLength(2); });
    await waitFor(() => { expect(within(reportRegion()).queryByText("В проекте пока нет целей.")).toBeNull(); });
    expect(await within(reportRegion()).findByRole("table", { name: "Браузерные цели" })).toBeTruthy();
  });
});
