# Предложение нарезки 4-03 «Frontend: подключение и диагностика»

Дата: **2026-12-10**. База: `main` `97c98f83a` (чистое дерево, 4-01 done). Статус: **черновик планировщика** (scratchpad), карточек не создаёт и статусов не меняет. S0…S8 — локальные обозначения срезов, не тикеты.

Нормативные источники: [карточка 4-03](../../backlog/stage-4.md#4-03-frontend-подключение-и-диагностика), [stage-4-screens.md](../../frontend/stage-4-screens.md) (общие состояния, раздел «Диагностика», S-7, таблица «Экраны»), [reference-screens.md](../../frontend/reference-screens.md) (эталоны подключения, пересъёмка), план `production-saas-plan.md` §«Подключение и диагностика» и «Карта экранов»; OpenAPI `getDiagnostics` (`Diagnostics`: 7 статусов, `reason_code`, `active_checks`, `next_steps`, `counters`, `sdk_versions`), `createDiagnosticToken` (`DiagnosticTokenRequest`, `DiagnosticToken`, `Cache-Control: no-store`, 429 `scope: project`), `listEnvironments`/`rotatePublicId` (`Environment.previous_public_id`), `getProjectSettings` (домены для ссылки и предупреждения), `createProject` (`ProjectInput.domains`); [contracts/README.md](../../contracts/README.md) «Решения 0-14» (`#mlk_diag`, токен не в сниппете); [operations «Версии SDK»](../../operations/README.md#версии-sdk); ADR-0004 п. 7 и 9; ADR-0010 п. 3 (скрипт на `ingest.`, SRI) и п. 5 (`connect-src` кабинета не меняется); `sdk/browser/README.md` (тег скрипта, `data-*`, `#mlk_diag`), `sdk/server-ts/README.md` (`Metrilark`, `diagnosticToken`). Решения 4-01 D1–D20 и `stage-4-decisions.md` действуют.

## Что уже есть (1-06, 1-08, 4-01) и что с этим делать

| Есть | Где | Решение |
| --- | --- | --- |
| Экран 1-08: `ContextBar`, `DiagnosticsView` (7 статусов, причина `<code>`, `next_steps`, время проверки/приёма/обработки, активные проверки, счётчики 24 ч), панель «Инструкции установки появятся после публикации SDK» | `src/app/o/[org]/p/[project]/integration/integration-screen.tsx`, `src/components/reports/diagnostics-view.tsx` | Эталоны `integration-*` (6 PNG) рисует он. Новые компоненты — рядом, монтаж и пересъёмка — один раз в S7 |
| `useDiagnostics`: опрос 5 с при активной проверке, иначе 30 с — **бесконечно** | `src/lib/queries.ts` | Политику опроса (стоп через 10 мин без смены статуса) вынести в `src/lib/integration/diagnostics-polling.ts` (S1) |
| `ErrorBlock` для ошибок экрана (без 503 `reports_restoring`, 409, 429) | `src/components/states.tsx` | Заменить на `DataBlock` (обобщённый `ReportBlock`, 4-02 S2) — R2 |
| Ротация public id и фильтр hostname, предыдущий id «действует до» | `src/components/management/environment-view.tsx` (экран настроек, эталон `auth-keys`) | Вынести ротацию в общий компонент без изменения разметки настроек (S3); экран подключения берёт его |
| Создание проекта (имя + timezone) | `src/components/management/project-list.tsx` | Добавить необязательный домен (`ProjectInput.domains`) и ссылку «Подключить» к новому проекту (S6) — путь «проект и домен» плана |
| `useAction`: двойная отправка, 429/503 cooldown по `Retry-After`, результат мутации вне react-query | `src/lib/actions/use-action.ts` | Выдача токена — через него: значение токена не попадает в кеш |
| `classifyReportFailure`, `FailureView`, `TimedRetry`, `LifecycleGate`, `OfflineBanner`, `DataText` | `src/lib/reports/*`, `src/components/reports/*`, `src/components/data/data-text.tsx` | Переиспользовать |
| Fixtures: `diagnostics.json` (12 случаев: все 7 статусов, `hostname_not_allowed`, `sdk_versions` с `outdated`), `environments.json`, `vectors/ids.json` (валидные `mlk_*_dt_*`) | `docs/contracts/fixtures/…`, `frontend/fixtures/dto/diagnostics.ts` | Нет: причин токена `diagnostic_token_{expired,exhausted,replaced}`, ответа `createDiagnosticToken`, ответа `rotatePublicId` с `previous_public_id`, ошибок операций диагностики — S0 и S1 |
| SDK: `sdk/browser` (0.1.0, тег `<script … data-project data-endpoint>`, SRI в `dist/manifest.json`, **dist не в git**), `sdk/server-ts` (0.1.0, `new Metrilark({ backendKey, endpoint, diagnosticToken })`), оба `private: true` — не опубликованы | `sdk/*` | Сниппеты — тег скрипта с ingest-хоста (ADR-0010 п. 3) и серверный код; контрактный тест — против исходников SDK в репозитории (S2) |
| Стенд 4-14: демо-сайт `http://demo.metrilark.localhost` грузит `/sdk/script.js` с PublicId **демо-проекта** из `/demo-config.js`; Caddy стенда **не монтирует** `/srv/tracker` → `/js/vX.Y.Z/script.js` на `ingest.` отвечает 404 | `deploy/local-staging.yml`, `deploy/local-staging/demo*`, `config/caddy/Caddyfile:247` | Живой тест подменяет `/demo-config.js` маршрутом Playwright (PublicId проекта теста) — R6; дословный сниппет на стенде — после Q2 |
| Живые шаги: вход, `newVisitor`, ожидание приёма, общий набор враждебных строк | `e2e-shared/report-live-flow.ts`, `e2e-shared/hostile-strings.ts`, `e2e-live/hostile-strings.live.spec.ts` | Переиспользовать |
| Инвентарь страниц stage1 (`read_operations` по графу импорта) | `tests/stage1_gate/inventory.json` | Срезы с новыми чтениями на странице: `python3 -I tests/stage1_gate/inventory.py` и `--check` |

## Принципы нарезки

1. **Один срез — один вливаемый инвариант**, узкий CI зоны зелёный после merge.
2. **Эталоны подключения (6 PNG) переснимаются один раз — в S7.** S1–S6 не трогают разметку `integration-screen.tsx`/`diagnostics-view.tsx` и экрана настроек; S3 и S6 трогают общие с эталонами файлы и подтверждают это прогоном образа без update.
3. **Токен диагностики — секрет одного показа:** не в URL кабинета, не в react-query-кеше, не в `localStorage`/`sessionStorage`, не в DOM браузерной инструкции; ссылка `#mlk_diag` открывается из JS (`window.open(url, "_blank", "noopener,noreferrer")`). Значение для серверной проверки показывается один раз в поле для копирования и стирается при уходе со страницы, смене среды или проекта.
4. **Сниппеты — только из настоящего SDK:** версия, путь, `data-*` и SRI берутся из `sdk/browser`, серверный код — из API `sdk/server-ts`; контрактный тест падает при расхождении.
5. **Только mock-сборка и DTO до S8.** Живой стенд нужен только S8.
6. **«Пишет» карточки — `frontend/`.** Контрактные правки — только срезом S0 по решению координатора (R1). Остальные DTO — типизированные локальные fixtures `frontend/fixtures/dto/`.
7. **Стиль кода — как вокруг:** плотный JSX, Tailwind-токены, `readonly`-пропсы, файлы < 400 строк, без `dangerouslySetInnerHTML`; сниппеты — `<pre><code>` текстом React.

### Общие проверки каждого среза (узкий CI)

`cd frontend && pnpm install --frozen-lockfile && pnpm lint && pnpm typecheck && pnpm test`; при новых чтениях на странице — `python3 -I tests/stage1_gate/inventory.py` и `--check`. Полный шаг `frontend` — в S7 и в конце тикета. Перед образом e2e — `df -h /`; прогоны образа не одновременно с 4-02.

## Срезы

### S0 — Контракт: ошибки и причины токена диагностики

**Цель:** состояния раздела «Диагностика», которые вызывает API, есть в общем корпусе и проверены `verify.py --require-schema`.

**Файлы (вне «Пишет»: решение координатора, как 4-01 S0; лучше общий срез с 4-02 S0 — R1):**
- `docs/contracts/fixtures/dto/errors.json` — случаи из таблицы ниже.
- `docs/contracts/fixtures/checks/dto_reports.py` — `OPERATION_STATUSES`/`REQUIRED_ROLES` для `createDiagnosticToken` (admin; 400, 401, 403, 404, 409, 413, 422, 429, 503 и 500 — если принят R3); `getDiagnostics` уже есть ({401, 403, 404, 409, 422, 503}). 429 `createDiagnosticToken` — только `scope: project`, `Retry-After` ≤ 3600; негативные образцы.
- `docs/contracts/fixtures/dto/diagnostics.json` — три случая `rejected` с `reason_code` `diagnostic_token_expired`, `diagnostic_token_exhausted`, `diagnostic_token_replaced` (последняя проверка токеном закончилась отказом; `next_steps = [retry_check]` по таблице `Diagnostics.next_steps`); `checks/dto_diagnostics.py` уже моделирует токен (`check_state_token`) — проверить, что состояние токена каждой причины выражается, иначе дополнить модель с негативным образцом.
- `docs/contracts/api.openapi.yaml` — по R3: `'500': InternalError` у `getDiagnostics` и `createDiagnosticToken`; затем `python3 -I tests/stage1_gate/inventory.py` и `--check`, `pnpm gen:api` в `frontend/`.
- `docs/frontend/stage-4-screens.md` — в строку «Подключение и диагностика» таблицы «Экраны» добавить `getProjectSettings` (домены для ссылки `#mlk_diag` и предупреждения) и `createProject` (путь «проект и домен»); правка текста, не контракта.

**CI:** `scripts/ci.sh --only fixtures,openapi,ci-lib` + `pnpm gen:api:check`. **Объём:** ~300. **Зависит от:** —. **Параллельно с:** S1, S2.

### S1 — Слой данных подключения: среды, домены, выдача токена, политика опроса, мок

**Цель:** всё, что экрану нужно от API, без UI; мок отвечает на все операции экрана, включая отказы.

**Файлы:**
- `src/lib/integration/integration-queries.ts` (новый): `useEnvironments(org, project)` (ключ проекта, не среды), `useProjectDomains` (`getProjectSettings` → `domains`; общий ключ с 4-02 `projectSettings`, если 4-02 S1 влит раньше — взять его), `issueDiagnosticToken(api, scope, sourceClass)` для `useAction` — результат возвращается вызывающему компоненту и **не кладётся в кеш**; после выдачи — инвалидация `getDiagnostics` (появится `active_checks`).
- `src/lib/integration/diagnostics-polling.ts` (новый): `refetchInterval` по состоянию — 5 с при непустом `active_checks`, 30 с иначе (как сейчас); **стоп через 10 минут без смены `status`** (отсчёт от последней смены статуса или от «Проверить ещё раз»), `stopped=true` → экран показывает «Проверить ещё раз»; на скрытой вкладке не опрашивает (react-query по умолчанию). `check_unavailable` — тот же цикл. `src/lib/queries.ts` — `useDiagnostics` берёт политику.
- `src/lib/integration/diagnostic-link.ts` (новый): `diagnosticUrl(domain, token)` → `https://<домен>/#mlk_diag=<token>` только для `Hostname` по схеме OpenAPI (иначе null); `openDiagnosticSite(url)` — `window.open(url, "_blank", "noopener,noreferrer")`, ничего в DOM.
- `src/mocks/integration.ts` (новый, вызов из `transport.ts` одной строкой): `listEnvironments`, `rotatePublicId` (in-memory: новый id, `previous_public_id` с `valid_until = now + 24 ч`, повтор гасит прежний), `createDiagnosticToken` (значение из `vectors/ids.json`, 20 в час на проект → 429 `scope: project`, `Retry-After`), `getDiagnostics` по сценарию cookie (`mlk_reference` как сейчас) и ошибки по cookie `mlk_report_error` (механизм 4-01), `getProjectSettings` (с доменами/без).
- `frontend/fixtures/dto/` (новые): `diagnostic-token.ts` (`DiagnosticToken` prod/stg, browser/server), `environments-rotated.ts` (`previous_public_id`), `diagnostics-token-reasons.ts` — если S0 не влит, три причины токена локально (потом — ре-экспорт из общего JSON), `project-settings-domains.ts` (0, 1, 3 домена).

**Тесты:** `tests/unit/diagnostics-polling.test.ts` (fake timers: 10 мин без смены → стоп; смена статуса продлевает; «Проверить ещё раз» — новый цикл; 5 с/30 с), `tests/unit/diagnostic-link.test.ts` (только Hostname; `javascript:`/пробелы/порт → null; `window.open` с `noopener,noreferrer`), `tests/unit/integration-queries.test.tsx` (токен не появляется в `queryClient.getQueryCache()`/`getMutationCache()`; инвалидация диагностики после выдачи), `tests/unit/mock-integration.test.ts` (21-я выдача → 429 с `Retry-After`; ротация дважды гасит прежний).

**CI:** общие + `pnpm build && pnpm check:bundle` + `pnpm build:mock`. **Объём:** ~650. **Зависит от:** —. **Параллельно с:** S0, S2.

### S2 — Сниппеты и контрактный тест против настоящего SDK

**Цель:** «Сниппеты проверены контрактным тестом против настоящего SDK»; в браузерной инструкции нет backend key и токена.

**Файлы:**
- `src/lib/integration/sdk-release.ts` (новый): версия браузерного SDK, путь `/js/v<версия>/script.js`, SRI (`sha384-…`), версия серверного SDK. Источник — `sdk/browser/dist/manifest.json` после `pnpm build` и `sdk/server-ts/package.json`; обновляется скриптом `frontend/scripts/sync-sdk-release.mjs` (по образцу `gen:api`), `pnpm sdk:check` сверяет (R4).
- `src/lib/integration/ingest-origin.ts` (новый): origin `ingest.` из серверной переменной `METRILARK_INGEST_ORIGIN` (zod: `https://` + Hostname[:port]; в production/staging отсутствие — отказ старта страницы, не молчаливое значение), в mock-сборке — `https://ingest.metrilark.localhost`. Передаётся из `page.tsx` (серверный компонент) пропсом (R5).
- `src/lib/integration/snippets.ts` (новый): по `(stack, publicId, ingestOrigin, release)`: **обычный JS** — `<script async src="<ingest>/js/v<версия>/script.js" integrity="<SRI>" crossorigin="anonymous" data-project="<PublicId>" data-endpoint="<ingest>/v1/events"></script>`; **Next.js** — `next/script` с теми же атрибутами (`strategy="afterInteractive"`) и пометкой про SPA-режим; **сервер (Node)** — `new Metrilark({ backendKey: process.env.METRILARK_BACKEND_KEY, endpoint: "<ingest>/v1/events" })`, `client.send(...)`, текст «ключ — в настройках проекта, только owner/admin, своя среда; не вставляйте ключ в браузер». В браузерных сниппетах нет ни токена, ни ключа; в серверном — только имя переменной окружения. Пометка «SDK 0.1.0 ещё не опубликован в npm» у серверного сниппета.
- `tests/contract/snippets.contract.test.ts` + `vitest.contract.config.ts` (или в основном `vitest.config.ts` с `server.fs.allow: ["../sdk"]`) — см. «Тесты».

**Тесты:**
- Контракт браузера: каждый браузерный сниппет разбирается `DOMParser`, полученный `<script>` становится `document.currentScript` в jsdom, затем импортируется **исходник** `../sdk/browser/src/script.ts` с заглушкой `fetch` → `window.metrilark` создан, первый запрос — `POST <ingest>/v1/events?pid=<PublicId>&sdk=browser/<версия>`; версия в пути = `sdk/browser/package.json`; неверный `data-project` в сниппете — трекер не стартует (тест на генератор).
- Контракт сервера: серверный сниппет компилируется TypeScript API против `../sdk/server-ts/src` (ошибок типов нет) и выполняется с заглушкой `fetch` через настоящий класс `Metrilark` → запрос на `<ingest>/v1/events` с `Authorization: Bearer <тестовый ключ из vectors/ids.json>`; с `diagnosticToken` — заголовок `X-Metrilark-Diagnostic`.
- SRI: `pnpm sdk:check` сверяет `sdk-release.ts` с `sdk/browser/dist/manifest.json` (R4 — где запускать); в живом S8 браузер сам проверяет SRI, если Q2 решён.
- `tests/unit/snippets.test.tsx`: в DOM браузерной инструкции (рендер компонента S3 после выдачи токена) нет подстроки значения токена и `mlk_*_sk_`; копирование — `navigator.clipboard.writeText` того же текста.

**CI:** общие + `pnpm test --config vitest.contract.config.ts` (если отдельный конфиг) + `pnpm sdk:check` (R4). **Объём:** ~600. **Зависит от:** — (S1 для `ingest-origin` не нужен). **Параллельно с:** S0, S1.

### S3 — Инструкция: среда, стек, public id, ротация, предупреждения (компоненты)

**Цель:** шаги «среда → стек → инструкция» пути клиента; UI ротации и предупреждения карточки. Не смонтировано на экране до S7.

**Файлы:**
- `src/components/integration/install-steps.tsx` (новый): среда — из `ContextBar` (production/staging; объяснение «staging — проверка установки»); стек — радиогруппа «Обычный JS / Next.js / Сервер (Node)» (стрелки, `aria-checked`, выбор в URL `stack=` для Back/Forward — добавить в `report-state.ts` без изменения канонического вида прежних URL); инструкция — `SnippetBlock` (`<pre><code>`, «Скопировать», `aria-live` «Скопировано»), публичный идентификатор среды из `useEnvironments`.
- `src/components/management/public-id-rotation.tsx` (новый): кнопка и диалог ротации, «Предыдущий: … действует до …» (24 ч, ADR-0004 п. 9), «повторная ротация сразу завершает предыдущий», admin/owner; `environment-view.tsx` переходит на него **без изменения разметки** (эталон `auth-keys`).
- `src/components/integration/integration-warnings.tsx` (новый): «Нет доменов — фильтр hostname не действует» при `domains = []` и `hostname_filter_enabled` среды (ADR-0004 п. 9) со ссылкой в настройки; устаревший SDK — по `sdk_versions[].outdated` («Версия browser 0.1.0 устаревает: поддержка до …», operations «Версии SDK»), `public_browser_unchecked` — «браузерные версии не проверяются», `support_ends_at = null` — без даты.

**Тесты:** `tests/unit/install-steps.test.tsx` (стек с клавиатуры; сниппет со своим PublicId среды; после ротации — новый id и строка «предыдущий действует до»; viewer без кнопки ротации), `tests/unit/integration-warnings.test.tsx` (`diag-accepted-with-sdk-versions`: устаревшая и актуальная версии; без доменов при включённом/выключенном фильтре), `tests/unit/report-state.test.ts` (расширить: `stack`).

**CI:** общие + `pnpm build:mock` + `run_e2e_in_image` **без update** (эталоны `auth-keys` не изменились после переноса ротации). **Объём:** ~600. **Зависит от:** S1, S2. **Параллельно с:** S4, S5.

### S4 — Диагностическая проверка: выдача токена, ссылка `#mlk_diag`, серверный токен (компонент)

**Цель:** «диагностическое событие» пути клиента и состояния токена раздела «Диагностика».

**Файлы:** `src/components/integration/diagnostic-check.tsx` (новый):
- Браузер: «Выдать токен и открыть сайт» (admin/owner) → `createDiagnosticToken {environment, source_class: public_browser}` → выбор домена (если доменов несколько; один — сразу) → `openDiagnosticSite`; без доменов — объяснение «Добавьте домен проекта, чтобы открыть сайт для проверки» и ссылка в настройки (R7). Токен не рендерится.
- Сервер: «Выдать токен для сервера» → значение один раз в `<input readonly>` с «Скопировать» и сниппет с `diagnosticToken: process.env.METRILARK_DIAGNOSTIC_TOKEN`; срок «действует до <expires_at>, примет 10 событий»; значение стирается при уходе/смене среды.
- Активная проверка: «Ждём событие до HH:MM» по `active_checks` (опрос S1).
- Состояния: viewer — блок выдачи не показан, текст «Проверку запускает администратор»; 403 `insufficient_role` от сервера — «Недостаточно прав»; 429 `scope: project` — «Лимит проверок: 20 в час», кнопка недоступна до `Retry-After` с обратным отсчётом (`TimedRetry`/`useAction`), без автоповтора; 503 `reports_restoring` — «Проверка временно недоступна: идёт восстановление», повтор не раньше `Retry-After`; 409 `project_deleting` — `LifecycleGate`; двойной клик — одна выдача.
- Токен по `reason_code`: `diagnostic_token_expired` — «Срок токена истёк», `diagnostic_token_exhausted` — «Токен принял 10 событий», `diagnostic_token_replaced` — «Выдан новый токен, прежний погашен», `diagnostic_token_mismatch` — «Токен другой среды», у всех — «Выдать новый».

**Тесты:** `tests/unit/diagnostic-check.test.tsx` — на DTO-fixtures: viewer без выдачи и ротации, выдача браузера (`window.open` вызван с `#mlk_diag`, в DOM токена нет), выдача сервера (значение показано один раз, исчезает после смены среды), три причины токена (S0/S1) с «Выдать новый», 429 с отсчётом, 503 `reports_restoring` у выдачи, двойная отправка.

**CI:** общие. **Объём:** ~650. **Зависит от:** S1, S2. **Параллельно с:** S3, S5.

### S5 — Статус подключения и общие состояния (компонент)

**Цель:** «семь статусов в порядке решения 0-14», `no_traffic` не как поломка, остановка опроса, все общие состояния на диагностике.

**Файлы:**
- `src/components/integration/connection-status.tsx` (новый, вместо `DiagnosticsView` на экране; старый живёт до S7 ради эталонов): статус с подписью и цветом по смыслу (`accepted` — успех; `no_traffic` и `not_checked` — нейтрально, не warning: «Раньше события поступали. Отсутствие трафика само по себе не означает поломку»; `rejected`/`not_detected` — предупреждение; `processing_delayed` — «Обработка задержана, принятые события сохранены»), `reason_code` словами (без сырого кода как основного текста; код — второй строкой `<code>` через `DataText`), `next_steps` по порядку, время проверки/приёма/обработки в timezone проекта, активные проверки, счётчики 24 ч (ключи `privacy_redactions` и `rejected_by_code` — через `DataText`), «Проверить ещё раз» после остановки опроса (S1), `check_unavailable` — «Проверка сейчас недоступна» и опрос продолжается.
- Обёртка `DataBlock` (4-02 S2; R2) для `getDiagnostics`: загрузка, нет прав, не участник, офлайн, 503 `temporarily_unavailable` и `reports_restoring` (повтор не раньше `Retry-After`), 409 удаление/удержание (`LifecycleGate`), ошибка сервера; «устарело» для диагностики не вводится — его роль играет `processing_delayed`.

**Тесты:** `tests/unit/connection-status.test.tsx` — по `it` на каждый из 12 случаев `diagnostics.json` + 3 причины токена; порядок `next_steps` как в ответе; `no_traffic` без классов/ролей ошибки; остановка опроса показывает кнопку и повторный запрос по ней; общие состояния на `errors.json` (`err-diagnostics-restoring`, `err-diagnostics-project-deleting`, …).

**CI:** общие. **Объём:** ~550. **Зависит от:** S1, 4-02 S2 (`DataBlock`) — или его перенос сюда (R2). **Параллельно с:** S3, S4.

### S6 — Путь «организация → проект и домен → подключение»

**Цель:** начало пути клиента ведёт на экран подключения.

**Файлы:** `src/components/management/project-list.tsx` — форма создания: необязательное поле «Домен сайта» (`ProjectInput.domains`, ошибки полей `/domains/0` — `invalid_format`, `domain_public_suffix`, `domain_single_label`); после создания — уведомление со ссылкой «Подключить сайт» на `…/integration`; у строк проекта (не `currentPage`) — ссылка «Подключение». Экран настроек (`currentPage`) не меняется (эталон `auth-keys`). `src/app/organizations/new` — после создания организации переход к созданию проекта (если сейчас ведёт иначе — сверить с 1-07 и не ломать `auth-management*.spec`).

**Тесты:** `tests/unit/project-ui.test.tsx` (расширить: домен уходит в теле, ошибка поля домена, ссылка на подключение), `e2e/auth-management*.spec.ts` — зелёные без изменений ожиданий.

**CI:** общие + `pnpm build:mock` + `run_e2e_in_image` без update (25 эталонов без изменений). **Объём:** ~250. **Зависит от:** S1 (тексты ошибок домена — общие с 4-02 S1 `messages.ts`; кто первый — тот вводит). **Параллельно с:** S3–S5.

### S7 — Сборка экрана подключения и пересъёмка 6 эталонов

**Цель:** экран по плану; mock-Playwright карточки; одна пересъёмка эталонов подключения.

**Файлы:**
- `integration-screen.tsx` — порядок: `ContextBar` (среда), предупреждения (S3), статус (S5), шаги установки (S3), проверка (S4); `LifecycleGate`; панель «Инструкции появятся после публикации SDK» удаляется. `page.tsx` передаёт `ingestOrigin` (S2). Удалить `diagnostics-view.tsx`, `DIAGNOSTIC_LABELS` (перенести в S5), если на них никто не ссылается (`reference-fixes`, stories — обновить).
- `e2e/integration.spec.ts` (новый, mock, `page.clock`): (а) опрос с управляемыми часами — активная проверка без смены статуса → через 10 мин запросы прекращаются (счётчик мока), видна «Проверить ещё раз» → клик → новый запрос; (б) выдача браузерного токена → popup с `#mlk_diag=` (`context.waitForEvent('page')`), в DOM экрана нет значения токена; (в) серверный токен показан один раз, после смены среды — нет; (г) 429 выдачи → отсчёт, кнопка недоступна до `Retry-After`; (д) viewer (сессия мока с ролью viewer) — нет выдачи и ротации; (е) 409 `project_deleting` и удержание — свои экраны; (ж) стек с клавиатуры, Back/Forward возвращают стек; axe — ноль нарушений любого уровня.
- `e2e/reference-screens.spec.ts` — тест подключения: axe без фильтра по impact; «seven diagnostics statuses…» — те же утверждения на новую разметку.
- `e2e/csp-gate.spec.ts` — экран подключения уже в списке; добавить состояние после выдачи токена.
- Пересъёмка `METRILARK_E2E_UPDATE=changed`, затем обычный gate: меняются `integration-{light,dark}-{desktop,mobile}`, `integration-rejected-light-desktop`, `integration-unavailable-light-desktop` (6). Остальные — без изменений (иначе разбор до merge). Если 4-02 S10 уже влит — desktop-PNG подключения включают новые ссылки sidebar (R8). Список с причинами — в отчёте среза, просмотр свежим ревьюером (Q-25).

**Тесты:** `tests/unit/integration-screen.test.tsx` (новый: блоки независимы — ошибка `getProjectSettings` не прячет статус; смена проекта скрывает старый статус и стирает серверный токен сразу).

**CI:** полный шаг `frontend`. **Объём:** ~600 + 6 PNG. **Зависит от:** S3–S6. **Параллельно с:** — (прогон образа — не одновременно с 4-02 S4/S10).

### S8 — Живые E2E: путь подключения и враждебные строки

**Файлы:**
- `e2e-live/integration.live.spec.ts`: вход демо-аккаунта (`loginDemo`) → «Управление проектами» → создать проект с доменом `demo.metrilark.localhost` (UI S6) → «Подключить сайт» → статус «Проверок ещё не было», без признаков поломки → среда production, стек «Обычный JS» — в сниппете PublicId проекта → «Выдать токен и открыть сайт» → тест ловит popup и берёт фрагмент `#mlk_diag=…`; в отдельном контексте посетителя (`newVisitor`) маршрут Playwright подменяет `/demo-config.js` на `{project: <PublicId проекта теста>, endpoint: <ingest стенда>}` (R6) и открывает `${demoUrl}/#mlk_diag=<токен>` (демо-сайт — plain http, https-ссылка кабинета на стенде не открывается) → экран без перезагрузки доходит до «События принимаются» (`accepted`) в пределах TTL токена; в DOM экрана нет значения токена. Затем проект удаляется (без следов для других spec).
- Если решён Q2 (ingest стенда отдаёт `/js/v…/script.js`): тот же тест второй раз со страницей, чьё HTML — **дословно** сниппет «Обычный JS» с экрана (`route.fulfill`), — браузер проверяет SRI настоящего артефакта.
- `e2e-live/hostile-strings.live.spec.ts` — расширить: после событий 4-01 с враждебными строками экран подключения демо-проекта — в DOM нет созданных из данных элементов и `on*`, ноль `securitypolicyviolation`; проект с враждебным именем (через API) — имя в заголовке экрана видно буквально.

**CI:** `pnpm exec playwright test --config playwright.live.config.ts --list` в шаге `frontend`; прогон — `scripts/ci.sh --only live-e2e` на стенде 4-14. **Объём:** ~400. **Зависит от:** S7, стенд 4-14 (есть). **Параллельно с:** —.

## Порядок и параллельность

```
S0 ──────────────────────────┐
S1 ─┬─ S3 ─┐                 │
S2 ─┼─ S4 ─┼─ S7 (6 PNG) ─ S8┘
    ├─ S5 ─┤   (S5 ждёт DataBlock 4-02 S2 — R2)
    └─ S6 ─┘
```

Волны (≤ 3 параллельно): **A** S0 ∥ S1 ∥ S2 → **B** S3 ∥ S4 ∥ S5 → **C** S6 → **D** S7 → **E** S8. Пересечения: S3 (`environment-view.tsx`, `report-state.ts`) и S6 (`project-list.tsx`) — разные файлы; S1 трогает `transport.ts` и `queries.ts` одной-двумя строками. С 4-02: общий `messages.ts` (тексты доменов), `report-state.ts` (`stack` против `goal`-хелперов 4-02 S1) — вливать по очереди; прогоны образа (S3, S6, S7 против 4-02 S2, S4, S5–S7, S10) — по одному.

## Новые случаи `errors.json` (S0)

| id | operation | status | Тело | Зачем |
| --- | --- | --- | --- | --- |
| `err-diagnostics-restoring` | `getDiagnostics` | 503, `Retry-After: 30` | `reports_restoring` | состояние раздела «Диагностика» |
| `err-diagnostics-unavailable` | `getDiagnostics` | 503, `Retry-After: 2` | `temporarily_unavailable` | общее состояние |
| `err-diagnostics-project-deleting` | `getDiagnostics` | 409 | `project_deleting` | «Проект в `deleting.*`» |
| `err-diagnostics-not-member` | `getDiagnostics` | 403 | `not_member` | не участник |
| `err-diag-token-rate-limited` | `createDiagnosticToken` | 429, `Retry-After: 1800` | `rate_limited`, `scope: project` | 429 выдачи токена |
| `err-diag-token-restoring` | `createDiagnosticToken` | 503, `Retry-After: 30` | `reports_restoring` | восстановление у выдачи |
| `err-diag-token-insufficient-role` | `createDiagnosticToken` | 403 | `insufficient_role`, `required_role: admin` | viewer |
| `err-diag-token-project-deleting` | `createDiagnosticToken` | 409 | `project_deleting` | удаление во время проверки |
| `err-diagnostics-internal-error` | `getDiagnostics` | 500 | `internal_error` | только если принят R3 |

И в `diagnostics.json` — три случая `rejected` с `diagnostic_token_{expired,exhausted,replaced}`.

## Эталоны 1-08, которые затрагивает 4-03

| PNG | Почему меняется | Срез |
| --- | --- | --- |
| `integration-{light,dark}-{desktop,mobile}` (4) | инструкция вместо заглушки, проверка, статус в новой разметке | S7 |
| `integration-rejected-light-desktop`, `integration-unavailable-light-desktop` (2) | новая разметка статуса | S7 |

Не меняются (проверяется прогоном без update в S3, S6): `auth-keys-*` (перенос ротации без изменения разметки), обзор, портфель, auth. Desktop-PNG подключения затрагивает и 4-02 S10 (sidebar) — порядок R8.

## Покрытие карточки

| Критерий / проверка | Срез |
| --- | --- |
| Путь организация → проект → среда → стек → инструкция → диагностическое событие → подтверждение | S6, S3, S4, S5, S7 (mock), S8 (живой) |
| Сниппеты проверены контрактным тестом против настоящего SDK | S2 (+ S8 дословно при Q2) |
| Состояния — общие и «Диагностика» | S5 (общие, статусы), S4 (токен, 429, 503, viewer), S1 (опрос) |
| Тест компонента на DTO-fixture на каждое состояние (viewer, три причины токена, `check_unavailable`, `reports_restoring`, 429 выдачи, `deleting.*`) | S4, S5 (+ S0 fixtures) |
| `integration.live.spec.ts`: проект → токен → событие SDK с тестовой страницы → `accepted`; `no_traffic` не поломка | S8 (живой путь), S5 (`no_traffic` — тест компонента; на живом стенде `no_traffic` недостижим без часов — Q3) |
| Playwright mock с управляемыми часами: опрос останавливается через 10 мин, «Проверить ещё раз» | S7 (+ логика S1) |
| В DOM браузерной инструкции нет backend key и токена; axe AA | S2, S4, S7 |
| `hostile-strings.live.spec.ts` на диагностике | S8 |
| Выдача токена и ссылка `#mlk_diag` | S1, S4 |
| Семь статусов в порядке 0-14 | S5 |
| Предупреждение об устаревшей версии SDK | S3 |
| UI ротации public id (старый действует 24 ч) | S3 |
| «Нет доменов — фильтр не действует» | S3 |

## Открытые вопросы (не в плане: backend, стенд и чужие тикеты)

- **Q1. Origin `ingest.` для кабинета.** Кабинет нигде не знает host `ingest.`: хосты задаются отдельно (`METRILARK_APP_HOST`, `METRILARK_INGEST_HOST` в Caddyfile), выводить из `location` нельзя. Нужна переменная web-процесса `METRILARK_INGEST_ORIGIN`: стенд передаёт её в `scripts/dev/stand_services.py` (владелец 4-14), production/staging — 4-09. Без неё S7 в живом режиме не покажет сниппет (fail closed). Рекомендация — R5; правку стенда сделать мелким срезом 4-14 до S8.
- **Q2. Скрипт трекера на `ingest.` стенда.** `config/caddy/Caddyfile` раздаёт `/js/v…/script.js` из `/srv/tracker`, но `deploy/local-staging.yml` его не монтирует (демо-сайт берёт `/sdk/script.js` со своего хоста) → сниппет с экрана на стенде даёт 404. Владелец — 4-14 (одна строка `../sdk/browser/dist/js:/srv/tracker:ro` у caddy). Не блокер S8 (подмена `/demo-config.js`), но без неё SRI сниппета живым тестом не проверяется.
- **Q3. `no_traffic` на живом стенде** требует принятого события старше 24 ч; без управляемых часов стенда (крючок `test-hooks` в staging-local запрещён) он проверяется только тестом компонента и mock-Playwright. Рекомендация: принять так, записать в отчёт тикета.
- **Q4. Live-прогон и демо-сайт.** Демо-сайт отдаёт PublicId только демо-проекта. Для «создать проект → событие» нужен PublicId проекта теста: рекомендованная подмена `/demo-config.js` маршрутом Playwright стенд не меняет; альтернатива — параметр демо-сайта (4-14). Решение — R6.
- **Q5. Ссылка `https://<домен>/#mlk_diag`** на стенде открывает несуществующий https-демо-сайт; тест перехватывает popup (S8). Это поведение контракта (OpenAPI `createDiagnosticToken`), не дефект; отметить в отчёте.

## Открытые решения (рекомендация планировщика)

| # | Вопрос | Рекомендация | Почему (одна строка) |
| --- | --- | --- | --- |
| R1 | Где случаи ошибок диагностики и причины токена | S0 правит `errors.json`, `diagnostics.json`, `dto_reports.py` (расширение «Пишет» решением координатора, как 4-01 S0); **один общий срез с 4-02 S0** | Checker уже моделирует токен; два S0 в одних файлах конфликтуют |
| R2 | Каркас общих состояний для `Diagnostics` | Брать `DataBlock` из 4-02 S2; если 4-03 S5 стартует раньше — вынос `DataBlock` делает 4-03 S5 (та же форма), 4-02 S2 берёт его (правило «кто первый», как `release_features.py`) | Одна реализация «ошибка на экране / повтор / 409» на этап |
| R3 | 500 у `getDiagnostics`/`createDiagnosticToken` | Добавить `'500': InternalError` в OpenAPI (S0), случай `err-diagnostics-internal-error`; классификатор и так ведёт любой 5xx ≠ 503 в «Ошибку сервера» | stage-4-screens.md распространяет общее состояние «Ошибка сервера» на диагностику; так сделано для отчётов в 4-01 G1 |
| R4 | Где сверять SRI сниппета с собранным SDK | `frontend/scripts/sync-sdk-release.mjs` + `pnpm sdk:check`; запускать в шаге `sdk-browser` **после** его `pnpm build` (одна строка в `scripts/ci/steps.sh`, решение координатора); исходники SDK (тесты S2) — в шаге `frontend` | `sdk/browser/dist` не в git и строится шагом, который идёт после `frontend`; так проверка не зависит от порядка шагов |
| R5 | Откуда кабинет берёт origin `ingest.` | Серверная переменная `METRILARK_INGEST_ORIGIN`, zod-проверка, отказ без неё вне mock; стенд передаёт её (Q1) | Хосты независимы; угадывание по `location` даст неверный сниппет на нестандартном хосте |
| R6 | PublicId проекта теста на демо-сайте стенда | Подмена `/demo-config.js` через `context.route` в контексте посетителя; стенд не меняется | SDK, ingest и диагностика — настоящие; подменяется только конфиг страницы, как сделал бы клиент |
| R7 | Ссылка `#mlk_diag` без доменов проекта | Не строить ссылку из ручного ввода; объяснить «Добавьте домен» со ссылкой в настройки (домен можно задать и при создании проекта — S6) | Контракт: `https://<домен>/`; домены проверены сервером (`Hostname`), ручной URL — новый вход для S-7 |
| R8 | Порядок пересъёмки с 4-02 S10 (sidebar на desktop-PNG подключения) | 4-03 S7 после 4-02 S10: rebase и `changed` поверх; если 4-03 S7 раньше — 4-02 S10 переснимает 4 desktop-PNG подключения | Каждый тикет переснимает свои изменения один раз; один свежий просмотр на PNG на тикет |
| R9 | Стек в URL | `stack=js|nextjs|server` в URL, по умолчанию `js`, не переносится на другие экраны | Back/Forward восстанавливает экран (план); без секретов в URL |
| R10 | Опрос диагностики | 5 с при активной проверке, 30 с иначе, стоп через 10 мин без смены статуса, не опрашивать скрытую вкладку | Буква stage-4-screens.md; текущие интервалы 1-08 сохраняются |
| R11 | Показ серверного токена | Один раз в поле только для чтения с «Скопировать», стирается при уходе/смене среды/проекта; браузерный — никогда в DOM | Токен 15 мин, 10 событий; серверу нужен для заголовка `X-Metrilark-Diagnostic`, браузеру — нет (фрагмент ссылки) |
| R12 | Сырой `reason_code` на экране | Основной текст — словами; код — второй строкой `<code>` для поддержки | План: «безопасная причина и следующий шаг»; код полезен при обращении в поддержку |

## Пробелы контракта

- **G1.** Нет случаев ошибок `createDiagnosticToken` и 503/409 `getDiagnostics` в `errors.json`; checker не знает `createDiagnosticToken` (S0).
- **G2.** В `diagnostics.json` нет причин токена `expired/exhausted/replaced`, которые карточка требует покрыть тестом (S0).
- **G3.** У `getDiagnostics`/`createDiagnosticToken` нет 500, хотя stage-4-screens.md распространяет общие состояния на диагностику (R3).
- **G4.** Таблица «Экраны» stage-4-screens.md не называет `getProjectSettings` и `createProject` для подключения, хотя ссылка `#mlk_diag`, предупреждение «нет доменов» и путь «проект и домен» их требуют (S0, текст).
- **G5.** Нет fixtures ответа `createDiagnosticToken` и `rotatePublicId` с `previous_public_id` — локальные typed fixtures (S1).

## Риски

- Контрактный тест S2 импортирует исходники `sdk/*` из `frontend/` (jsdom + `document.currentScript`, TypeScript API): возможны трения vitest с `server.fs` и ESM-путями SDK (`.js`-суффиксы в `server-ts`). Запасной путь — отдельный `vitest.contract.config.ts` с корнем на уровне репозитория.
- Пересъёмка S7 — Docker и amd64-эмуляция, по одному прогону с 4-02; перед прогоном `df -h /`.
- Живой S8 упирается в TTL токена (15 мин) и окно опроса: ожидание `accepted` после события — до ~60 с сброса `ingest_last`/`ingest_outcome_hourly` (OpenAPI `last_accepted_at`), плюс watermark не нужен (статус со стороны приёма).
- Без Q1 экран в живом режиме не покажет сниппет — S8 ждёт правку стенда 4-14.

