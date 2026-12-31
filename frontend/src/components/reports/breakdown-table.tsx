import { useId, type ReactNode } from "react";

import { IdentifierText } from "@/components/data/identifier-text";
import { DimensionValueText } from "@/components/reports/dimension-value-text";
import { hasValueNotes, METRIC_LABELS, MetricValue } from "@/components/reports/metric";
import { SourceIcon } from "@/components/reports/source-icon";
import { dimensionLabel } from "@/lib/reports/dimension-labels";
import { filterExpression } from "@/lib/reports/filter-groups";
import { TIME_ON_PAGE_NOTE } from "@/lib/reports/metric-definitions";
import { DIRECT_SOURCE_LABEL } from "@/lib/reports/source-icons";
import type { Metric, Schemas } from "@/lib/reports/types";

/**
 * A breakdown by one dimension with every metric of its rows (OpenAPI
 * `BreakdownRow`: visitors, visits, pageviews, events, bounce rate; for pages
 * also time on page, with a goal also conversion and goal events), shared by the detailed reports and 4-02.
 * The folded tail is the `other` field, never a row whose value reads
 * `"(other)"`: such a value from ingestion is real data (stage-4-screens.md, S-7;
 * G10). Values are data strings: shown through `DataText`, never as links, and a
 * click on a named value adds the filter `is` (D15).
 */

type BreakdownResult = Schemas["BreakdownResult"];
type BreakdownRow = Schemas["BreakdownRow"];

export const OTHER_ROW_LABEL = "Остальные";
export const NOT_SET_LABEL = "Не указано";
const REFERRER_DIMENSIONS: ReadonlySet<string> = new Set(["referrer_source", "referrer_host"]);

/** What a `null` value means: no referrer is a direct visit, anything else was not set (OpenAPI `BreakdownRow.value`). */
export const nullValueLabel = (dimension: string): string => (REFERRER_DIMENSIONS.has(dimension) ? DIRECT_SOURCE_LABEL : NOT_SET_LABEL);

/** One row of the table: a named value, a value that was not set, or the folded tail `other`. */
export type BreakdownTableRow =
  | { readonly kind: "value"; readonly key: string; readonly value: string; readonly metrics: readonly Metric[] }
  | { readonly kind: "not_set"; readonly key: string; readonly metrics: readonly Metric[] }
  | { readonly kind: "other"; readonly key: string; readonly metrics: readonly Metric[] };

type TableRow = BreakdownTableRow;

/**
 * A column a screen adds after the metrics, e.g. the source of an event. A cell
 * that shows a string from the API renders it through `DataText`.
 */
export interface BreakdownColumn {
  readonly key: string;
  readonly header: string;
  readonly cell: (row: BreakdownTableRow) => ReactNode;
}

function tableRows(breakdown: BreakdownResult): readonly TableRow[] {
  const named = breakdown.rows.map((row: BreakdownRow): TableRow => (row.value === null
    ? { kind: "not_set", key: "not_set", metrics: row.metrics }
    : { kind: "value", key: `value:${row.value}`, value: row.value, metrics: row.metrics }));
  return breakdown.other === null ? named : [...named, { kind: "other", key: "other", metrics: breakdown.other.metrics }];
}

export interface BreakdownTableProps {
  readonly breakdown: BreakdownResult;
  /** Show the change against the previous period under each value. */
  readonly compare: boolean;
  /** Adds `<dimension>:is:<value>`; without it values are plain text (a dimension that cannot be filtered by). */
  readonly onFilter?: (expression: string) => void;
  /** One metric column for a report card: pageviews of event dimensions, visitors of visit ones. */
  readonly compact?: boolean;
  /** Columns after the metrics, in this order (4-02: the events screen). */
  readonly extraColumns?: readonly BreakdownColumn[];
  /**
   * A note under the value, outside its filter button (e.g. «нет в реестре»):
   * the button's name and the filter stay the value alone. Null — no note.
   */
  readonly valueLabel?: (row: BreakdownTableRow) => ReactNode;
}

function ValueCell({ row, dimension, onFilter, hintId }: {
  readonly row: TableRow; readonly dimension: string; readonly onFilter: BreakdownTableProps["onFilter"]; readonly hintId: string;
}) {
  const isSource = dimension === "referrer_source";
  const icon = isSource && row.kind !== "other" ? <SourceIcon source={row.kind === "value" ? row.value : null} decorative /> : null;
  if (row.kind === "other") return <span className="text-text-secondary">{OTHER_ROW_LABEL}</span>;
  if (row.kind === "not_set") return <span className="inline-flex items-center gap-2 text-text-secondary">{icon}{nullValueLabel(dimension)}</span>;
  // An event name wraps only between its words; other values may wrap anywhere.
  const text = dimension === "name" ? <IdentifierText value={row.value} /> : <DimensionValueText dimension={dimension} value={row.value} className="[overflow-wrap:anywhere]" />;
  if (onFilter === undefined) return <span className="inline-flex min-w-0 items-center gap-2">{icon}{text}</span>;
  // The name is the value alone; what a click does is the table's hint.
  return <button type="button" aria-describedby={hintId} onClick={() => onFilter(filterExpression(dimension, "is", row.value))}
    className="inline-flex min-h-11 min-w-0 items-center gap-2 text-left underline-offset-4 hover:underline">
    {icon}{text}
  </button>;
}

