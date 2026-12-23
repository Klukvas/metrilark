"use client";

import { useRef, useState, type FormEvent } from "react";

import { LiveRegion } from "@/components/live-region";

import { DataText, visibleDataString } from "@/components/data/data-text";
import { programmaticFocusClass } from "@/components/controls";
import { ActionFeedback, Field, inputClass, panelClass, primaryButtonClass } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { createExport, type ExportJob, type ExportRequest } from "@/lib/exports/export-queries";
import { EXPORT_DATASET_LABELS, EXPORT_DATASETS, type ExportDataset } from "@/lib/exports/export-texts";
import type { ProjectScope } from "@/lib/query/keys";
import { dimensionLabel, FILTER_OP_LABELS } from "@/lib/reports/dimension-labels";
import { parseFilterExpression } from "@/lib/reports/filter-groups";
import { useServices } from "@/lib/services";
import type { DateRange } from "@/lib/url/period";

/**
 * A new export of the current project and environment (4-13 S3). The period
 * and the report's filters come from the screen the user stands on (R6): the
 * filters are chips that can only be removed, not a second filter editor.
 * The project's timezone applies unless the request names one. Refusals go
 * through `useAction`: the organization's limit locks the button until
 * `Retry-After`, a double click sends one request, 422 lands on its field.
 */

export interface ExportFormProps {
  readonly scope: ProjectScope;
  /** The project's timezone, shown so the user knows how days are cut. */
  readonly timezone: string;
  readonly initialRange: DateRange;
  /** The report's filters from the URL, already canonical. */
  readonly initialFilters: readonly string[];
  readonly onCreated?: (job: ExportJob) => void;
  /** Parameters of an earlier export to start from: the person checks them and starts it again. */
  readonly prefill?: { readonly request: ExportRequest; readonly needsChange: boolean } | undefined;
}

type FormField = "from" | "to" | "datasets";

const CREATED_TEXT = "Экспорт запущен. Его статус появится в списке ниже.";
const FIELD_IDS = { from: "export-from", to: "export-to" } as const;

function validate(range: DateRange, datasets: readonly ExportDataset[]): Partial<Record<FormField, string>> {
  const errors: Partial<Record<FormField, string>> = {};
  if (range.from === "") errors.from = "Укажите начало периода.";
  if (range.to === "") errors.to = "Укажите конец периода.";
  else if (range.from !== "" && range.to < range.from) errors.to = "Конец периода не может быть раньше начала.";
  if (datasets.length === 0) errors.datasets = "Выберите хотя бы один набор данных.";
  return errors;
}

function filterText(raw: string): string {
  const expression = parseFilterExpression(raw);
  if (expression === null) return visibleDataString(raw);
  return `${dimensionLabel(expression.dimension)} ${FILTER_OP_LABELS[expression.op]} ${visibleDataString(expression.value)}`;
}

function FilterList({ filters, onRemove }: { readonly filters: readonly string[]; readonly onRemove: (index: number) => void }) {
  if (filters.length === 0) return <p className="text-sm text-text-secondary">Без фильтров: в экспорт попадут все данные проекта за период.</p>;
  return <ul className="flex flex-wrap gap-2" aria-label="Фильтры экспорта">{filters.map((raw, index) => {
    const expression = parseFilterExpression(raw);
    return <li key={raw} className="flex max-w-full items-center gap-2 rounded-control border border-control-border pl-3 text-sm">
      <span className="min-w-0 py-2 [overflow-wrap:anywhere]">{expression === null ? <DataText value={raw} /> : <>
        <span className="font-semibold">{dimensionLabel(expression.dimension)}</span> {FILTER_OP_LABELS[expression.op]} <DataText value={expression.value} />
      </>}</span>
      <button type="button" data-filter-index={index} className="inline-flex min-h-11 items-center rounded-control px-2 underline-offset-4 hover:underline" aria-label={`Убрать фильтр: ${filterText(raw)}`} onClick={() => onRemove(index)}>Убрать</button>
    </li>;
  })}</ul>;
}

