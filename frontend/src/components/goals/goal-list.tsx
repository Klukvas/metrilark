"use client";

import type { ReactNode } from "react";

import { primaryButtonClass, quietDestructiveButtonClass, rowActionButtonClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { GoalCondition } from "@/components/goals/goal-condition";
import { ActionFeedback } from "@/components/management/ui";
import { DataBlock, type DataQuery } from "@/components/reports/data-block";
import { useAction } from "@/lib/actions/use-action";
import type { components } from "@/lib/api/schema.gen";
import { isBrowserGoal } from "@/lib/goals/goal-draft";
import { setPrimaryGoal } from "@/lib/goals/goal-mutations";
import type { ProjectRef } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import { parseGoalId, type GoalId } from "@/lib/url/ids";

/**
 * The project's goals with what an owner or admin may do to them (4-02 S6):
 * create, rename, delete, and choose the primary goal (`updateProject`,
 * `primary_goal_id`; R11 — no `If-Match`). Only a browser goal can be primary.
 * A viewer reads the same list without any action; the server checks the role
 * of every change anyway.
 */

type Schemas = components["schemas"];
type Goal = Schemas["Goal"];

export interface GoalListProps {
  readonly project: ProjectRef;
  readonly goals: DataQuery<Schemas["GoalList"]>;
  readonly primaryGoalId: string | null;
  readonly canManage: boolean;
  readonly onCreate: () => void;
  readonly onRename: (goal: Goal, goalId: GoalId) => void;
  readonly onDelete: (goal: Goal, goalId: GoalId) => void;
}

/** A row button: the action is visible, the goal it acts on is read out. */
function RowButton({ action, goal, className, disabled, onClick }: {
  readonly action: string; readonly goal: Goal; readonly className: string; readonly disabled?: boolean; readonly onClick: () => void;
}) {
  return <button type="button" className={className} disabled={disabled} onClick={onClick}>
    {action}{" "}<span className="sr-only">цель <DataText value={goal.name} /></span>
  </button>;
}

interface ItemProps extends Omit<GoalListProps, "goals" | "onCreate"> {
  readonly goal: Goal;
  readonly isBusy: boolean;
  readonly onPrimary: (goalId: GoalId | null) => void;
}

function PrimaryControl({ goal, goalId, isPrimary, isBusy, onPrimary }: { readonly goal: Goal; readonly goalId: GoalId; readonly isPrimary: boolean; readonly isBusy: boolean; readonly onPrimary: ItemProps["onPrimary"] }) {
  if (isPrimary) return <RowButton action="Снять основную" goal={goal} className={rowActionButtonClass} disabled={isBusy} onClick={() => onPrimary(null)} />;
  if (!isBrowserGoal(goal.match)) return <span className="text-xs text-text-secondary">Серверная цель не может быть основной.</span>;
  return <RowButton action="Сделать основной" goal={goal} className={rowActionButtonClass} disabled={isBusy} onClick={() => onPrimary(goalId)} />;
}

function GoalItem({ goal, primaryGoalId, canManage, isBusy, onPrimary, onRename, onDelete }: ItemProps) {
  const goalId = parseGoalId(goal.id);
  const isPrimary = goal.id === primaryGoalId;
  // One compact row, like a project's row: the primary choice, then rename and a quiet delete (the dialog asks for the rest).
  const actions: ReactNode = !canManage || goalId === null ? null : <div className="flex flex-wrap items-center gap-x-2 gap-y-2">
    <PrimaryControl goal={goal} goalId={goalId} isPrimary={isPrimary} isBusy={isBusy} onPrimary={onPrimary} />
    <RowButton action="Переименовать" goal={goal} className={rowActionButtonClass} onClick={() => onRename(goal, goalId)} />
    <RowButton action="Удалить" goal={goal} className={quietDestructiveButtonClass} onClick={() => onDelete(goal, goalId)} />
  </div>;
  return <li className="flex flex-col gap-2 border-t border-border py-3 first:border-t-0">
    <div className="flex min-w-0 flex-col gap-1">
      <DataText value={goal.name} className="font-semibold [overflow-wrap:anywhere]" />
      <span className="text-sm text-text-secondary"><GoalCondition match={goal.match} /></span>
      {isPrimary ? <span className="self-start rounded-control border border-selected-indicator px-2 py-0.5 text-xs">Основная цель</span> : null}
    </div>
    {actions}
  </li>;
}

export function GoalList({ project, goals, primaryGoalId, canManage, onCreate, onRename, onDelete }: GoalListProps) {
  const services = useServices();
  const action = useAction();
  const primaryError = action.fieldError("primary_goal_id");
  const choosePrimary = (goalId: GoalId | null) => void action.run(async () => { await setPrimaryGoal(services, project, goalId); });
  const render = (list: Schemas["GoalList"]) => <ul className="flex flex-col">
    {list.items.map((goal) => <GoalItem key={goal.id} goal={goal} project={project} primaryGoalId={primaryGoalId} canManage={canManage}
      isBusy={action.pending || action.remaining > 0} onPrimary={choosePrimary} onRename={onRename} onDelete={onDelete} />)}
  </ul>;
  return <section className="report-panel flex flex-col gap-3" aria-labelledby="goal-list-title">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <h2 id="goal-list-title" className="report-heading">Цели проекта</h2>
      {canManage ? <button type="button" className={primaryButtonClass} onClick={onCreate}>Создать цель</button> : null}
    </div>
    <p className="text-xs text-text-secondary">Основная цель — браузерная; её конверсия видна в портфеле.</p>
    {canManage ? null : <p className="text-xs text-text-secondary">Цели и основную цель меняют владелец и администраторы.</p>}
    {primaryError === undefined ? <ActionFeedback action={action} operation="updateProject" /> : <p role="alert" className="text-sm text-danger">{primaryError}</p>}
    <DataBlock query={goals} loading={{ kind: "portfolio", label: "Загрузка списка целей" }} render={render} isEmpty={(list) => list.items.length === 0}
      empty={<p className="text-sm text-text-secondary">Целей пока нет.</p>} />
  </section>;
}
