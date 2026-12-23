# Экраны кабинета этапа 4: операции, состояния, проверки

Нормативно для тикетов 4-01…4-05 и 4-13. Записано входным gate 4-12 по находкам Q-3, Q-6, Q-7, Q-12, A-12 и S-7 (решение координатора 2026-12-10 (4-12)). Карточка тикета называет проверки; здесь — какие состояния есть у экрана и каким ответом API каждое вызвано. Коды и поля — из [OpenAPI](../contracts/api.openapi.yaml), он главнее. Расхождение этого файла с OpenAPI — находка.

## Как проверяется

| Вид проверки | Где | Шаг CI |
| --- | --- | --- |
| Тест компонента на DTO-fixture — по одному на каждое состояние таблиц ниже | `frontend/`, vitest (`pnpm test`) | `frontend` |
| Playwright на mock-сборке — состояния, которые требуют навигации, фокуса или повтора | `frontend/e2e/*.spec.ts` | `frontend` |
| Playwright на живом API — пути, названные в карточке | `frontend/e2e-live/*.live.spec.ts` (`pnpm e2e:live`) | `live-e2e` |
| axe (`@axe-core/playwright`) без нарушений WCAG 2.2 AA; основные действия выполнимы с клавиатуры | на каждом экране таблицы «Экраны» | `frontend` |

«Живой API» — стенд живого CI (`scripts/dev/live_stack.py`): сборки с features `test-hooks` и `fake-providers` в отдельном каталоге target при `METRILARK__ENV=test`, не release-артефакты; fake-провайдер — отдельный процесс 4-04 ([ADR-0003](../adr/0003-dashboard-auth-sessions.md) п. 2; находка 4-12 A2-3). Выходной gate 4-10 повторяет пути на локальном staging-стенде 4-14 (`METRILARK__ENV=staging-local`, та же пара features). DTO-fixtures ошибок лежат в [fixtures/dto/errors.json](../contracts/fixtures/dto/errors.json). Тикет, которому не хватает случая, добавляет его туда, и `verify.py --require-schema` проверяет его по OpenAPI.

## Общие состояния экранов с данными

Действуют на всех экранах отчётов (4-01, 4-02, realtime в 4-13), на диагностике (4-03) и на экспорте (4-13), если ниже не сказано иначе.

