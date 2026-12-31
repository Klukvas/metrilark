"use client";

import { useEffect, useId, useRef, useState, type FormEvent } from "react";

import { primaryButtonClass } from "@/components/controls";

import type { DateRange } from "@/lib/url/period";
import { PERIOD_PRESETS, type Period, type PeriodPreset } from "@/lib/url/report-state";

/**
 * The period controls without any report request behind them: the preset
 * buttons and «Свои даты». `PeriodPicker` adds the range estimate of a
 * project's reports; the portfolio uses them as they are (4-02 S4).
 */

export const PERIOD_PRESET_LABELS: Readonly<Record<PeriodPreset, string>> = { today: "Сегодня", "7d": "7 дней", "31d": "31 день", "90d": "90 дней", "12mo": "12 месяцев" };

/** The preset buttons; the current one is pressed. Shared by the report screens and the portfolio. */
export function PeriodPresets({ period, onPick, className = "flex-wrap" }: { readonly period: Period; readonly onPick: (period: Period) => void; readonly className?: string }) {
  return <div role="group" aria-label="Готовые периоды" className={`flex gap-2 ${className}`}>
    {PERIOD_PRESETS.map((preset) => {
      const isCurrent = period.kind === "preset" && period.preset === preset;
      return <button key={preset} type="button" aria-pressed={isCurrent} onClick={() => onPick({ kind: "preset", preset })}
        className={`min-h-11 rounded-control border px-3 text-sm ${isCurrent ? "border-selected-indicator bg-selected font-semibold text-on-selected" : "border-control-border bg-surface hover:bg-surface-raised"}`}>{PERIOD_PRESET_LABELS[preset]}</button>;
    })}
  </div>;
}

interface CustomDatesFormProps {
  readonly current: DateRange | null;
  readonly onApply: (period: Period) => void;
  /** The form opened from a button: the first date takes the focus. */
  readonly isFocusedOnOpen?: boolean;
}

/** The С/По form: both dates required, the start not after the end. */
export function CustomDatesForm({ current, onApply, isFocusedOnOpen = false }: CustomDatesFormProps) {
  const fromId = useId();
  const toId = useId();
  const errorId = useId();
  const fromRef = useRef<HTMLInputElement>(null);
  const [hasRangeError, setHasRangeError] = useState(false);
  useEffect(() => { if (isFocusedOnOpen) fromRef.current?.focus(); }, [isFocusedOnOpen]);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    const from = data.get("from");
    const to = data.get("to");
    if (typeof from !== "string" || typeof to !== "string" || !from || !to) return;
    if (from > to) { setHasRangeError(true); fromRef.current?.focus(); return; }
    setHasRangeError(false);
    onApply({ kind: "custom", from, to });
  };
  const invalid = { "aria-invalid": hasRangeError || undefined, "aria-describedby": hasRangeError ? errorId : undefined, onChange: () => setHasRangeError(false) };
  const inputClass = "min-h-11 rounded-control border border-control-border bg-surface px-2";
  return <>
    {/* A new period from the URL refills the dates; a refused submit keeps what was typed. */}
    <form key={current === null ? "" : `${current.from}/${current.to}`} className="flex flex-wrap items-end gap-3 py-3" onSubmit={submit}>
      <label htmlFor={fromId} className="flex flex-col gap-1 text-xs">С<input id={fromId} ref={fromRef} name="from" type="date" required defaultValue={current?.from ?? ""} className={inputClass} {...invalid} /></label>
      <label htmlFor={toId} className="flex flex-col gap-1 text-xs">По<input id={toId} name="to" type="date" required defaultValue={current?.to ?? ""} className={inputClass} {...invalid} /></label>
      <button type="submit" className={primaryButtonClass}>Применить даты</button>
    </form>
    {hasRangeError ? <p id={errorId} role="alert" className="pb-3 text-sm text-danger">Дата начала должна быть не позже даты окончания.</p> : null}
  </>;
}

/** «Свои даты» folded under its summary, as the portfolio shows it. */
export function CustomDates({ current, onApply }: { readonly current: DateRange | null; readonly onApply: (period: Period) => void }) {
  return <details><summary className="min-h-11 cursor-pointer py-2 text-sm font-semibold">Свои даты</summary>
    <CustomDatesForm current={current} onApply={onApply} />
  </details>;
}
