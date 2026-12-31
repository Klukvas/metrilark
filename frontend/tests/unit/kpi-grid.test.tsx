// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { KpiGrid, type KpiGridProps } from "@/components/reports/kpi-grid";
import { METRIC_LABELS, valueLabel } from "@/components/reports/metric";
import { ESTIMATE_NOTE, METRIC_DEFINITIONS, USAGE_MONTH_NOTE, isOverviewMetric } from "@/lib/reports/metric-definitions";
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
/** A card's duration may break between its parts, so it uses ordinary spaces where a table uses non-breaking ones. */
const spaced = (text: string | null): string => (text ?? "").replace(/\s/g, " ");
const cardLabels = () => within(screen.getByRole("list", { name: "Показатели" })).getAllByRole("button").map((button) => button.textContent);

describe("KpiGrid", () => {
  it("lays the cards out two to a row from the narrowest screen, with the definitions of all of them in one block at every width", () => {
    renderGrid(previousInGap);
    expect(screen.getByRole("list", { name: "Показатели" }).className).toContain("grid-cols-2");
    const block = screen.getByText("Как считаются показатели").closest("details");
    expect(block?.className).not.toMatch(/hidden/);
    expect(screen.queryByText(/^Как считается/)).toBeNull();
    for (const metric of (previousInGap.data.metrics ?? []).filter(isOverviewMetric)) {
      expect(block?.textContent).toContain(METRIC_DEFINITIONS[metric.key]);
    }
  });

  it("shows every metric of overview.json in contract order, with the previous period in a gap as a reason, not a zero", () => {
    renderGrid(previousInGap);
    expect(cardLabels()).toEqual(previousInGap.data.metrics?.map((metric) => METRIC_LABELS[metric.key]));
    for (const metric of previousInGap.data.metrics ?? []) {
      const text = card(METRIC_LABELS[metric.key]).textContent;
      expect(spaced(text)).toContain(spaced(valueLabel(metric.value, metric.unit)));
      expect(text).toContain("Прошлый период: Данные недоступны");
    }
  });

  it("partial-error.json: without the comparison block no card shows a change", () => {
    renderGrid(comparisonFailed);
    expect(cardLabels()).toHaveLength(8);
    for (const metric of comparisonFailed.data.metrics ?? []) {
      const text = card(METRIC_LABELS[metric.key]).textContent;
      expect(spaced(text)).toContain(spaced(valueLabel(metric.value, metric.unit)));
      expect(text).not.toMatch(/Нет базы|п\.п\.|Прошлый период/);
      // No change line under the number: the only small lines left are the conversion's parts.
      const notes = [...card(METRIC_LABELS[metric.key]).querySelectorAll("span.text-xs:not(.exact-value)")].map((note) => note.textContent ?? "");
      expect(notes.filter((note) => note.includes("%"))).toEqual([]);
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
    expect(conversion.textContent).toContain("≈\u202fПриблизительно: ");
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

  it("marks estimates with «≈» and a spoken «Приблизительно:», never with the visible word, and small samples", () => {
    renderGrid(overviewLowSampleGoal, { goal: GOAL });
    const visitors = card(METRIC_LABELS.visitors);
    const sign = visitors.querySelector("[title='Приблизительное значение']");
    expect(sign?.textContent).toBe("≈\u202f");
    expect(sign?.getAttribute("aria-hidden")).toBe("true");
    expect(within(visitors).getByText("Приблизительно:").className).toContain("sr-only");
    const visible = visitors.cloneNode(true) as HTMLElement;
    for (const hidden of visible.querySelectorAll(".sr-only")) hidden.remove();
    expect(visible.textContent).not.toContain("Приблизительно");
    expect(card(METRIC_LABELS.pageviews).textContent).not.toMatch(/≈|Приблизительно/);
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

  it("the one disclosure is closed until its summary is activated and holds every explanation of the block", () => {
    renderGrid({ ...previousInGap, legacy_metrics_v_days: ["2026-11-10"] }, { context: { project_timezone: "Europe/Kyiv", first_analytic_date: "2026-03-01" } });
    const summary = screen.getByText("Как считаются показатели");
    const details = summary.closest("details");
    expect(details?.open).toBe(false);
    fireEvent.click(summary);
    expect(details?.open).toBe(true);
    const text = details?.textContent ?? "";
    expect(text).toContain(METRIC_DEFINITIONS.visitors);
    expect(text).toContain(ESTIMATE_NOTE);
    expect(text).toContain("Первый аналитический день: 1\u00A0мар.\u00A02026 · Europe/Kyiv");
    expect(text).toContain("Определения метрик v1");
    expect(text).toContain(USAGE_MONTH_NOTE);
    expect(text).toContain("Дни 10\u00A0нояб.\u00A02026 посчитаны по прежним определениям метрик.");
    expect(document.querySelectorAll("details")).toHaveLength(1);
  });

  it("a duration reads in minutes and seconds, with «Точно:» only when the label rounds it", () => {
    const withDuration = (value: number) => ({ ...previousInGap, data: { ...previousInGap.data, metrics: (previousInGap.data.metrics ?? []).map((metric) => metric.key === "visit_duration" ? { ...metric, value } : metric) } });
    renderGrid(withDuration(125));
    const whole = card(METRIC_LABELS.visit_duration);
    // The «≈» sits inside the value's inline block, so it never wraps away from the first part.
    expect(spaced(whole.querySelector(".precise-value")?.textContent ?? "")).toBe("≈ Приблизительно: 2 мин 5 с");
    expect(whole.textContent).not.toContain("Точно");
    cleanup();
    renderGrid(withDuration(125.4));
    expect(card(METRIC_LABELS.visit_duration).querySelector(".precise-value[title]")?.getAttribute("title")).toBe("Точно: 125,4 с");
    cleanup();
    renderGrid(withDuration(3725));
    // The card breaks a long duration between its parts only: ordinary spaces between, non-breaking ones inside.
    expect(card(METRIC_LABELS.visit_duration).querySelector(".precise-value")?.textContent).toBe("≈\u202fПриблизительно: 1\u00A0ч 2\u00A0мин 5\u00A0с");
  });

  it("an estimate of zero or with no value has no «≈»", () => {
    const metrics = (previousInGap.data.metrics ?? []).map((metric) => metric.key === "visitors" ? { ...metric, value: 0 } : metric.key === "visits" ? { ...metric, estimate: true, value: null, reason: "no_denominator" as const } : metric);
    renderGrid({ ...previousInGap, data: { ...previousInGap.data, metrics } });
    expect(card(METRIC_LABELS.visitors).textContent).not.toMatch(/≈|Приблизительно/);
    expect(card(METRIC_LABELS.visits).textContent).not.toMatch(/≈|Приблизительно/);
  });

  it("the whole card selects: the label's button stretches over it, the value sits above it", () => {
    renderGrid(previousInGap, { selected: "visits" });
    const button = screen.getByRole("button", { name: METRIC_LABELS.visitors });
    expect(button.className).toContain("after:inset-0");
    expect(card(METRIC_LABELS.visitors).className).toContain("relative");
    expect(card(METRIC_LABELS.visits).className).toContain("bg-selected");
    expect(card(METRIC_LABELS.visitors).querySelector(".kpi-value")).not.toBeNull();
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
