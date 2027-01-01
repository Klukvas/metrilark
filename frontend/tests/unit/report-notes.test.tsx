// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { BreakdownTable } from "@/components/reports/breakdown-table";
import type { Schemas } from "@/lib/reports/types";

import { breakdown } from "../../fixtures/dto/breakdown";

/**
 * The notes above a breakdown table (D15): at most one short line in sight, the
 * rest in one closed «Пояснения к таблице»; the daily-tail caveat stays visible.
 */

afterEach(cleanup);

type BreakdownResult = Schemas["BreakdownResult"];

function caseResult(id: string): BreakdownResult {
  const result = breakdown.cases.find((item) => item.id === id)?.response.data.breakdown;
  if (result === undefined) throw new Error(`Missing breakdown fixture ${id}`);
  return result;
}

const truncated = caseResult("bd-path-truncated");
const explanations = () => screen.getByText("Пояснения к таблице").closest("details");

describe("BreakdownTable notes", () => {
  it("shows the click hint in sight and puts the truncation and time-on-page notes in a closed disclosure", () => {
    render(<BreakdownTable breakdown={truncated} compare={false} onFilter={vi.fn()} />);
    expect(screen.getByText("Нажмите на значение, чтобы отфильтровать по нему отчёт.").closest("details")).toBeNull();
    const details = explanations();
    expect(details).not.toBeNull();
    expect(details?.open).toBe(false);
    expect(details?.textContent).toMatch(/Показаны значения с наибольшим числом событий/);
    expect(details?.textContent).toMatch(/оценка: считается, пока вкладка видна/);
  });

  it("the time-on-page header is still described by its note inside the closed disclosure", () => {
    render(<BreakdownTable breakdown={truncated} compare={false} />);
    const described = screen.getByRole("columnheader", { name: "Время на странице" }).getAttribute("aria-describedby");
    const note = document.getElementById(described ?? "");
    expect(note?.textContent).toMatch(/оценка: считается, пока вкладка видна/);
    expect(note?.closest("details")).toBe(explanations());
  });

  it("keeps the daily-tail caveat in sight", () => {
    render(<BreakdownTable breakdown={{ ...truncated, daily_tail_folded: true }} compare={false} />);
    expect(screen.getByText(/редкие значения объединялись в «Остальные»/).closest("details")).toBeNull();
  });

  it("has no disclosure when there is nothing to explain", () => {
    render(<BreakdownTable breakdown={{ ...truncated, truncated: false }} compare={false} compact />);
    expect(screen.queryByText("Пояснения к таблице")).toBeNull();
  });
});
