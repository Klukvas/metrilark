# Browser SDK 0.1.0

Браузерный трекер Metrilark (тикет 2-04): pageview обычной навигации и SPA, ручные события, очистка URL/PII и ограниченная очередь в памяти, без cookies и storage. Проверен против локального макета ingestion, который повторяет контракт `ingestEvents`; сквозная проверка против настоящего `ingest` — после 2-32. История подготовки — коммит `04f555da2` и раньше.

Node 24, pnpm 12.18.0, runtime dependencies отсутствуют. Установить зависимости: `pnpm install --frozen-lockfile`, используя обычный глобальный pnpm store.

```ts
import { createTracker } from '@metrilark/browser';

const tracker = createTracker({
  project: 'mlk_prod_pk_ПУБЛИЧНЫЙ_ID', // заменить полным PublicId из кабинета
  endpoint: 'https://ingest.example/v1/events',
  mode: 'auto',
  onResult: notice => { /* status, code, event_id; без payload */ },
});
tracker.track('signup', { plan: 'pro' });
```

Для подключения скриптом скопируйте настоящий PublicId и SRI из `dist/manifest.json`:

```html
<script async src="https://ingest.example/js/v0.1.0/script.js"
  integrity="SRI_ИЗ_MANIFEST" crossorigin="anonymous"
  data-project="ПОЛНЫЙ_PUBLIC_ID"
  data-endpoint="https://ingest.example/v1/events"
  data-mode="auto"></script>
```

`data-project` обязателен. Без `data-endpoint` используется `/v1/events` на origin скрипта. Только `data-mode="manual"` выключает автоматические pageview, остальные значения означают `auto`. Скрипт публикует tracker как `window.metrilark`. Если в `window.metrilark` уже есть tracker (скрипт вставлен дважды, например вручную и через tag manager), вторая копия ничего не запускает; элемент с `id="metrilark"` этому не мешает. Ошибку конфигурации тега (нет `src` и `data-endpoint`, неверный `data-project`) скрипт не выбрасывает в страницу и молча не стартует; npm API бросает `invalid_project` и `invalid_endpoint`. Доступны versioned `/js/v0.1.0/script.js` и alias `/js/script.js`; оба артефакта идентичны и подходят для SRI. После обновления alias фиксированный SRI перестанет совпадать; для долговечного pin используйте versioned путь. Реальная раздача и кеширование на двух узлах остаются внешней проверкой.

API: `track(name, properties?)` и `pageview()` возвращают UUIDv7 либо `undefined` при отказе; `flush()` отправляет один готовый пакет и планирует остальные; если запрос уже идёт, офлайн или действует пауза сервера, он ничего не отправляет и сразу возвращается, поэтому доставку не гарантирует; `destroy()` снимает подписки и отбрасывает очередь с уведомлением. `onResult` получает проверенные per-event результаты, локальные `dropped`/`stopped` и предупреждения. Очереди, общая остановка проекта, таймеры и бюджет pagehide фиксируются до вызова внешнего кода; повторный вход через callback безопасен, синхронные ошибки и rejected promise/thenable из callback изолированы; `debug: true` выводит только проверенный `X-Request-Id`.

В режиме `auto` tracker собирает начальный pageview и переходы `pushState`, `replaceState`, `popstate`; URL, referrer, время и обе отметки 15-минутного бюджета фиксируются при переходе, даже если доставка ждёт других callbacks. Изменение только fragment и повтор того же URL не создают события. Подписки действуют до возврата `createTracker()`, включая создание внутри callback. В `manual` вызывайте `pageview()` после перехода собственного роутера. Несколько tracker разделяют остановку проекта только в памяти страницы, вкладки независимы. PublicId приводится к нижнему ASCII-регистру и должен совпасть с форматом `PublicId` из OpenAPI (`mlk_(prod|stg)_pk_` и 33 символа base32 Crockford), иначе `createTracker` бросает `invalid_project` и ничего не отправляет. CRC проверяет сервер. Backend keys SDK не принимает.

