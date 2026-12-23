import { ScrollRegion } from "@/components/data/scroll-region";
import { GoalCondition } from "@/components/goals/goal-condition";
import type { components } from "@/lib/api/schema.gen";
import { FunnelBars } from "@/components/funnels/funnel-bars";
import { windowLabel } from "@/lib/funnels/funnel-draft";

/**
 * The funnel report (`getFunnelReport`, 4-02 S7; metrics.md «Воронка»): per
 * step the visitor-days that reached it — an estimate — the loss to the
 * previous step and the share of the first, drawn as bars above the table;
 * the conversion as one plain sentence. A missing conversion says why and is never shown as a zero: data
 * unavailable, a foreign timezone, or no one who started.
 */

type FunnelResult = components["schemas"]["FunnelResult"];
type FunnelSteps = NonNullable<FunnelResult["steps"]>;

const integer = new Intl.NumberFormat("ru-RU", { maximumFractionDigits: 0 });
const percent = new Intl.NumberFormat("ru-RU", { style: "percent", maximumFractionDigits: 1 });
export const LOW_SAMPLE_VISITORS = 30;

const shareOf = (part: number, whole: number): string => (whole === 0 ? "—" : percent.format(part / whole));

const MISSING_TEXT: Readonly<Record<NonNullable<FunnelResult["reason"]>, { readonly title: string; readonly text: string }>> = {
  data_unavailable: { title: "Данные недоступны", text: "За этот период данных нет — это не ноль. Выберите другой период." },
  timezone_differs_from_project: { title: "Данные недоступны", text: "Часовой пояс отчёта отличается от пояса проекта: посетители по дням в нём не считаются. Выберите пояс проекта." },
  no_denominator: { title: "Конверсия не считается", text: "Конверсия не считается: никто не начал воронку за период." },
};

function StepsTable({ steps }: { readonly steps: FunnelSteps }) {
  const first = steps[0]?.visitors ?? 0;
  return <ScrollRegion label="шаги воронки" hint>
    <table aria-label="Шаги воронки" className="tabular w-full text-sm">
      <thead><tr className="text-left text-xs text-text-secondary">
        <th scope="col" className="py-2 pr-2 align-bottom sm:pr-4">Шаг</th>
        <th scope="col" className="py-2 pl-3 text-right sm:pl-4 align-bottom">Дошли</th>
        <th scope="col" className="py-2 pl-3 text-right sm:pl-4 align-bottom">Потери к предыдущему</th>
        <th scope="col" className="py-2 pl-3 text-right sm:pl-4 align-bottom">Доля от первого шага</th>
      </tr></thead>
      <tbody>{steps.map((step) => <tr key={step.index} className="border-t border-border align-top">
        <th scope="row" className="min-w-28 max-w-80 py-2 pr-2 sm:min-w-36 sm:pr-4 text-left font-normal">
          <span className="text-text-secondary">{step.index}.</span> <GoalCondition match={step.match} />
        </th>
        <td className="py-2 pl-3 text-right sm:pl-4">{integer.format(step.visitors)}</td>
        <td className="py-2 pl-3 text-right sm:pl-4">{step.dropoff === undefined ? "—" : `−${integer.format(step.dropoff)}`}</td>
        <td className="py-2 pl-3 text-right sm:pl-4">{shareOf(step.visitors, first)}</td>
      </tr>)}</tbody>
    </table>
  </ScrollRegion>;
}

function Conversion({ result }: { readonly result: FunnelResult }) {
  const { conversion_rate: rate, numerator, denominator, low_sample: isLowSample, reason } = result;
  if (rate === null) return <p className="text-sm">{reason === undefined ? "Конверсия не считается." : MISSING_TEXT[reason].text}</p>;
  const counts = numerator === undefined || denominator === undefined ? "" : `: ${integer.format(numerator)} из ${integer.format(denominator)}`;
  return <div className="flex flex-col gap-1 text-sm">
    <p className="text-lg font-semibold">{percent.format(rate)} дошли до конца{counts}</p>
    {isLowSample === true ? <p className="text-text-secondary">Мало данных: начали меньше {LOW_SAMPLE_VISITORS} посетителей, конверсия неустойчива.</p> : null}
  </div>;
}

export function FunnelReport({ result }: { readonly result: FunnelResult }) {
  const context = <p className="text-xs text-text-secondary">Посетители считаются по дням: тот, кто пришёл в три разных дня, учтён трижды, поэтому это оценка, а не число людей. Окно: {windowLabel(result.window).toLowerCase()}.</p>;
  if (result.steps === null) {
    const missing = MISSING_TEXT[result.reason ?? "data_unavailable"];
    return <div className="flex flex-col gap-2 text-sm">
      {context}
      <p className="font-semibold">{missing.title}</p>
      <p>{missing.text}</p>
    </div>;
  }
  return <div className="flex min-w-0 flex-col gap-4">
    {context}
    <Conversion result={result} />
    <FunnelBars steps={result.steps} />
    <StepsTable steps={result.steps} />
  </div>;
}
