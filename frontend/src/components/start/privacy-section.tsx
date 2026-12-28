import { SectionHeading, SectionText } from "@/components/start/section-parts";

/** docs/contracts/privacy.md, «Данные, которые никогда не сохраняются». */
const KEPT_INSTEAD = [
  { data: "IP-адрес", kept: "Ничего" },
  { data: "Строка User-Agent", kept: "Браузер и ОС с основным номером версии, тип устройства" },
  { data: "Адрес сайта, с которого пришли", kept: "Домен и название источника" },
  { data: "Параметры в адресе страницы", kept: "Только UTM-метки и ref" },
  { data: "Cookies, localStorage, содержимое форм", kept: "Ничего: счётчик их не использует" },
  { data: "Страна и город", kept: "Ничего: не определяются" },
] as const;

export function PrivacySection() {
  return <section aria-labelledby="privacy" className="bg-surface-raised">
    <div className="mx-auto max-w-[73rem] px-4 py-16 sm:px-8 sm:py-24">
      <SectionHeading id="privacy">Что остаётся от визита</SectionHeading>
      <SectionText>Браузерный счётчик не читает и не пишет cookies и не использует хранилище браузера. Отчёты показывают только сводные числа: посмотреть отдельного человека нельзя.</SectionText>
      <table className="mt-10 w-full text-left text-[0.9375rem] leading-[1.5]">
        <caption className="sr-only">Данные о визите и что из них сохраняется</caption>
        <thead><tr className="text-sm text-text-secondary">
          <th scope="col" className="w-1/2 pb-3 pr-6 font-medium">Данные</th>
          <th scope="col" className="pb-3 font-medium">Сохраняется</th>
        </tr></thead>
        <tbody>{KEPT_INSTEAD.map(({ data, kept }) => <tr key={data} className="border-t border-control-border/45 align-top">
          <th scope="row" className="py-3.5 pr-6 font-semibold">{data}</th>
          <td className="py-3.5">{kept}</td>
        </tr>)}</tbody>
      </table>
      <div className="mt-10 grid gap-x-16 gap-y-7 text-base leading-[1.6] text-text-secondary md:grid-cols-2">
        <p>Чтобы посчитать посетителей за день, сервер вычисляет хеш из IP-адреса, User-Agent и случайного значения, которое меняется каждый день и потом удаляется. Поэтому посетители — это оценка: кто пришёл в два разных дня, посчитан дважды.</p>
        <p>Адреса страниц и свойства событий проверяются до сохранения. Найденные email, телефоны и номера карт заменяются меткой.</p>
      </div>
    </div>
  </section>;
}
