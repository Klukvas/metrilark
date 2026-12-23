# Предложение нарезки 4-02 «Frontend: портфель, события, цели, воронки»

Дата: **2026-12-10**. База: `main` `97c98f83a` (чистое дерево, 4-01 done). Статус: **черновик планировщика** (scratchpad), карточек не создаёт и статусов не меняет. S0…S12 — локальные обозначения срезов, не тикеты.

Нормативные источники: [карточка 4-02](../../backlog/stage-4.md#4-02-frontend-портфель-события-цели-воронки), [stage-4-screens.md](../../frontend/stage-4-screens.md) (общие состояния, S-7, таблица «Экраны»), [reference-screens.md](../../frontend/reference-screens.md) («Передача 4-02», пересъёмка), план `production-saas-plan.md` §«Карта экранов», «Основной экран аналитики» п. 5–6 и «Сценарий диагностики конверсии», §«Портфель и события»; OpenAPI `getPortfolioReport` (`PortfolioReport`, `PortfolioProject`), `listProjects`, `getBreakdownReport` (`name`), `listEventNames` (`EventName`), `listPropertyKeys` (`PropertyKeyList`), `listGoals`/`createGoal`/`updateGoal`/`deleteGoal` (`Goal`, `GoalInput`, `NamePatch`, `StepMatch`), `listFunnels`/`createFunnel`/`getFunnel`/`updateFunnel`/`deleteFunnel` (`Funnel`, `FunnelInput`, `FunnelPatch`, `FunnelWindow`), `getGoalsReport` (`GoalsResult`), `getFunnelReport` (`FunnelResult`), `updateProject` (`primary_goal_id`, `timezone`, `timezone_change`), `getProjectSettings`/`updateProjectSettings` (`If-Match`, 412/428), `updateEnvironment` (фильтр hostname); [metrics.md](../../contracts/metrics.md) «Портфель», «Цель», «Воронка»; ADR-0004 п. 9 (домены и фильтр hostname), ADR-0005 п. 3/7 (timezone, `config_version`), ADR-0006 п. 7–8. Решения 4-01 D1–D20 и «Решения по ходу» из `stage-4-decisions.md` действуют (31 день по умолчанию на экранах проекта; оценка периода по D3; иконки — свои монограммы; `ScreenPeriod` — одна панель «Период недоступен» на экран).

## Что уже есть (1-07, 1-08, 4-01) и что с этим делать

| Есть | Где | Решение |
| --- | --- | --- |
| Портфель 1-08: таблица, поиск, сортировка (имя/просмотры), среда, сравнение, «Выбрать общие даты»; **старая семантика** — диапазон считается в timezone каждого проекта, при разных днях запрос не уходит («Для общего итога выберите даты») | `src/app/o/[org]/projects/portfolio-screen.tsx`, `components/reports/portfolio-view.tsx`, `lib/reports/use-portfolio.ts`, `lib/reports/portfolio.ts` (`selectPortfolioRows`), `mocks/reference.ts` + `fixtures/dto/portfolio-reference.ts` | Семантика противоречит карточке (пресет — по календарю браузера, один запрос). Новая логика рядом (S3), новый экран и удаление reference-адаптера — в S4 вместе с пересъёмкой 5 PNG портфеля. `usePortfolio` в `lib/queries.ts` не используется — удалить в S3 |
| `ReportBlock` (все общие состояния), `FailureView`, `ScreenPeriod`, `PeriodPicker` (+ `needsRangeEstimate`), `FilterChips`/`FilterEditor`, `ReportSearch`, `LifecycleGate`, `RefreshFailedBanner`, `BlockErrors` | `src/components/reports/*` | Переиспользовать. `ReportBlock` привязан к `ReportEnvelope`; портфелю (и диагностике 4-03) нужен тот же каркас для другого DTO — вынести обобщённое ядро (S2), не копировать |
| `BreakdownTable` (other по полю `other`, null-подписи, клик = фильтр, `DataText`) | `components/reports/breakdown-table.tsx` | События = разбивка по `name`: расширить колонками-слотами (S2), не копировать |
| `ReportCard` (вкладки, только активная грузится, «Все») | `components/reports/report-card.tsx` | Карточка целей обзора — отдельный компонент на `getGoalsReport`, рядом (S9) |
| URL: `goal` (GoalId), `metric`, `interval`, пресет `31d`, `PROJECT_DEFAULT_PERIOD`; `carryOverToProject` сбрасывает `goal` | `src/lib/url/report-state.ts` | Переиспользовать; удалённая/чужая цель в URL → 404 `not_found` отчёта → убрать `goal` из URL с уведомлением (S1) |
| `useReport` (overview/timeseries/breakdown), ключи с полным scope, политика повторов, классификатор отказов | `lib/reports/report-queries.ts`, `report-failure.ts`, `retry-policy.ts` | Добавить операции `goals` и `funnel` в `ReportRequest` (S1) |
| KPI конверсии при `goal` в URL | `components/reports/kpi-grid.tsx` | Не трогать; выбор цели на обзоре — S9 |
| Мутации: `useAction` (двойная отправка, 429/503 cooldown, step-up, секреты вне кеша), `actions/messages.ts` (тексты по операции и коду), `management/ui.tsx` (`Dialog`, `Field`, `ActionFeedback`, `QueryState`) | `src/lib/actions/*`, `src/components/management/ui.tsx` | Переиспользовать для CRUD целей/воронок и настроек; тексты новых кодов — в `messages.ts` |
| Фильтр hostname (вкл/выкл) и ротация public id | `components/management/environment-view.tsx` (экран настроек, эталон `auth-keys`) | Не дублировать: предупреждение «нет доменов» и домены — новым блоком настроек (S8) |
| Переименование проекта, без смены timezone | `components/management/project-list.tsx` (`ProjectRow`) | Смена timezone — в блоке настроек S8 |
| Sidebar: «События», «Цели», «Воронки» — `href: null` («скоро») | `components/shell/sidebar-nav.tsx` | Включить ссылки только в S10 (меняет desktop-эталоны обзора, подключения и `auth-keys`) |
| Мок: отчёты по cookie `mlk_report_error=<case-id>`, счётчик запросов, hold по cookie | `src/mocks/reports.ts`, `e2e/helpers/report-mock.ts` | Новые маршруты — отдельными файлами `src/mocks/goals.ts`, `src/mocks/portfolio.ts`, вызов из `transport.ts` одной строкой |
| Живой стенд 4-14 (S0–S4 влиты): демо-сайт с SDK, вход демо-аккаунта, ожидание watermark, общий набор враждебных строк | `e2e-shared/report-live-flow.ts`, `e2e-shared/hostile-strings.ts`, `e2e-live/hostile-strings.live.spec.ts` (расширяемый `REPORT_SCREENS`) | Переиспользовать; новые шаги (создать цель/воронку через API) — в `e2e-shared/goals-live-flow.ts` |
| Инвентарь страниц и операций stage1 | `tests/stage1_gate/inventory.json` (19 страниц, `read_operations` по графу импорта) | Каждый срез с новой страницей или новым чтением на странице: `python3 -I tests/stage1_gate/inventory.py` и `--check` (иначе краснеет `ci-lib`) |

## Принципы нарезки

1. **Один срез — один вливаемый инвариант**, узкий CI зоны зелёный после merge.
2. **Каждый эталон 1-08 переснимается ровно один раз за тикет.** Портфель (5 PNG) — в S4, где он монтируется; обзор, подключение (desktop) и `auth-keys` — один раз в S10. Остальные срезы не меняют разметку экранов с эталонами и подтверждают это прогоном образа без `METRILARK_E2E_UPDATE` там, где трогают общие компоненты (S2).
3. **Новые экраны без эталонов** (`…/events`, `…/goals`, `…/funnels`, `…/funnels/[funnel]`) монтируются сразу по URL; в sidebar они появляются в S10. Новые эталоны для них не вводятся (как 4-01 D10): axe + DOM-проверки.
4. **Только mock-сборка и DTO до S11.** Живой стенд нужен S11–S12.
5. **Переиспользование, не копии:** общий каркас состояний, `BreakdownTable`, `PeriodPicker`/`ScreenPeriod`/`FilterChips`, `useAction`, `Dialog`. Всё, что 4-03/4-05/4-13 возьмут, — в `src/lib/*`/`src/components/reports|data/*`, без привязки к экрану.
6. **«Пишет» карточки — `frontend/`.** Контрактные правки (`docs/contracts/…`) — только срезом S0 по решению координатора (как «4-01 S0 контракт»). Остальные недостающие DTO — типизированные локальные fixtures в `frontend/fixtures/dto/` (решение 4-01 G6).
7. **Стиль кода — как вокруг:** плотный JSX, Tailwind-токены, `readonly`-пропсы, файлы < 400 строк, без `dangerouslySetInnerHTML`, все строки из API (имена целей/воронок/проектов, значения разбивки) — через `DataText`.

### Общие проверки каждого среза (узкий CI)

`cd frontend && pnpm install --frozen-lockfile && pnpm lint && pnpm typecheck && pnpm test`. Если срез добавил страницу или чтение на странице — `python3 -I tests/stage1_gate/inventory.py && python3 -I tests/stage1_gate/inventory.py --check`. Дополнительно — в разделе среза. Полный шаг `frontend` (`gen:api:check`, `build`, `build:mock`, `run_e2e_in_image`, `pnpm audit`) — в S4, S10 и в конце тикета (режим скорости). Перед образом e2e — `df -h /`; два прогона образа одновременно не запускать (свой и 4-03).

## Что ждут 4-03, 4-05, 4-13 от 4-02

| Потребитель | Что берёт | Срез |
| --- | --- | --- |
| 4-03 диагностика | обобщённый каркас состояний `DataBlock` (для `Diagnostics`), `useProjectRole` | S2 |
| 4-05 потребление | `DataBlock` (для `Usage`), включённые ссылки sidebar (порядок пересъёмки — см. «Открытые решения») | S2, S10 |
| 4-13 реестр ключей | хук `usePropertyKeys` и локальная fixture `PropertyKeyList` | S1 |
| 4-13 realtime | ничего нового (берёт 4-01) | — |

## Срезы

### S0 — Контракт: случаи ошибок экранов 4-02 и уточнения OpenAPI

**Цель:** состояния 4-02, которые вызывает API, есть в общем корпусе и проверены `verify.py --require-schema`.

**Файлы (вне «Пишет»: решение координатора, как 4-01 S0):**
- `docs/contracts/fixtures/dto/errors.json` — случаи из таблицы «Новые случаи errors.json» ниже.
- `docs/contracts/fixtures/checks/dto_reports.py` — `getGoalsReport`/`getFunnelReport` уже в `REPORT_OPS`; добавить `OPERATION_STATUSES`/`REQUIRED_ROLES` для `createGoal`, `updateGoal`, `deleteGoal`, `createFunnel`, `updateFunnel`, `updateProjectSettings` (admin) с их кодами (`already_exists`, `limit_exceeded`, `validation_failed`, `version_conflict`, `precondition_required`, `invalid_state`). Без ослабления существующих проверок; негативные образцы самопроверки на каждый новый код.
- `docs/contracts/api.openapi.yaml` — текст, без новых полей: (а) `FunnelInput.steps`/`FunnelPatch.steps`: серверный шаг — 422 `validation_failed` с `details.fields[{path: /steps/<i>/source_class, code: invalid_format}]` (так отвечает `crates/control/src/goal.rs:197`); (б) `GoalQuery`: «цель не этого проекта или удалённая — 404 `not_found`» (так отвечает `reports/goal_cells.rs:81`, долг 3-05). После правки — `python3 -I tests/stage1_gate/inventory.py` и `--check`, `pnpm gen:api` в `frontend/` (`schema.gen.ts` синхронно).

**Тесты:** самопроверка `verify.py` (наоборот) — испорченная копия каждого нового случая отвергается своей проверкой.

**CI:** `scripts/ci.sh --only fixtures,openapi,ci-lib` + в `frontend/` `pnpm gen:api:check`. **Объём:** ~350 (JSON ~220). **Зависит от:** —. **Параллельно с:** S1, S2. **Если координатор объединит с 4-03 S0** — один срез «S0 контракт 4-02/4-03» (оба правят `errors.json` и `dto_reports.py`; см. «Открытые решения» R1).

### S1 — Слой данных: цели, воронки, события, свойства, настройки

**Цель:** всё, что экранам 4-02 нужно от API, без UI; мок-сборка отвечает на все операции экранов.

**Файлы:**
- `src/lib/query/keys.ts` — проектные (не зависящие от среды) ключи: `goals(org, project)`, `funnels(org, project)`, `funnel(org, project, id)`, `eventNames(...)`, `propertyKeys(org, project, env)`, `projectSettings(...)` — все под префиксом `queryKeys.project(...)`, чтобы удаление проекта сбрасывало их (как отчёты).
- `src/lib/goals/goal-queries.ts` (новый): `useGoals`, `useFunnels`, `useFunnel`, `useEventNames` (только чтения, `guardEpoch`); `src/lib/goals/goal-mutations.ts` — функции `createGoal/renameGoal/deleteGoal/createFunnel/updateFunnel/deleteFunnel/setPrimaryGoal` для `useAction` + инвалидация: цели → `goals`, отчёт целей, `projects` (портфель берёт `primary_goal_id`), отчёты с этим `goal`; воронка → `funnels`, `funnel`, отчёт воронки.
- `src/lib/reports/report-queries.ts` — `ReportRequest` += `goals` (`getGoalsReport`: compare, filter) и `funnel` (`getFunnelReport`: `funnel_id`, filter, без compare); ключи с `funnel_id`.
- `src/lib/settings/settings-queries.ts` (новый): `useProjectSettings` (тело + `ETag` из заголовка ответа), `updateProjectSettings(etag, patch)` с `If-Match`; `usePropertyKeys(scope)`.
- `src/lib/url/report-state.ts` — 404 `not_found` отчёта при `goal` в URL: хелпер `dropUnknownGoal` (экран убирает `goal` из URL и показывает «Цель не найдена — показан отчёт без цели»).
- `src/lib/actions/messages.ts` — тексты: `createGoal` (`already_exists` — «Цель с таким условием уже есть», `limit_exceeded` — «В проекте уже 100 целей»), `createFunnel` (`limit_exceeded` — 50), `updateProjectSettings` (`version_conflict`, `precondition_required`), полевые коды `/steps/<i>/source_class invalid_format` — «Шаг воронки не может быть серверным событием», `/primary_goal_id no_visitor_identity` — «Серверная цель не может быть основной», домены (`invalid_format`, `domain_public_suffix`, `domain_single_label`), `timezone_unsupported`.
- `src/mocks/goals.ts` (новый, in-memory CRUD как `management.ts`; лимиты 100/50; `already_exists` по одинаковому `match`; серверный шаг → 422 с тем же `path`), `src/mocks/settings.ts` (ETag/`config_version`, 412 при чужой версии, 428 без заголовка), маршрут `listPropertyKeys` и `getBreakdownReport` по `name`; ошибки — по cookie `mlk_report_error` (механизм 4-01).
- `frontend/fixtures/dto/` (новые, типизированные по `schema.gen`): `goals-list.ts` (браузерная pageview, браузерная event, серверная event, враждебное имя), `funnels.ts` (3 шага, 8 шагов, окна `visit/1h/6h/day`), `event-breakdown.ts` (разбивка по `name`: `pageview`, имя из реестра, имя вне реестра, `other`), `property-keys.ts` (`PropertyKeyList`: allowed, pending_approval, denied, auto_denied, excluded, deleted), `goals-report-empty.ts`, `project-settings.ts` (без доменов / с доменами / `timezone_change`).

**Тесты:** `tests/unit/goal-queries.test.tsx` (ключи проектные, инвалидация после каждой мутации, удаление цели сбрасывает её отчёты), `tests/unit/report-queries.test.tsx` (расширить: `goals`, `funnel` — все параметры в ключе), `tests/unit/settings-queries.test.ts` (ETag уходит в `If-Match`; 412 → свежий GET; 428 не повторяется молча), `tests/unit/mock-goals.test.ts` (лимиты, `already_exists`, серверный шаг → 422 с полем).

**CI:** общие + `pnpm build && pnpm check:bundle` (мок не утёк) + `pnpm build:mock`. **Объём:** ~800. **Зависит от:** — (S0 желателен, но коды и так в `schema.gen`). **Параллельно с:** S0, S2.

### S2 — Общие компоненты: каркас состояний для любого DTO, роль, слоты `BreakdownTable`

**Цель:** портфель, события и (в 4-03) диагностика получают общие состояния без копий `ReportBlock`.

**Файлы:**
- `src/components/reports/data-block.tsx` (новый): ядро из `ReportBlock` — skeleton при новом scope, `FailureView` по `classifyReportFailure`, «ошибка остаётся на экране при повторе» (`useErrorOnScreen`), `RefreshFailedBanner`, «Обновляется», `useReportDeleting`, `useScreenPeriodRefusal`; параметризовано `isEmpty(data)`, `staleText(data)`, `render(data)`. `report-block.tsx` — тонкая обёртка над ним (+ `BlockErrors`, `staleMarkerText`) **без изменения разметки**.
- `src/lib/reports/freshness.ts` — `staleMarkerText` для `PortfolioReport` (`freshness.processed_until` может быть null — тогда не «устарело»).
- `src/lib/session/project-role.ts` (новый): `useOrganizationRole(organizationId)` → `owner|admin|viewer|null` из `useOrganizations` (тот же источник, что `project-settings.tsx`); `canManage`.
- `src/components/reports/breakdown-table.tsx` — необязательные `extraColumns: readonly {header, cell(row)}[]` и `valueLabel(row)`; по умолчанию разметка прежняя.

**Тесты:** `tests/unit/data-block.test.tsx` — по `it` на общее состояние для не-отчётного DTO (загрузка, пусто, устарело, нет прав, временная недоступность, восстановление, очередь, период недоступен, период ещё не начался, удаление/удержание, ошибка сервера, офлайн); существующие `report-shared-states`, `report-block-lifecycle`, `report-auto-retry`, `breakdown-table` — без изменений и зелёные.

**CI:** общие + `pnpm build:mock` + `run_e2e_in_image` **без update** (25 эталонов не изменились — `ReportBlock` и `BreakdownTable` рисуют обзор). **Объём:** ~450. **Зависит от:** —. **Параллельно с:** S0, S1.

### S3 — Портфель: семантика пресетов между timezone (логика и запрос)

**Цель:** требования карточки «Пресеты портфеля между timezone» как чистая логика и один хук; два теста компонента из карточки.

**Файлы:**
- `src/lib/reports/portfolio-period.ts` (новый): `browserTimezone()` (Intl, запасной `Etc/UTC`, гидратация как в `project-timezone.tsx`); `portfolioRange(period, browserTz, now)` — пресет по календарю браузера (`resolvePeriod` 4-01 с timezone браузера), свои даты — как есть; `projectDayState(project.timezone, range, now)` → `not_started` (локальное «сегодня» проекта < `from`), `in_progress` (`to` = «сегодня» проекта), `closed`; `previousDay(range)`.
- `src/lib/reports/use-portfolio.ts` — переписать: **один** запрос `getPortfolioReport` с `from/to` браузерного календаря; 422 `validation_failed` + `query.from period_in_future` **у пресета** → ровно один повторный запрос `from = to = previousDay`, результат помечен `shiftedFrom: <дата>` (не ошибка); у своих дат — обычное состояние «Период ещё не начался» без повтора. Ключ кеша содержит браузерную timezone и фактические даты.
- `src/lib/reports/portfolio.ts` — модель строки: `dayState`, «сутки проекта ещё не начались» вместо нулей, итог `isIncomplete` = `period.is_current_interval_incomplete || !freshness.is_complete`; удалить `selectPortfolioRows` (переезд мока — S4). `src/lib/queries.ts` — удалить мёртвый `usePortfolio`.

**Тесты (тесты компонента из карточки, vitest, fake timers, `TZ`/Intl браузера Europe/Kyiv):**
- `tests/unit/portfolio-presets.test.tsx`: проекты Asia/Tokyo и America/Los_Angeles, `now = 2026-11-11T23:30:00Z`, «Сегодня» → запрос `from = to = 2026-11-12`; у Tokyo сутки неполные, у LA «сутки проекта ещё не начались» (не ноль), итог помечен неполным, подпись «каждый проект — за эти даты по своему времени».
- тот же файл: оба LA → 422 `period_in_future` (случай S0 `err-portfolio-period-in-future`) → ровно один повторный запрос `from = to = 2026-11-11`; на экране «У ваших проектов этот день ещё не начался» и дата; `role=alert` ошибки нет.
- `tests/unit/portfolio-period.test.ts`: границы полуночи, DST, свои даты не пересчитываются, «7 дней» по браузеру.

**CI:** общие. **Объём:** ~500. **Зависит от:** S1 (мок-маршрут портфеля для хука — или прямой mock `api` в тесте). **Параллельно с:** S5, S6, S7.

### S4 — Портфель: экран, мок по любым датам, пересъёмка 5 эталонов

**Цель:** портфель по плану на новой семантике; эталоны портфеля пересняты один раз.

**Файлы:**
- `src/components/reports/portfolio-table.tsx` (новый, вместо `portfolio-view.tsx`): колонки плана — проект (имя через `DataText`, домен, ссылка в проект с периодом), сбор (5 статусов `collection.status`; «Обработка задержана» ≠ «Нет недавних событий»), последнее событие (`last_accepted_at`), свежесть (`processed_until`), просмотры, события, изменение (при сравнении), основная цель (`conversion_rate` с числителем/знаменателем; «не задана» при `primary_goal_id = null`); поиск (имя/домен), сортировка (имя, просмотры, события, изменение, последнее событие; `aria-sort`), фильтр среды; «сутки проекта ещё не начались»; подпись итога «Сумма visitor-дней по проектам — не уникальные люди»; разрывы — «Часть данных недоступна».
- `portfolio-screen.tsx` — `PeriodPicker`-пресеты (умолчание портфеля — см. R4), `DataBlock` вместо `ErrorBlock`, подпись «каждый проект — за эти даты по своему времени», `shiftedFrom`-объяснение.
- `src/mocks/portfolio.ts` (новый): `getPortfolioReport` на любые `from/to` — строки проектов из `portfolio.json`/`project-catalog.ts` с периодом запроса, `period_in_future` по самому восточному проекту, ошибки по cookie. Удалить `mocks/reference.ts` (портфельную часть), `fixtures/dto/portfolio-reference.ts`, `selectPortfolioRows`.
- `e2e/reference-screens.spec.ts` — тест портфеля: `timezoneId: "Europe/Kyiv"` и `page.clock` на `REFERENCE_NOW` для детерминированных дат; axe без фильтра по impact; `e2e/portfolio.spec.ts` (новый, mock): пресеты и свои даты, среда, поиск/сортировка с клавиатуры, переход в проект с периодом, Back.
- `e2e/csp-gate.spec.ts` — без изменений экранов (портфель уже в списке).
- Пересъёмка `METRILARK_E2E_UPDATE=changed`, затем обычный gate: меняются `portfolio-{light,dark}-{desktop,mobile}`, `portfolio-error-light-desktop` (5); остальные 20 — без изменений (иначе разбор до merge). Список с причинами — в отчёте среза, просмотр свежим ревьюером (Q-25).

**Тесты:** `tests/unit/portfolio-table.test.tsx` — каждое состояние на DTO-fixture (загрузка, пусто «нет проектов», ничего не найдено, `never_received`, `processing_delayed`, `no_recent_events`, `check_unavailable`, `not_started`, неполный итог, без основной цели, разрыв, устарело, `period_in_future`-сдвиг) и общие состояния через `DataBlock` (нет прав, не участник, 503, 429 очереди, 500); враждебное имя проекта видно буквально; `reference-projects.test.ts`, `reference-fixes`, `organization-access` — обновить на новую разметку без ослабления.

**CI:** полный шаг `frontend`. **Объём:** ~850 + 5 PNG. **Зависит от:** S2, S3. **Параллельно с:** S5–S7 (но прогоны образа — по очереди).

### S5 — События

**Цель:** экран «События» по требованиям карточки, без индивидуального журнала.

**Маршрут:** `src/app/o/[org]/p/[project]/events/page.tsx` + `events-screen.tsx`.

**Файлы:**
- Экран: `ContextBar` + `PeriodPicker` (умолчание `31d`, D1) + `FilterChips` + `LifecycleGate` + `ScreenPeriod`; строки и число — `useReport(breakdown, dimension: name)` (лимит 100, «Показать все» → 1000, поиск `ReportSearch` — как подробный отчёт 4-01).
- `src/components/events/event-table.tsx` (новый) на `BreakdownTable` со слотами: «Источник» — `EventName.source_class` из `useEventNames` с подписью «преобладающий за 7 дней» (имя вне реестра — без источника; `pageview` — «Просмотр страницы»); «Связанные цели» — `useGoals`, соединение по `match.name` на клиенте; клик по имени = фильтр `name:is:<имя>`.
- `src/components/events/allowed-properties.tsx` (новый): общий список ключей проекта из `listPropertyKeys` (не по событию), статус ключа словами; у ключа ссылка «Значения» → подробный отчёт 4-01 `reports/prop:<key>` с фильтром `name:is:<событие>`, если событие выбрано фильтром (так значения свойств — строки приёма — показываются только через `DataText` 4-01). Отказ `listPropertyKeys` — `DataBlock` только этой панели, таблица событий видна.
- `e2e/csp-gate.spec.ts` — экран `events` в `SCREENS`.

**Тесты:** `tests/unit/events-screen.test.tsx` — состояния на fixtures (загрузка, пусто, нет результатов при фильтре, частичная ошибка, устарело, нет прав, 503/429/422 `allowed_period`, удаление/удержание, ошибка сервера); источник и «нет в реестре»; связанные цели; панель свойств падает отдельно. `e2e/events.spec.ts` (mock): клик по имени → chip → Back/Forward; клавиатура; axe — ноль нарушений любого уровня.

**CI:** общие + `pnpm build:mock` + `run_e2e_in_image` без update (новый spec зелёный, 25 PNG без изменений; если S4 уже влит — 25 с новыми PNG портфеля). **Объём:** ~750. **Зависит от:** S1, S2. **Параллельно с:** S3, S6, S7. **Ждёт backend** только для живой проверки панели свойств (`listPropertyKeys` не смонтирован — «Открытые вопросы» Q1).

### S6 — Цели: отчёт, CRUD, основная цель

**Маршрут:** `src/app/o/[org]/p/[project]/goals/page.tsx` + `goals-screen.tsx`.

**Файлы:**
- `src/components/goals/goals-report.tsx` (новый): `useReport(goals)` в `ReportBlock` (свой `isEmpty`): строки `GoalsResult` — имя (`DataText`), условие словами, `goal_events`, `conversion_rate` с числителем и знаменателем; серверная цель — «подтверждено сервером», конверсия «нет данных о посетителях» (`no_visitor_identity`), **отдельная группа** — серверные конверсии не смешиваются с кликами; сравнение — как KPI 4-01 (`MetricValue`).
- `src/components/goals/goal-form.tsx` (новый): создание — тип (просмотр страницы `path` с `^/`, ≤512 байт; событие `name` по формату `StepMatch.name`, подсказки `listEventNames` через `<datalist>`), источник события (браузер/сервер); переименование — только имя; текст «Условие цели не меняется. Чтобы изменить его, удалите цель и создайте новую»; удаление с подтверждением (`Dialog`), основная цель — предупреждение «основная цель будет снята».
- Основная цель: «Сделать основной» у браузерных целей (admin/owner, `updateProject { primary_goal_id }`), «Снять»; у серверных кнопки нет; 422 `no_visitor_identity`/`not_found` — полевая ошибка. Viewer не видит действий CRUD и основной цели (`useOrganizationRole`); 403 `insufficient_role` от сервера — «Недостаточно прав» без очистки кеша.
- Защита от двойной отправки — `useAction`; после мутаций — инвалидация S1.
- `e2e/csp-gate.spec.ts` — экран `goals`.

**Тесты:** `tests/unit/goals-screen.test.tsx` — все общие состояния отчёта целей + пусто «целей нет» (с кнопкой создания у admin); `tests/unit/goal-form.test.tsx` — валидация, `already_exists`, `limit_exceeded`, двойной клик = один запрос, переименование не шлёт `match`, удаление основной; враждебное имя цели буквально; viewer без действий. `e2e/goals.spec.ts` (mock): создать → в отчёте → переименовать → сделать основной → удалить, всё с клавиатуры; axe ноль.

**CI:** как S5. **Объём:** ~850. **Зависит от:** S1, S2. **Параллельно с:** S3, S5, S7.

### S7 — Воронки: список, редактор, отчёт

**Маршруты:** `…/funnels/page.tsx` (список + «Создать»), `…/funnels/[funnel]/page.tsx` (отчёт + «Изменить»), редактор — `…/funnels/new` и режим правки на странице воронки (R6).

**Файлы:**
- `src/components/funnels/funnel-editor.tsx` (новый): имя; шаги 2–8 (условие как у цели: просмотр/событие; «Шаг из цели» — выбор из `listGoals`, включая серверные); порядок — кнопки «Выше/Ниже» у каждого шага (фокус следует за шагом, `aria-live` объявляет новую позицию), удалить шаг; окно (`visit`, `1h`, `6h`, `day` — с пояснением); 422 → ошибка поля у шага по `path /steps/<i>/…` (серверный шаг — «Шаг воронки не может быть серверным событием»); сохранение `createFunnel`/`updateFunnel` (патч только изменённых полей), удаление с подтверждением.
- `src/components/funnels/funnel-report.tsx` (новый): `useReport(funnel)` в `ReportBlock`: по шагу — дошедшие (visitor-дни, «оценка»), потери к предыдущему, доля; итог «Конверсия = дошли до последнего шага / начали = N / M = X %», `low_sample` — «Мало данных», причины null (`no_denominator`, `timezone_differs_from_project`, `data_unavailable` — «Данные недоступны», не ноль); `ScreenPeriod` + `PeriodPicker` + `FilterChips` (фильтры переносятся из обзора по URL).
- `e2e/csp-gate.spec.ts` — экраны `funnels`, `funnel`.

**Тесты:** `tests/unit/funnel-editor.test.tsx` (2 и 8 шагов — границы, перестановка с клавиатуры и порядок в теле запроса, окно, серверный шаг → ошибка у нужного шага, двойная отправка), `tests/unit/funnel-report.test.tsx` (3 случая `funnel.json` + общие состояния, `raw_not_retained` с/без `allowed_period` из `errors.json`), враждебные имена шагов/воронки. `e2e/funnels.spec.ts` (mock): создать из трёх шагов → поменять порядок и окно → отчёт → удалить; axe ноль на редакторе и отчёте.

**CI:** как S5. **Объём:** ~900. **Зависит от:** S1, S2. **Параллельно с:** S3, S5, S6.

### S8 — Настройки проекта второго этапа (компонент, без монтажа)

**Цель:** домены, timezone и фильтр hostname с `If-Match` и предупреждением; монтаж в S10 (меняет эталон `auth-keys`).

**Файлы:** `src/components/management/project-config.tsx` (новый): домены — список 0–20 (`DomainInput`), «Добавить/Удалить», сохранение `updateProjectSettings` с `If-Match: <ETag>` (массив целиком, merge patch); 412 `version_conflict` — «Настройки изменил кто-то другой» + перечитать, введённое сохраняется для повтора; 428 — ошибка формы; ошибки полей `/domains/<i>`. Timezone — `updateProject { timezone }` (выбор как `ProjectTimezone`), «вступит в силу в полночь …» из `timezone_change`; 503 `reports_restoring` — объяснение, имя и цель меняются. Предупреждение «Нет доменов — фильтр hostname не действует» (ADR-0004 п. 9) у сред с `hostname_filter_enabled`. Viewer — только чтение. Переключатель фильтра остаётся в `EnvironmentManagement` (не дублировать).

**Тесты:** `tests/unit/project-config.test.tsx` (If-Match уходит; 412 → перечитать без потери ввода; двойная отправка; viewer read-only; предупреждение без доменов; `timezone_change`).

**CI:** общие. **Объём:** ~450. **Зависит от:** S1. **Параллельно с:** S5–S7, S9.

### S9 — Обзор: выбор цели и карточка целей (компоненты, без монтажа)

**Цель:** закрыть D8 4-01 — выбор цели на обзоре и компактная карточка целей.

**Файлы:** `src/components/goals/goal-picker.tsx` (новый): select «Цель» в строке контекста — цели проекта (`useGoals`), «Без цели»; пишет `goal` в URL (KPI конверсии 4-01 подхватывает). `src/components/goals/goals-card.tsx` (новый): компактный отчёт `getGoalsReport` (до 10 строк, `goal_events` и конверсия), клик по цели — выбрать её (`goal` в URL), «Все» → экран целей с контекстом.

**Тесты:** `tests/unit/goal-picker.test.tsx`, `tests/unit/goals-card.test.tsx` (состояния, серверная цель без конверсии, выбор пишет URL, удалённая цель в URL → `dropUnknownGoal`).

**CI:** общие. **Объём:** ~400. **Зависит от:** S1, S6 (общие подписи условий). **Параллельно с:** S8.

### S10 — Сборка: sidebar, обзор, настройки, пересъёмка

**Цель:** новые экраны доступны из навигации; цель на обзоре; настройки этапа 2 на экране настроек; одна пересъёмка затронутых эталонов.

**Файлы:**
- `src/components/shell/sidebar-nav.tsx` — «События», «Цели», «Воронки» — ссылки (`sectionPrefix` у воронок — `…/funnels/`); `tests/unit/sidebar-nav.test.tsx`, `navigation-inventory.test.ts`.
- `overview-screen.tsx` — `GoalPicker` в `ContextBar` (`periodControl`-подобный слот), `GoalsCard` во второй колонке карточек.
- `components/management/project-settings.tsx` — `ProjectConfig` над средами.
- Переход из обзора/подробного отчёта в воронку с теми же фильтрами (sidebar уже несёт query).
- Пересъёмка: ожидаемо меняются `overview-{light,dark}-desktop`, `overview-gaps/zero/partial-light-desktop` (sidebar + карточка целей), `overview-{light,dark}-mobile` (карточка целей), `integration-{light,dark}-desktop`, `integration-rejected/unavailable-light-desktop` (sidebar), `auth-keys-{light,dark}-desktop` (sidebar + блок настроек) — 13 PNG; портфель, `integration-*-mobile`, auth-login/team — без изменений. Список с причинами, просмотр свежим ревьюером (Q-25). Порядок с 4-03 — R2.
- `e2e/conversion-diagnosis.spec.ts` (mock, сценарий плана целиком): выбрать цель → сравнение → KPI абсолютные и изменение → карточка «Источники» → клик = фильтр → воронка с тем же фильтром (видно, на каком шаге падение) → снять фильтр → Back — период тот же; axe ноль на обзоре с карточкой целей.

**Тесты:** `overview-screen.test.tsx` (карточка целей независима от остальных блоков; без целей — «Целей нет» со ссылкой), обновить затронутые тесты без ослабления.

**CI:** полный шаг `frontend`. **Объём:** ~500 + 13 PNG. **Зависит от:** S4–S9. **Параллельно с:** —.

### S11 — Живые E2E: цели и воронки, диагностика конверсии

**Файлы:**
- `e2e-shared/goals-live-flow.ts` (новый): создание/удаление цели и воронки через API кабинета (CSRF как в `auth-management-flow.ts`), события демо-сайта для целей (pageview `/checkout`, событие `signup`) от нескольких посетителей с разными `utm_source` (`newVisitor` 4-01), ожидание watermark.
- `e2e-live/goals-funnels.live.spec.ts`: цель — создать в UI → видна в отчёте целей с ненулевыми `goal_events` → переименовать → удалить; воронка — создать из трёх шагов → поменять порядок и окно → отчёт воронки (дошедшие по шагам) → удалить; **серверный шаг** — «Шаг из цели» с серверной целью → ошибка поля у шага (ответ настоящего API).
- `e2e-live/conversion-diagnosis.live.spec.ts`: сценарий плана от начала до конца на стенде; там же — фильтр по источнику и по цели, Back/Forward, **ответы в обратном порядке** (`page.route` задерживает первый ответ отчёта до прихода второго — на экране результат второго), axe AA на портфеле, событиях, целях и редакторе воронки.

**CI:** `pnpm exec playwright test --config playwright.live.config.ts --list` в шаге `frontend`; прогон — `scripts/ci.sh --only live-e2e` на стенде 4-14. **Объём:** ~550. **Зависит от:** S10, стенд 4-14 (есть). **Параллельно с:** S12.

### S12 — Живые враждебные строки 4-02

**Файлы:** `e2e-live/hostile-strings.live.spec.ts` — расширить: (а) **события** — после событий 4-01 с враждебным строковым свойством: экран событий → ссылка «Значения» ключа `label` → значения видны буквально, без созданных элементов, `on*` и `securitypolicyviolation`; (б) **цели и воронки** — имена из `HOSTILE_STRINGS`, созданные через API кабинета тем же тестом, на экранах целей, воронок, в карточке целей и в редакторе; (в) **портфель** — проект с враждебным именем, созданный через API (`createProject`), в таблице портфеля; (г) имя события и ключ свойства с враждебным именем — отказ приёма (уже в 4-01) и их нет ни на экране событий, ни в списке свойств.

**CI:** как S11. **Объём:** ~300. **Зависит от:** S10, S5 (панель свойств на настоящем API — после Q1). **Параллельно с:** S11.

## Порядок и параллельность

```
S0 ─────────────────────────────┐
S1 ─┬─ S3 ─┐                    │
S2 ─┼──────┴─ S4 (PNG портфеля) │
    ├─ S5 ─┐                    │
    ├─ S6 ─┼─ S9 ─┐             │
    ├─ S7 ─┤      ├─ S10 (PNG) ─┴─ S11 ∥ S12
    └─ S8 ─┴──────┘
```

Волны (≤ 3 параллельно, разные файлы): **A** S0 ∥ S1 ∥ S2 → **B** S3 ∥ S5 ∥ S6 → **C** S4 ∥ S7 ∥ S8 → **D** S9 → **E** S10 → **F** S11 ∥ S12. Пересечения: S1 и S2 не делят файлов (`report-queries.ts` — S1, `report-block.tsx`/`breakdown-table.tsx` — S2). S5/S6/S7 правят `csp-gate.spec.ts` одной строкой каждый — конфликт тривиальный, вливать по очереди. Прогоны образа — строго по одному (свой и 4-03).

## Новые случаи `errors.json` (S0)

| id | operation | status | Тело | Зачем |
| --- | --- | --- | --- | --- |
| `err-portfolio-period-in-future` | `getPortfolioReport` | 422 | `validation_failed`, `fields[{path: query.from, code: period_in_future}]` | тест карточки «оба LA» |
| `err-portfolio-filter-not-allowed` | `getPortfolioReport` | 422 | `validation_failed`, `fields[{path: query.filter, code: not_allowed}]` | фильтры на портфель не переносятся (защита от регресса) |
| `err-portfolio-unavailable` | `getPortfolioReport` | 503, `Retry-After: 2` | `temporarily_unavailable` | «Без ClickHouse — 503 на весь портфель» |
| `err-goals-report-queued` | `getGoalsReport` | 429, `Retry-After: 5`, `scope: organization` | `rate_limited` | очередь отчётов на экране целей |
| `err-funnel-report-restoring` | `getFunnelReport` | 503, `Retry-After: 30` | `reports_restoring` | восстановление на отчёте воронки |
| `err-report-goal-not-found` | `getOverviewReport` | 404 | `not_found` (с `goal_id` в запросе) | удалённая цель в URL |
| `err-create-goal-exists` | `createGoal` | 409 | `already_exists` | дубль условия |
| `err-create-goal-limit` | `createGoal` | 409 | `limit_exceeded` | 100 целей |
| `err-create-funnel-server-step` | `createFunnel` | 422 | `validation_failed`, `fields[{path: /steps/1/source_class, code: invalid_format}]` | «серверный шаг — ошибка поля» |
| `err-create-funnel-limit` | `createFunnel` | 409 | `limit_exceeded` | 50 воронок |
| `err-goal-insufficient-role` | `createGoal` | 403 | `insufficient_role`, `required_role: admin` | viewer |
| `err-settings-version-conflict` | `updateProjectSettings` | 412 | `version_conflict` | If-Match устарел |
| `err-settings-precondition-required` | `updateProjectSettings` | 428 | `precondition_required` | без If-Match |
| `err-settings-domain-public-suffix` | `updateProjectSettings` | 422 | `validation_failed`, `fields[{path: /domains/0, code: domain_public_suffix}]` | ошибка поля домена |
| `err-update-project-timezone-restoring` | `updateProject` | 503 | `reports_restoring` | смена timezone после restore |

Уже есть и переиспользуются: `err-not-member` (портфель), `err-raw-not-retained(-whole-period)` (воронка), `err-primary-goal-server`, `err-insufficient-role-primary-goal`, `err-internal-error`, `err-project-deleting`, `err-organization-deleting`.

## Эталоны 1-08, которые затрагивает 4-02

| PNG | Почему меняется | Срез |
| --- | --- | --- |
| `portfolio-{light,dark}-{desktop,mobile}` (4) | новая семантика периода (одни даты, подпись), колонки плана | S4 |
| `portfolio-error-light-desktop` | `DataBlock`/`FailureView` вместо `ErrorBlock` | S4 |
| `overview-{light,dark}-desktop`, `overview-gaps/zero/partial-light-desktop` (5) | ссылки sidebar + карточка целей | S10 |
| `overview-{light,dark}-mobile` (2) | карточка целей | S10 |
| `integration-{light,dark}-desktop`, `integration-rejected/unavailable-light-desktop` (4) | ссылки sidebar | S10 (порядок с 4-03 — R2) |
| `auth-keys-{light,dark}-desktop` (2) | ссылки sidebar + блок настроек этапа 2 | S10 |

Без изменений: `integration-*-mobile` (drawer закрыт), `auth-login-*`, `auth-team-*`.

## Покрытие карточки

| Критерий / проверка | Срез |
| --- | --- |
| Тест компонента на DTO-fixture на каждое состояние (портфель, события, цели, воронки) | S2 (каркас), S4, S5, S6, S7, S8, S9 |
| axe без нарушений AA на портфеле, событиях, целях, редакторе воронки | S4, S5, S6, S7 (mock, ноль нарушений), S11 (живой) |
| `goals-funnels.live.spec.ts` (цель CRUD, воронка 3 шага/порядок/окно/отчёт/удаление, серверный шаг — ошибка поля) | S11 (+ S0 код поля) |
| `conversion-diagnosis.live.spec.ts` | S10 (mock), S11 (живой) |
| Пресеты портфеля — два теста компонента | S3 |
| `hostile-strings.live.spec.ts`: события, цели, воронки, портфель; отказ имени события/ключа | S12 |
| Скриншоты портфеля, пересъёмка `changed`, перечень, свежий ревьюер | S4 (+ S10 для прочих) |
| Портфель 8–10 проектов: колонки, поиск, сортировка, среда; задержка ≠ отсутствие; не «уникальные люди»; доли из числителей | S4 |
| Пресеты между timezone (подпись, неполный итог, «не начались», `period_in_future` → предыдущие сутки) | S3, S4 |
| События: `name`, источник из `listEventNames`, свойства из `listPropertyKeys`, связанные цели | S5 (свойства на настоящем API — после Q1) |
| Цели: CRUD, числитель/знаменатель, сервер ≠ клики, условие не редактируется, основная цель (admin) | S6 |
| Воронка: шаги, порядок, окно; отчёт: дошедшие, потери, формула | S7 |
| Настройки этапа 2 с `If-Match`, «нет доменов — фильтр не действует» | S8, S10 |
| Все состояния; `data_gaps`; forbidden ≠ пусто; двойная отправка | S2, S4–S8 |
| Playwright на настоящем API: фильтр по источнику и цели, Back/Forward, обратный порядок ответов | S11 |

## Открытые вопросы (не в плане: backend и чужие тикеты)

- **Q1. `listPropertyKeys` не реализован.** В `tests/stage1_gate/inventory.json` `implemented: false`, маршрута нет ни в `crates/api/src/reports/routes.rs`, ни в `tenancy/routes.rs` (смонтированы только `approve`/`deny`). Владелец по `docs/backlog/README.md` — 3-04 (done 2026-12-08, долг не записан). Блокирует живую проверку панели свойств событий (S5/S12) и весь реестр 4-13. Нужен backend-срез «долг 3-04: `listPropertyKeys`» (чтение `property_key_registry`, `removed_keys`, `over_project_limit`) до S12 и до 4-13. Рекомендация — отдельный тикет-поправка через координатора сейчас, параллельно волне B.
- **Q2. Имя основной цели в портфеле.** `PortfolioProject` несёт `primary_goal_id` и `conversion_rate`, но не имя цели; план требует «главная цель». Без контракта — N запросов `listGoals`. Рекомендация в R5; если нужно имя — тикет-поправка контракта (`primary_goal_name`) у владельца 3-10.
- **Q3. Прошлый период на стенде.** Браузерный SDK не задаёт `occurred_at` в прошлом, поэтому в живом `conversion-diagnosis` прошлый период — нулевая база («нет базы для сравнения»). Изменение «X → Y» проверяется на mock (S10). Если нужен живой ненулевой прошлый период — крючок стенда (4-14) или серверные события с прошлым `occurred_at` через backend key (в пределах `event_too_old`).
- **Q4. Время живых прогонов.** Каждый путь ждёт watermark (~150 с, `report-live-flow.ts`); два новых spec с несколькими путями — +8–12 мин к `live-e2e`. Решение по бюджету шага — у владельца 4-14/4-10.

## Открытые решения (рекомендация планировщика)

| # | Вопрос | Рекомендация | Почему (одна строка) |
| --- | --- | --- | --- |
| R1 | Где случаи ошибок 4-02: общий `errors.json` или локальные fixtures | S0 правит `errors.json` и `dto_reports.py` (расширение «Пишет» решением координатора, как 4-01 S0); **объединить с 4-03 S0** в один срез | Проверка по OpenAPI бесплатна; два параллельных S0 конфликтуют в одних файлах |
| R2 | Эталоны подключения desktop трогают и 4-02 S10 (sidebar), и 4-03 (содержимое) | 4-02 S10 переснимает только своё; 4-03 переснимает все 6 `integration-*` **после** влития 4-02 S10 (rebase + `changed`). Если 4-03 успеет раньше — 4-02 S10 переснимает 4 desktop поверх | Каждый тикет переснимает свои изменения один раз; порядок убирает двойной просмотр |
| R3 | `ReportBlock` для не-отчётных DTO | Вынести ядро `DataBlock<T>` (S2), `ReportBlock` — обёртка без изменения разметки; 4-03 и 4-05 берут `DataBlock` | Одно поведение «ошибка остаётся на экране», автоповторы и 409 — без копий |
| R4 | Период портфеля по умолчанию | Оставить `7d` (как сейчас и как D1 4-01); пресеты те же, что у экранов проекта | Портфель — один запрос на все проекты; 31 день по ADR-0006 п. 7 — про проектные отчёты |
| R5 | Колонка «основная цель» в портфеле | Показывать конверсию основной цели с числителем/знаменателем и подписью «Основная цель», имя — ссылкой «Цели проекта»; без N запросов `listGoals` | Контракт не несёт имени (Q2); 8–10 лишних запросов на каждый показ портфеля не нужны |
| R6 | Редактор воронки: диалог или страница | Страницы `…/funnels/new` и режим правки на `…/funnels/[funnel]`; порядок — кнопки «Выше/Ниже», без drag-and-drop | До 8 шагов неудобны в диалоге; Back работает; клавиатура и axe проще |
| R7 | Серверный шаг воронки: проверять на клиенте или только сервером | Только сервер: редактор даёт выбрать «Шаг из цели», включая серверные, 422 `/steps/<i>/source_class` → ошибка у шага | Карточка требует «ошибку поля» на настоящем API; один источник правды |
| R8 | Где показывать значения свойств событий | Не на экране событий: ключ → подробный отчёт 4-01 `prop:<key>` с фильтром `name:is:<событие>` | План: «не журнал человека»; защита S-7 уже в подробном отчёте |
| R9 | Пресет «Сегодня» с `period_in_future` у своих дат | Автосдвиг на предыдущие сутки — только у пресета; у своих дат — «Период ещё не начался» без повтора | Буква карточки (A2-10) говорит о пресете; свои даты пользователь выбрал сам |
| R10 | Удалённая цель в URL (`goal`) | 404 `not_found` отчёта → убрать `goal` из URL (replace), уведомление «Цель не найдена», отчёт без цели | Иначе экран застревает в ошибке; поведение 3-05 (404) уже в коде API |
| R11 | Настройки этапа 2: путь правки timezone и фильтра hostname | Timezone — `updateProject` (без `If-Match`), домены — `updateProjectSettings` с `If-Match`, фильтр — существующий `updateEnvironment` в блоке сред | Так разделён контракт; карточка «с If-Match» относится к `updateProjectSettings` |
| R12 | Портфель в mock-эталоне: часы и timezone браузера | `timezoneId: "Europe/Kyiv"`, `page.clock` на `2026-11-11T23:30:00Z` в тесте портфеля | Детерминированные даты пресета; тот же `REFERENCE_NOW`, что в 1-08 и тесте карточки |

## Пробелы контракта

- **G1.** Код ошибки серверного шага воронки не записан в OpenAPI (`FunnelInput`: «— 422» без `path`/`code`); реализация — `/steps/<i>/source_class invalid_format`. Закрывает S0 текстом.
- **G2.** 404 на чужую/удалённую `goal_id` в отчётах не описан у `GoalQuery` (долг 3-05). Закрывает S0 текстом.
- **G3.** `PortfolioProject` без имени основной цели (Q2, R5).
- **G4.** `errors.json`/checker не знают операций целей, воронок и настроек (`OPERATION_STATUSES`): S0.
- **G5.** Нет DTO-fixtures `GoalList`, `FunnelList`/`Funnel`, `PropertyKeyList`, разбивки по `name`, пустого отчёта целей, `ProjectSettings` без доменов и с `timezone_change`, портфеля с Tokyo/LA на одни даты: локальные typed fixtures (S1, S3).

## Риски

- Пересъёмка S4 и S10 — Docker и amd64-эмуляция (~3–4 мин на прогон), строго по одному прогону с 4-03; перед каждым `df -h /`.
- Смена семантики портфеля ломает тесты 1-08 (`reference-projects`, `reference-fixes`, «portfolio search, sort, per-project dates» в `reference-screens.spec.ts`) — переписать утверждения на новую семантику в S4, не ослабляя.
- `DataBlock` в S2 трогает код, рисующий 7 эталонов обзора: обязательный прогон образа без update.
- Живые spec 4-02 зависят от свежести watermark стенда и Q1; S11 закрывается без Q1, S12 — нет (панель свойств).
