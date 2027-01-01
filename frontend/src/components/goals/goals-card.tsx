"use client";

import Link from "next/link";
import { useId } from "react";

import { linkButtonClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { SERVER_CONVERSION_TEXT, SERVER_CONVERSION_TITLE } from "@/components/goals/goals-report";
import { MetricValue, reasonLabel } from "@/components/reports/metric";
import { CARD_LIMIT } from "@/components/reports/report-card";
import { ReportBlock, type ReportBlockProps } from "@/components/reports/report-block";
import type { components } from "@/lib/api/schema.gen";
import type { ProjectScope } from "@/lib/query/keys";
import { useReport, type ReportParams } from "@/lib/reports/report-queries";
import type { Metric, Report } from "@/lib/reports/types";
import { parseGoalId, type GoalId } from "@/lib/url/ids";

/**
 * The goals card of the overview (4-02 S9): a compact `getGoalsReport` of the
 * screen's period, comparison and filters — the goal itself is not sent, the
 * card lists them all. Up to ten goals with their events and conversion; a
 * server goal has no conversion of visitors. A click on a goal chooses it for
 * the whole screen, a click on the chosen one takes it away; «Все цели» opens
 * the goals screen in the same context.
 */

type GoalRow = components["schemas"]["GoalsResult"]["rows"][number];

export interface GoalsCardProps extends Pick<ReportBlockProps, "filters" | "onResetFilters" | "onShowPeriod"> {
  readonly scope: ProjectScope;
  readonly params: ReportParams;
  readonly compare: boolean;
  readonly selectedGoal: GoalId | null;
  readonly onSelectGoal: (goal: GoalId | null) => void;
  /** The goals screen with the current context. */
  readonly goalsHref: string;
}

const metricOf = (row: GoalRow, key: Metric["key"]): Metric | undefined => row.metrics.find((metric) => metric.key === key);

function GoalButton({ row, isSelected, onSelect }: { readonly row: GoalRow; readonly isSelected: boolean; readonly onSelect: (goal: GoalId | null) => void }) {
  const goalId = parseGoalId(row.goal_id);
  const name = <DataText value={row.name} className="[overflow-wrap:anywhere]" />;
  if (goalId === null) return name;
  return <button type="button" aria-pressed={isSelected} onClick={() => onSelect(isSelected ? null : goalId)}
    className={`min-h-11 text-left underline-offset-4 hover:underline ${isSelected ? "font-semibold" : ""}`}>
    <span className="sr-only">Выбрать цель</span>{" "}{name}
  </button>;
}

/** A conversion that has no value says why in the same quiet style as a server goal's, not as a bold number. */
function Conversion({ row, compare }: { readonly row: GoalRow; readonly compare: boolean }) {
  if (row.source_class === "trusted_server") return <span className="text-text-secondary" title={SERVER_CONVERSION_TITLE}>{SERVER_CONVERSION_TEXT}</span>;
  const metric = metricOf(row, "conversion_rate");
  if (metric !== undefined && metric.value === null) return <span className="text-text-secondary">{reasonLabel(metric.reason)}</span>;
  return <MetricValue metric={metric} compare={compare} />;
}

function GoalRows({ rows, compare, selectedGoal, onSelectGoal }: { readonly rows: readonly GoalRow[]; readonly compare: boolean; readonly selectedGoal: GoalId | null; readonly onSelectGoal: GoalsCardProps["onSelectGoal"] }) {
  return <div role="region" aria-label="Таблица: цели за период" tabIndex={0} className="max-w-full overflow-x-auto">
    <table aria-label="Цели за период" className="tabular w-full text-sm">
      <thead><tr className="text-left text-xs text-text-secondary">
        <th scope="col" className="py-2 pr-3">Цель</th>
        <th scope="col" className="py-2 pl-3 text-right">Достижения</th>
        <th scope="col" className="py-2 pl-3 text-right">Конверсия</th>
      </tr></thead>
      <tbody>{rows.slice(0, CARD_LIMIT).map((row) => <tr key={row.goal_id} className="border-t border-border align-top">
        <th scope="row" className="relative min-w-28 max-w-56 py-1 pr-3 text-left font-normal">
          <GoalButton row={row} isSelected={row.goal_id === selectedGoal} onSelect={onSelectGoal} />
        </th>
        <td className="min-w-24 py-2 pl-3 text-right"><MetricValue metric={metricOf(row, "goal_events")} compare={compare} /></td>
        <td className="whitespace-nowrap py-2 pl-3 text-right"><Conversion row={row} compare={compare} /></td>
      </tr>)}</tbody>
    </table>
  </div>;
}

export function GoalsCard({ scope, params, compare, selectedGoal, onSelectGoal, goalsHref, ...blockProps }: GoalsCardProps) {
  const titleId = useId();
  const { range, timezone, filters } = params;
  const query = useReport(scope, { operation: "goals", params: { range, timezone, compare: params.compare, filters } });
  const render = (report: Report) => {
    const rows = report.data.goals?.rows ?? [];
    return rows.length === 0 ? <p className="text-sm">В проекте пока нет целей.</p>
      : <GoalRows rows={rows} compare={compare} selectedGoal={selectedGoal} onSelectGoal={onSelectGoal} />;
  };
  return <section className="report-panel flex min-w-0 flex-col gap-3" aria-labelledby={titleId} aria-busy={query.isFetching}>
    <div className="flex flex-wrap items-baseline justify-between gap-3">
      <h2 id={titleId} className="report-heading">Цели</h2>
      <Link href={goalsHref} className={linkButtonClass}>Все цели</Link>
    </div>
    <ReportBlock query={query} loading={{ kind: "portfolio", label: "Загрузка целей" }} render={render} isEmpty={() => false} countsTowardEmptyScreen={false} {...blockProps} />
  </section>;
}
