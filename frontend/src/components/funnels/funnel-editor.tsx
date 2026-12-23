"use client";

import { useEffect, useId, useMemo, useRef, useState, type FormEvent, type RefObject } from "react";

import { primaryButtonClass, secondaryButtonClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { HIT_AREA_CONTROL_CLASS, HitArea } from "@/components/data/hit-area";
import { FunnelStep, type MoveDirection } from "@/components/funnels/funnel-step";
import { ActionFeedback, destructiveButtonClass, Dialog, Field } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import type { components } from "@/lib/api/schema.gen";
import {
  draftOf, emptyStep, FUNNEL_MAX_STEPS, FUNNEL_MIN_STEPS, funnelInputOf, funnelPatchOf, moveStep, stepField, WINDOW_OPTIONS,
  type Funnel, type FunnelDraft, type StepDraft, type StepField,
} from "@/lib/funnels/funnel-draft";
import { createFunnel, deleteFunnel, updateFunnel } from "@/lib/goals/goal-mutations";
import type { ProjectRef } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import { useFocusAdded } from "@/lib/ui/use-focus-added";
import type { FunnelId } from "@/lib/url/ids";

/**
 * The funnel editor of 4-02 S7 on its own page (R6): a name, 2–8 steps put in
 * order with «Выше» and «Ниже» — no drag and drop; the focus follows the moved
 * step and the new place is announced — and the window with its meaning.
 * Errors stay with the step they were about, also after it moves: the editor's
 * own checks and the API's `/steps/<i>/…` alike. A change sends only what
 * changed. `useAction` keeps a double click to one request.
 */

type Schemas = components["schemas"];

export interface FunnelEditorProps {
  readonly project: ProjectRef;
  /** The funnel being changed, its id already checked; null — a new funnel. */
  readonly target: { readonly funnel: Funnel; readonly funnelId: FunnelId } | null;
  readonly goals: readonly Schemas["Goal"][];
  readonly eventNames: readonly Schemas["EventName"][];
  readonly onSaved: (funnel: Funnel) => void;
  readonly onCancel: () => void;
}

/** What the last submit checked: the steps' keys in that order, and the editor's own errors then. */
interface Submitted {
  readonly keys: readonly string[];
  readonly errors: Readonly<Record<string, string>>;
}

const NOTHING_SUBMITTED: Submitted = { keys: [], errors: {} };

function useStepKeys(): () => string {
  const next = useRef(0);
  return () => {
    next.current += 1;
    return `step-${next.current}`;
  };
}

/** Focus after a move goes to the same button of the moved step, or to its other one at an edge. */
function useMoveFocus(steps: readonly StepDraft[]) {
  const buttons = useRef(new Map<string, HTMLButtonElement>());
  const pending = useRef<{ readonly key: string; readonly direction: MoveDirection } | null>(null);
  useEffect(() => {
    const moved = pending.current;
    if (moved === null) return;
    pending.current = null;
    const same = buttons.current.get(`${moved.key}:${moved.direction}`);
    const other = buttons.current.get(`${moved.key}:${moved.direction === "up" ? "down" : "up"}`);
    (same !== undefined && !same.disabled ? same : other)?.focus();
  }, [steps]);
  const register = (key: string) => (direction: MoveDirection, element: HTMLButtonElement | null) => {
    if (element === null) buttons.current.delete(`${key}:${direction}`);
    else buttons.current.set(`${key}:${direction}`, element);
  };
  return { register, focusAfterMove: (key: string, direction: MoveDirection) => { pending.current = { key, direction }; } };
}

/**
 * After a submit that found errors, focus goes to the first invalid field: the
 * errors can be far above the button that was pressed, and a screen reader
 * announces them only for the field that has focus. The field is found by
 * `aria-invalid` once the render with the errors is in the document.
 */
function useFocusFirstInvalid(formRef: RefObject<HTMLFormElement | null>, submitted: Submitted) {
  const isWanted = useRef(false);
  useEffect(() => {
    if (!isWanted.current) return;
    isWanted.current = false;
    formRef.current?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
  }, [formRef, submitted]);
  return () => { isWanted.current = true; };
}

function WindowChoice({ value, error, onChange }: { readonly value: FunnelDraft["window"]; readonly error: string | undefined; readonly onChange: (value: FunnelDraft["window"]) => void }) {
  const id = useId();
  return <fieldset className="flex flex-col gap-2">
    <legend className="text-sm font-semibold">Окно воронки</legend>
    <p className="text-xs text-text-secondary">За какое время посетитель должен пройти шаги, чтобы они засчитались.</p>
    {WINDOW_OPTIONS.map((option) => <div key={option.value} className="flex min-h-11 items-start gap-2 text-sm">
      <span className="relative mt-1 inline-flex">
        <input type="radio" id={`${id}-${option.value}`} name={`${id}-window`} value={option.value} checked={value === option.value}
          onChange={() => onChange(option.value)} aria-describedby={`${id}-${option.value}-hint`} className={HIT_AREA_CONTROL_CLASS} />
        <HitArea controlId={`${id}-${option.value}`} />
      </span>
      <span className="flex flex-col">
        <label htmlFor={`${id}-${option.value}`} className="font-semibold">{option.label}</label>
        <span id={`${id}-${option.value}-hint`} className="text-text-secondary">{option.hint}</span>
      </span>
    </div>)}
    {error ? <p className="text-sm text-danger">{error}</p> : null}
  </fieldset>;
}

export function FunnelEditor({ project, target, goals, eventNames, onSaved, onCancel }: FunnelEditorProps) {
  const services = useServices();
  const action = useAction();
  const eventListId = useId();
  const keyOf = useStepKeys();
  const [draft, setDraft] = useState<FunnelDraft>(() => draftOf(target?.funnel ?? null, keyOf));
  const [submitted, setSubmitted] = useState<Submitted>(NOTHING_SUBMITTED);
  const [announcement, setAnnouncement] = useState("");
  const { register, focusAfterMove } = useMoveFocus(draft.steps);
  const { listRef, focusAdded } = useFocusAdded<HTMLOListElement>();
  const formRef = useRef<HTMLFormElement>(null);
  const focusFirstInvalid = useFocusFirstInvalid(formRef, submitted);
  const goalsById = useMemo(() => new Map(goals.map((goal) => [goal.id, goal])), [goals]);
  const browserEvents = eventNames.filter((item) => item.source_class === "public_browser");
  const steps = draft.steps;

  const setSteps = (next: readonly StepDraft[]) => setDraft((current) => ({ ...current, steps: next }));
  const move = (index: number, direction: MoveDirection) => {
    const step = steps[index];
    if (step === undefined) return;
    setSteps(moveStep(steps, index, direction === "up" ? -1 : 1));
    focusAfterMove(step.key, direction);
    setAnnouncement(`Шаг перемещён на место ${index + (direction === "up" ? 0 : 2)} из ${steps.length}.`);
  };
  const stepErrorOf = (step: StepDraft) => (field: StepField): string | undefined => {
    const at = submitted.keys.indexOf(step.key);
    return at < 0 ? undefined : submitted.errors[stepField(at, field)] ?? action.fieldError(`steps/${at}`);
  };

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const result = funnelInputOf(draft, goalsById);
    setSubmitted({ keys: steps.map((step) => step.key), errors: result.ok ? {} : result.errors });
    if (!result.ok) {
      focusFirstInvalid();
      return;
    }
    if (target === null) {
      void action.run(async () => onSaved(await createFunnel(services, project, result.input)));
      return;
    }
    const patch = funnelPatchOf(target.funnel, result.input);
    if (Object.keys(patch).length === 0) {
      onCancel();
      return;
    }
    void action.run(async () => onSaved(await updateFunnel(services, project, target.funnelId, patch)));
  };

  const isFull = steps.length >= FUNNEL_MAX_STEPS;
  return <form ref={formRef} noValidate aria-label={target === null ? "Новая воронка" : "Изменение воронки"} className="report-panel flex flex-col gap-5" onSubmit={submit}>
    <Field label="Название воронки" value={draft.name} autoComplete="off" onChange={(event) => setDraft((current) => ({ ...current, name: event.target.value }))}
      error={submitted.errors.name ?? action.fieldError("name")} />
    <fieldset className="flex min-w-0 flex-col gap-3">
      <legend className="text-sm font-semibold">Шаги</legend>
      <p className="text-xs text-text-secondary">От {FUNNEL_MIN_STEPS} до {FUNNEL_MAX_STEPS} шагов, по порядку. Шаги — только браузерные: просмотры страниц и события браузера.</p>
      <ol ref={listRef} className="flex flex-col gap-3">
        {steps.map((step, index) => <FunnelStep key={step.key} step={step} index={index} count={steps.length} goals={goals} eventListId={eventListId}
          canRemove={steps.length > FUNNEL_MIN_STEPS} errorOf={stepErrorOf(step)} buttonRef={register(step.key)}
          onChange={(next) => setSteps(steps.map((item) => (item.key === step.key ? next : item)))}
          onMove={(direction) => move(index, direction)} onRemove={() => setSteps(steps.filter((item) => item.key !== step.key))} />)}
      </ol>
      <datalist id={eventListId}>{browserEvents.map((item) => <option key={item.name} value={item.name} />)}</datalist>
      <div className="flex flex-wrap items-center gap-3">
        <button type="button" className={secondaryButtonClass} disabled={isFull} onClick={() => { setSteps([...steps, emptyStep(keyOf())]); focusAdded(); }}>Добавить шаг</button>
        {isFull ? <p className="text-sm text-text-secondary">Не больше {FUNNEL_MAX_STEPS} шагов.</p> : null}
      </div>
    </fieldset>
    <WindowChoice value={draft.window} error={action.fieldError("window")} onChange={(window) => setDraft((current) => ({ ...current, window }))} />
    <p role="status" aria-live="polite" className="sr-only">{announcement}</p>
    <ActionFeedback action={action} operation={target === null ? "createFunnel" : "updateFunnel"} />
    <div className="flex flex-wrap gap-3">
      <button type="submit" className={primaryButtonClass} disabled={action.pending || action.remaining > 0}>{target === null ? "Создать воронку" : "Сохранить воронку"}</button>
      <button type="button" className={secondaryButtonClass} onClick={onCancel}>Отмена</button>
    </div>
  </form>;
}

export interface DeleteFunnelDialogProps {
  readonly project: ProjectRef;
  readonly funnel: Funnel;
  readonly funnelId: FunnelId;
  readonly onClose: () => void;
  readonly onDeleted: () => void;
}

export function DeleteFunnelDialog({ project, funnel, funnelId, onClose, onDeleted }: DeleteFunnelDialogProps) {
  const services = useServices();
  const action = useAction();
  const remove = () => void action.run(async () => { await deleteFunnel(services, project, funnelId); onDeleted(); });
  return <Dialog title="Удалить воронку?" onClose={onClose}>
    <div className="flex flex-col gap-4">
      <p className="text-sm">Воронка «<DataText value={funnel.name} />» и её отчёт пропадут. Вернуть её нельзя — только создать заново.</p>
      <ActionFeedback action={action} operation="deleteFunnel" />
      <button type="button" className={`${destructiveButtonClass} self-start`} disabled={action.pending || action.remaining > 0} onClick={remove}>Удалить воронку</button>
    </div>
  </Dialog>;
}
