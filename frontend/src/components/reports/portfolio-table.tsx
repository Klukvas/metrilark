"use client";

import { useId, useState } from "react";

import { DataText } from "@/components/data/data-text";
import { MetricChange, MetricValue } from "@/components/reports/metric";
import { timestamp } from "@/components/reports/report-meta";
import { PORTFOLIO_DATES_CAPTION, PORTFOLIO_INCOMPLETE_TEXT, dayStateText, type PortfolioModel, type PortfolioProjectRow } from "@/lib/reports/portfolio";
import { PORTFOLIO_SORTS, PORTFOLIO_SORT_LABELS, isPortfolioSort, portfolioRows, sortDirection, type PortfolioSort } from "@/lib/reports/portfolio-order";
import type { Metric, Portfolio } from "@/lib/reports/types";
import { formatDayRange } from "@/lib/time/format";

/**
 * The portfolio table (card 4-02, plan «Портфель и события»): domain,
 * collection, the last accepted event, freshness, visitor-days, pageviews,
 * events, the change of pageviews and the primary goal of every project, for
 * one pair of dates read on each project's own clock. A project whose day has
 * not started shows that instead of zeros. «Обработка задержана» and «Нет
 * недавних событий» are different states; visitor-days are a sum, not people.
 */

type Collection = Portfolio["projects"][number]["collection"];

const STATUS: Readonly<Record<Collection["status"], { readonly text: string; readonly tone: string }>> = {
  receiving: { text: "Данные поступают", tone: "text-positive" },
  processing_delayed: { text: "Обработка задержана", tone: "text-warning" },
  no_recent_events: { text: "Нет недавних событий", tone: "text-warning" },
  never_received: { text: "Событий ещё не было", tone: "text-text-secondary" },
  check_unavailable: { text: "Проверка сейчас недоступна", tone: "text-text-secondary" },
};
const GAP_TEXT = "Часть данных недоступна";
const COUNTERS = [["visitors", "Посетители по дням"], ["pageviews", "Просмотры"], ["events", "События"]] as const satisfies readonly (readonly [Metric["key"], string])[];
const CHANGE_LABEL = "Изменение просмотров";
const GOAL_LABEL = "Основная цель";
/** The column each order sorts, for `aria-sort`. */
const SORTED_COLUMN: Readonly<Record<PortfolioSort, string>> = {
  name: "Проект", pageviews: "Просмотры", events: "События", change: CHANGE_LABEL, last_event: "Последнее событие",
};

const metricOf = (metrics: readonly Metric[] | null | undefined, key: Metric["key"]) => metrics?.find((metric) => metric.key === key);
const integer = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 0 });

function GoalCell({ metric, hasGoal, compare }: { readonly metric: Metric | undefined; readonly hasGoal: boolean; readonly compare: boolean }) {
  if (!hasGoal) return <span className="text-text-secondary">Не задана</span>;
  return <div className="flex flex-col gap-1">
    <MetricValue metric={metric} compare={compare} />
    {metric?.numerator === undefined || metric.denominator === undefined ? null
      : <span className="tabular text-xs text-text-secondary">{integer.format(metric.numerator)} из {integer.format(metric.denominator)} посетителей по дням</span>}
  </div>;
}

function ProjectRow({ row, compare, href, columns }: { readonly row: PortfolioProjectRow; readonly compare: boolean; readonly href: string; readonly columns: number }) {
  const { project } = row;
  const status = STATUS[project.collection.status];
  return <tr>
    <th scope="row" className="project-name">
      <a href={href} className="font-semibold underline-offset-4 hover:underline"><DataText value={project.name} /></a>
      <span className="mt-1 block text-xs font-normal text-text-secondary">{project.domain === null ? "Домен не указан" : <DataText value={project.domain} />}</span>
      <span className="mt-1 block text-xs font-normal text-text-secondary">{project.timezone}</span>
      {row.dayState === "in_progress" ? <span className="mt-1 block text-xs font-normal text-text-secondary">{dayStateText(row.dayState)}</span> : null}
    </th>
    <td data-label="Сбор данных"><span className={status.tone}>{status.text}</span>{project.data_gaps.length > 0 ? <span className="mt-1 block text-xs text-warning">{GAP_TEXT}</span> : null}</td>
    <td data-label="Последнее событие" className="tabular text-xs">{project.collection.last_accepted_at === null ? "Событий ещё не было" : timestamp(project.collection.last_accepted_at, project.timezone)}</td>
    <td data-label="Обработано до" className="tabular text-xs">{timestamp(project.collection.processed_until, project.timezone)}</td>
    {row.metrics === null
      ? <td data-label="Показатели" colSpan={columns} className="[grid-column:1/-1] text-text-secondary">{dayStateText(row.dayState)}</td>
      : <>
        {COUNTERS.map(([key, label]) => <td key={key} data-label={label}><MetricValue metric={metricOf(row.metrics, key)} compare={false} /></td>)}
        {compare ? <td data-label={CHANGE_LABEL}><MetricChange metric={metricOf(row.metrics, "pageviews")} /></td> : null}
        <td data-label={GOAL_LABEL}><GoalCell metric={metricOf(row.metrics, "conversion_rate")} hasGoal={project.primary_goal_id !== null && project.primary_goal_id !== undefined} compare={compare} /></td>
      </>}
  </tr>;
}

