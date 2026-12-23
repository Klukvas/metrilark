"use client";

import { useEffect, useId, useRef, useState, type FormEvent } from "react";

import { primaryButtonClass, secondaryButtonClass } from "@/components/controls";
import { Dialog, inputClass } from "@/components/management/ui";
import type { components } from "@/lib/api/schema.gen";
import { DIMENSION_REASON_LABELS, dimensionLabel, FILTER_OP_HINTS, FILTER_OP_LABELS, FILTER_OPS } from "@/lib/reports/dimension-labels";
import { applyDraft, MAX_FILTER_VALUE_BYTES, utf8Length, type FilterDraft, type FilterGroup } from "@/lib/reports/filter-groups";
import { MAX_FILTERS } from "@/lib/url/report-state";

/**
 * The editor of one filter chip in a native `<dialog>` (focus stays inside,
 * Escape closes, focus returns to the button that opened it). Only dimensions
 * `listDimensions` marks filterable can be chosen; the others are listed with
 * their reason. A value is 1–512 bytes of UTF-8, and all chips together hold
 * at most `MAX_FILTERS` expressions (OpenAPI `FilterQuery`).
 */

type DimensionInfo = components["schemas"]["DimensionInfo"];

/** What the editor reads from `useDimensions`; a `UseQueryResult<DimensionList>` fits as is. */
export interface DimensionsQuery {
  readonly data: components["schemas"]["DimensionList"] | undefined;
  readonly isError: boolean;
  readonly isFetching: boolean;
  readonly refetch: () => Promise<unknown>;
}

export interface FilterEditorProps {
  readonly dimensions: DimensionsQuery;
  /** The chip being changed; null adds a new one. */
  readonly editing: FilterGroup | null;
  /** All URL filters, to keep the total within `MAX_FILTERS`. */
  readonly filters: readonly string[];
  readonly onApply: (filters: readonly string[], draft: FilterDraft) => void;
  readonly onClose: () => void;
}

interface DraftErrors {
  readonly dimension: string | null;
  readonly values: readonly (string | null)[];
  readonly total: string | null;
}

const NOT_LISTED = "нет в списке измерений проекта";
const selectClass = "min-h-11 w-full rounded-control border border-control-border bg-surface px-3 text-sm";

const unavailableText = (info: DimensionInfo): string => (info.reason === undefined ? NOT_LISTED : DIMENSION_REASON_LABELS[info.reason]);

function valueError(value: string): string | null {
  if (value === "") return "Введите значение.";
  const bytes = utf8Length(value);
  return bytes > MAX_FILTER_VALUE_BYTES ? `Значение длиннее ${MAX_FILTER_VALUE_BYTES} байт: сейчас ${bytes}.` : null;
}

function validateDraft(draft: FilterDraft, options: readonly DimensionInfo[], props: Pick<FilterEditorProps, "filters" | "editing">): DraftErrors | null {
  const isFilterable = options.some((info) => info.dimension === draft.dimension && info.filterable);
  const values = draft.values.map(valueError);
  const total = applyDraft(props.filters, props.editing, draft).length;
  const errors: DraftErrors = {
    dimension: isFilterable ? null : "Это измерение нельзя использовать в фильтре.",
    values,
    total: total > MAX_FILTERS ? `Во всех фильтрах может быть не больше ${MAX_FILTERS} условий, а получилось бы ${total}.` : null,
  };
  return errors.dimension === null && errors.total === null && values.every((error) => error === null) ? null : errors;
}

/** The project's dimensions, plus the edited one if the project no longer lists it. */
function dimensionOptions(items: readonly DimensionInfo[], editing: FilterGroup | null): readonly DimensionInfo[] {
  if (editing === null || items.some((info) => info.dimension === editing.dimension)) return items;
  return [...items, { dimension: editing.dimension, scope: "event", filterable: false }];
}

function initialDraft(options: readonly DimensionInfo[], editing: FilterGroup | null): FilterDraft {
  if (editing !== null) return { dimension: editing.dimension, op: editing.op, values: editing.values };
  return { dimension: options.find((info) => info.filterable)?.dimension ?? "", op: "is", values: [""] };
}

const describedBy = (...ids: readonly (string | null)[]): string | undefined => ids.filter((id) => id !== null).join(" ") || undefined;

