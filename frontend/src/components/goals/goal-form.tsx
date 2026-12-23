"use client";

import { useId, useState, type FormEvent } from "react";

import { DataText } from "@/components/data/data-text";
import { ActionFeedback, destructiveButtonClass, Dialog, Field, primaryButtonClass } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import type { components } from "@/lib/api/schema.gen";
import { createGoal, deleteGoal, renameGoal } from "@/lib/goals/goal-mutations";
import { EMPTY_DRAFT, goalInputOf, goalNameError, type GoalDraft, type GoalField, type GoalKind, type SourceClass } from "@/lib/goals/goal-draft";
import type { ProjectRef } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import type { GoalId } from "@/lib/url/ids";

/**
 * The goal dialogs of 4-02 S6. Create checks the condition before sending and
 * suggests event names of the registry; rename sends only the name — a goal's
 * condition never changes; delete asks once and warns when the goal is the
 * project's primary one. `useAction` keeps a double click to one request.
 */

type Schemas = components["schemas"];
type Goal = Schemas["Goal"];

const radioClass = "flex min-h-11 items-center gap-2 text-sm";

interface CreateProps {
  readonly project: ProjectRef;
  readonly eventNames: readonly Schemas["EventName"][];
  readonly onClose: () => void;
}

function Choice<T extends string>({ legend, name, value, options, onChange }: {
  readonly legend: string; readonly name: string; readonly value: T;
  readonly options: readonly { readonly value: T; readonly label: string }[]; readonly onChange: (value: T) => void;
}) {
  return <fieldset className="flex flex-col gap-1">
    <legend className="text-sm font-semibold">{legend}</legend>
    <div className="flex flex-wrap gap-x-5">{options.map((option) => <label key={option.value} className={radioClass}>
      <input type="radio" name={name} value={option.value} checked={value === option.value} onChange={() => onChange(option.value)} />{option.label}
    </label>)}</div>
  </fieldset>;
}

const KINDS: readonly { readonly value: GoalKind; readonly label: string }[] = [{ value: "pageview", label: "Просмотр страницы" }, { value: "event", label: "Событие" }];
const SOURCES: readonly { readonly value: SourceClass; readonly label: string }[] = [{ value: "public_browser", label: "Браузер" }, { value: "trusted_server", label: "Сервер" }];

export function CreateGoalDialog({ project, eventNames, onClose }: CreateProps) {
  const services = useServices();
  const action = useAction();
  const listId = useId();
  const [draft, setDraft] = useState<GoalDraft>(EMPTY_DRAFT);
  const [errors, setErrors] = useState<Partial<Record<GoalField, string>>>({});
  const change = (next: Partial<GoalDraft>) => setDraft((current) => ({ ...current, ...next }));
  const errorOf = (field: GoalField) => errors[field] ?? action.fieldError(field);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const result = goalInputOf(draft);
    setErrors(result.ok ? {} : result.errors);
    if (!result.ok) return;
    void action.run(async () => { await createGoal(services, project, result.input); onClose(); });
  };
  return <Dialog title="Новая цель" onClose={onClose}>
    <form noValidate className="flex flex-col gap-4" onSubmit={submit}>
      <Field label="Название" value={draft.name} onChange={(event) => change({ name: event.target.value })} autoComplete="off" error={errorOf("name")} />
      <Choice legend="Что считать" name="goal-kind" value={draft.kind} options={KINDS} onChange={(kind) => change({ kind })} />
      {draft.kind === "pageview"
        ? <Field label="Путь страницы" value={draft.path} onChange={(event) => change({ path: event.target.value })} placeholder="/pricing" autoComplete="off" error={errorOf("match/path")} />
        : <>
          <Field label="Имя события" value={draft.eventName} onChange={(event) => change({ eventName: event.target.value })} list={listId} autoComplete="off" error={errorOf("match/name")} />
          <datalist id={listId}>{eventNames.map((item) => <option key={item.name} value={item.name} />)}</datalist>
          <Choice legend="Источник события" name="goal-source" value={draft.sourceClass} options={SOURCES} onChange={(sourceClass) => change({ sourceClass })} />
          {draft.sourceClass === "trusted_server" ? <p className="text-sm text-text-secondary">Серверная цель считает события, подтверждённые сервером. Конверсии посетителей у неё нет, и она не может быть основной.</p> : null}
        </>}
      <p className="text-xs text-text-secondary">Условие цели потом не меняется: для другого условия создают новую цель.</p>
      <ActionFeedback action={action} operation="createGoal" />
      <button type="submit" className={`${primaryButtonClass} self-start`} disabled={action.pending || action.remaining > 0}>Создать цель</button>
    </form>
  </Dialog>;
}

interface GoalDialogProps {
  readonly project: ProjectRef;
  readonly goal: Goal;
  /** The goal's id, already checked against the contract's format. */
  readonly goalId: GoalId;
  readonly onClose: () => void;
}

export function RenameGoalDialog({ project, goal, goalId, onClose }: GoalDialogProps) {
  const services = useServices();
  const action = useAction();
  const [name, setName] = useState(goal.name);
  const [error, setError] = useState<string | undefined>(undefined);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const refused = goalNameError(name);
    setError(refused);
    if (refused !== undefined) return;
    void action.run(async () => { await renameGoal(services, project, goalId, name); onClose(); });
  };
  return <Dialog title="Переименовать цель" onClose={onClose}>
    <form noValidate className="flex flex-col gap-4" onSubmit={submit}>
      <Field label="Название" value={name} onChange={(event) => setName(event.target.value)} autoComplete="off" error={error ?? action.fieldError("name")} />
      <p className="text-sm text-text-secondary">Условие цели не меняется. Чтобы изменить его, удалите цель и создайте новую.</p>
      <ActionFeedback action={action} operation="updateGoal" />
      <button type="submit" className={`${primaryButtonClass} self-start`} disabled={action.pending || action.remaining > 0}>Сохранить название</button>
    </form>
  </Dialog>;
}

export function DeleteGoalDialog({ project, goal, goalId, isPrimary, onClose, onDeleted }: GoalDialogProps & { readonly isPrimary: boolean; readonly onDeleted: () => void }) {
  const services = useServices();
  const action = useAction();
  const remove = () => void action.run(async () => { await deleteGoal(services, project, goalId); onDeleted(); onClose(); });
  return <Dialog title="Удалить цель?" onClose={onClose}>
    <div className="flex flex-col gap-4">
      <p className="text-sm">Цель «<DataText value={goal.name} />» и её отчёты пропадут. Вернуть её нельзя — только создать заново.</p>
      {isPrimary ? <p className="rounded-control border border-warning bg-warning-subtle p-3 text-sm">Это основная цель проекта: основная цель будет снята.</p> : null}
      <ActionFeedback action={action} operation="deleteGoal" />
      <button type="button" className={`${destructiveButtonClass} self-start`} disabled={action.pending || action.remaining > 0} onClick={remove}>Удалить цель</button>
    </div>
  </Dialog>;
}
