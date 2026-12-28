// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { KpiGrid, type KpiGridProps } from "@/components/reports/kpi-grid";
import { METRIC_LABELS, valueLabel } from "@/components/reports/metric";
import { METRIC_DEFINITIONS, USAGE_MONTH_NOTE, isOverviewMetric } from "@/lib/reports/metric-definitions";
import type { Report } from "@/lib/reports/types";
import { parseGoalId } from "@/lib/url/ids";

import { overview } from "../../fixtures/dto/overview";
import { overviewBrowserGoal, overviewLowSampleGoal, overviewServerGoal } from "../../fixtures/dto/overview-goal";
import { overviewIncomplete, overviewReference } from "../../fixtures/dto/overview-reference";
import { partial_error } from "../../fixtures/dto/partial-error";
import { expectNoAxeViolations } from "./support/axe";

afterEach(cleanup);

const GOAL = parseGoalId("goal_01j3tw4000e008000000000061");
const previousInGap = overview.cases[0]?.response;
const comparisonFailed = partial_error.cases[0]?.response;
if (!previousInGap || !comparisonFailed) throw new Error("Missing overview fixtures");

function renderGrid(report: Report, props: Partial<KpiGridProps> = {}) {
  const onSelect = vi.fn();
  const view = render(<main><KpiGrid report={report} selected="pageviews" onSelect={onSelect} goal={null} {...props} /></main>);
  return { ...view, onSelect };
}

function card(label: string): HTMLElement {
  const item = screen.getByRole("button", { name: label }).closest("li");
  if (!item) throw new Error(`No card ${label}`);
  return item;
}
const cardLabels = () => within(screen.getByRole("list", { name: "Показатели" })).getAllByRole("button").map((button) => button.textContent);