export function ExportForm({ scope, timezone, initialRange, initialFilters, onCreated, prefill }: ExportFormProps) {
  const services = useServices();
  const action = useAction();
  const [range, setRange] = useState<DateRange>(prefill === undefined ? initialRange : { from: prefill.request.from, to: prefill.request.to });
  const [datasets, setDatasets] = useState<readonly ExportDataset[]>(prefill?.request.datasets ?? EXPORT_DATASETS);
  const [filters, setFilters] = useState<readonly string[]>(prefill === undefined ? initialFilters : (prefill.request.filters ?? []));
  const [errors, setErrors] = useState<Partial<Record<FormField, string>>>({});
  const [createdText, setCreatedText] = useState("");
  const filtersRef = useRef<HTMLFieldSetElement>(null);
  const formRef = useRef<HTMLFormElement>(null);
  const isBusy = action.pending || action.remaining > 0;
  const errorOf = (field: FormField) => errors[field] ?? action.fieldError(field);

  const toggle = (dataset: ExportDataset, isChecked: boolean) =>
    setDatasets((current) => (isChecked ? EXPORT_DATASETS.filter((item) => item === dataset || current.includes(item)) : current.filter((item) => item !== dataset)));
  const removeFilter = (index: number) => {
    setFilters((current) => current.filter((_, position) => position !== index));
    // The removed chip's button is gone: keep focus inside the filters, on the next chip or the group itself.
    requestAnimationFrame(() => {
      const next = filtersRef.current?.querySelector<HTMLButtonElement>(`[data-filter-index="${index}"]`) ?? filtersRef.current?.querySelector<HTMLButtonElement>("[data-filter-index]");
      (next ?? filtersRef.current)?.focus();
    });
  };
  /** The first field with an error gets focus, as in the filter editor; the group's first checkbox stands for the datasets. */
  const focusFirstInvalid = (found: Partial<Record<FormField, string>>) => {
    const form = formRef.current;
    if (form === null) return;
    const target = found.from !== undefined ? form.querySelector<HTMLElement>(`#${FIELD_IDS.from}`)
      : found.to !== undefined ? form.querySelector<HTMLElement>(`#${FIELD_IDS.to}`)
        : form.querySelector<HTMLElement>("fieldset input[type='checkbox']");
    target?.focus();
  };
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    // The button stays focusable while a request runs (aria-disabled), so the guard lives here.
    if (isBusy) return;
    const found = validate(range, datasets);
    setErrors(found);
    if (Object.keys(found).length > 0) { focusFirstInvalid(found); return; }
    setCreatedText("");
    const request: ExportRequest = { environment: scope.environment, from: range.from, to: range.to, datasets: [...datasets], ...(filters.length > 0 ? { filters: [...filters] } : {}) };
    void action.run(async () => { const job = await createExport(services, scope, request); onCreated?.(job); setCreatedText(CREATED_TEXT); });
  };

  const datasetsError = errorOf("datasets");
  // Server-only: the form cannot build a bad filter list itself, but the report's filters arrive from outside.
  const filtersError = action.fieldError("filters");
  return <form ref={formRef} noValidate aria-labelledby="export-form-title" className={panelClass} onSubmit={submit}>
    <h2 id="export-form-title" className="text-lg font-semibold">Новый экспорт</h2>
    <p className="text-sm text-text-secondary">Только агрегированные данные, без событий и посетителей. Дни считаются в часовом поясе проекта: <DataText value={timezone} />.</p>
    {prefill === undefined ? null : <p role="status" className="rounded-control border border-border px-3 py-2 text-sm">{prefill.needsChange ? "Параметры взяты из экспорта, который не собрался: с ними он не соберётся снова. Сократите период, выберите меньше наборов или уберите фильтр и нажмите «Запустить экспорт»." : "Параметры взяты из прежнего экспорта. Проверьте их и нажмите «Запустить экспорт»."}</p>}
    <div className="grid gap-4 sm:grid-cols-2">
      <Field id={FIELD_IDS.from} className={`${inputClass} ${programmaticFocusClass}`} label="Начало периода" type="date" value={range.from} onChange={(event) => setRange((current) => ({ ...current, from: event.target.value }))} error={errorOf("from")} />
      <Field id={FIELD_IDS.to} className={`${inputClass} ${programmaticFocusClass}`} label="Конец периода" type="date" value={range.to} onChange={(event) => setRange((current) => ({ ...current, to: event.target.value }))} error={errorOf("to")} />
    </div>
    <fieldset className="flex flex-col gap-1" aria-describedby={datasetsError ? "export-datasets-error" : undefined} aria-invalid={datasetsError ? true : undefined}>
      <legend className="text-sm font-semibold">Наборы данных</legend>
      <div className="flex flex-wrap gap-x-5">{EXPORT_DATASETS.map((dataset) => <label key={dataset} className="flex min-h-11 items-center gap-2 text-sm">
        <input type="checkbox" className={programmaticFocusClass} checked={datasets.includes(dataset)} onChange={(event) => toggle(dataset, event.target.checked)} />{EXPORT_DATASET_LABELS[dataset]}
      </label>)}</div>
      {datasetsError ? <p id="export-datasets-error" className="text-sm text-danger">{datasetsError}</p> : null}
    </fieldset>
    <fieldset ref={filtersRef} tabIndex={-1} className="flex flex-col gap-2" aria-describedby={filtersError ? "export-filters-error" : undefined} aria-invalid={filtersError ? true : undefined}>
      <legend className="text-sm font-semibold">Фильтры отчёта</legend>
      <FilterList filters={filters} onRemove={removeFilter} />
      {filtersError ? <p id="export-filters-error" className="text-sm text-danger">{filtersError}</p> : null}
    </fieldset>
    <ActionFeedback action={action} operation="createExport" />
    <LiveRegion message={action.pending ? "Запускаем экспорт…" : createdText} isVisible />
    <button type="submit" className={`${primaryButtonClass} self-start`} aria-disabled={isBusy || undefined}>{action.pending ? "Запускаем…" : "Запустить экспорт"}</button>
  </form>;
}
