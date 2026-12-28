import { FunnelBars } from "@/components/funnels/funnel-bars";
import { SERVER_CONVERSION_TEXT } from "@/components/goals/goals-report";
import { valueLabel } from "@/components/reports/metric";
import { SAMPLE_FUNNEL_STEPS, SAMPLE_GOALS, SAMPLE_PERIOD } from "@/components/start/sample-data";
import { PageSection, ProductFigure, SectionHeading, SectionText } from "@/components/start/section-parts";

/** The goals card of the overview, without its links. */
function GoalsTable() {
  return <table className="tabular w-full text-sm max-[359px]:text-xs">
    <thead><tr className="text-left text-xs text-text-secondary">
      <th scope="col" className="py-2 pr-4 max-[359px]:pr-2">Цель</th>
      <th scope="col" className="py-2 pl-4 max-[359px]:pl-2 text-right">Достижения</th>
      <th scope="col" className="py-2 pl-4 max-[359px]:pl-2 text-right">Конверсия</th>
    </tr></thead>
    <tbody>{SAMPLE_GOALS.map(({ name, events, conversion }) => <tr key={name} className="border-t border-border align-top">
      <th scope="row" className="py-2 pr-4 max-[359px]:pr-2 text-left font-normal">{name}</th>
      <td className="py-2 pl-4 max-[359px]:pl-2 text-right font-semibold">{valueLabel(events)}</td>
      <td className={`py-2 pl-4 max-[359px]:pl-2 text-right ${conversion === null ? "text-text-secondary" : "font-semibold"}`}>{conversion === null ? SERVER_CONVERSION_TEXT : valueLabel(conversion, "fraction")}</td>
    </tr>)}</tbody>
  </table>;
}

export function FunnelsSection() {
  return <PageSection id="funnels" className="grid gap-10 lg:grid-cols-[5fr_7fr] lg:grid-rows-[auto_1fr] lg:gap-x-16 lg:gap-y-8">
    <div>
      <SectionHeading id="funnels">На каком шаге уходят</SectionHeading>
      <SectionText>Воронка собирает от двух до восьми шагов по порядку: просмотры страниц и события в браузере. Видно, сколько посетителей дошло до каждого шага и сколько потерялось перед ним.</SectionText>
      <SectionText>Отдельное действие можно сделать целью: просмотр страницы оплаты или событие регистрации. Для цели считаются достижения, а для действий в браузере ещё и конверсия.</SectionText>
    </div>
    <ProductFigure title="От тарифов до регистрации" note={SAMPLE_PERIOD} caption="Воронка из четырёх шагов: от страницы тарифов до завершённой регистрации, с потерями на каждом шаге." className="lg:col-start-2 lg:row-span-2 lg:row-start-1">
      <FunnelBars steps={SAMPLE_FUNNEL_STEPS} />
    </ProductFigure>
    <ProductFigure title="Цели" note={SAMPLE_PERIOD} caption="Цели: регистрация в браузере и оплата, подтверждённая сервером.">
      <GoalsTable />
    </ProductFigure>
  </PageSection>;
}