function EditorForm({ items, editing, filters, onApply, onClose }: Omit<FilterEditorProps, "dimensions"> & { readonly items: readonly DimensionInfo[] }) {
  const options = dimensionOptions(items, editing);
  const [draft, setDraft] = useState<FilterDraft>(() => initialDraft(options, editing));
  const [errors, setErrors] = useState<DraftErrors | null>(null);
  const formRef = useRef<HTMLFormElement>(null);
  const baseId = useId();
  const unavailable = options.filter((info) => !info.filterable);
  const canAddValue = applyDraft(filters, editing, draft).length < MAX_FILTERS;

  useEffect(() => {
    formRef.current?.querySelector<HTMLElement>("[aria-invalid='true']")?.focus();
  }, [errors]);

  const change = (next: FilterDraft) => { setDraft(next); setErrors(null); };
  const setValue = (index: number, value: string) => change({ ...draft, values: draft.values.map((current, position) => (position === index ? value : current)) });
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const found = validateDraft(draft, options, { filters, editing });
    if (found !== null) { setErrors(found); return; }
    onApply(applyDraft(filters, editing, draft), draft);
  };

  return <form ref={formRef} noValidate onSubmit={submit} className="flex flex-col gap-4 text-sm">
    <div className="flex flex-col gap-1.5">
      <label htmlFor={`${baseId}-dimension`} className="font-semibold">Измерение</label>
      <select id={`${baseId}-dimension`} value={draft.dimension} onChange={(event) => change({ ...draft, dimension: event.target.value })} className={selectClass}
        aria-invalid={errors?.dimension ? true : undefined} aria-describedby={describedBy(errors?.dimension ? `${baseId}-dimension-error` : null, unavailable.length > 0 ? `${baseId}-unavailable` : null)}>
        {options.map((info) => <option key={info.dimension} value={info.dimension} disabled={!info.filterable}>
          {info.filterable ? dimensionLabel(info.dimension) : `${dimensionLabel(info.dimension)} — нельзя: ${unavailableText(info)}`}
        </option>)}
      </select>
      {errors?.dimension ? <p id={`${baseId}-dimension-error`} className="text-danger">{errors.dimension}</p> : null}
      {unavailable.length > 0 ? <div id={`${baseId}-unavailable`} className="text-xs text-text-secondary">
        <p>Нельзя использовать в фильтре:</p>
        <ul className="list-disc pl-5">{unavailable.map((info) => <li key={info.dimension}>{dimensionLabel(info.dimension)} — {unavailableText(info)}</li>)}</ul>
      </div> : null}
    </div>
    <div className="flex flex-col gap-1.5">
      <label htmlFor={`${baseId}-op`} className="font-semibold">Условие</label>
      <select id={`${baseId}-op`} value={draft.op} aria-describedby={`${baseId}-op-hint`} className={selectClass}
        onChange={(event) => { const op = FILTER_OPS.find((value) => value === event.target.value); if (op) change({ ...draft, op }); }}>
        {FILTER_OPS.map((op) => <option key={op} value={op}>{FILTER_OP_LABELS[op]}</option>)}
      </select>
      <p id={`${baseId}-op-hint`} className="text-xs text-text-secondary">{FILTER_OP_HINTS[draft.op]}</p>
    </div>
    <fieldset className="flex flex-col gap-3">
      <legend className="mb-1.5 font-semibold">Значения</legend>
      {draft.values.map((value, index) => {
        const inputId = `${baseId}-value-${index}`;
        const error = errors?.values[index] ?? null;
        // Values have no identity of their own: a position is what the user edits.
        return <div key={index} className="flex flex-col gap-1.5">
          <label htmlFor={inputId}>Значение {index + 1}</label>
          <div className="flex gap-2">
            <input id={inputId} value={value} onChange={(event) => setValue(index, event.target.value)} className={inputClass} autoComplete="off" spellCheck={false}
              aria-invalid={error ? true : undefined} aria-describedby={error ? `${inputId}-error` : undefined} />
            {draft.values.length > 1 ? <button type="button" className={secondaryButtonClass} aria-label={`Убрать значение ${index + 1}`}
              onClick={() => change({ ...draft, values: draft.values.filter((_, position) => position !== index) })}>Убрать</button> : null}
          </div>
          {error ? <p id={`${inputId}-error`} className="text-danger">{error}</p> : null}
        </div>;
      })}
      <button type="button" className={`${secondaryButtonClass} self-start`} disabled={!canAddValue} onClick={() => change({ ...draft, values: [...draft.values, ""] })}>Ещё значение</button>
    </fieldset>
    {errors?.total ? <p role="alert" className="rounded-control border border-danger bg-danger-subtle p-3">{errors.total}</p> : null}
    <div className="flex flex-wrap gap-3">
      <button type="submit" className={primaryButtonClass}>Применить</button>
      <button type="button" className={secondaryButtonClass} onClick={onClose}>Отмена</button>
    </div>
  </form>;
}

export function FilterEditor({ dimensions, ...props }: FilterEditorProps) {
  const items = dimensions.data?.items;
  return <Dialog title={props.editing === null ? "Добавить фильтр" : "Изменить фильтр"} onClose={props.onClose}>
    {items !== undefined ? <EditorForm items={items} {...props} />
      : dimensions.isError ? <div className="flex flex-col gap-3 text-sm">
        <p role="alert">Не удалось загрузить список измерений.</p>
        <button type="button" className={`${secondaryButtonClass} self-start`} disabled={dimensions.isFetching} onClick={() => void dimensions.refetch()}>Повторить</button>
      </div>
        : <p role="status" className="text-sm text-text-secondary">Загружаем измерения…</p>}
  </Dialog>;
}
