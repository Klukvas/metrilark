import { SOURCE_LABELS } from "@/components/events/event-table";
import { BreakdownTable, type BreakdownColumn } from "@/components/reports/breakdown-table";
import { SAMPLE_EVENTS, SAMPLE_PERIOD, SERVER_EVENTS } from "@/components/start/sample-data";
import { PageSection, ProductFigure, SectionHeading, SectionText } from "@/components/start/section-parts";

const COLUMNS: readonly BreakdownColumn[] = [{
  key: "source", header: "Источник",
  cell: (row) => row.kind === "value" && SERVER_EVENTS.has(row.value) ? SOURCE_LABELS.trusted_server : SOURCE_LABELS.public_browser,
}];

export function EventsSection() {
  return <PageSection id="events" className="grid gap-10 lg:grid-cols-[7fr_5fr] lg:gap-16">
    <div className="lg:order-2">
      <SectionHeading id="events">События из браузера и с сервера</SectionHeading>
      <SectionText>Нажатие кнопки или регистрацию отправит страница. Оплату можно подтвердить с вашего сервера: для этого у проекта есть отдельный ключ, который не попадает в браузер.</SectionText>
      <SectionText>Если передать номер заказа, повторная отправка в течение семи дней не посчитается второй раз.</SectionText>
    </div>
    <ProductFigure title="События" note={SAMPLE_PERIOD} caption="События: сколько раз случилось каждое и откуда пришло: из браузера или с сервера.">
      <BreakdownTable breakdown={SAMPLE_EVENTS} compare={false} extraColumns={COLUMNS} />
    </ProductFigure>
  </PageSection>;
}