describe("KpiGrid", () => {
  it("lays the cards out two to a row from the narrowest screen, with the definitions of all of them in one block for phones", () => {
    renderGrid(previousInGap);
    expect(screen.getByRole("list", { name: "Показатели" }).className).toContain("grid-cols-2");
    const block = screen.getByText("Как считаются показатели").closest("details");
    expect(block?.className).toContain("sm:hidden");
    for (const metric of (previousInGap.data.metrics ?? []).filter(isOverviewMetric)) {
      expect(block?.textContent).toContain(METRIC_DEFINITIONS[metric.key]);
    }
  });

  it("shows every metric of overview.json in contract order, with the previous period in a gap as a reason, not a zero", () => {
    renderGrid(previousInGap);
    expect(cardLabels()).toEqual(previousInGap.data.metrics?.map((metric) => METRIC_LABELS[metric.key]));
    for (const metric of previousInGap.data.metrics ?? []) {
      const text = card(METRIC_LABELS[metric.key]).textContent;
      expect(text).toContain(valueLabel(metric.value, metric.unit));
      expect(text).toContain("Прошлый период: Данные недоступны");
    }
  });

  it("partial-error.json: without the comparison block no card shows a change", () => {
    renderGrid(comparisonFailed);
    expect(cardLabels()).toHaveLength(8);
    for (const metric of comparisonFailed.data.metrics ?? []) {
      const text = card(METRIC_LABELS[metric.key]).textContent;
      expect(text).toContain(valueLabel(metric.value, metric.unit));
      expect(text).not.toMatch(/Нет базы|п\.п\.|%\s*$|Прошлый период/);
    }
  });

  it("comparison on with a base: the cards carry the change; comparison off: no card says anything about a comparison", () => {
    renderGrid(overviewIncomplete);
    expect(screen.getAllByText("Неполная база для сравнения").length).toBeGreaterThan(0);
    cleanup();
    renderGrid(overviewIncomplete, { isCompareOn: false });
    expect(screen.queryByText(/для сравнения|Прошлый период/)).toBeNull();
    cleanup();
    renderGrid(previousInGap, { isCompareOn: false });
    expect(screen.queryByText(/для сравнения|Прошлый период/)).toBeNull();
  });

  it("comparison on without a base: no card repeats «Нет базы» (the chart writes the one note), and no infinite growth", () => {
    renderGrid(overviewReference);
    for (const button of screen.getAllByRole("button", { pressed: false })) {
      const text = button.closest("li")?.textContent ?? "";
      expect(text).not.toMatch(/Нет базы|∞|Infinity|NaN/);
    }
  });

  it("an incomplete baseline is named as such", () => {
    renderGrid(overviewIncomplete);
    expect(screen.getAllByText("Неполная база для сравнения")).toHaveLength(overviewIncomplete.data.metrics?.length ?? 0);
  });

  it("goal metrics appear only with a goal, the conversion with its numerator and denominator", () => {
    renderGrid(overviewBrowserGoal);
    expect(screen.queryByRole("button", { name: METRIC_LABELS.conversion_rate })).toBeNull();
    expect(screen.queryByRole("button", { name: METRIC_LABELS.goal_events })).toBeNull();
    cleanup();
    renderGrid(overviewBrowserGoal, { goal: GOAL });
    const conversion = card(METRIC_LABELS.conversion_rate);
    expect(conversion.textContent).toContain("3,9 %");
    expect(conversion.textContent).toContain(`${valueLabel(46, "count")} из ${valueLabel(1180, "count")} посетителей по дням`);
    expect(conversion.textContent).toContain("Приблизительно");
    expect(card(METRIC_LABELS.goal_events).textContent).toContain("52");
    expect(card(METRIC_LABELS.goal_events).textContent).not.toContain("Подтверждено сервером");
  });

  it("a server goal has no conversion, with the reason, and its events are marked as confirmed by the server", () => {
    renderGrid(overviewServerGoal, { goal: GOAL });
    const conversion = card(METRIC_LABELS.conversion_rate);
    expect(conversion.textContent).toContain("Нет идентификатора посетителя");
    expect(conversion.textContent).not.toMatch(/\sиз\s/);
    expect(card(METRIC_LABELS.goal_events).textContent).toContain("Подтверждено сервером");
  });

  it("marks estimates and small samples", () => {
    renderGrid(overviewLowSampleGoal, { goal: GOAL });
    expect(card(METRIC_LABELS.visitors).textContent).toContain("Приблизительно");
    expect(card(METRIC_LABELS.pageviews).textContent).not.toContain("Приблизительно");
    const conversion = card(METRIC_LABELS.conversion_rate);
    expect(conversion.textContent).toContain("Мало данных: меньше 30 в знаменателе");
    expect(conversion.textContent).not.toContain("Мало наблюдений");
    expect(card(METRIC_LABELS.bounce_rate).textContent).not.toContain("Мало данных");
  });

  it("each card picks the chart metric: the chosen one is pressed", () => {
    const { onSelect } = renderGrid(previousInGap, { selected: "visits" });
    expect(screen.getByRole("button", { name: METRIC_LABELS.visits }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getAllByRole("button", { pressed: true })).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: METRIC_LABELS.bounce_rate }));
    expect(onSelect).toHaveBeenCalledExactlyOnceWith("bounce_rate");
  });

  it("definitions are closed until their summary is activated, which a keyboard reaches natively", () => {
    renderGrid(previousInGap);
    const details = card(METRIC_LABELS.visitors).querySelector("details");
    const summary = details?.querySelector("summary");
    expect(summary?.textContent).toBe(`Как считается — ${METRIC_LABELS.visitors}`);
    expect(details?.open).toBe(false);
    if (!summary) throw new Error("No summary");
    fireEvent.click(summary);
    expect(details?.open).toBe(true);
    expect(details?.textContent).toContain(METRIC_DEFINITIONS.visitors);
    expect(details?.textContent).toContain("Это оценка, а не число людей");
  });

  it("names the version of the definitions and the UTC month of usage, and lists legacy days", () => {
    renderGrid({ ...previousInGap, legacy_metrics_v_days: ["2026-11-10"] });
    const summary = screen.getByText("Определения метрик v1");
    const block = summary.closest("details");
    expect(block?.textContent).toContain(USAGE_MONTH_NOTE);
    expect(block?.textContent).toContain("Дни 10\u00A0нояб.\u00A02026 посчитаны по прежним определениям метрик.");
  });

  it("draws nothing without a metrics block", () => {
    const { container } = renderGrid({ ...comparisonFailed, data: { comparison: { from: "2026-10-25", to: "2026-10-31" } } });
    expect(container.querySelector("ul")).toBeNull();
  });

  it("has no axe violations", async () => {
    const { container } = renderGrid(overviewLowSampleGoal, { goal: GOAL });
    for (const summary of container.querySelectorAll("summary")) fireEvent.click(summary);
    await expectNoAxeViolations(container);
  });
});
