// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BreakdownTable, NOT_SET_LABEL, OTHER_ROW_LABEL } from "@/components/reports/breakdown-table";
import { LOW_SAMPLE_NOTE } from "@/components/reports/metric";
import type { Metric, Report, Schemas } from "@/lib/reports/types";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { breakdown } from "../../fixtures/dto/breakdown";
import { breakdownByDimension } from "../../fixtures/dto/breakdown-dimensions";
import { hostileBreakdowns } from "../../fixtures/dto/hostile-reports";
import { expectNoAxeViolations } from "./support/axe";

afterEach(cleanup);

type BreakdownResult = Schemas["BreakdownResult"];

function resultOf(report: Report | undefined): BreakdownResult {
  const result = report?.data.breakdown;
  if (result === undefined) throw new Error("Missing breakdown fixture");
  return result;
}

const caseResult = (id: string): BreakdownResult => resultOf(breakdown.cases.find((item) => item.id === id)?.response);
const dimensionResult = (dimension: string): BreakdownResult => resultOf(breakdownByDimension.get(dimension));

/** `null` renders the table without filtering. */
function renderTable(result: BreakdownResult, onFilter: ((expression: string) => void) | null = vi.fn()) {
  const view = render(<main><BreakdownTable breakdown={result} compare={false} {...(onFilter ? { onFilter } : {})} /></main>);
  return { view, table: screen.getByRole("table") };
}

/** The text of a cell without decorative icons (their monogram letter is not part of the value). */
function cellText(cell: Element): string {
  const copy = cell.cloneNode(true) as Element;
  for (const hidden of copy.querySelectorAll("[aria-hidden='true']")) hidden.remove();
  return copy.textContent ?? "";
}

/** The row header cells, top to bottom, as the screen reads them. */
const rowHeaders = (table: HTMLElement) => within(table).getAllByRole("rowheader").map(cellText);
const valueButton = (table: HTMLElement, text: string) => {
  const button = within(table).getAllByRole("button").find((item) => cellText(item) === text);
  if (!button) throw new Error(`No button ${text}`);
  return button;
};
const rowOf = (table: HTMLElement, label: string) => {
  const header = within(table).getAllByRole("rowheader").find((cell) => cellText(cell).startsWith(label));
  const row = header?.closest("tr");
  if (!row) throw new Error(`No row ${label}`);
  return row;
};

describe("BreakdownTable row alignment", () => {
  it("centres a row without a line under its number, and keeps a row with a change on the value's text line", () => {
    const result = caseResult("bd-referrer-source-compare");
    const plain = render(<BreakdownTable breakdown={result} compare={false} onFilter={vi.fn()} compact />);
    const [plainRow] = within(plain.container).getAllByRole("row").slice(1);
    expect(plainRow?.className).toContain("align-middle");
    expect(plainRow?.querySelector("td")?.className).toContain("py-2");
    cleanup();
    const compared = render(<BreakdownTable breakdown={result} compare onFilter={vi.fn()} compact />);
    const [comparedRow] = within(compared.container).getAllByRole("row").slice(1);
    expect(comparedRow?.className).toContain("align-top");
    expect(comparedRow?.querySelector("td")?.className).toContain("pt-5");
  });
});