/**
 * The total is the API's, over every project of the period; a search narrows
 * the rows only, so while it is on the label says the total is not theirs.
 */
function TotalsRow({ model, compare, isSearching }: { readonly model: PortfolioModel; readonly compare: boolean; readonly isSearching: boolean }) {
  const totals = model.totals.metrics;
  const conversion = metricOf(totals, "conversion_rate");
  return <tr>
    <th scope="row" className="project-name">{isSearching ? "Итого по всем проектам" : "Итого по проектам"}
      <span className="block text-xs font-normal text-text-secondary">{PORTFOLIO_DATES_CAPTION}</span>
      <span className="block text-xs font-normal text-text-secondary">Сумма посетителей по дням по проектам — не уникальные люди</span>
      {model.isIncomplete ? <span className="block text-xs font-normal text-warning">{PORTFOLIO_INCOMPLETE_TEXT}</span> : null}
      {model.rows.some(({ project }) => project.data_gaps.length > 0) ? <span className="block text-xs font-normal text-warning">{GAP_TEXT}</span> : null}
    </th>
    {/* Collection, last event and freshness belong to projects; the cards of a narrow screen skip them. */}
    <td aria-hidden="true" className="max-[1100px]:hidden" /><td aria-hidden="true" className="max-[1100px]:hidden" /><td aria-hidden="true" className="max-[1100px]:hidden" />
    {COUNTERS.map(([key, label]) => <td key={key} data-label={label}><MetricValue metric={metricOf(totals, key)} compare={false} /></td>)}
    {compare ? <td data-label={CHANGE_LABEL}><MetricChange metric={metricOf(totals, "pageviews")} /></td> : null}
    <td data-label={GOAL_LABEL}><GoalCell metric={conversion} hasGoal={conversion !== undefined} compare={compare} /></td>
  </tr>;
}

export interface PortfolioTableProps {
  readonly model: PortfolioModel;
  readonly compare: boolean;
  readonly hrefFor: (projectId: string) => string;
}

export function PortfolioTable({ model, compare, hrefFor }: PortfolioTableProps) {
  const searchId = useId();
  const sortId = useId();
  const [search, setSearch] = useState("");
  const [chosenSort, setSort] = useState<PortfolioSort>("name");
  // Without a comparison there is no change to order by.
  const sort = !compare && chosenSort === "change" ? "name" : chosenSort;
  const rows = portfolioRows(model.rows, search, sort);
  const headers = ["Проект", "Сбор данных", "Последнее событие", "Обработано до", ...COUNTERS.map(([, label]) => label), ...(compare ? [CHANGE_LABEL] : []), GOAL_LABEL];
  // The metric columns a project whose day has not started spans with one explanation.
  const metricColumns = headers.length - 4;
  return <div className="flex min-w-0 flex-col gap-4">
    <div className="flex flex-wrap items-end gap-3">
      <label htmlFor={searchId} className="flex w-full min-w-0 flex-col gap-1 text-xs text-text-secondary sm:w-auto sm:flex-1">Поиск проекта
        <input id={searchId} type="search" value={search} onChange={(event) => setSearch(event.target.value)} placeholder="Название или домен" className="min-h-11 min-w-0 rounded-control border border-control-border bg-surface px-3 text-sm text-text-primary" />
      </label>
      <label htmlFor={sortId} className="flex w-full min-w-0 flex-col gap-1 text-xs text-text-secondary sm:w-auto">Порядок
        <select id={sortId} value={sort} onChange={(event) => { if (isPortfolioSort(event.target.value)) setSort(event.target.value); }} className="min-h-11 w-full min-w-0 rounded-control border border-control-border bg-surface px-3 text-sm text-text-primary">
          {PORTFOLIO_SORTS.filter((option) => compare || option !== "change").map((option) => <option key={option} value={option}>{PORTFOLIO_SORT_LABELS[option]}</option>)}
        </select>
      </label>
    </div>
    <p role="status" className="text-xs text-text-secondary">Показано проектов: {rows.length}</p>
    {rows.length === 0 ? <p className="report-panel">Ничего не найдено. Измените название или очистите поиск.</p> : <table className="portfolio-table tabular w-full text-sm">
      <caption className="pb-3 text-left text-xs text-text-secondary">Проекты за {formatDayRange(model.range.from, model.range.to)}. Посетители по дням — оценка, а не уникальные люди.</caption>
      <thead><tr>{headers.map((label) => <th key={label} scope="col" aria-sort={SORTED_COLUMN[sort] === label ? sortDirection(sort) : undefined}>{label}</th>)}</tr></thead>
      <tbody>{rows.map((row) => <ProjectRow key={row.project.project_id} row={row} compare={compare} href={hrefFor(row.project.project_id)} columns={metricColumns} />)}</tbody>
      <tfoot><TotalsRow model={model} compare={compare} isSearching={search.trim() !== ""} /></tfoot>
    </table>}
  </div>;
}
