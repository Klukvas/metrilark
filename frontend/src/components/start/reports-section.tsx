import { BreakdownTable } from "@/components/reports/breakdown-table";
import { SAMPLE_PAGES, SAMPLE_PERIOD, SAMPLE_SOURCES } from "@/components/start/sample-data";
import { PageSection, ProductFigure, SectionHeading, SectionText } from "@/components/start/section-parts";

const DETAILS = [
  { term: "Период", text: "Сегодня, 7 дней, 31 день, 90 дней, 12 месяцев или свои даты. Можно сравнить с прошлым периодом." },
  { term: "Фильтры", text: "Нажмите на источник или страницу, и отчёт пересчитается только по ним." },
  { term: "Кампании", text: "UTM-метки из адреса страницы собираются в отдельный отчёт." },
  { term: "Устройства", text: "Компьютер, телефон или планшет, браузер и операционная система." },
  { term: "Недавняя активность", text: "Просмотры по минутам за последние 30 минут." },
  { term: "Несколько проектов", text: "Все проекты организации в одной таблице с общим итогом." },
] as const;

export function ReportsSection() {
  return <PageSection id="reports">
    <SectionHeading id="reports">Откуда приходят и что читают</SectionHeading>
    <SectionText>Источники, страницы и устройства за выбранный период. Отдельно видно, с каких страниц начинают и на каких заканчивают.</SectionText>
    <div className="mt-10 grid gap-8 md:grid-cols-2">
      <ProductFigure title="Источники" note={SAMPLE_PERIOD} caption="Источники: посетители с поиска, из мессенджеров, с других сайтов и прямые заходы.">
        <BreakdownTable breakdown={SAMPLE_SOURCES} compare={false} />
      </ProductFigure>
      <ProductFigure title="Страницы" note={SAMPLE_PERIOD} caption="Страницы: сколько раз открывали каждую.">
        <BreakdownTable breakdown={SAMPLE_PAGES} compare={false} />
      </ProductFigure>
    </div>
    <dl className="mt-12 grid gap-x-12 gap-y-7 sm:grid-cols-2 lg:grid-cols-3">
      {DETAILS.map(({ term, text }) => <div key={term}>
        <dt className="font-bold">{term}</dt>
        <dd className="mt-1 text-[0.9375rem] leading-[1.5] text-text-secondary">{text}</dd>
      </div>)}
    </dl>
  </PageSection>;
}
