import type { PortfolioProjectRow } from "@/lib/reports/portfolio";
import type { Metric } from "@/lib/reports/types";

/**
 * Search and order of the portfolio table (card 4-02): by name or domain; by
 * name, pageviews, events, the change of pageviews or the last accepted event.
 * A project without a value — its day has not started, the value is
 * unavailable, there is no event yet — goes after every project with one, in
 * either direction, so a missing number never ranks as a zero.
 */

export const PORTFOLIO_SORTS = ["name", "pageviews", "events", "change", "last_event"] as const;
export type PortfolioSort = (typeof PORTFOLIO_SORTS)[number];
export type SortDirection = "ascending" | "descending";

export const PORTFOLIO_SORT_LABELS: Readonly<Record<PortfolioSort, string>> = {
  name: "По названию", pageviews: "По просмотрам", events: "По событиям", change: "По изменению просмотров", last_event: "По последнему событию",
};

/** Names read A→Я; numbers and moments read from the largest and the latest. */
export const sortDirection = (sort: PortfolioSort): SortDirection => sort === "name" ? "ascending" : "descending";

export const isPortfolioSort = (value: string): value is PortfolioSort => (PORTFOLIO_SORTS as readonly string[]).includes(value);

const metricOf = (row: PortfolioProjectRow, key: Metric["key"]): Metric | undefined => row.metrics?.find((metric) => metric.key === key);

function sortValue(row: PortfolioProjectRow, sort: Exclude<PortfolioSort, "name">): number | null {
  switch (sort) {
    case "pageviews":
    case "events":
      return metricOf(row, sort)?.value ?? null;
    case "change":
      return metricOf(row, "pageviews")?.change ?? null;
    case "last_event": {
      const moment = row.project.collection.last_accepted_at;
      const parsed = moment === null ? Number.NaN : Date.parse(moment);
      return Number.isNaN(parsed) ? null : parsed;
    }
  }
}

const byName = (left: PortfolioProjectRow, right: PortfolioProjectRow): number => left.project.name.localeCompare(right.project.name, "ru");

function compareRows(sort: PortfolioSort, left: PortfolioProjectRow, right: PortfolioProjectRow): number {
  if (sort === "name") return byName(left, right);
  const leftValue = sortValue(left, sort);
  const rightValue = sortValue(right, sort);
  if (leftValue === null || rightValue === null) {
    if (leftValue === rightValue) return byName(left, right);
    return leftValue === null ? 1 : -1;
  }
  // Equal values keep a stable, readable order.
  return rightValue - leftValue || byName(left, right);
}

const folded = (text: string): string => text.toLocaleLowerCase("ru");

/** Rows whose name or domain contains the query, case-insensitively, in the chosen order. */
export function portfolioRows(rows: readonly PortfolioProjectRow[], query: string, sort: PortfolioSort): readonly PortfolioProjectRow[] {
  const needle = folded(query.trim());
  const found = needle === "" ? rows : rows.filter(({ project }) => folded(project.name).includes(needle) || folded(project.domain ?? "").includes(needle));
  return found.toSorted((left, right) => compareRows(sort, left, right));
}