/** A named value with a filter is a 44 px button whose text line sits in its middle. */
const isButtonRow = (row: TableRow, onFilter: BreakdownTableProps["onFilter"]): boolean => onFilter !== undefined && row.kind === "value";
/**
 * A row with a line under its number stays top-aligned, so the number sits on the
 * button's text line: py-2 plus (44 px button − 20 px line) / 2 = 20 px above it.
 * A row without such a line is centred instead.
 */
const NUMBER_BESIDE_BUTTON = "pb-2 pt-5";

/** The daily-tail caveat stays in sight: it says some numbers may be too low. */
function TailCaveat({ breakdown }: { readonly breakdown: BreakdownResult }) {
  if (!breakdown.daily_tail_folded) return null;
  return <p className="text-xs text-text-secondary">В отдельные дни редкие значения объединялись в «{OTHER_ROW_LABEL}»: числа строк за эти дни могут быть занижены.</p>;
}

/**
 * The rest of the notes sit in one closed «Пояснения к таблице» (D15): less grey
 * text above a table on the phone. The time-on-page note keeps its id, so it
 * still describes its column header while the disclosure is closed.
 */
function Explanations({ breakdown, timeNoteId }: { readonly breakdown: BreakdownResult; readonly timeNoteId: string | null }) {
  if (!breakdown.truncated && timeNoteId === null) return null;
  return <details className="text-xs text-text-secondary">
    <summary className="inline-flex min-h-11 cursor-pointer items-center underline underline-offset-4 hover:text-text-primary">Пояснения к таблице</summary>
    <div className="flex flex-col gap-1 pb-1">
      {breakdown.truncated ? <p>Показаны значения с наибольшим числом событий, остальные объединены в строку «{OTHER_ROW_LABEL}».</p> : null}
      {timeNoteId === null ? null : <p id={timeNoteId}>{TIME_ON_PAGE_NOTE}</p>}
    </div>
  </details>;
}

/** The one column of a compact table; any metric the rows carry when that one is missing. */
function compactMetricKeys(breakdown: BreakdownResult, keys: readonly Metric["key"][]): readonly Metric["key"][] {
  const preferred: Metric["key"] = breakdown.scope === "event" ? "pageviews" : "visitors";
  const key = keys.includes(preferred) ? preferred : keys[0];
  return key === undefined ? [] : [key];
}

function ValueNote({ row, valueLabel }: { readonly row: TableRow; readonly valueLabel: BreakdownTableProps["valueLabel"] }) {
  const note = valueLabel?.(row) ?? null;
  return note === null ? null : <span className="block text-xs text-text-secondary">{note}</span>;
}

export function BreakdownTable({ breakdown, compare, onFilter, compact = false, extraColumns = [], valueLabel }: BreakdownTableProps) {
  const rows = tableRows(breakdown);
  // Every row and `other` carry the same metrics in the same order (OpenAPI `BreakdownRow`).
  const allKeys = (rows[0]?.metrics ?? []).map((metric) => metric.key);
  const metricKeys = compact ? compactMetricKeys(breakdown, allKeys) : allKeys;
  const label = dimensionLabel(breakdown.dimension);
  const hintId = useId();
  const timeNoteId = useId();
  return <div className="flex min-w-0 flex-col gap-3">
    {onFilter === undefined ? null : <p id={hintId} className="text-xs text-text-secondary">Нажмите на значение, чтобы отфильтровать по нему отчёт.</p>}
    <TailCaveat breakdown={breakdown} />
    <Explanations breakdown={breakdown} timeNoteId={metricKeys.includes("time_on_page") ? timeNoteId : null} />
    <div role="region" aria-label={`Таблица: ${label}`} tabIndex={0} className="max-w-full overflow-x-auto">
      <table className="tabular w-full text-sm">
        <caption className="sr-only">{label}</caption>
        <thead><tr className="text-left text-xs text-text-secondary">
          <th scope="col" className="py-2 pr-4">{label}</th>
          {metricKeys.map((key) => <th key={key} scope="col" aria-describedby={key === "time_on_page" ? timeNoteId : undefined} className="py-2 pl-4 text-right">{METRIC_LABELS[key]}</th>)}
          {extraColumns.map((column) => <th key={column.key} scope="col" className="py-2 pl-4 text-left">{column.header}</th>)}
        </tr></thead>
        <tbody>{rows.map((row) => {
          const metrics = metricKeys.map((key) => ({ key, metric: row.metrics.find((metric) => metric.key === key) }));
          const hasNotes = metrics.some(({ metric }) => hasValueNotes(metric, compare));
          const cellPadding = hasNotes && isButtonRow(row, onFilter) ? NUMBER_BESIDE_BUTTON : "py-2";
          return <tr key={row.key} className={`border-t border-border ${hasNotes ? "align-top" : "align-middle"}`}>
            <th scope="row" className="max-w-80 py-2 pr-4 text-left font-normal"><ValueCell row={row} dimension={breakdown.dimension} onFilter={onFilter} hintId={hintId} /><ValueNote row={row} valueLabel={valueLabel} /></th>
            {metrics.map(({ key, metric }) => <td key={key} className={`pl-4 text-right ${cellPadding}`}><MetricValue metric={metric} compare={compare} /></td>)}
            {extraColumns.map((column) => <td key={column.key} className={`pl-4 text-left ${cellPadding}`}>{column.cell(row)}</td>)}
          </tr>;
        })}</tbody>
      </table>
    </div>
  </div>;
}
