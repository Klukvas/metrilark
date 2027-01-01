// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { MetricChart, type MetricChartProps } from "@/components/reports/metric-chart";
import { pointStep, pointX } from "@/lib/reports/chart-geometry";
import { HOURLY_VISITORS_DEFINITION } from "@/lib/reports/metric-definitions";
import { COMPARISON_FAILED_NOTE, NO_COMPARISON_BASE_NOTE } from "@/lib/reports/comparison-base";
import type { Report } from "@/lib/reports/types";

import { LEGACY_DAYS, legacyMetricsSeries } from "../../fixtures/dto/legacy-metrics";
import { timeseries } from "../../fixtures/dto/timeseries";
import { expectNoAxeViolations } from "./support/axe";

afterEach(cleanup);

function seriesCase(id: string): Report {
  const found = timeseries.cases.find((item) => item.id === id);
  if (!found) throw new Error(`Missing timeseries case ${id}`);
  return found.response;
}

function renderChart(report: Report, props: Partial<MetricChartProps> = {}) {
  const onIntervalChange = vi.fn();
  const interval = report.data.timeseries?.interval ?? "day";
  const view = render(<main><MetricChart report={report} interval={interval} isHourAvailable onIntervalChange={onIntervalChange} {...props} /></main>);
  return { ...view, onIntervalChange };
}

const byTestId = (container: HTMLElement, id: string) => [...container.querySelectorAll(`[data-testid="${id}"]`)];
const rows = () => within(screen.getByRole("table")).getAllByRole("row").slice(1).map((row) => [...row.querySelectorAll("th, td")].map((cell) => cell.textContent));
/** The x of every vertex of an SVG path. */
const pathXs = (path: Element | undefined) => [...(path?.getAttribute("d") ?? "").matchAll(/[ML](-?[\d.]+),/g)].map((match) => Number(match[1]));
const x = (index: number, count: number) => Number(pointX(index, count).toFixed(2));