describe("BreakdownTable on the breakdown.json cases", () => {
  it("path, truncated: every metric of the row, and «Остальные» from `other` with «Недоступно для остальных» for visit counters", async () => {
    const result = caseResult("bd-path-truncated");
    const { view, table } = renderTable(result);
    expect(within(table).getAllByRole("columnheader").map((cell) => cell.textContent)).toEqual([
      "Страница", "Посетители", "Визиты", "Просмотры", "События", "Отказы", "Время на странице",
    ]);
    expect(rowHeaders(table)).toEqual(["/", "/pricing", "/blog/clickhouse-dedup", OTHER_ROW_LABEL]);
    const other = rowOf(table, OTHER_ROW_LABEL);
    expect(within(other).getAllByText("Недоступно для остальных")).toHaveLength(3);
    expect(within(other).getByText("640")).toBeTruthy();
    expect(within(other).queryByRole("button")).toBeNull();
    expect(screen.getByText(/остальные объединены в строку «Остальные»/)).toBeTruthy();
    // A path is data: it is never a link out of the dashboard.
    expect(view.container.querySelector("a")).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("utm_campaign with a folded daily tail: the undercount note and real numbers in «Остальные»", () => {
    const { table } = renderTable(caseResult("bd-utm-campaign-tail-folded"));
    expect(screen.getByText(/редкие значения объединялись в «Остальные»/)).toBeTruthy();
    expect(within(rowOf(table, OTHER_ROW_LABEL)).getByText("103")).toBeTruthy();
    expect(within(rowOf(table, OTHER_ROW_LABEL)).queryByText("Недоступно для остальных")).toBeNull();
  });

  it("referrer_source with no referrer: «Прямые заходы», not clickable; sources carry their icon", async () => {
    const { view, table } = renderTable(caseResult("bd-referrer-source-direct"));
    expect(rowHeaders(table)).toEqual(["Google", "Прямые заходы", "GitHub", "news.example.org"]);
    expect(within(rowOf(table, "Прямые заходы")).queryByRole("button")).toBeNull();
    expect(view.container.querySelectorAll("tbody svg")).toHaveLength(4);
    expect(screen.queryByText(/объединены|объединялись/)).toBeNull();
    await expectNoAxeViolations(view.container);
  });
});

const TIME_COLUMN = "Время на странице";
const timeMetric = (over: Partial<Metric>): Metric => ({ key: "time_on_page", unit: "seconds", value: 72.4, numerator: 2896, denominator: 40, low_sample: false, estimate: true, suppressed: false, ...over });
/** The pages report with one row, whose time on page is `metric`. */
function pagesWith(metric: Metric): BreakdownResult {
  const base = caseResult("bd-path-truncated");
  const row = base.rows[0];
  if (!row) throw new Error("Missing path row");
  return { ...base, rows: [{ ...row, metrics: row.metrics.map((item) => (item.key === "time_on_page" ? metric : item)) }], other: null };
}
const timeCell = (table: HTMLElement, label: string): HTMLElement => {
  const cell = rowOf(table, label).querySelector<HTMLElement>("td:last-child");
  if (!cell) throw new Error(`No time cell in ${label}`);
  return cell;
};

describe("BreakdownTable: time on page", () => {
  it("pages show minutes and seconds with the exact value, and a dash without reports", () => {
    const { table } = renderTable(caseResult("bd-path-truncated"));
    expect(within(timeCell(table, "/pricing")).getByText("2 мин 5 с")).toBeTruthy();
    expect(within(timeCell(table, "/")).getByTitle("Точно: 72,0017 с")).toBeTruthy();
    const empty = timeCell(table, "/blog");
    expect(empty.textContent).toBe("—Нет данных для расчёта");
    expect(within(empty).getByText("—").getAttribute("aria-hidden")).toBe("true");
    expect(screen.getByText(/оценка: считается, пока вкладка видна/)).toBeTruthy();
  });

  it("the column and its note are only in the full pages table", () => {
    for (const item of breakdown.cases) {
      const result = item.response.data.breakdown;
      if (!result || result.dimension === "path") continue;
      renderTable(result);
      expect(screen.queryByText(TIME_COLUMN)).toBeNull();
      expect(screen.queryByText(/Время на странице/)).toBeNull();
      cleanup();
    }
    render(<BreakdownTable breakdown={caseResult("bd-path-truncated")} compare={false} compact />);
    expect(screen.queryByText(/Время на странице/)).toBeNull();
  });

  it("shows the change against the previous period, and only a dash when this period has no reports", () => {
    const compared = render(<BreakdownTable compare breakdown={pagesWith(timeMetric({ previous: 57.9, change: 0.25, change_kind: "relative" }))} />);
    expect(within(timeCell(screen.getByRole("table"), "/")).getByText("+25 %")).toBeTruthy();
    compared.unmount();
    render(<BreakdownTable compare breakdown={pagesWith(timeMetric({ value: null, reason: "no_denominator", denominator: 0, low_sample: true, previous: null, previous_reason: "no_denominator", change: null, change_reason: "no_value", change_kind: "relative" }))} />);
    expect(timeCell(screen.getByRole("table"), "/").textContent).toBe("—Нет данных для расчёта");
  });

  const noTimeBaseline = { previous: null, previous_reason: "no_denominator", previous_numerator: 0, previous_denominator: 0, change: null, change_reason: "no_baseline", change_kind: "relative", low_sample: true } as const;

  it("a previous period without reports leaves the current value alone in its cell", () => {
    render(<BreakdownTable compare breakdown={pagesWith(timeMetric({ ...noTimeBaseline, value: 72, numerator: 2880 }))} />);
    expect(timeCell(screen.getByRole("table"), "/").textContent).toBe("1\u00a0мин\u00a012\u00a0с");
  });

  it("a small current sample is still marked when the previous period has no reports", () => {
    render(<BreakdownTable compare breakdown={pagesWith(timeMetric({ ...noTimeBaseline, value: 72, numerator: 2088, denominator: 29 }))} />);
    expect(timeCell(screen.getByRole("table"), "/").textContent).toBe(`1\u00a0мин\u00a012\u00a0с${LOW_SAMPLE_NOTE}`);
  });

  it("with both periods the change stays, and a small previous sample is marked", () => {
    render(<BreakdownTable compare breakdown={pagesWith(timeMetric({ previous: 57.9, previous_numerator: 579, previous_denominator: 10, change: 0.25, change_kind: "relative", low_sample: true }))} />);
    const cell = within(timeCell(screen.getByRole("table"), "/"));
    expect(cell.getByText("+25 %")).toBeTruthy();
    expect(cell.getByText(LOW_SAMPLE_NOTE)).toBeTruthy();
  });

  it("the column header is described by the note about time on page", () => {
    renderTable(caseResult("bd-path-truncated"));
    const described = screen.getByRole("columnheader", { name: TIME_COLUMN }).getAttribute("aria-describedby");
    expect(document.getElementById(described ?? "")?.textContent).toMatch(/оценка: считается, пока вкладка видна/);
  });

  it("a data gap keeps its own words: it is not a page without reports", () => {
    const { table } = renderTable(pagesWith(timeMetric({ value: null, reason: "data_unavailable" })));
    expect(within(timeCell(table, "/")).getByText("Данные недоступны")).toBeTruthy();
  });
});

describe("BreakdownTable on local dimensions", () => {
  it("a property or a browser without a value: «Не указано», not «Прямые заходы»", () => {
    const property = renderTable(dimensionResult("prop:plan"));
    expect(rowHeaders(property.table)).toContain(NOT_SET_LABEL);
    expect(rowHeaders(property.table)).not.toContain("Прямые заходы");
    cleanup();
    const browser = renderTable(dimensionResult("browser"));
    expect(rowHeaders(browser.table).at(-1)).toBe(NOT_SET_LABEL);
  });

  it("the folded tail is told by the `other` field: a real value «(other)» is an ordinary, filterable row (G10)", () => {
    const onFilter = vi.fn();
    const base = dimensionResult("prop:plan");
    const firstRow = base.rows[0];
    if (!firstRow) throw new Error("Missing property row");
    const { table } = renderTable({ ...base, rows: [{ ...firstRow, value: "(other)" }], other: null }, onFilter);
    expect(rowHeaders(table)).toEqual(["(other)"]);
    expect(within(table).queryByText(OTHER_ROW_LABEL)).toBeNull();
    fireEvent.click(within(table).getByRole("button", { name: "(other)" }));
    expect(onFilter).toHaveBeenCalledWith("prop:plan:is:(other)");
  });

  it("with a goal the rows add conversion and goal events, in the order of the row", () => {
    const base = caseResult("bd-referrer-source-direct");
    const goalMetrics: readonly Metric[] = [
      { key: "conversion_rate", unit: "fraction", value: 0.25, numerator: 1, denominator: 4, estimate: true, suppressed: false },
      { key: "goal_events", unit: "count", value: 3, estimate: false, suppressed: false },
    ];
    const { table } = renderTable({ ...base, rows: base.rows.map((row) => ({ ...row, metrics: [...row.metrics, ...goalMetrics] })) });
    expect(within(table).getAllByRole("columnheader").map((cell) => cell.textContent).slice(-2)).toEqual(["Конверсия", "Достижения цели"]);
    expect(within(rowOf(table, "Google")).getByText("25,0 %")).toBeTruthy();
  });
});

describe("BreakdownTable: values are data", () => {
  it("hostile values are shown literally and create no element or handler", async () => {
    const { view, table } = renderTable(resultOf(hostileBreakdowns.get("utm_campaign")));
    for (const hostile of HOSTILE_STRINGS) expect(rowHeaders(table)).toContain(`${hostile.visible}`);
    expect(table.querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
    expect(view.container.querySelector("a")).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("a click on a named value adds the filter `is` with the value as it came; null and «Остальные» are not clickable (D15)", () => {
    const onFilter = vi.fn();
    const { table } = renderTable(caseResult("bd-path-truncated"), onFilter);
    fireEvent.click(within(table).getByRole("button", { name: "/pricing" }));
    expect(onFilter).toHaveBeenCalledWith("path:is:/pricing");
    const hostile = resultOf(hostileBreakdowns.get("prop:plan"));
    cleanup();
    const second = renderTable(hostile, onFilter);
    fireEvent.click(valueButton(second.table, "invoice‹U+202E›fdp.exe"));
    expect(onFilter).toHaveBeenLastCalledWith("prop:plan:is:invoice‮fdp.exe");
    expect(within(second.table).getAllByRole("button")).toHaveLength(HOSTILE_STRINGS.length);
  });

  it("without onFilter the values are plain text", () => {
    const { table } = renderTable(caseResult("bd-referrer-source-direct"), null);
    expect(within(table).queryByRole("button")).toBeNull();
    expect(rowHeaders(table)).toContain("Google");
  });
});
