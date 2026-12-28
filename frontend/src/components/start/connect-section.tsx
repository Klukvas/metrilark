import { BROWSER_SAMPLE, KEY_PLACEHOLDER, PROJECT_PLACEHOLDER, SERVER_EVENT_PLACEHOLDERS, SERVER_SAMPLE } from "@/components/start/connect-samples";
import { CodeSample, PageSection, SectionHeading } from "@/components/start/section-parts";

const STEPS = [
  { title: "Зарегистрируйтесь", text: "Укажите email и откройте ссылку из письма. Пароль вы зададите там же." },
  { title: "Создайте проект", text: "Сначала организация, в ней проект: один сайт или приложение. По часовому поясу проекта считаются дни в отчётах." },
  { title: "Вставьте код", text: "Кабинет покажет готовый тег с идентификатором вашего проекта. Добавьте его в <head> каждой страницы. На том же экране видно, принимаются ли события." },
] as const;

export function ConnectSection() {
  return <PageSection id="connect" className="grid gap-10 lg:grid-cols-[5fr_7fr] lg:gap-16">
    <div>
      <SectionHeading id="connect">Как подключить сайт</SectionHeading>
      <ol className="mt-7 flex list-decimal flex-col gap-6 pl-6 marker:font-bold marker:text-primary">
        {STEPS.map(({ title, text }) => <li key={title} className="pl-2">
          <h3 className="text-lg font-bold">{title}</h3>
          <p className="mt-1 text-base leading-[1.55] text-text-secondary">{text}</p>
        </li>)}
      </ol>
    </div>
    <div className="flex min-w-0 flex-col gap-8">
      <CodeSample title="Счётчик на сайте" label="Пример тега счётчика" code={BROWSER_SAMPLE} />
      <CodeSample title="Событие с вашего сервера" label="Пример запроса с сервера" code={SERVER_SAMPLE} />
      <p className="-mt-3 text-sm text-text-secondary wrap-anywhere">В примерах стоят заглушки: адрес ingest.example, {PROJECT_PLACEHOLDER}, {KEY_PLACEHOLDER}, {SERVER_EVENT_PLACEHOLDERS.event_id} и {SERVER_EVENT_PLACEHOLDERS.occurred_at}, а значение integrity сокращено. Кабинет покажет тег с настоящими значениями, серверный ключ выпускают в настройках проекта. UUID и время у каждого события свои, событие старше 72 часов сервер не примет.</p>
    </div>
  </PageSection>;
}