describe("MetricChart on every case of timeseries.json", () => {
  it("ts-day-compare: one unbroken line, a real zero plotted on the baseline, the previous period dashed and labelled", async () => {
    const { container } = renderChart(seriesCase("ts-day-compare"));
    expect(byTestId(container, "chart-current")).toHaveLength(1);
    expect(byTestId(container, "chart-previous")).toHaveLength(1);
    expect(byTestId(container, "chart-incomplete")).toHaveLength(0);
    expect(byTestId(container, "chart-gap")).toHaveLength(0);
    expect(container.querySelectorAll("circle.chart-point")).toHaveLength(7);
    expect(screen.getByText("┄┄ Прошлый период: 25–31 окт. 2026")).toBeTruthy();
    expect(rows()[3]).toEqual(["4\u00A0нояб.", "0", "350"]);
    expect(rows()[2]).toEqual(["3\u00A0нояб.", "390", "0"]);
    await expectNoAxeViolations(container);
  });

  it("ts-incomplete-today: the open interval is its own dashed segment with a legend, and the closed line stops before it", async () => {
    const { container } = renderChart(seriesCase("ts-incomplete-today"));
    const [closed] = byTestId(container, "chart-current");
    const incomplete = byTestId(container, "chart-incomplete");
    expect(incomplete).toHaveLength(1);
    expect(pathXs(incomplete[0])).toEqual([x(5, 7), x(6, 7)]);
    expect(pathXs(closed).at(-1)).toBe(x(5, 7));
    expect(screen.getByText("╌╌ Интервал ещё не закрыт")).toBeTruthy();
    expect(screen.getByText(/^┄┄ Прошлый период: 29 окт. – 4 нояб. 2026, учтён до 4 нояб., 14:30$/)).toBeTruthy();
    expect(rows().at(-1)).toEqual(["11\u00A0нояб. · ещё не закрыт", "281", "288"]);
    await expectNoAxeViolations(container);
  });

  it("ts-data-gaps: a hatched band «Данные недоступны», a broken line, and null shown as a reason, never as zero", async () => {
    const { container } = renderChart(seriesCase("ts-data-gaps"));
    const bands = byTestId(container, "chart-gap");
    expect(bands).toHaveLength(1);
    expect(bands[0]?.textContent).toBe("Данные недоступны");
    // The gap runs from 3 нояб., 00:00 to 4 нояб., 12:00 in Kyiv: from the third point to half of the fourth.
    const band = bands[0]?.querySelector("rect");
    expect(Number(band?.getAttribute("x"))).toBeCloseTo(pointX(2, 7));
    expect(Number(band?.getAttribute("width"))).toBeCloseTo(1.5 * pointStep(7));
    const current = byTestId(container, "chart-current");
    expect(current).toHaveLength(2);
    expect(pathXs(current[0])).toEqual([x(0, 7), x(1, 7)]);
    expect(pathXs(current[1])?.[0]).toBe(x(3, 7));
    expect(container.querySelectorAll("circle.chart-point")).toHaveLength(6);
    expect(rows()[2]).toEqual(["3\u00A0нояб.", "Данные недоступны", "366"]);
    expect(rows()[3]).toEqual(["4\u00A0нояб. · часть интервала без данных", "214", "Данные недоступны"]);
    expect(screen.getByText("В прошлом периоде есть интервалы без данных")).toBeTruthy();
    await expectNoAxeViolations(container);
  });

  it("ts-hour-visitors: unique visitors per hour, explained, and never summed into a total", async () => {
    const report = seriesCase("ts-hour-visitors");
    const { container } = renderChart(report);
    const total = report.data.timeseries?.points.reduce((sum, point) => sum + (point.value ?? 0), 0) ?? 0;
    expect(screen.getByText(HOURLY_VISITORS_DEFINITION)).toBeTruthy();
    expect(screen.getByText("Единица: уникальные за час, не складываются")).toBeTruthy();
    expect(container.querySelector("svg title")?.textContent).toBe("Посетители за час · по часам");
    expect(rows()).toHaveLength(24);
    expect(rows()[7]).toEqual(["10\u00A0нояб., 07:00", "9"]);
    expect(rows().some((cells) => cells.includes(String(total)))).toBe(false);
    expect(container.textContent).not.toMatch(/Итого|Всего/);
    await expectNoAxeViolations(container);
  });

  it("ts-foreign-timezone-visitors: no line at all, and the reason instead of an empty chart", async () => {
    const { container } = renderChart(seriesCase("ts-foreign-timezone-visitors"));
    expect(byTestId(container, "chart-current")).toHaveLength(0);
    expect(screen.getByText("Значений для графика нет: недоступно в другом часовом поясе.")).toBeTruthy();
    expect(rows().every((cells) => cells[1] === "Недоступно в другом часовом поясе" && cells[2] === "Недоступно в другом часовом поясе")).toBe(true);
    expect(screen.getByRole("columnheader", { name: "День · Etc/UTC" })).toBeTruthy();
    await expectNoAxeViolations(container);
  });

  it("ts-fraction-null-previous: percentages on a 0–100 % scale, no denominator as a reason, small samples marked", async () => {
    const { container } = renderChart(seriesCase("ts-fraction-null-previous"));
    expect(rows()).toEqual([
      ["8\u00A0нояб. · мало данных", "41,7 %", "50,0 %"],
      ["9\u00A0нояб. · мало данных", "Нет данных для расчёта", "33,3 %"],
      ["10\u00A0нояб. · мало данных", "60,0 %", "Нет данных для расчёта"],
    ]);
    expect(within(screen.getByRole("group", { name: "Шкала значений" })).getAllByText(/%$/).map((label) => label.textContent)).toEqual(["100,0 %", "50,0 %", "0,0 %"]);
    expect(byTestId(container, "chart-current")).toHaveLength(2);
    await expectNoAxeViolations(container);
  });

  it("ts-week-clipped: weeks are labelled by their clipped days, without a comparison column", async () => {
    const { container } = renderChart(seriesCase("ts-week-clipped"));
    expect(rows()).toEqual([["7–11\u00A0окт.", "1 630"], ["12–18\u00A0окт.", "3 311"], ["19–25\u00A0окт.", "3 207"]].map(([label, value]) => [label, value?.replace(" ", " ")]));
    expect(screen.queryByRole("columnheader", { name: "Прошлый период" })).toBeNull();
    await expectNoAxeViolations(container);
  });
});

