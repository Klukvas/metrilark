"use client";

import { useId } from "react";

import { secondaryButtonClass } from "@/components/controls";
import { goalOptionLabel } from "@/components/goals/goal-option";
import { inputClass } from "@/components/management/ui";
import type { components } from "@/lib/api/schema.gen";
import type { StepDraft, StepField, StepKind } from "@/lib/funnels/funnel-draft";

/**
 * One step of the funnel editor (4-02 S7): its condition — a page, a browser
 * event or one of the project's goals, server goals included and marked —
 * with «Выше», «Ниже» and «Удалить шаг». Every control names its step, since
 * up to eight steps carry the same labels.
 */

type Goal = components["schemas"]["Goal"];
export type MoveDirection = "up" | "down";

const KIND_OPTIONS: readonly { readonly value: StepKind; readonly label: string }[] = [
  { value: "pageview", label: "Просмотр страницы" },
  { value: "event", label: "Событие" },
  { value: "goal", label: "Цель проекта" },
];

const kindOf = (value: string): StepKind | undefined => KIND_OPTIONS.find((option) => option.value === value)?.value;

export interface FunnelStepProps {
  readonly step: StepDraft;
  readonly index: number;
  readonly count: number;
  readonly goals: readonly Goal[];
  readonly eventListId: string;
  readonly canRemove: boolean;
  /** The message at a field of this step, the editor's or the server's. */
  readonly errorOf: (field: StepField) => string | undefined;
  readonly onChange: (next: StepDraft) => void;
  readonly onMove: (direction: MoveDirection) => void;
  readonly onRemove: () => void;
  readonly buttonRef: (direction: MoveDirection, element: HTMLButtonElement | null) => void;
}

function StepInput({ id, label, number, error, ...props }: {
  readonly id: string; readonly label: string; readonly number: number; readonly error: string | undefined;
  readonly value: string; readonly onChange: (value: string) => void; readonly list?: string; readonly placeholder?: string;
}) {
  return <div className="flex min-w-0 flex-col gap-1.5">
    <label htmlFor={id} className="text-sm font-semibold">{label}{" "}<span className="sr-only">шага {number}</span></label>
    <input id={id} className={inputClass} autoComplete="off" value={props.value} list={props.list} placeholder={props.placeholder}
      onChange={(event) => props.onChange(event.target.value)} aria-invalid={error ? true : undefined} aria-describedby={error ? `${id}-error` : undefined} />
    {error ? <p id={`${id}-error`} className="text-sm text-danger">{error}</p> : null}
  </div>;
}

function GoalSelect({ id, number, step, goals, error, onChange }: {
  readonly id: string; readonly number: number; readonly step: StepDraft; readonly goals: readonly Goal[]; readonly error: string | undefined; readonly onChange: (goalId: string) => void;
}) {
  return <div className="flex min-w-0 flex-col gap-1.5">
    <label htmlFor={id} className="text-sm font-semibold">Цель{" "}<span className="sr-only">шага {number}</span></label>
    <select id={id} className={inputClass} value={step.goalId} onChange={(event) => onChange(event.target.value)}
      aria-invalid={error ? true : undefined} aria-describedby={error ? `${id}-error` : undefined}>
      <option value="">Выберите цель</option>
      {goals.map((goal) => <option key={goal.id} value={goal.id}>{goalOptionLabel(goal)}</option>)}
    </select>
    {error ? <p id={`${id}-error`} className="text-sm text-danger">{error}</p> : null}
  </div>;
}

function Condition({ step, index, goals, eventListId, errorOf, onChange }: Pick<FunnelStepProps, "step" | "index" | "goals" | "eventListId" | "errorOf" | "onChange">) {
  const id = useId();
  const number = index + 1;
  switch (step.kind) {
    case "pageview":
      return <StepInput id={id} label="Путь страницы" number={number} value={step.path} placeholder="/pricing" error={errorOf("path")}
        onChange={(path) => onChange({ ...step, path })} />;
    case "event":
      return <StepInput id={id} label="Имя события" number={number} value={step.eventName} list={eventListId} error={errorOf("name")}
        onChange={(eventName) => onChange({ ...step, eventName })} />;
    case "goal":
      return <GoalSelect id={id} number={number} step={step} goals={goals} error={errorOf("goal")} onChange={(goalId) => onChange({ ...step, goalId })} />;
  }
}

export function FunnelStep({ step, index, count, canRemove, onChange, onMove, onRemove, buttonRef, ...props }: FunnelStepProps) {
  const kindId = useId();
  const number = index + 1;
  const moveButton = (direction: MoveDirection, text: string, isDisabled: boolean) =>
    <button type="button" ref={(element) => buttonRef(direction, element)} className={secondaryButtonClass} disabled={isDisabled} onClick={() => onMove(direction)}>
      {text}{" "}<span className="sr-only">— шаг {number}</span>
    </button>;
  return <li className="border-t border-border pt-3 first:border-t-0 first:pt-0">
    <fieldset className="flex min-w-0 flex-col gap-3">
      <legend className="text-sm font-semibold">Шаг {number}</legend>
      <div className="grid gap-3 sm:grid-cols-[minmax(0,12rem)_minmax(0,1fr)]">
        <div className="flex min-w-0 flex-col gap-1.5">
          <label htmlFor={kindId} className="text-sm font-semibold">Условие{" "}<span className="sr-only">шага {number}</span></label>
          <select id={kindId} className={inputClass} value={step.kind} onChange={(event) => onChange({ ...step, kind: kindOf(event.target.value) ?? step.kind })}>
            {KIND_OPTIONS.map((option) => <option key={option.value} value={option.value}>{option.label}</option>)}
          </select>
        </div>
        <Condition step={step} index={index} onChange={onChange} {...props} />
      </div>
      <div className="flex flex-wrap gap-2">
        {moveButton("up", "Выше", index === 0)}
        {moveButton("down", "Ниже", index === count - 1)}
        <button type="button" className={secondaryButtonClass} disabled={!canRemove} onClick={onRemove}>Удалить шаг{" "}<span className="sr-only">{number}</span></button>
      </div>
    </fieldset>
  </li>;
}
