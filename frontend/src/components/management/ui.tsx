"use client";

import { useEffect, useId, useRef, useState, type InputHTMLAttributes, type ReactNode } from "react";

import { SlowLoadHint } from "@/components/reports/slow-load-hint";
import { ErrorBlock } from "@/components/states";
import { actionErrorText, type ActionOperation } from "@/lib/actions/messages";
import { ApiError } from "@/lib/api/errors";
import type { ActionState } from "@/lib/actions/use-action";
import { waitText } from "@/lib/actions/wait-text";
import { secondaryButtonClass } from "@/components/controls";

export { primaryButtonClass, secondaryButtonClass, destructiveButtonClass, linkButtonClass, formLayoutClass } from "@/components/controls";
export const buttonClass = secondaryButtonClass;
export const inputClass = "min-h-11 w-full rounded-control border border-control-border bg-surface px-3 py-2 text-sm";
export const panelClass = "flex flex-col gap-4 rounded-card border border-border bg-surface p-4 md:p-6";
export const formClass = panelClass;

export function Field({ label, error, ...props }: InputHTMLAttributes<HTMLInputElement> & { readonly label: ReactNode; readonly error?: string | undefined }) {
  const generatedId = useId();
  const id = props.id ?? generatedId;
  return <div className="flex flex-col gap-1.5">
    <label htmlFor={id} className="text-sm font-semibold">{label}</label>
    <input {...props} id={id} className={props.className ?? inputClass} aria-invalid={error ? true : undefined} aria-describedby={error ? `${id}-error` : props["aria-describedby"]} />
    {error ? <p id={`${id}-error`} className="text-sm text-danger">{error}</p> : null}
  </div>;
}

/** Native dialog provides focus containment, Escape and restoration of focus. */
export function Dialog({ title, onClose, children }: { readonly title: string; readonly onClose: () => void; readonly children: ReactNode }) {
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();
  useEffect(() => {
    const dialog = ref.current;
    const previous = document.activeElement;
    dialog?.showModal();
    // `showModal` focuses the first control, «Закрыть»; a form marks the field that should have it instead.
    dialog?.querySelector<HTMLElement>("[data-autofocus]")?.focus();
    return () => { dialog?.close(); if (previous instanceof HTMLElement) previous.focus(); };
  }, []);
  return <dialog ref={ref} aria-labelledby={titleId} aria-modal="true" onCancel={(event) => { event.preventDefault(); onClose(); }} className="m-auto max-h-[90dvh] w-[calc(100%-2rem)] max-w-lg overflow-y-auto rounded-card border border-control-border bg-surface p-6 text-text-primary backdrop:bg-black/40">
    <div className="mb-5 flex items-start justify-between gap-4"><h2 id={titleId} className="min-w-0 text-xl font-semibold [overflow-wrap:anywhere]">{title}</h2><button type="button" className={buttonClass} onClick={onClose} aria-label="Закрыть диалог">Закрыть</button></div>
    {children}
  </dialog>;
}

export function ActionFeedback({ action, operation }: { readonly action: Pick<ActionState, "error" | "remaining">; readonly operation?: ActionOperation }) {
  return <>
    {action.error === null || action.error === undefined ? null : <p role="alert" className="rounded-control border border-danger bg-danger-subtle p-3 text-sm">{actionErrorText(action.error, operation)}</p>}
    {/* The changing digits are intentionally outside the live region. */}
    {action.remaining > 0 ? <div className="text-sm"><p role="status" aria-live="polite">Повтор станет доступен после ожидания.</p><p aria-live="off" className="tabular-nums">Осталось {waitText(action.remaining)}.</p></div> : null}
  </>;
}

interface QueryView {
  readonly isPending: boolean;
  readonly isError: boolean;
  readonly error: unknown;
  readonly refetch: () => unknown;
  readonly data?: unknown;
}

/** Reserve the same rows immediately; reveal the skeleton only after 200ms. */
function ListSkeleton({ runKey }: { readonly runKey?: string }) {
  const [shown, setShown] = useState(false);
  useEffect(() => { const timer = setTimeout(() => setShown(true), 200); return () => clearTimeout(timer); }, []);
  return <div className="flex min-w-0 flex-col gap-2">
    <div role="status" aria-label="Загружаем данные" aria-busy="true" className={`management-skeleton ${shown ? "" : "invisible"}`}>
      {[0, 1, 2].map((row) => <div key={row} className="h-16 animate-pulse rounded-control bg-surface-raised motion-reduce:animate-none" />)}
    </div>
    <SlowLoadHint {...(runKey === undefined ? {} : { runKey })} />
  </div>;
}

export function QueryState({ query, children, empty, isEmpty = false, notFoundText, runKey }: {
  readonly query: QueryView; readonly children: ReactNode; readonly empty?: ReactNode; readonly isEmpty?: boolean; readonly notFoundText?: string;
  /** Names the load (its scope): a new one restarts the «still loading» delay. */
  readonly runKey?: string;
}) {
  const notFound = notFoundText === undefined ? {} : { notFoundText };
  if (query.isPending) return <ListSkeleton {...(runKey === undefined ? {} : { runKey })} />;
  if (query.error instanceof ApiError && query.error.status === 403 && query.error.code === "insufficient_role") return <ErrorBlock context="general" error={query.error} onRetry={() => { void query.refetch(); }} {...notFound} />;
  if (query.isError && query.data === undefined) return <ErrorBlock context="general" error={query.error} onRetry={() => { void query.refetch(); }} {...notFound} />;
  const emptyContent = empty ?? "Пока ничего нет. Создайте первую запись.";
  return <>{query.isError ? <ErrorBlock context="general" error={query.error} onRetry={() => { void query.refetch(); }} {...notFound} /> : null}{isEmpty ? typeof emptyContent === "string" ? <div className={panelClass}><p className="text-sm text-text-secondary">{emptyContent}</p></div> : emptyContent : children}</>;
}
