// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { DataText } from "@/components/data/data-text";
import { BreakdownTable, OTHER_ROW_LABEL, type BreakdownColumn, type BreakdownTableRow } from "@/components/reports/breakdown-table";
import type { Report, Schemas } from "@/lib/reports/types";

import { HOSTILE_MARKUP_SELECTOR, HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import { breakdown } from "../../fixtures/dto/breakdown";
import { hostileBreakdowns } from "../../fixtures/dto/hostile-reports";
import { expectNoAxeViolations } from "./support/axe";

/**
 * The slots 4-02 adds to `BreakdownTable` for the events screen (a breakdown by
 * `name`): extra columns after the metrics and a note under a value. Without
 * them the table is the one of 4-01, which `breakdown-table.test.tsx` holds.
 */

afterEach(cleanup);

type BreakdownResult = Schemas["BreakdownResult"];

function resultOf(report: Report | undefined): BreakdownResult {
  const result = report?.data.breakdown;
  if (result === undefined) throw new Error("Missing breakdown fixture");
  return result;
}

const truncated = resultOf(breakdown.cases.find((item) => item.id === "bd-path-truncated")?.response);

const rowName = (row: BreakdownTableRow): string => (row.kind === "value" ? row.value : row.kind);
const SOURCE_COLUMN: BreakdownColumn = { key: "source", header: "Источник", cell: (row) => (row.kind === "value" ? `источник ${row.value}` : "—") };

const headersOf = (table: HTMLElement) => within(table).getAllByRole("columnheader").map((cell) => cell.textContent);
const rowOf = (table: HTMLElement, label: string) => {
  const row = within(table).getAllByRole("rowheader").find((cell) => (cell.textContent ?? "").startsWith(label))?.closest("tr");
  if (!row) throw new Error(`No row ${label}`);
  return row;
};

describe("BreakdownTable slots", () => {
  it("without slots the markup is the same as before: no extra header, cell or note", () => {
    // `useId` differs between two renders; everything else must not.
    const markupOf = (container: HTMLElement) => container.innerHTML.replaceAll(/(id|aria-describedby)="[^"]*"/g, "$1=\"\"");
    const plain = markupOf(render(<BreakdownTable breakdown={truncated} compare={false} onFilter={vi.fn()} />).container);
    cleanup();
    const empty = markupOf(render(<BreakdownTable breakdown={truncated} compare={false} onFilter={vi.fn()} extraColumns={[]} valueLabel={() => null} />).container);
    expect(empty).toBe(plain);
  });

  it("extra columns follow the metric columns, one cell per row, «Остальные» included", async () => {
    const cell = vi.fn(SOURCE_COLUMN.cell);
    const view = render(<main><BreakdownTable breakdown={truncated} compare={false} onFilter={vi.fn()} extraColumns={[{ ...SOURCE_COLUMN, cell }]} /></main>);
    const table = screen.getByRole("table");
    expect(headersOf(table)).toEqual(["Страница", "Посетители", "Визиты", "Просмотры", "События", "Отказы", "Время на странице", "Источник"]);
    expect(within(rowOf(table, "/pricing")).getAllByRole("cell").at(-1)?.textContent).toBe("источник /pricing");
    expect(within(rowOf(table, OTHER_ROW_LABEL)).getAllByRole("cell").at(-1)?.textContent).toBe("—");
    expect(cell.mock.calls.map(([row]) => rowName(row))).toEqual(["/", "/pricing", "/blog/clickhouse-dedup", "other"]);
    await expectNoAxeViolations(view.container);
  });

  it("extra columns keep the compact table's one metric", () => {
    render(<BreakdownTable breakdown={truncated} compare={false} compact extraColumns={[SOURCE_COLUMN]} />);
    expect(headersOf(screen.getByRole("table"))).toEqual(["Страница", "Просмотры", "Источник"]);
  });

  it("a value label sits under the value, outside the filter button: the click and the button's name stay the value", async () => {
    const onFilter = vi.fn();
    const valueLabel = (row: BreakdownTableRow) => (row.kind === "value" && row.value === "/pricing" ? "нет в реестре" : null);
    const view = render(<main><BreakdownTable breakdown={truncated} compare={false} onFilter={onFilter} valueLabel={valueLabel} /></main>);
    const table = screen.getByRole("table");
    const header = within(rowOf(table, "/pricing")).getByRole("rowheader");
    expect(within(header).getByText("нет в реестре").closest("button")).toBeNull();
    fireEvent.click(within(table).getByRole("button", { name: "/pricing" }));
    expect(onFilter).toHaveBeenCalledWith("path:is:/pricing");
    expect(within(rowOf(table, "/blog/clickhouse-dedup")).queryByText("нет в реестре")).toBeNull();
    await expectNoAxeViolations(view.container);
  });

  it("hostile values passed to a slot through DataText stay text", () => {
    const hostile = resultOf(hostileBreakdowns.get("prop:plan"));
    const echo: BreakdownColumn = { key: "echo", header: "Повтор", cell: (row) => (row.kind === "value" ? <DataText value={row.value} /> : null) };
    const view = render(<BreakdownTable breakdown={hostile} compare={false} extraColumns={[echo]} valueLabel={(row) => (row.kind === "value" ? <DataText value={row.value} /> : null)} />);
    expect(view.container.querySelector(HOSTILE_MARKUP_SELECTOR)).toBeNull();
    const shown = [...view.container.querySelectorAll("bdi")].map((element) => element.textContent);
    // Each value three times: the value itself, its note and the extra column.
    for (const { visible } of HOSTILE_STRINGS) expect(shown.filter((text) => text === visible)).toHaveLength(3);
  });
});
