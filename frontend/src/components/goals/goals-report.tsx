import { primaryButtonClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { GoalCondition } from "@/components/goals/goal-condition";
import { MetricValue } from "@/components/reports/metric";
import type { components } from "@/lib/api/schema.gen";
import type { Metric } from "@/lib/reports/types";

/**
 * The goals report (`getGoalsReport`, 4-02 S6): every goal of the project is a
 * row. Browser goals show events and the conversion with its numerator and
 * denominator; server goals are a group of their own — confirmed by the
 * server, without a conversion of visitors — so they never mix with clicks.
 * The condition comes from `listGoals`, joined by id.
 */

type Schemas = components["schemas"];
type GoalRow = Schemas["GoalsResult"]["rows"][number];
type Goal = Schemas["Goal"];

const integer = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 0 });
/** A server goal's events have no visitor, so its conversion is not counted by design: said quietly, not as missing data. */
export const SERVER_CONVERSION_TEXT = "Не считается";
export const SERVER_CONVERSION_TITLE = "У событий серверной цели нет посетителя, поэтому конверсия не считается";

const metricOf = (row: GoalRow, key: Metric["key"]): Metric | undefined => row.metrics.find((metric) => metric.key === key);

function Conversion({ metric, compare }: { readonly metric: Metric | undefined; readonly compare: boolean }) {
  return <div className="flex flex-col items-end gap-1">
    <MetricValue metric={metric} compare={compare} />
    {metric?.numerator === undefined || metric.denominator === undefined ? null
      : <span className="tabular text-xs text-text-secondary">{integer.format(metric.numerator)} из {integer.format(metric.denominator)} посетителей по дням</span>}
  </div>;
}

function Condition({ goal }: { readonly goal: Goal | undefined }) {
  return goal === undefined ? <span className="text-text-secondary">Условие недоступно</span> : <GoalCondition match={goal.match} />;
}

interface GroupProps {
  readonly label: string;
  readonly rows: readonly GoalRow[];
  readonly goals: ReadonlyMap<string, Goal>;
  readonly compare: boolean;
}

function GoalGroup({ label, rows, goals, compare }: GroupProps) {
  const isServer = rows[0]?.source_class === "trusted_server";
  return <div role="region" aria-label={`Таблица: ${label}`} tabIndex={0} className="max-w-full overflow-x-auto">
    <table aria-label={label} className="tabular w-full text-sm">
      <thead><tr className="text-left text-xs text-text-secondary">
        <th scope="col" className="py-2 pr-4">Цель</th>
        <th scope="col" className="py-2 pr-4">Условие</th>
        <th scope="col" className="py-2 pl-4 text-right">Достижения цели</th>
        <th scope="col" className="py-2 pl-4 text-right">Конверсия</th>
      </tr></thead>
      <tbody>{rows.map((row) => <tr key={row.goal_id} className="border-t border-border align-top">
        <th scope="row" className="min-w-36 max-w-64 py-2 pr-4 text-left font-normal"><DataText value={row.name} className="[overflow-wrap:anywhere]" /></th>
        <td className="min-w-36 max-w-64 py-2 pr-4 text-text-secondary"><Condition goal={goals.get(row.goal_id)} /></td>
        <td className="py-2 pl-4 text-right"><MetricValue metric={metricOf(row, "goal_events")} compare={compare} /></td>
        <td className="py-2 pl-4 text-right">{isServer ? <span className="text-text-secondary" title={SERVER_CONVERSION_TITLE}>{SERVER_CONVERSION_TEXT}</span> : <Conversion metric={metricOf(row, "conversion_rate")} compare={compare} />}</td>
      </tr>)}</tbody>
    </table>
  </div>;
}

export interface GoalsReportProps {
  readonly result: Schemas["GoalsResult"];
  /** The project's goals by id, for the conditions; empty while the list is missing. */
  readonly goals: ReadonlyMap<string, Goal>;
  readonly compare: boolean;
  /** «Создать цель» under «Пусто»; null for someone who cannot create goals. */
  readonly onCreate: (() => void) | null;
}

export function GoalsReport({ result, goals, compare, onCreate }: GoalsReportProps) {
  if (result.rows.length === 0) {
    return <div className="flex flex-col gap-3 text-sm">
      <p>В проекте пока нет целей.</p>
      {onCreate === null ? null : <button type="button" className={`${primaryButtonClass} self-start`} onClick={onCreate}>Создать цель</button>}
    </div>;
  }
  const browser = result.rows.filter((row) => row.source_class === "public_browser");
  const server = result.rows.filter((row) => row.source_class === "trusted_server");
  return <div className="flex min-w-0 flex-col gap-5">
    {browser.length === 0 ? null : <div className="flex flex-col gap-2">
      <h3 className="text-sm font-semibold">Браузерные цели</h3>
      <p className="text-xs text-text-secondary">Конверсия — доля посетителей (по дням), достигших цели: человек, пришедший в разные дни, учитывается каждый раз.</p>
      <GoalGroup label="Браузерные цели" rows={browser} goals={goals} compare={compare} />
    </div>}
    {server.length === 0 ? null : <div className="flex flex-col gap-2">
      <h3 className="text-sm font-semibold">Подтверждено сервером</h3>
      <p className="text-xs text-text-secondary">Серверные конверсии не смешиваются с браузерными: у серверных событий нет данных о посетителях, поэтому считаются только достижения.</p>
      <GoalGroup label="Серверные цели" rows={server} goals={goals} compare={compare} />
    </div>}
  </div>;
}
