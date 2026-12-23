import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { MetricValue, valueLabel } from "@/components/reports/metric";
import { ReportMeta } from "@/components/reports/report-meta";
import { MetricChart } from "@/components/reports/metric-chart";
import { overview } from "../../fixtures/dto/overview";
import { timeseriesZero } from "../../fixtures/dto/timeseries-reference";

it("labels a comparison-only gap without calling current values partial", () => {
  const report = overview.cases[0]?.response;
  if (!report) throw new Error("Missing fixture");
  const html = renderToStaticMarkup(<ReportMeta report={report} />);
  expect(html).toContain("Данные прошлого периода недоступны");
  expect(html).not.toContain("Значения посчитаны по доступной части периода");
});
it("keeps the available-part warning for a current-period gap", () => {
  const report = overview.cases[0]?.response;
  if (!report) throw new Error("Missing fixture");
  const current = { ...report, data_gaps: report.data_gaps.map((gap) => ({ ...gap, in_comparison: false })) };
  expect(renderToStaticMarkup(<ReportMeta report={current} />)).toContain("Значения посчитаны по доступной части периода");
});
it("zero chart axis labels are distinct integers", () => {
  const html = renderToStaticMarkup(<MetricChart report={timeseriesZero} interval="day" isHourAvailable onIntervalChange={() => undefined} />);
  const labels = [...html.matchAll(/class="chart-axis" style="[^"]*">(\d+)</g)].map((match) => match[1]);
  expect(labels.length).toBeGreaterThan(1);
  expect(new Set(labels).size).toBe(labels.length);
});
it("uses contract precision for fractions and changes while retaining exact accessible values", () => {
  expect(valueLabel(0.0205, "fraction")).toBe("2,1 %");
  expect(valueLabel(0.4101, "fraction")).toBe("41,0 %");
  expect(valueLabel(1.7315, "ratio")).toBe("1,73");
  expect(valueLabel(7410)).toBe("7 410");
  const relative = renderToStaticMarkup(<MetricValue metric={{ key: "pageviews", unit: "count", value: 7410, estimate: false, suppressed: false, change_kind: "relative", previous: 7020, change: 0.0556 }} />);
  expect(relative).toContain("+6 %");
  expect(relative).toContain("+5,56 %");
  const absolute = renderToStaticMarkup(<MetricValue metric={{ key: "conversion_rate", unit: "fraction", value: 0.0205, estimate: true, suppressed: false, change_kind: "absolute", previous: 0.0173, change: 0.0032 }} />);
  expect(absolute).toContain("+0,3 п.п.");
  expect(absolute).toContain("2,05 %");
});
