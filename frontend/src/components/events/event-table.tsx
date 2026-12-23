import type { ReactNode } from "react";

import { secondaryButtonClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { BreakdownTable, type BreakdownColumn, type BreakdownTableRow } from "@/components/reports/breakdown-table";
import type { components } from "@/lib/api/schema.gen";
import { eventSourceOf, relatedGoalsOf, type EventSource, type SourceClass } from "@/lib/events/event-catalog";

/**
 * The events of a period (4-02 S5): the shared `BreakdownTable` by `name` with
 * two columns of its own — the name's source from the registry and the goals
 * that count it. A click on a name adds `name:is:<name>`. Names and goal names
 * are data: text through `DataText`, never markup or links.
 */

type Schemas = components["schemas"];

/** The part of a `useQuery` result the table reads. */
export interface ListQuery<T> {
  readonly data: T | undefined;
  readonly isError: boolean;
  readonly isFetching: boolean;
  readonly refetch: () => Promise<unknown>;
}

export interface EventTableProps {
  readonly breakdown: Schemas["BreakdownResult"];
  readonly compare: boolean;
  readonly onFilter: (expression: string) => void;
  readonly names: ListQuery<Schemas["EventNameList"]>;
  readonly goals: ListQuery<Schemas["GoalList"]>;
}

export const SOURCE_LABELS: Readonly<Record<SourceClass, string>> = { public_browser: "Браузер", trusted_server: "Сервер" };
export const NOT_IN_REGISTRY = "нет в реестре";

/**
 * A dash for the eye and words for a screen reader. The words are positioned
 * inside the cell, so the table's horizontal scroll keeps them and the page
 * does not grow wider on a phone.
 */
function Missing({ label }: { readonly label: string }) {
  return <span className="relative"><span aria-hidden="true">—</span><span className="sr-only">{label}</span></span>;
}

const unknownLabel = (query: ListQuery<unknown>): string => (query.isError ? "Нет данных" : "Загрузка");

function sourceCell(source: EventSource, names: ListQuery<unknown>): ReactNode {
  switch (source.kind) {
    case "pageview":
      return "Просмотр страницы";
    case "registered":
      return SOURCE_LABELS[source.sourceClass];
    case "unregistered":
      return <Missing label="Источник не указан" />;
    case "unknown":
      return <Missing label={unknownLabel(names)} />;
  }
}

function goalsCell(name: string, goals: EventTableProps["goals"]): ReactNode {
  const related = relatedGoalsOf(name, goals.data?.items);
  if (related === undefined) return <Missing label={unknownLabel(goals)} />;
  if (related.length === 0) return <Missing label="Целей нет" />;
  return <ul className="flex flex-col gap-1">{related.map((goal) => <li key={goal.id}><DataText value={goal.name} className="[overflow-wrap:anywhere]" /></li>)}</ul>;
}

const NOT_ONE_NAME = <Missing label="Не одно имя" />;

function Unavailable({ text, retryLabel, query }: { readonly text: string; readonly retryLabel: string; readonly query: ListQuery<unknown> }) {
  if (!query.isError) return null;
  return <div className="flex flex-wrap items-center gap-3 text-sm">
    <p>{text}</p>
    <button type="button" className={secondaryButtonClass} disabled={query.isFetching} onClick={() => void query.refetch()}>{retryLabel}</button>
  </div>;
}

export function EventTable({ breakdown, compare, onFilter, names, goals }: EventTableProps) {
  const sourceOf = (row: BreakdownTableRow): EventSource | null => (row.kind === "value" ? eventSourceOf(row.value, names.data?.items) : null);
  const columns: readonly BreakdownColumn[] = [
    { key: "source", header: "Источник", cell: (row) => { const source = sourceOf(row); return source === null ? NOT_ONE_NAME : sourceCell(source, names); } },
    { key: "goals", header: "Связанные цели", cell: (row) => (row.kind === "value" ? goalsCell(row.value, goals) : NOT_ONE_NAME) },
  ];
  const note = (row: BreakdownTableRow) => (sourceOf(row)?.kind === "unregistered" ? NOT_IN_REGISTRY : null);
  return <div className="flex min-w-0 flex-col gap-3">
    <p className="text-xs text-text-secondary">Источник — преобладающий за 7 дней в обеих средах, по реестру имён. У имени, которого нет в реестре, источник не указан.</p>
    <Unavailable text="Источник событий сейчас недоступен." retryLabel="Повторить загрузку источников" query={names} />
    <Unavailable text="Связанные цели сейчас недоступны." retryLabel="Повторить загрузку целей" query={goals} />
    <BreakdownTable breakdown={breakdown} compare={compare} onFilter={onFilter} extraColumns={columns} valueLabel={note} />
  </div>;
}