Основной transport — `POST /v1/events?pid=…&sdk=browser/0.1.0`, JSON-тело с `Content-Type: text/plain;charset=UTF-8`, `mode: 'cors'`, `credentials: 'omit'`, без custom headers, по финальному [контракту 2-23 / ADR-0010 §2](../../docs/adr/0010-http-headers-cors.md#2-cors-хоста-ingest) и [OpenAPI](../../docs/contracts/api.openapi.yaml). Bare `text/plain` тоже означает UTF-8 JSON; нет credentials → 401, приоритет ошибок транспорта 403→401→400→415. Redirect запрещён, Referer отключён. Endpoint — HTTPS либо HTTP localhost, строго `/v1/events`, без query, fragment и userinfo. Для чтения ответов серверу нужны `Access-Control-Allow-Origin: *` и `Access-Control-Expose-Headers: Retry-After, X-Request-Id` на всех статусах.

Очередь содержит до 1000 событий, только в памяти. Пакет ≤100 событий / 524288 UTF-8 байт, событие ≤16384 байт. Fetch повторяет неизменный сериализованный пакет и `event_id`: ≤6 попыток за 15 минут по max(wall, monotonic). Backoff — full jitter от базы 1 с с потолком 60 с; ожидание `max(Retry-After, backoff)` измеряется monotonic. `Retry-After` — только целые секунды 1–300: дата, дробь, 0 и прочее считаются отсутствующим заголовком, больше 300 — ждать 300 (общие векторы `docs/contracts/fixtures/vectors/retry_after.json`, их прогоняют оба SDK). Таймаут запроса 30 с включает чтение тела и ограничен остатком бюджета. Повторяемый отказ ставит на паузу всю очередь, а не только свой пакет: события, добавленные во время запроса, тоже ждут `Retry-After`. Пауза очереди поэтому не длиннее 300 с. Исключение — 429 диагностического запроса со `scope: ip_prefix` (лимит неудачных поисков токена): он задерживает только сам этот запрос. Диагностический 503 ставит на паузу всю очередь, даже если это 503 общего лимитера поисков токена: клиент не отличает его от перегрузки, а пауза ограничена `Retry-After` (5 с) и потолком 300 с. После `online` новые события не сокращают jitter переподключения.

Пока браузер сообщает `navigator.onLine === false`, запросы не отправляются и попытки не тратятся; бюджет 15 минут продолжает идти и ограничивает ожидание (консилиум 2-04). После события `online` очередь отправляет с jitter, а если событие потерялось, состояние сети перепроверяется раз в минуту. Ограничения: captive portal и браузеры, у которых `onLine` всегда `true`, тратят шесть попыток примерно за 30 секунд, как при обычном сбое сети. За 15 минут офлайна очередь может упереться в 1000 событий, дальше — `queue_full`.

| Ответ | Действие |
| --- | --- |
| 202 accepted / duplicate / conflict / rejected | Проверить весь результат; завершить без повтора |
| 400, 401, 403, 409, 413, 415 | Отбросить без повтора: у 400 с кодом `invalid_payload`, `invalid_occurred_at`, `event_too_old`, `hostname_not_allowed`, `event_name_blocked` или `diagnostic_token_invalid` — этот код, иначе `request_rejected` |
| 500, 501, 505 и прочие 5xx, кроме 502/503/504 | Отбросить без повтора (`server_error`): ошибка сервера, не временный отказ (ADR-0002 §11, решение владельца 2026-12-02) |
| 410 или 429 quota_exceeded | Очистить очереди проекта, остановить его tracker до перезагрузки страницы |
| 408, 499, прочие 429, 502, 503, 504, сетевая ошибка, невалидный 202 | Повтор в пределах бюджета; собственные 502/503/504 Caddy без `Retry-After` — по backoff от 1 с |

В ответе 202 неизвестные поля envelope, result, details и details.fields игнорируются и не передаются в `onResult`. Неизвестный строковый `code` завершает событие по известному `status`, включая terminal rejected; неизвестный status или невалидные известные поля оставляют весь пакет на повтор.

На `visibilitychange` в hidden запрашивается обычный fetch-flush без beacon и остановки сбора. На `pagehide` выполняется максимум один `sendBeacon` на всю страницу: `pid`, `sdk`, Blob `text/plain;charset=UTF-8`, ≤60000 байт / ≤100 событий, без `dt` и повторов (рекомендация SDK; серверный контракт допускает `dt` на fetch и beacon). Первой очереди с подходящими событиями достаётся beacon; остаток, включая другие tracker/проекты, теряется с уведомлением. `beacon_unconfirmed` означает только принятие браузером в очередь, подтверждения приёма нет. После bfcache `pageshow` сбор возобновляется, остановленный проект остаётся остановленным.

`#mlk_diag=<token>` удаляется через `replaceState` с сохранением history.state и остальных частей fragment. Значение, не совпавшее с форматом `DiagnosticTokenInput`, не отправляется: `onResult` получает `dropped` / `diagnostic_token_invalid`, а в режиме `auto` уходит обычный pageview. Совпавшее отправляется как написано, регистр приводит сервер. Одно диагностическое pageview отправляется как raw event через fetch с `dt`, в том числе в manual mode. 400 `diagnostic_token_invalid` не повторяется и не останавливает обычные события. На pagehide незавершённая диагностика отбрасывается с кодом `diagnostic_discarded`: снимать `dt` и превращать её в оплачиваемое событие нельзя.

URL готовится по privacy 2-20: все завершающие точки host удаляются, непустой host повторно разбирается WHATWG; путь защищает оставшийся `\` и некорректный `%`. Транспорт сохраняет Unicode query как UTF-8, пробел заменяет на `+`, экранирует разделители и controls, путь копирует без повторного экранирования. При превышении 2048 Б параметры исключаются в порядке `ref`, `utm_content`, `utm_term`, `utm_campaign`, `utm_medium`, `utm_source`. Если основа слишком длинна или повторный этап 1 меняет подготовленную структуру, поле `url` пропускается, остальные поля события сохраняются; сырого fallback нет. Повторы используют прежний подготовленный payload.

`tracker.diagnostics()` возвращает новый объект `{ excludedUrlParameters, omittedUrls }`: суммарное число исключённых query-параметров и пропусков URL для событий, добавленных этим tracker в очередь. Счётчики ограничены `Number.MAX_SAFE_INTEGER`, не содержат URL/значений и не растут от повторов. Изменение возвращённого объекта не меняет счётчики; `debug` для чтения не требуется.

SDK не читает и не пишет cookies, localStorage, sessionStorage и IndexedDB. URL/referrer/properties очищаются до сети по этапу 1 privacy-контракта; сервер обязан повторить очистку и применить настройки проекта. Имена событий и безопасные slug могут содержать PII по ошибке интеграции: используйте имена без персональных данных и шаблоны проекта. Числовые идентификаторы от девяти цифр дают `numeric_identifier_warning`, но числа не редактируются по контракту. При отказе CSPRNG событие теряется без небезопасного fallback. В payload/уведомлениях/debug нет диагностического токена.

Проверки из этого каталога:

```sh
pnpm lint            # ESLint, правила с типами на src/
pnpm typecheck
pnpm build           # ESM, declarations, оба пути IIFE, manifest с SRI, бюджет gzip
pnpm test:unit       # Vitest
pnpm test:browser    # Playwright, Chromium, сам запускает локальный макет
pnpm audit --audit-level=high
```

`pnpm test` выполняет первые пять подряд. Сборка создаёт ESM, declarations, оба пути IIFE и manifest с SHA-384 SRI; бюджет gzip ≤ 12000 байт. Текущий minified bundle — **25275 байт**, gzip — **9260 байт**.

Макет (`test/mock-server.mjs`, `test/mock-contract.mjs`) читает правила транспорта из OpenAPI и падает, если их текст изменился: шаг 0 (сырая query ≤ 4096 Б), порядок 403→401→400→415→lookup, пауза окружения (429 `quota_exceeded`, `Retry-After: 300` без чтения тела), `Retry-After` 300 у квоты и 5 у 503. Он не доказывает серверные гарантии приватности, hostname, дедупликации и квот; их проверяет 2-02 и сквозной прогон после 2-32.
