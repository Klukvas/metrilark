"use client";

import { useEffect, useId, useRef, useState } from "react";

import { secondaryButtonClass } from "@/components/controls";
import { visibleDataString } from "@/components/data/data-text";
import { DimensionValueText } from "@/components/reports/dimension-value-text";
import { FilterEditor, type DimensionsQuery } from "@/components/reports/filter-editor";
import { filterChipId } from "@/components/reports/failure-view";
import { dimensionLabel, FILTER_OP_LABELS } from "@/lib/reports/dimension-labels";
import { valueText } from "@/lib/reports/dimension-values";
import { groupFilters, groupKey, withoutGroup, type FilterDraft, type FilterGroup } from "@/lib/reports/filter-groups";
import { MAX_FILTERS } from "@/lib/url/report-state";

/**
 * The URL filters as chips (plan, «Основной экран аналитики»): one chip per
 * `(dimension, op)` in the order of the canonical URL, values from data shown
 * through `DataText`. Each chip can be changed or removed alone, «Сбросить все»
 * removes every one. After a removal focus moves to the neighbouring chip, or
 * to «Добавить фильтр» when none is left.
 */

export interface FilterChipsProps {
  /** `ReportState.filters`, already canonical. */
  readonly filters: readonly string[];
  readonly dimensions: DimensionsQuery;
  readonly onChange: (filters: readonly string[]) => void;
  /** `filter_not_allowed.filterIndex` of the current report: that chip is marked. */
  readonly refusedFilterIndex?: number | null;
}

type EditorTarget = { readonly kind: "new" } | { readonly kind: "edit"; readonly group: FilterGroup };
type FocusTarget = { readonly kind: "add" } | { readonly kind: "chip"; readonly key: string };

const chipButtonClass = "inline-flex min-h-11 items-center rounded-control px-2 text-sm underline-offset-4 hover:underline";

/** The chip as plain text, for button names: data strings with their hidden characters made visible. */
const chipText = (group: FilterGroup): string =>
  `${dimensionLabel(group.dimension)} ${FILTER_OP_LABELS[group.op]} ${group.values.map((value) => valueText(group.dimension, visibleDataString(value))).join(", ")}`;

function Chip({ group, isRefused, onEdit, onRemove, editRef }: {
  readonly group: FilterGroup; readonly isRefused: boolean; readonly onEdit: () => void; readonly onRemove: () => void; readonly editRef: (node: HTMLButtonElement | null) => void;
}) {
  const text = chipText(group);
  return <li className={`flex max-w-full flex-wrap items-center gap-x-2 rounded-control border bg-surface pl-3 text-sm ${isRefused ? "border-danger" : "border-control-border"}`}>
    <span className="min-w-0 py-2 [overflow-wrap:anywhere]">
      <span className="font-semibold">{dimensionLabel(group.dimension)}</span> {FILTER_OP_LABELS[group.op]}{" "}
      {group.values.map((value, position) => <span key={value} id={filterChipId(group.indexes[position] ?? position)}>{position > 0 ? ", " : null}<DimensionValueText dimension={group.dimension} value={value} /></span>)}
      {isRefused ? <span className="text-danger"> · этот фильтр нельзя использовать</span> : null}
    </span>
    <span className="flex">
      <button ref={editRef} type="button" className={chipButtonClass} aria-label={`Изменить фильтр: ${text}`} onClick={onEdit}>Изменить</button>
      <button type="button" className={chipButtonClass} aria-label={`Удалить фильтр: ${text}`} onClick={onRemove}>Удалить</button>
    </span>
  </li>;
}

export function FilterChips({ filters, dimensions, onChange, refusedFilterIndex = null }: FilterChipsProps) {
  const groups = groupFilters(filters);
  const [editor, setEditor] = useState<EditorTarget | null>(null);
  const addRef = useRef<HTMLButtonElement>(null);
  const editButtons = useRef(new Map<string, HTMLButtonElement>());
  const pendingFocus = useRef<FocusTarget | null>(null);
  const limitId = useId();
  const filtersKey = filters.join("\n");
  const isAtLimit = filters.length >= MAX_FILTERS;

  // Runs after the new filters arrive from the URL, and after the dialog returned focus to its opener.
  useEffect(() => {
    const target = pendingFocus.current;
    if (target === null) return;
    pendingFocus.current = null;
    const element = target.kind === "chip" ? editButtons.current.get(target.key) : undefined;
    (element ?? addRef.current)?.focus();
  }, [filtersKey]);

  const change = (next: readonly string[], focus: FocusTarget | null) => {
    // An unchanged list re-renders nothing, so a focus request would wait for an unrelated change.
    pendingFocus.current = next.join("\n") === filtersKey ? null : focus;
    onChange(next);
  };
  const remove = (group: FilterGroup, position: number) => {
    const next = withoutGroup(filters, group);
    const remaining = groupFilters(next);
    const neighbour = remaining[Math.min(position, remaining.length - 1)];
    change(next, neighbour === undefined ? { kind: "add" } : { kind: "chip", key: groupKey(neighbour) });
  };
  const apply = (next: readonly string[], draft: FilterDraft) => {
    setEditor(null);
    change(next, editor?.kind === "edit" ? { kind: "chip", key: groupKey(draft) } : null);
  };

  return <div role="group" aria-label="Фильтры" className="flex min-w-0 flex-col gap-2">
    {groups.length > 0 ? <ul aria-label="Применённые фильтры" className="flex flex-wrap gap-2">
      {groups.map((group, position) => {
        const key = groupKey(group);
        return <Chip key={key} group={group} isRefused={refusedFilterIndex !== null && group.indexes.includes(refusedFilterIndex)}
          onEdit={() => setEditor({ kind: "edit", group })} onRemove={() => remove(group, position)}
          editRef={(node) => { if (node === null) editButtons.current.delete(key); else editButtons.current.set(key, node); }} />;
      })}
    </ul> : null}
    <div className="flex flex-wrap items-center gap-2">
      <button ref={addRef} type="button" className={secondaryButtonClass} disabled={isAtLimit} aria-describedby={isAtLimit ? limitId : undefined} onClick={() => setEditor({ kind: "new" })}>Добавить фильтр</button>
      {groups.length > 0 ? <button type="button" className={secondaryButtonClass} onClick={() => change([], { kind: "add" })}>Сбросить все</button> : null}
    </div>
    {isAtLimit ? <p id={limitId} className="text-xs text-text-secondary">Добавлено {MAX_FILTERS} условий — больше нельзя. Уберите одно, чтобы добавить другое.</p> : null}
    {editor === null ? null : <FilterEditor dimensions={dimensions} editing={editor.kind === "edit" ? editor.group : null} filters={filters} onApply={apply} onClose={() => setEditor(null)} />}
  </div>;
}