describe("MetricChart: legacy days, intervals, accessibility", () => {
  it("marks the days of the previous metric definitions in the chart and the table", async () => {
    const { container } = renderChart(legacyMetricsSeries);
    expect(LEGACY_DAYS).toEqual(["2026-11-01", "2026-11-02"]);
    expect(byTestId(container, "chart-legacy-point")).toHaveLength(2);
    expect(container.querySelectorAll("circle.chart-point")).toHaveLength(5);
    expect(rows().slice(0, 3).map((cells) => cells[0])).toEqual(["1\u00A0нояб. · по прежним определениям", "2\u00A0нояб. · по прежним определениям", "3\u00A0нояб."]);
    expect(screen.getByText("◇ Посчитано по прежним определениям метрик")).toBeTruthy();
    await expectNoAxeViolations(container);
  });

  it("offers the hour only up to 31 days and reports the chosen interval", () => {
    const { onIntervalChange } = renderChart(seriesCase("ts-day-compare"), { isHourAvailable: false });
    const group = screen.getByRole("group", { name: "Интервал графика" });
    const hour = within(group).getByRole("button", { name: "По часам" });
    expect(hour).toHaveProperty("disabled", true);
    expect(document.getElementById(hour.getAttribute("aria-describedby") ?? "")?.textContent).toBe("По часам — только для периода до 31 дня.");
    expect(within(group).getByRole("button", { name: "По дням" }).getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(within(group).getByRole("button", { name: "По неделям" }));
    expect(onIntervalChange).toHaveBeenCalledExactlyOnceWith("week");
  });

  it("folds the values table by default behind a keyboard-reachable disclosure, with row headers", () => {
    renderChart(seriesCase("ts-day-compare"));
    const details = screen.getByRole("table", { hidden: true }).closest("details");
    expect(details?.open).toBe(false);
    const summary = details?.querySelector("summary");
    expect(summary?.textContent).toBe("Точные значения");
    // A summary is a focusable disclosure: the table is one Enter away for a keyboard or a screen reader.
    expect(summary?.tabIndex).not.toBe(-1);
    fireEvent.click(summary as Element);
    expect(within(screen.getByRole("table")).getAllByRole("rowheader")).toHaveLength(7);
  });

  it("labels a week of days on the X axis one by one, and a month at an even spread with both ends", () => {
    const week = renderChart(seriesCase("ts-day-compare"));
    expect([...week.container.querySelectorAll(".chart-x-labels span")].map((label) => label.textContent)).toEqual(["1\u00A0нояб.", "2\u00A0нояб.", "3\u00A0нояб.", "4\u00A0нояб.", "5\u00A0нояб.", "6\u00A0нояб.", "7\u00A0нояб."]);
    cleanup();
    const report = seriesCase("ts-day-compare");
    const base = report.data.timeseries?.points[0];
    if (!base || !report.data.timeseries) throw new Error("No series");
    const day = 24 * 3_600_000;
    const points = Array.from({ length: 31 }, (_, index) => ({ ...base, start: new Date(Date.parse(base.start) + index * day).toISOString(), end: new Date(Date.parse(base.start) + (index + 1) * day).toISOString(), value: 100 + index }));
    const month = renderChart({ ...report, data: { ...report.data, timeseries: { ...report.data.timeseries, points } } });
    const labels = [...month.container.querySelectorAll(".chart-x-labels span")].map((label) => label.textContent);
    expect(labels).toHaveLength(7);
    expect(labels[0]).toBe("1\u00A0нояб.");
    expect(labels.at(-1)).toBe("1\u00A0дек.");
  });

  it.each([31, 90, 365])("labels a series of %i days with at most seven X labels, both ends included, ascending and not overlapping", (count) => {
    const report = seriesCase("ts-day-compare");
    const base = report.data.timeseries?.points[0];
    if (!base || !report.data.timeseries) throw new Error("No series");
    const day = 24 * 3_600_000;
    const points = Array.from({ length: count }, (_, index) => ({ ...base, start: new Date(Date.parse(base.start) + index * day).toISOString(), end: new Date(Date.parse(base.start) + (index + 1) * day).toISOString(), value: 10 + index, previous: null }));
    const { container } = renderChart({ ...report, data: { ...report.data, timeseries: { ...report.data.timeseries, points } } });
    const spans = [...container.querySelectorAll<HTMLElement>(".chart-x-labels span")];
    const lefts = spans.map((span) => Number.parseFloat(span.style.left));
    expect(spans.length).toBeLessThanOrEqual(7);
    expect(spans.length).toBeGreaterThanOrEqual(2);
    expect(lefts[0]).toBeCloseTo(6, 0);
    expect(lefts.at(-1)).toBeCloseTo(94, 0);
    // 12 % of the width between neighbours: wider than a «01.11» label at the narrowest plot.
    expect(lefts.every((left, index) => index === 0 || left - (lefts[index - 1] ?? 0) >= 12)).toBe(true);
  });

  it.each([[1_200_000, "млн"], [1_000_000_000, "млрд"], [12_000, "тыс."]])("a Y axis up to %i reads in the compact form, not a wide number", (top, unitWord) => {
    const report = seriesCase("ts-day-compare");
    if (!report.data.timeseries) throw new Error("No series");
    const points = report.data.timeseries.points.map((point, index) => ({ ...point, value: index === 0 ? top : 1, previous: null }));
    renderChart({ ...report, data: { ...report.data, timeseries: { ...report.data.timeseries, points } } });
    const labels = within(screen.getByRole("group", { name: "Шкала значений" })).getAllByText(/\d/).map((node) => node.textContent ?? "");
    expect(labels[0]).toContain(unitWord);
    expect(labels.every((text) => text.length <= 8)).toBe(true);
  });

  it("puts round ticks on the Y axis, highest first", () => {
    renderChart(seriesCase("ts-day-compare"));
    const labels = within(screen.getByRole("group", { name: "Шкала значений" })).getAllByText(/^\d/).map((label) => Number(label.textContent?.replace(/\s/g, "")));
    expect(labels).toEqual([...labels].sort((a, b) => b - a));
    expect(labels.at(-1)).toBe(0);
    expect(labels.every((value) => value % 50 === 0 || value % 25 === 0)).toBe(true);
  });

  it("without a comparison base there is no dashed line, no legend entry and no column, only one note", () => {
    const report = seriesCase("ts-day-compare");
    if (!report.data.timeseries) throw new Error("No series");
    const flat = { ...report, data: { ...report.data, timeseries: { ...report.data.timeseries, points: report.data.timeseries.points.map((point) => ({ ...point, previous: 0 })) } } };
    const { container } = renderChart(flat);
    expect(byTestId(container, "chart-previous")).toHaveLength(0);
    expect(screen.queryByText(/^┄┄/)).toBeNull();
    expect(screen.queryByRole("columnheader", { name: "Прошлый период", hidden: true })).toBeNull();
    expect(screen.getByText(NO_COMPARISON_BASE_NOTE)).toBeTruthy();
  });

  it("tells a comparison that was computed, one with no base and one that failed apart", () => {
    const ok = seriesCase("ts-day-compare");
    if (!ok.data.timeseries) throw new Error("No series");
    const { container, unmount } = renderChart(ok);
    expect(byTestId(container, "chart-previous").length).toBeGreaterThan(0);
    expect(screen.queryByText(NO_COMPARISON_BASE_NOTE)).toBeNull();
    expect(screen.queryByText(COMPARISON_FAILED_NOTE)).toBeNull();
    unmount();

    const emptyPoints = ok.data.timeseries.points.map((point) => ({ ...point, previous: 0 }));
    const empty = { ...ok, data: { ...ok.data, timeseries: { ...ok.data.timeseries, points: emptyPoints } } };
    // The empty case: the note about «no data», not about a failure.
    renderChart(empty);
    expect(screen.getByText(NO_COMPARISON_BASE_NOTE)).toBeTruthy();
    expect(screen.queryByText(COMPARISON_FAILED_NOTE)).toBeNull();
    cleanup();

    const failed = { ...empty, errors: [{ code: "temporary_unavailable", block: "comparison" }] } as unknown as Report;
    renderChart(failed);
    expect(screen.getByText(COMPARISON_FAILED_NOTE)).toBeTruthy();
    expect(screen.queryByText(NO_COMPARISON_BASE_NOTE)).toBeNull();
    cleanup();

    // The cards' report carries the error while the series report does not.
    renderChart(empty, { isComparisonFailed: true });
    expect(screen.getByText(COMPARISON_FAILED_NOTE)).toBeTruthy();
    expect(screen.queryByText(NO_COMPARISON_BASE_NOTE)).toBeNull();
  });

  it("with the comparison switched off the previous period is not drawn even if the report carries it", () => {
    const { container } = renderChart(seriesCase("ts-day-compare"), { isCompareOn: false });
    expect(byTestId(container, "chart-previous")).toHaveLength(0);
    expect(screen.queryByText(/Прошлый период/)).toBeNull();
    expect(screen.queryByText(NO_COMPARISON_BASE_NOTE)).toBeNull();
  });

  it("draws labels as text only: no HTML inside the SVG", () => {
    const { container } = renderChart(seriesCase("ts-data-gaps"));
    expect(container.querySelector("svg foreignObject, svg div, svg span")).toBeNull();
  });

  it("draws nothing without a series", () => {
    const report = seriesCase("ts-day-compare");
    const { container } = renderChart({ ...report, data: {} });
    expect(container.querySelector("main")?.childElementCount).toBe(0);
  });

  it("writes a duration in minutes and seconds in the table and the unit line", () => {
    const report = seriesCase("ts-day-compare");
    const series = report.data.timeseries;
    if (!series) throw new Error("No series");
    const values = [125, 0, 0.4, 3725];
    const points = series.points.map((point, index) => ({ ...point, value: values[index % values.length] ?? 0 }));
    const rest = Object.fromEntries(Object.entries(series).filter(([key]) => key !== "basis")) as Omit<typeof series, "basis">;
    const { container } = renderChart({ ...report, data: { ...report.data, timeseries: { ...rest, metric: "visit_duration", unit: "seconds", points } } });
    const table = container.querySelector("table")?.textContent ?? "";
    for (const label of ["2\u00A0мин\u00A05\u00A0с", "0\u00A0с", "<\u00A01\u00A0с", "1\u00A0ч\u00A02\u00A0мин\u00A05\u00A0с"]) expect(table).toContain(label);
    expect(table).not.toMatch(/\d{3}\s?с/);
    expect(screen.getByText("Единица: минуты и секунды")).toBeTruthy();
  });
});
