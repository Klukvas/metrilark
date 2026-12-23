import type { Metric, Portfolio } from "@/lib/reports/types";
import { portfolio } from "./portfolio";

/**
 * `getPortfolioReport` of an organization with nine projects (QA 4-02): the
 * four of `portfolio-four-projects-compare` and five more made from them at a
 * whole multiple, so each rate and change stays the template's. The total is
 * summed again as the API sums it: counters over every project, the
 * conversion rate as Σ numerators / Σ denominators of the projects with a
 * primary goal.
 */

type Project = Portfolio["projects"][number];

const base = portfolio.cases[0]?.response;
if (base === undefined) throw new Error("The shared portfolio fixture is missing");
const [blog, shop, docs, landing] = base.projects;
if (blog === undefined || shop === undefined || docs === undefined || landing === undefined) throw new Error("The shared portfolio fixture lost a project");

const COUNTERS: ReadonlySet<Metric["key"]> = new Set(["visitors", "pageviews", "events", "server_events"]);
const round4 = (value: number): number => Math.round(value * 10_000) / 10_000;
const times = (value: number | null | undefined, factor: number): number | null => (value === null || value === undefined ? null : value * factor);

function scaledMetric(metric: Metric, factor: number): Metric {
  if (COUNTERS.has(metric.key)) {
    return { ...metric, value: times(metric.value, factor), ...(metric.previous === undefined ? {} : { previous: times(metric.previous, factor) }) };
  }
  return {
    ...metric,
    ...(metric.numerator === undefined ? {} : { numerator: times(metric.numerator, factor) ?? 0 }),
    ...(metric.denominator === undefined ? {} : { denominator: times(metric.denominator, factor) ?? 0 }),
    ...(metric.previous_numerator === undefined ? {} : { previous_numerator: times(metric.previous_numerator, factor) ?? 0 }),
    ...(metric.previous_denominator === undefined ? {} : { previous_denominator: times(metric.previous_denominator, factor) ?? 0 }),
  };
}

const copyOf = (template: Project, factor: number, suffix: string, name: string, domain: string): Project => ({
  ...template, project_id: `prj_01j3tw4000e0080000000000${suffix}`, name, domain, data_gaps: [],
  metrics: template.metrics.map((metric) => scaledMetric(metric, factor)),
});

const projects: readonly Project[] = [
  blog, shop, docs, landing,
  copyOf(blog, 2, "b1", "Академия", "academy.example.com"),
  copyOf(docs, 3, "b2", "Вакансии", "jobs.example.com"),
  copyOf(landing, 2, "b3", "Журнал", "journal.example.org"),
  copyOf(shop, 2, "b4", "Оптовый магазин", "wholesale.example.com"),
  copyOf(blog, 3, "b5", "Форум", "forum.example.net"),
];

const metricOf = (project: Project, key: Metric["key"]): Metric | undefined => project.metrics.find((metric) => metric.key === key);
const sumOf = (items: readonly Project[], read: (metric: Metric) => number | null | undefined, key: Metric["key"]): number =>
  items.reduce((sum, project) => { const metric = metricOf(project, key); return sum + (metric === undefined ? 0 : read(metric) ?? 0); }, 0);

function total(template: Metric): Metric {
  if (COUNTERS.has(template.key)) {
    const value = sumOf(projects, (metric) => metric.value, template.key);
    const previous = sumOf(projects, (metric) => metric.previous, template.key);
    return { ...template, value, previous, change: previous === 0 ? null : round4((value - previous) / previous) };
  }
  const withGoal = projects.filter((project) => project.primary_goal_id !== null && project.primary_goal_id !== undefined);
  const numerator = sumOf(withGoal, (metric) => metric.numerator, template.key);
  const denominator = sumOf(withGoal, (metric) => metric.denominator, template.key);
  const previousNumerator = sumOf(withGoal, (metric) => metric.previous_numerator, template.key);
  const previousDenominator = sumOf(withGoal, (metric) => metric.previous_denominator, template.key);
  const value = round4(numerator / denominator);
  const previous = round4(previousNumerator / previousDenominator);
  return { ...template, value, numerator, denominator, previous, previous_numerator: previousNumerator, previous_denominator: previousDenominator, change: round4(value - previous) };
}

export const nineProjects: Portfolio = { ...base, projects: [...projects], totals: { metrics: base.totals.metrics.map(total) } };
