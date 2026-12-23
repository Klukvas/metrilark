import { secondaryButtonClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import type { Schemas } from "@/lib/reports/types";

/**
 * What a full breakdown screen shows around its rows (the detailed reports of
 * 4-01 and the events screen of 4-02): 100 rows first, «Показать все» asks for
 * 1000 (D17), and a search that matched nothing offers to clear it.
 */

export const DETAIL_LIMIT = 100;
export const DETAIL_LIMIT_ALL = 1000;

export function RowLimit({ breakdown, onShowAll }: { readonly breakdown: Schemas["BreakdownResult"]; readonly onShowAll: () => void }) {
  if (!breakdown.truncated) return null;
  if (breakdown.limit < DETAIL_LIMIT_ALL) return <button type="button" className={`${secondaryButtonClass} self-start`} onClick={onShowAll}>Показать все</button>;
  return <p className="text-xs text-text-secondary">Показаны первые {DETAIL_LIMIT_ALL} значений.</p>;
}

export function NothingFound({ search, onClear }: { readonly search: string; readonly onClear: () => void }) {
  return <div className="flex flex-col gap-2 text-sm">
    <p className="font-semibold">Ничего не найдено</p>
    <p className="text-text-secondary">Нет значений, в которых есть «<DataText value={search} />».</p>
    <button type="button" className={`${secondaryButtonClass} self-start`} onClick={onClear}>Очистить поиск</button>
  </div>;
}