| Состояние | Чем вызвано | Что показывает UI |
| --- | --- | --- |
| Загрузка | запрос идёт | устойчивый skeleton; при смене scope старый результат скрыт сразу, запоздалый ответ игнорируется |
| Пусто | 200 с нулями или пустым `items` | объяснение «нет данных за период»; ноль — только при успешном ответе |
| Нет результатов | 200, пусто при активном фильтре | кнопка «Сбросить фильтры» |
| Частичная ошибка | `ReportEnvelope.errors[]` с `block` | ошибка и retry только у этого блока, остальные блоки видны |
| Устарело | отчёт: `generated_at − processed_until > 120 с` в `ReportEnvelope` ([metrics.md](../contracts/metrics.md), «Периоды и timezone»); потребление: `Usage.stale` | время последнего обновления, пометка «данные устарели» |
| Нет прав | 403 `insufficient_role` | «Недостаточно прав», кеш организации не трогается |
| Не участник | 403 `not_member`, 401 | кеш организации очищается, переход к выбору организации |
| Офлайн | сети нет | баннер «Нет соединения», повтор при восстановлении сети |
| Временная недоступность | 503 `temporarily_unavailable` с `Retry-After` | «Временно недоступно», автоповтор не раньше `Retry-After`; не ноль и не пустой экран |
| Отчёты восстанавливаются | 503 `reports_restoring` | «Отчёты восстанавливаются после сбоя», остальной кабинет работает, повтор после `Retry-After` |
| Очередь отчётов | 429 `rate_limited`, `scope: organization` | автоповтор после `Retry-After` не больше трёх раз, затем кнопка «Повторить» |
| Период недоступен | 422 `range_too_large`, `raw_not_retained`, `history_not_retained` | с `details.allowed_period` — одна кнопка «Показать за <период>»; без него — объяснение без кнопки retry |
| Период ещё не начался | 422 `validation_failed` с `details.fields[{path: query.from, code: period_in_future}]` (код поля, не `Error.code`) | объяснение без retry; портфель с пресетом сам запрашивает предыдущие сутки (4-02, находка A2-10) |
| Сущность удаляется | 409 `project_deleting`, `organization_deleting`, у сущности `registry_hold` null | экран удаления сущности (4-05), запросы сущности сброшены |
| Удержание реестра | `registry_hold` не null (`RegistryHoldInfo`); API отвечает тем же 409, что при удалении, — признака удержания в теле 409 нет, клиент перечитывает `Project` (`listProjects`) или `OrganizationSummary` (сессия) и смотрит `registry_hold` | экран удержания, а не удаления, текст — [lifecycle.md](../contracts/lifecycle.md#тексты-для-пользователя); баннер — 4-13 |
| Разрыв данных | `data_gaps` | «Данные недоступны» на интервале, не ноль |
| Ошибка сервера | 500 `internal_error` (OpenAPI `InternalError`) | ошибка экрана без частичных данных |

## Строки из данных приёма (находка S-7)

Пути, referrer, источники, UTM и значения свойств приходят из неаутентифицированного приёма; имена событий и ключи свойств тоже, но схема приёма пропускает в них только `[A-Za-z0-9_.:-]` и `[a-z0-9_]`. Имена целей и воронок задаёт пользователь кабинета. Правила для всех этих строк:
- выводятся только как текст: без `dangerouslySetInnerHTML`, без HTML-форматтеров tooltip, легенды и подписей осей графиков;
- ссылку из данных UI строит только для схем `http` и `https`, с `rel="noopener noreferrer"`; остальное — текст;
- bidi-переключатели и символы нулевой ширины показываются видимой заменой (например, `‮`) и не меняют порядок соседних подписей.
- свёрнутый хвост разбивки UI узнаёт по полю `BreakdownResult.other`, а не по строке `"(other)"` в `value`: строки `rows` такого значения не содержат, а настоящее значение `(other)` из приёма неотличимо от хвоста и попадает в `other`.

Проверка — `hostile-strings.live.spec.ts`, Playwright на живом API с общей fixture враждебных строк: `<img src=x onerror=…>`, `"><svg onload=…>`, `javascript:alert(1)`, U+202E, U+200B. Поля и путь строки в систему (находка 4-12 A2-9, решение координатора 2026-12-10 (4-12)):

| Поле | Как попадает | Ожидание |
| --- | --- | --- |
| путь страницы (`url`) | демо-страница с SDK, а не прямая запись в базу | в DOM нет созданных из данных элементов и атрибутов-обработчиков, ноль событий `securitypolicyviolation`, строка видна буквально (с видимой заменой bidi и нулевой ширины) |
| значения `utm_*` в `url` (источник, кампания) | то же | то же |
| `referrer` | то же; после очистки остаётся только host, поэтому до экрана доходят только символы, которые пропускает разбор host (IDN, bidi) | то же для дошедшего; недошедшее — нет строки, а не пустая ячейка |
| строковые значения свойств | то же | то же |
| имена целей и воронок | создаются через API кабинета тем же тестом | то же |
| имя события, ключ свойства | демо-страница отправляет, приём отвечает отказом по схеме | события нет ни в отчётах, ни в реестре: тест проверяет, что защита стоит на входе |

Тест проходит обзор, подробные отчёты (4-01), события, цели, воронки, портфель (4-02), диагностику (4-03) и realtime (4-13); в реестре ключей — только значения свойств в подсказках, если они там показаны. Независимо тот же набор проходит 4-10.

## Экраны

| Экран | Операции | Тикет |
| --- | --- | --- |
| Обзор и подробные отчёты | `getOverviewReport`, `getTimeseriesReport`, `getBreakdownReport`, `listDimensions`, `getRangeEstimate` | 4-01 |
| Портфель | `getPortfolioReport`, `listProjects` | 4-02 |
| События | `getBreakdownReport` (`name`), `listEventNames`, `listPropertyKeys`, `listGoals` | 4-02 |
| Цели и воронки | `listGoals`, `createGoal`, `updateGoal`, `deleteGoal`, `listFunnels`, `createFunnel`, `getFunnel`, `updateFunnel`, `deleteFunnel`, `getGoalsReport`, `getFunnelReport`, `updateProject` (главная цель) | 4-02 |
| Настройки проекта второго этапа | `getProjectSettings`, `updateProjectSettings` | 4-02 |
| Подключение и диагностика | `getDiagnostics`, `createDiagnosticToken`, `rotatePublicId`, `listEnvironments`, `getProjectSettings` (домены для ссылки `#mlk_diag` и предупреждения «нет доменов»), `createProject` (путь «проект и домен») | 4-03 |
| Потребление | `getUsage`, `listPlans`, `getSubscription` (только owner) | 4-05 |
| Подписка | `listPlans`, `getSubscription`, `createCheckout`, `getCheckout`, `previewPlanChange`, `changePlan` | 4-05 |
| Удаление проекта и организации | `request…Deletion`, `get…Deletion`, `cancel…Deletion`, `keepOrganizationData` | 4-05 |
| Экспорт | `createExport`, `listExports`, `getExport`, `downloadExport` | 4-13 |
| Реестр ключей свойств | `listPropertyKeys`, `approvePropertyKey`, `denyPropertyKey`, `requestPropertyDeletion`, `getPropertyDeletion` | 4-13 |
| Аудит организации | `listAuditEvents` | 4-13 |
| Realtime | `getRealtimeReport` | 4-13 |
| Баннер удержания реестра | `registry_hold` в `Organization`, `OrganizationSummary` и `Project`; ответ 409 его не несёт — клиент перечитывает сущность | 4-13 |

Экраны команды, приглашений, ключей и аккаунта — этап 1 (1-07, 1-09).

## Состояния по экранам

Сверх общих состояний.

**Диагностика (4-03).**
- Нет прав: viewer не видит выдачу токена и ротацию публичного идентификатора.
- Токен: истёк, исчерпан или заменён — по `reason_code` (`diagnostic_token_expired`, `diagnostic_token_exhausted`, `diagnostic_token_replaced`) с кнопкой «Выдать новый». `diagnostic_token_replaced` у последней проверки не приходит: её токен — самый новый, заменённый токен всегда старше; экран всё равно знает этот код (закрытый перечень `reason_code`). Исчерпанный токен даёт `rejected`, только если его события не были приняты; иначе статус — `accepted` (fixtures `diag-rejected-token-*`, 4-03 S0).
- `check_unavailable`; 503 `reports_restoring` у `getDiagnostics` и `createDiagnosticToken`; 429 выдачи токена (`scope: project`) с `Retry-After`.
- Проект в `deleting.*`.
- Опрос статуса останавливается через 10 минут без смены статуса и показывает кнопку «Проверить ещё раз».
- `no_traffic` не выглядит как поломка.

**Потребление (4-05).**
- Загрузка.
- `window = null`: приёма нет, причина по `subscription.state`.
- `stale`; `updated_at = null`.
- 500 без частичных данных.
- Удалённый проект в разбивке («Удалённый проект»).
- План `internal`: числовые поля null, шкалы нет.
- Блок даты платежа, цены и валюты — только у owner. У admin и viewer его нет, и `getSubscription` не вызывается.

**Подписка (4-05).**
- Состояния `none`, `trialing`, `pending`, `active`, `active` с `cancel_at_period_end`, `active` с запланированным понижением (`scheduled_plan_id`; кнопка «Оставить текущий тариф» — `changePlan` с текущим тарифом, без step-up), `past_due` с датой остановки, `canceled`.
- Оплата другого тарифа не завершена: у живого `pending` checkout `plan_id` не тот, что выбран. «Продолжить оплату» открывает его `url`; «Оплатить выбранный» вызывает `createCheckout`, старый checkout становится `expired` (находки 4-12 A2-5, A2-13).
- Нет прав (не owner).
- `Checkout`: `pending`, `completed`, `failed` по `error_code`, `expired`.
- Превью: `upgrade`, `downgrade`, `cancel`, `resume` с ценой, датой действия и `retention`.
- 403 `reauth_required`: окно пароля, после него действие повторяется.
- 409 `invalid_state`; 429 с `Retry-After`; 503 `billing_restoring` — «Оплата временно недоступна: идёт восстановление», без автоповтора чаще `Retry-After`; 503 `temporarily_unavailable` у превью — провайдер недоступен (находка A2-14).

**Удаление (4-05).**
- `scheduled` с баннером и датой; `cancel_pending_at` после 503.
- После fence отмены нет.
- Автоудаление от `system`; «Сохранить данные».
- 429 `deletion_rate_limited`.

**Экспорт (4-13).**
- Задание `queued`, `running`, `ready` со сроком `expires_at`, `failed` по `error_code`, `expired`.
- 410 `export_expired`; 409 `export_not_ready`.
- 429 лимита организации с `Retry-After`; 503 `reports_restoring`.
- Пустой список; пагинация курсором.

**Реестр ключей свойств (4-13).**
- Пусто; ключ в режимах allowlist и denylist.
- Одобрение и запрет без step-up, удаление задним числом — со step-up (403 `reauth_required`) и диалогом из [lifecycle.md](../contracts/lifecycle.md#тексты-для-пользователя).
- Операция удаления в процессе и завершена; 429 `deletion_rate_limited`.
- Баннер hold `property_key` без имени ключа.

**Аудит (4-13).**
- Нет прав (не owner); пусто; пагинация.
- `ActorRef` удалённого пользователя: «Удалённый пользователь».

**Realtime (4-13).**
- Общие состояния; обновление без сброса фокуса и фильтров.

**Баннер удержания реестра (4-13).**
- Проект или организация с `registry_hold`: экран удержания вместо данных, текст без имени ключа и без слов об удалении.
