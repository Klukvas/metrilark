import type { components } from "@/lib/api/schema.gen";
import type { Metric } from "@/lib/reports/types";
import type { MetricKey } from "@/lib/url/report-state";

/**
 * What each metric counts, in plain words (metrics.md «Метрики», `metrics_v = 1`).
 * Shown next to the KPI and the chart; the formulas themselves live in the
 * contract, not here.
 */

export type SeriesUnit = components["schemas"]["TimeseriesResult"]["unit"];

export const METRIC_DEFINITIONS: Readonly<Record<MetricKey, string>> = {
  visitors: "Посетители, посчитанные по дням: сумма уникальных посетителей за каждый день периода. Это оценка, а не число людей: человек, заходивший три дня, учтён три раза; NAT и VPN объединяют людей, смена IP разделяет одного.",
  visits: "Визиты, день которых входит в период. Визит заканчивается после 30 минут без действий и на границе дня.",
  pageviews: "Просмотры страниц в браузере за период, в том числе без идентификатора посетителя.",
  events: "Браузерные события за период, кроме просмотров страниц.",
  server_events: "События, отправленные с сервера. С браузерными не складываются.",
  views_per_visit: "Просмотры внутри визитов, делённые на число визитов. Просмотры без посетителя не входят.",
  bounce_rate: "Доля визитов из одного события, если это просмотр страницы. Визит из одного другого события — не отказ.",
  visit_duration: "Среднее время от первого до последнего действия визита. Время на последней странице не учитывается, визит из одного события длится 0 с.",
  conversion_rate: "Доля посетителей (по дням), у которых было хотя бы одно событие цели. Считается только для браузерной цели.",
  goal_events: "Все события цели за период, включая повторы одного посетителя.",
};

/** A metric the overview and the chart have: `time_on_page` lives in the pages breakdown alone (OpenAPI `ReportMetric`). */
export type OverviewMetric = Metric & { readonly key: MetricKey };
export const isOverviewMetric = (metric: Metric): metric is OverviewMetric => Object.hasOwn(METRIC_DEFINITIONS, metric.key);

/** «Посетители — оценка, не люди»: explains the «≈» of the KPI cards. */
export const ESTIMATE_NOTE = "≈ — приблизительное значение: считается по обезличенному идентификатору, а не по людям.";

/** Under the pages table: what «Время на странице» counts and why it can be missing (metrics.md `time_on_page`, ADR-0011). */
export const TIME_ON_PAGE_NOTE = "«Время на странице» — оценка: считается, пока вкладка видна на экране. Появляется только на сайтах с обновлённым скриптом счётчика.";

/** Hourly visitors are unique within the hour and do not add up to a day (metrics.md, «Временные ряды»). */
export const HOURLY_VISITORS_DEFINITION = "Уникальные посетители внутри часа. Часы не складываются в сумму дня: значение за день — в показателях выше.";

/** ADR-0002 §4, D18: usage and reports count days differently, and the sums can differ at a month boundary. */
export const USAGE_MONTH_NOTE = "Потребление считается по месяцам UTC, отчёт — по дням часового пояса проекта; на границе месяца числа могут не совпасть.";

export const LEGACY_DAYS_NOTE = "по прежним определениям";

export const definitionsVersionLabel = (metricsVersion: number): string => `Определения метрик v${metricsVersion}`;

export const SERIES_UNIT_LABELS: Readonly<Record<SeriesUnit, string>> = {
  visitor_days: "посетители по дням: сумма уникальных посетителей за каждый день",
  visitors: "уникальные за час, не складываются",
  count: "штуки",
  fraction: "доля, %",
  ratio: "в среднем на визит",
  seconds: "минуты и секунды",
};
