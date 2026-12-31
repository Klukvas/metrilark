// @vitest-environment jsdom
import { cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { ReportMeta } from "@/components/reports/report-meta";
import type { Report } from "@/lib/reports/types";
import { formatDateTime, formatShortDateTime } from "@/lib/time/format";

import { overview } from "../../fixtures/dto/overview";

afterEach(cleanup);

const base = overview.cases[0]?.response;
if (!base) throw new Error("Missing overview fixture");

const lines = (report: Report) => [...render(<ReportMeta report={report} />).container.querySelectorAll("p")].map((line) => line.textContent);

describe("ReportMeta", () => {
  it("is one line: zone, closed or not, and how far the data is processed; no range, no first day", () => {
    const processed = "2026-11-11T09:59:00Z";
    const report: Report = { ...base, data_gaps: [], freshness: { ...base.freshness, is_complete: true, processed_until: processed } };
    const line = render(<ReportMeta report={report} />).container.querySelector("p");
    // A phone shows the date without the year, sm and up the whole one; one of the two is hidden at any width.
    const phone = line?.querySelector(".sm\\:hidden");
    const wide = line?.querySelector(".max-sm\\:hidden");
    expect(phone?.textContent).toBe(formatShortDateTime(processed, base.period.timezone));
    expect(phone?.textContent).not.toContain("2026");
    expect(wide?.textContent).toBe(formatDateTime(processed, base.period.timezone));
    expect(line?.textContent).toBe(`${base.period.timezone} · Период закрыт · данные до ${phone?.textContent ?? ""}${wide?.textContent ?? ""}`);
  });

  it("says when the period is still open, and «Нет данных» without a watermark", () => {
    const report: Report = { ...base, data_gaps: [], freshness: { ...base.freshness, is_complete: false, processed_until: "" } };
    expect(lines(report)).toEqual([`${base.period.timezone} · Период ещё не закрыт · данные до Нет данных`]);
  });

  it("keeps the gap warnings as separate lines", () => {
    const gap = { from: "2026-11-02", to: "2026-11-03", in_comparison: false };
    const previous = { ...gap, in_comparison: true };
    const report = { ...base, data_gaps: [gap, previous] } as Report;
    const text = lines(report);
    expect(text).toHaveLength(3);
    expect(text[1]).toBe("Часть данных недоступна. Значения посчитаны по доступной части периода.");
    expect(text[2]).toBe("Данные прошлого периода недоступны частично.");
  });
});
