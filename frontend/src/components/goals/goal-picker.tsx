"use client";

import { useId } from "react";

import { secondaryButtonClass } from "@/components/controls";
import { goalOptionLabel } from "@/components/goals/goal-option";
import { useGoals } from "@/lib/goals/goal-queries";
import type { ProjectRef } from "@/lib/query/keys";
import { parseGoalId } from "@/lib/url/ids";
import { withGoal, type ReportState } from "@/lib/url/report-state";

/**
 * «Цель» in the context row of the overview (4-02 S9, D8 of 4-01): the
 * project's goals and «Без цели». The choice goes to the URL, where the KPI of
 * the conversion picks it up. A goal of the URL the list does not have stays
 * selected as «Цель не найдена»: the report's 404 decides, and R10 drops it.
 */

const controlClass = "min-h-11 rounded-control border border-control-border bg-surface px-2 py-1.5 text-sm";

/** The goal of the URL while the list cannot vouch for it. */
function unlistedLabel(goals: { readonly isPending: boolean; readonly isSuccess: boolean }): string {
  if (goals.isPending) return "Загрузка целей";
  return goals.isSuccess ? "Цель не найдена" : "Выбранная цель";
}

export interface GoalPickerProps {
  readonly project: ProjectRef;
  readonly state: ReportState;
  readonly onChange: (next: ReportState) => void;
}

export function GoalPicker({ project, state, onChange }: GoalPickerProps) {
  const id = useId();
  const goals = useGoals(project);
  const items = goals.data?.items ?? [];
  const isKnown = state.goal === null || items.some((goal) => goal.id === state.goal);
  const choose = (value: string) => onChange(withGoal(state, value === "" ? null : parseGoalId(value)));

  // A long goal name widens a select to its option: the row's width caps it on a phone, a fixed width from md up keeps the
  // context bar one row at 1440 (the select clips a long name; the open list shows it whole). The label sits beside it there.
  return <div className="flex min-w-0 max-w-full flex-col gap-1">
    <div className="flex min-w-0 max-w-full flex-col gap-1 md:flex-row md:items-center md:gap-2">
      <label htmlFor={id} className="text-xs text-text-secondary md:text-sm">Цель</label>
      <select id={id} className={`${controlClass} max-w-full md:w-36`} value={state.goal ?? ""} disabled={goals.isPending} aria-busy={goals.isPending}
        onChange={(event) => choose(event.target.value)}>
        <option value="">Без цели</option>
        {state.goal !== null && !isKnown ? <option value={state.goal} disabled>{unlistedLabel(goals)}</option> : null}
        {items.map((goal) => <option key={goal.id} value={goal.id}>{goalOptionLabel(goal)}</option>)}
      </select>
    </div>
    {goals.isSuccess && items.length === 0 ? <p className="text-xs text-text-secondary">Целей пока нет — их создают на экране «Цели».</p> : null}
    {goals.isError ? <div role="alert" className="flex flex-wrap items-center gap-2 text-xs">
      <span>Не удалось загрузить цели.</span>
      <button type="button" className={secondaryButtonClass} onClick={() => void goals.refetch()}>Повторить загрузку целей</button>
    </div> : null}
  </div>;
}
