import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, expect, it, vi } from "vitest";
import { MetricValue, valueLabel } from "@/components/reports/metric";
import { chartSegments } from "@/lib/reports/chart-geometry";
import { portfolioModel } from "@/lib/reports/portfolio";
import { mockPortfolio } from "./support/mock-portfolio";
import { overviewZero, overviewIncomplete } from "../../fixtures/dto/overview-reference";
import { diagnostics } from "../../fixtures/dto/diagnostics";
import { StatusView } from "@/components/integration/connection-status";

const RUNNING = { stopped: false, restart: () => undefined };

it("preserves zero and labels unavailable values", () => {
  expect(valueLabel(0)).toBe("0");
  expect(valueLabel(null, "count", "data_unavailable")).toBe("Данные недоступны");
});
it("breaks a chart at missing data while plotting a real zero", () => {
  const points = [12, null, 0, 8].map((value, index) => ({ start: `${index}`, end: `${index+1}`, value, incomplete: false }));
  const paths = chartSegments(points, "value", 12);
  expect(paths).toHaveLength(2);
  expect(paths[1]).toContain("228.00");
});
it("does not label an incomplete baseline as a zero baseline", () => {
  const zero = renderToStaticMarkup(<MetricValue metric={overviewZero.data.metrics?.[0]} />);
  const incomplete = renderToStaticMarkup(<MetricValue metric={overviewIncomplete.data.metrics?.[0]} />);
  expect(zero).toContain("Нет базы для сравнения");
  expect(incomplete).toContain("Неполная база для сравнения");
});
afterEach(() => { vi.useRealTimers(); });
it("one pair of dates across midnight: Tokyo's day is under way, Los Angeles' and UTC's have not started, the total leaves them out", async () => {
  // The browser in Kyiv says «Сегодня» = 2026-11-12 (R12).
  vi.useFakeTimers({ now: Date.parse("2026-11-11T23:30:00Z"), toFake: ["Date"] });
  const today = await mockPortfolio({ from: "2026-11-12", to: "2026-11-12" });
  const model = portfolioModel(today, null, new Date(today.generated_at));
  expect(model.rows.map((row) => [row.project.timezone, row.dayState, row.metrics === null])).toEqual([
    ["Europe/Kyiv", "in_progress", false],
    ["America/Los_Angeles", "not_started", true],
    ["Asia/Tokyo", "in_progress", false],
    ["Etc/UTC", "not_started", true],
  ]);
  // Blog 7 410 + docs 1 530: the projects whose day has not started add nothing.
  expect(model.totals.metrics.find((metric) => metric.key === "pageviews")?.value).toBe(8940);
  expect(model.isIncomplete).toBe(true);
  const common = portfolioModel(await mockPortfolio({ from: "2026-11-01", to: "2026-11-07" }), null, new Date());
  expect(common.rows.every((row) => row.dayState === "closed")).toBe(true);
  expect(common.totals.metrics.find((metric) => metric.key === "pageviews")?.value).toBe(49410);
});
it("renders seven statuses; the active checks are left to the check block", () => {
  expect(new Set(diagnostics.cases.map((item) => item.response.status)).size).toBe(7);
  const accepted = diagnostics.cases.find((item) => item.response.status === "accepted");
  if (!accepted) throw new Error("Missing fixture");
  const html = renderToStaticMarkup(<StatusView data={accepted.response} polling={RUNNING} timezone="Europe/Kyiv" />);
  expect(html).toContain("События принимаются");
  expect(html).not.toContain("ждём событие");
  const unavailable = diagnostics.cases.find((item) => item.response.status === "check_unavailable");
  if (!unavailable) throw new Error("Missing fixture");
  const missingHtml = renderToStaticMarkup(<StatusView data={unavailable.response} polling={RUNNING} timezone="Europe/Kyiv" />);
  expect(missingHtml).toContain("Проверка сейчас недоступна");
  expect(missingHtml).not.toContain("Отклонений нет");
});
