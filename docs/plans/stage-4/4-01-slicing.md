# Предложение нарезки 4-01 «Frontend: обзор и отчёты»

Дата: **2026-12-10**. База: `main` `adca310a9` (чистое дерево). Статус: **черновик исполнителя** (scratchpad), карточек не создаёт и статусов не меняет. S1…S11 — локальные обозначения срезов, не тикеты.

Нормативные источники: [карточка 4-01](../../backlog/stage-4.md#4-01-frontend-обзор-и-отчёты), [stage-4-screens.md](../../frontend/stage-4-screens.md) (общие состояния, S-7), [reference-screens.md](../../frontend/reference-screens.md) (эталоны, пересъёмка), план `production-saas-plan.md` §«Основной экран аналитики», «Карта экранов», «Адаптивность и состояния»; OpenAPI `getOverviewReport`, `getTimeseriesReport`, `getBreakdownReport`, `listDimensions`, `getRangeEstimate`, ответы `ReportError`, `RateLimited`, `Unavailable`, `Conflict`, схемы `ReportEnvelope`, `ErrorDetails.allowed_period`, `DataGap`, `TimeseriesResult`, `BreakdownResult`/`BreakdownRow`, `DimensionInfo`, `RangeEstimate`, `RegistryHoldInfo`; [metrics.md](../../contracts/metrics.md) «Метрики», «Периоды и timezone», «Формат значений», «Разрывы данных», «Временные ряды», «Фильтры»; ADR-0002 §4 (месяц UTC), ADR-0006 п. 7 (31 день, оценка), ADR-0008 п. 2 (`metrics_v`), ADR-0010 п. 5 (иконки без внешних `img-src`). Входной gate: [stage-4-entry-gate.md](../../reviews/stage-4-entry-gate.md) — текст закрыт, `schema.gen.ts` совпадает со спецификацией.

## Что уже есть (1-07, 1-08, 1-09) и что с этим делать

| Есть | Где | Решение |
| --- | --- | --- |
| Обзор: KPI (`MetricsView`), ряд просмотров по дням (`TimeseriesView`, своя SVG, таблица значений в `<details open>`), top страниц (`BreakdownView`), частичные ошибки (`PartialErrors`), skeleton | `src/app/o/[org]/p/[project]/overview/overview-screen.tsx`, `src/components/reports/*` | Не переписывать на месте до S10: эти компоненты рисуют 7 эталонов обзора. Новые компоненты — рядом, монтаж на обзор один раз в S10 |
| `ErrorBlock` (общая ошибка без кодов отчётов) | `src/components/states.tsx`, используется портфелем, диагностикой, home | Не трогать (эталон `portfolio-error`). Новый `ReportBlock` для отчётов; 4-02/4-03 мигрируют сами |
| URL-состояние: env, period (пресеты `today/7d/30d/90d/12mo` или from/to), compare, filters (валидные, сортированные, ≤10), carry-over без `prop:` | `src/lib/url/report-state.ts`, `use-report-state.ts`, `period.ts` | Расширить (metric, interval, goal, пресет 31d), не ломая канонический вид текущих URL |
| Ключи кеша с полным scope, поколения (`CacheEpoch`), «Обновляется» только при смене фильтра | `src/lib/query/keys.ts`, `epoch.ts`, `src/lib/queries.ts` | Переиспользовать; новые хуки — в `src/lib/reports/report-queries.ts` |
| Транспорт: повтор GET на 503 ≤3 раз за 30 с по `Retry-After` (cap 10 с) | `src/lib/api/read-retry.ts` | Оставить. 429 он не повторяет — это задача уровня запроса (S1) |
| Разбор ошибки: `toApiError` → `ApiError{status, code, details, retryAfterMs}` | `src/lib/api/errors.ts` | **Баг:** `errorDetailsOf` выбрасывает `allowed_period` и `required_role`, в `ApiError` нет `scope`. Чинится в S1 |
| Мок-транспорт из fixtures, сценарии по cookie `mlk_reference` | `src/mocks/transport.ts` (161 стр.) | Новые маршруты отчётов — в отдельном `src/mocks/reports.ts` |
| Эталоны: 25 PNG (обзор 4 основных + gaps/zero/partial; портфель 5; подключение 6; auth 7), axe в spec фильтрует только serious/critical | `frontend/e2e/reference-screens*` | Пересъёмка только в S10, список — в отчёте среза |
| Live-прогон `pnpm e2e:live` на `scripts/dev/live_stack.py` | `frontend/e2e-live`, шаг `live-e2e` | В стеке **нет ingest, worker и демо-сайта** — см. пробел G8 |

## Принципы нарезки

1. **Один срез — один вливаемый инвариант**, CI зоны зелёный после merge.
2. **Пиксели эталонов не меняются до S10.** Срезы S1–S9 не трогают разметку обзора, портфеля и подключения; S7/S8/S9 подтверждают это прогоном образа без `METRILARK_E2E_UPDATE`. Одна пересъёмка и один просмотр ревьюером (находка Q-25).
3. **Ранняя точка монтажа — подробный отчёт** (`…/reports/[dimension]`, новый экран без эталонов, S8): на нём живут все общие состояния, фильтры и mock-Playwright до сборки обзора.
4. **Только mock-сборка и DTO до S11.** Живой стенд нужен только S11.
5. **Переиспользование 4-02/4-03/4-13** — общие модули в `src/lib/reports/` и `src/components/reports/`, без привязки к обзору (таблица «Что ждут 4-02 и 4-13»).
6. **«Пишет» карточки:** `frontend/` и `docs/contracts/fixtures/dto/errors.json`. Остальные недостающие DTO — типизированные локальные fixtures в `frontend/fixtures/dto/` (как 1-08).
7. **Стиль кода — как вокруг:** плотный JSX, Tailwind-токены, `readonly`-пропсы, файлы < 400 строк, без `dangerouslySetInnerHTML` (lint), тексты UI на русском.

### Общие проверки каждого среза (узкий CI, решение владельца 2026-12-07)

`cd frontend && pnpm install --frozen-lockfile && pnpm lint && pnpm typecheck && pnpm test`. Дополнительно по срезу — в его разделе. Полный шаг `frontend` (с `gen:api:check`, `build`, `build:mock`, `run_e2e_in_image`, `pnpm audit`) — при merge S10 и в конце тикета (режим скорости 2026-12-10). Перед образом e2e — `df -h /` (правило диска).

## Что ждут 4-02, 4-13 (и 4-03, 4-05) от 4-01

| Потребитель | Что берёт | Срез |
| --- | --- | --- |
| 4-02 события, цели, воронки, портфель | `ReportBlock` и классификатор отказов; `FilterChips` + редактор; `PeriodPicker`; `BreakdownTable` (события = `getBreakdownReport` по `name`); `useReport`/`useDimensions`; goal в URL; `DataText`/`SafeLink`; общий набор враждебных строк и `hostile-strings.live.spec.ts`; разбор 422 `period_in_future` (портфель сам запрашивает прошлые сутки) | S1, S2, S3, S5, S6, S8, S11 |
| 4-13 realtime, экспорт, реестр, аудит, баннер hold | `ReportBlock`/`FailureView` (503 `reports_restoring`, 429 с `Retry-After`), `useRetryAfter`, `OfflineBanner`, `LifecycleGate` (экран удержания; баннер добавит 4-13), `DataText` | S1, S3, S4 |
| 4-03 диагностика | `FailureView` для 503 `reports_restoring` и 429 `scope: project` | S1, S3 |
| 4-05 удаление | `LifecycleGate` ведёт 409 `project_deleting`/`organization_deleting` на экран удаления; 4-05 заменяет временный экран своим | S4 |

## Срезы

### S1 — Ошибки отчётов: fixtures, разбор, классификатор, политика повторов

**Цель:** один источник правды «ответ API → состояние отчёта» для всех экранов этапа 4, проверенный на `errors.json`.

**Файлы:**
- `docs/contracts/fixtures/dto/errors.json` — новые случаи (раздел «Новые случаи errors.json»).
- `src/lib/api/errors.ts` — `ErrorDetails` через zod: `fields`, `organizations`, `required_role`, `allowed_period{from,to,max_days}` (даты ISO, `from ≤ to`, `max_days ≥ 1`; иначе поле отбрасывается); `ApiError.scope` (enum из `Error.scope`).
- `src/lib/reports/report-failure.ts` (новый) — `classifyReportFailure(error): ReportFailure`, union: `unavailable{retryAt}`, `restoring{retryAt}`, `queued{retryAt}`, `period_unavailable{code, allowedPeriod|null}`, `period_in_future`, `period_invalid{fieldCode}`, `filter_not_allowed{filterIndex|null}`, `forbidden{requiredRole}`, `access_lost`, `deleting{entity}`, `server_error`, `offline`, `unknown`.
- `src/lib/reports/retry-policy.ts` (новый) — `reportRetry(failureCount, error)` и `reportRetryDelay(...)`: 429 `scope: organization` — до 3 повторов с задержкой `Retry-After` + 0–100 мс; остальные ApiError — без повтора; сетевые — как сейчас (2).
- `frontend/fixtures/dto/errors.ts` (новый) — типизированная обёртка `errors.json` + локальные случаи вне контракта: 500 `internal_error`, 403 `insufficient_role` у отчёта (G1).

**Состояния:** модель всех общих состояний-ошибок (UI — S3).

**Тесты (vitest):**
- `tests/unit/report-failure.test.ts` — каждый случай `errors.json` и локальные → ожидаемый вид; неизвестный код → `unknown` (контракт: новый код = общая ошибка); `raw_not_retained` с и без `allowed_period`; `validation_failed` + `fields[{path: query.from, code: period_in_future}]` → `period_in_future`.
- `tests/unit/error-details.test.ts` — `allowed_period` и `scope` доходят до `ApiError`; кривой `allowed_period` (from > to, max_days 0, не дата) отбрасывается, ошибка не падает.
- `tests/unit/report-retry-policy.test.ts` — fake timers: 429 `organization` повторяется не раньше `Retry-After`, максимум 3, затем ошибка наружу; 429 без scope и 503 на уровне запроса не повторяются.

**CI:** общие + `scripts/ci.sh --only fixtures` (`verify.py --require-schema` с закреплённым jsonschema 4.26; локальный 4.21 даёт известный ложный отказ «hour 24»).

**Объём:** ~550 строк (JSON ~200). **Зависит от:** —. **Параллельно с:** S2.

### S2 — Строки из приёма и иконки источников

**Цель:** общая защита S-7 для всех экранов и встроенный набор иконок (ADR-0010 п. 5).

**Файлы:**
- `src/components/data/data-text.tsx` (новый): `visibleDataString(value)` — bidi (U+202A–202E, U+2066–2069, U+200E/200F, U+061C) и нулевая ширина (U+200B–200D, U+2060, U+FEFF) заменяются видимой меткой (`‹U+202E›`-подобно, в `<span>` с `aria-label`); `<DataText value>` — только текст, изоляция `<bdi>`, чтобы не менять порядок соседних подписей; `<SafeLink href>` — ссылка только для `http:`/`https:` (разбор `URL`), `rel="noopener noreferrer"`, иначе текст.
- `src/lib/reports/source-icons.ts` + `src/components/reports/source-icon.tsx` (новые): inline SVG-монограммы по `name` из `docs/contracts/referrer-sources.json` (25 источников, версия 1), нейтральная иконка для неизвестного host и `null`; ни одного `<img>`.
- `e2e-shared/hostile-strings.ts` (новый) — общий набор: `<img src=x onerror=…>`, `"><svg onload=…>`, `javascript:alert(1)`, U+202E, U+200B (+ ожидания видимой замены); его же берут 4-02/4-03/4-13/4-10.

**Тесты:**
- `tests/unit/data-text.test.tsx` — каждая враждебная строка видна буквально, в DOM нет созданных элементов и `on*`-атрибутов; bidi/нулевая ширина заменены; `SafeLink` для `javascript:`, `data:`, относительной и `http(s)`.
- `tests/unit/source-icons.test.ts` — у каждого `name` из `referrer-sources.json` есть иконка (версия таблицы закреплена в тесте), неизвестный → нейтральная; в разметке нет `<img`/`href=` внешних.

**CI:** общие. **Объём:** ~450 (SVG-пути монограмм — генератор по букве, не 25 файлов). **Зависит от:** —. **Параллельно с:** S1.

### S3 — Общие состояния отчёта: `ReportBlock` и `FailureView`

**Цель:** все общие состояния stage-4-screens.md в одном переиспользуемом блоке; «ноль только при успешном нулевом ответе».

**Файлы:**
- `src/components/reports/report-block.tsx` (новый): принимает результат `useQuery<Report>` и `render(data)`; состояния: загрузка (устойчивый skeleton, при смене scope старое скрыто), «Обновляется» (только `isPlaceholderData`), пусто (200 с нулями/пустым `items` — «нет данных за период»), нет результатов (пусто при активных фильтрах — кнопка «Сбросить фильтры» через колбэк), частичная ошибка (`errors[]` с `block` — retry только этого блока, остальное видно; обобщить `PartialErrors` для блоков `breakdown`, `timeseries`, `metrics`, `comparison`), устарело (S4 даёт маркер), ошибка → `FailureView`.
- `src/components/reports/failure-view.tsx` (новый): тексты из stage-4-screens.md; `unavailable` — «Временно недоступно», `restoring` — «Отчёты восстанавливаются после сбоя», `queued` — «Отчёты в очереди», после 3 автоповторов кнопка «Повторить»; `period_unavailable` с `allowedPeriod` — одна кнопка «Показать за <from> — <to>» (меняет период в URL), без него — объяснение без retry; `period_in_future`, `period_invalid` — объяснение без retry; `filter_not_allowed` — «Этот фильтр нельзя использовать» + ссылка на chip; `forbidden` — «Недостаточно прав» (кеш не трогается); `server_error` — ошибка экрана без частичных данных.
- `src/lib/reports/use-retry-after.ts` (новый): таймер повторного запроса не раньше `retryAt`; кнопка недоступна до `retryAt` (обратный отсчёт в `aria-live=polite`); для `unavailable` — до 3 циклов, для `restoring` — пока вкладка видима (решение D4).
- `stories/report-states.stories.tsx` — по истории на состояние.

**Тест компонента на DTO-fixture на каждое общее состояние** (требование карточки, шаг CI `frontend`): `tests/unit/report-shared-states.test.tsx` — по `it` на строку таблицы «Общие состояния»: загрузка, пусто (`overviewZero`), нет результатов, частичная ошибка (`partial-error.json`), устарело, нет прав, не участник (вызов `loseAccess`, без своего UI), временная недоступность, восстановление, очередь, период недоступен ×2, период ещё не начался, разрыв данных (`ts-data-gaps`), ошибка сервера. Офлайн, удаление и удержание тестирует S4 своими файлами; проводку `LifecycleGate`/`isStale` в `ReportBlock` и её тест делает S8 (S3 ∥ S4 без общих файлов). Плюс `tests/unit/report-retry-after.test.tsx` (fake timers: нет запроса до `retryAt`, ровно один после).

**CI:** общие. **Объём:** ~800. **Зависит от:** S1. **Параллельно с:** S4, S5.

### S4 — Жизненный цикл сущности, офлайн, «устарело»

**Цель:** 409 удаления, удержание реестра, «Нет соединения», пометка «данные устарели».

**Файлы:**
- `src/components/reports/lifecycle-gate.tsx` (новый): на 409 `project_deleting`/`organization_deleting` — `removeQueries` по префиксу `projectScope`/`organization`, перечитать `listProjects`/сессию и выбрать экран по `Project.registry_hold`/`OrganizationSummary.registry_hold`: удержание — экран удержания без слов об удалении и без данных сущности (G3, G4); иначе — временный экран «Проект удаляется» со ссылкой на настройки проекта (4-05 заменит, D7).
- `src/components/shell/offline-banner.tsx` (новый) + монтаж в `app-shell.tsx`: `onlineManager` react-query, «Нет соединения», повтор при восстановлении (react-query сам продолжит `paused`-запросы). Онлайн — баннер не рендерится, пиксели эталонов не меняются.
- `src/lib/reports/freshness.ts` (новый): `isStale(report)` — `generated_at − processed_until > 120 с` (D13, G5); маркер «Данные устарели · обработано до …» для `ReportBlock`.
- `frontend/fixtures/dto/lifecycle.ts` (новый) — проекты с `registry_hold` и в `deleting.*` поверх `projects.json` (G6).

**Тесты:** `tests/unit/lifecycle-gate.test.tsx` (hold ≠ deleting; текст hold без «удал*»; запросы сущности сброшены), `tests/unit/offline-banner.test.tsx`, `tests/unit/freshness.test.ts`.

**CI:** общие. **Объём:** ~400. **Зависит от:** S1. **Параллельно с:** S3, S5.

### S5 — Слой данных: URL, хуки отчётов, измерения, оценка периода, мок-маршруты

**Цель:** всё, что обзору и подробным отчётам нужно от API и URL, без UI.

**Файлы:**
- `src/lib/url/report-state.ts`: `metric` (MetricKey, по умолчанию `pageviews`), `interval` (`hour|day|week|month`, по умолчанию `day`; `hour` отбрасывается при периоде > 31 дня), `goal` (`GoalId`), пресет `31d` вместо `30d` (старый `period=30d` → по умолчанию, D1); умолчание периода — параметр экрана (`defaultPeriod`), значение для обзора пока прежнее `7d` (переключит S10). `carryOverToProject` сбрасывает `goal` (цель проектная). Канонический порядок ключей сохраняет текущие URL байт в байт.
- `src/lib/reports/report-queries.ts` (новый): `useReport(scope, op, params)` для overview/timeseries/breakdown (`dimension`, `limit`, `search`, `goal_id`, `metric`, `interval`), `retry`/`retryDelay` из S1, `keepPreviousWhileFiltering`, ключи со всеми параметрами; `useDimensions(scope)`; `useRangeEstimate(...)`. `src/lib/queries.ts` — прежние `useOverview`/`useTimeseries`/`useBreakdown` остаются (обзор до S10).
- `src/mocks/reports.ts` (новый), вызов из `transport.ts`: разбивка по любому измерению (fixtures + локальные), `listDimensions`, `getRangeEstimate` из `range-estimate.json`, ошибки по cookie `mlk_report_error=<case-id>` с заголовками (`Retry-After`) из `errors.json`; запрос за `allowed_period` → 200; счётчик запросов в `sessionStorage` для e2e.
- `frontend/fixtures/dto/`: `dimensions.ts` (DimensionList: встроенные + `prop:plan` filterable, `prop:session_hash` с `reason: excluded`), `breakdown-dimensions.ts` (device_type, browser, os, entry_path, exit_path, referrer_source с `null`-строкой), `legacy-metrics.ts` (конверт с `legacy_metrics_v_days`), `hostile-reports.ts` (значения разбивки из набора S2).

**Тесты:** `tests/unit/report-state.test.ts` (расширить: metric/interval/goal/31d, неверное → умолчание, канонический вид прежних URL не меняется), `tests/unit/report-queries.test.tsx` (ключ содержит все параметры; ответы в обратном порядке не попадают в кеш; смена только фильтра держит прежний результат с «Обновляется»; 429 повторяется по политике S1), `tests/unit/mock-reports.test.ts` (каждый случай `errors.json` отдаётся с кодом и заголовками; `allowed_period` → 200).

**CI:** общие + `pnpm build && pnpm check:bundle` (мок не утёк) + `pnpm build:mock`. **Объём:** ~800. **Зависит от:** S1. **Параллельно с:** S3, S4.

### S6 — Фильтры-chips и выбор периода

**Цель:** chips «изменить / удалить один / сбросить все», редактор фильтра, период с пресетами и своими датами, предварительная оценка.

**Файлы:**
- `src/components/reports/filter-chips.tsx` (новый): chip = `AppliedFilter`-группа из URL (подпись измерения, оператор, значения через `DataText`); кнопки «Изменить», «Удалить фильтр …», «Сбросить все»; фокус после удаления уходит на соседний chip или «Добавить фильтр»; chip с `filter_not_allowed` помечен.
- `src/components/reports/filter-editor.tsx` (новый): диалог (`<dialog>`, возврат фокуса), измерения из `useDimensions` (только `filterable`; `reason` объясняет недоступные), операторы `is/is_not/contains/not_contains`, значение 1–512 байт UTF-8, ≤10 фильтров (`MAX_FILTERS`).
- `src/components/reports/period-picker.tsx` (новый): пресеты (`Сегодня`, `7 дней`, `31 день`, `90 дней`, `12 месяцев`) + «Свои даты» (валидация как в портфеле: `aria-invalid`, `describedby`, значения и фокус сохраняются); перед применением периода > 31 дня, с фильтрами или с `interval=hour` — `getRangeEstimate` (`report=overview` и текущий ряд): `allowed=false` → предложение «Показать за <allowed_period>» одной кнопкой, без `allowed_period` — объяснение (D3).

**Тесты:** `tests/unit/filter-chips.test.tsx` (добавить/изменить/удалить/сбросить, клавиатура, враждебное значение буквально, порядок совпадает с каноническим URL), `tests/unit/filter-editor.test.tsx` (неfilterable недоступно с причиной; 512 байт; 11-й фильтр запрещён), `tests/unit/period-picker.test.tsx` (оценка denied → кнопка допустимого периода; allowed → применение; `history_not_retained` без `allowed_period` → без кнопки; клавиатура).

**CI:** общие. **Объём:** ~750. **Зависит от:** S2, S5. **Параллельно с:** S7.

### S7 — KPI с определениями и график выбранной метрики

**Цель:** компоненты KPI и графика по плану (не смонтированы на обзоре до S10).

**Файлы:**
- `src/lib/reports/metric-definitions.ts` (новый): определения 10 метрик по metrics.md «Метрики» коротким языком; «Посетители — оценка, не люди»; подпись ADR-0002 §4: «Потребление считается по месяцам UTC, отчёт — по дням часового пояса проекта; на границе месяца числа могут не совпасть» (D18); «Определения метрик v{metrics_v}».
- `src/components/reports/kpi-grid.tsx` (новый): карточка KPI — кнопка выбора метрики графика (`aria-pressed`, пишет `metric` в URL), значение через существующий `MetricValue`, раскрываемое определение (`<details>`), у конверсии числитель/знаменатель, «оценка», «мало данных», сравнение («нет базы для сравнения» вместо бесконечного роста), причины null; `conversion_rate`/`goal_events` — только при `goal` (D8).
- `src/components/reports/metric-chart.tsx` (новый, на основе `chartSegments`): ряд выбранной метрики и единицы (`visitor_days`/`visitors`/`count`/`fraction`/`ratio`/`seconds`), прошлый период — подписанный пунктир, **неполный интервал** — отдельный штриховой сегмент + легенда «Интервал ещё не закрыт», **разрывы** — заштрихованная полоса с подписью «Данные недоступны» (null рвёт линию, не ноль), дни `legacy_metrics_v_days` — пометка «по прежним определениям»; выбор интервала (`hour` только при ≤ 31 дне); таблица значений с клавиатуры (`<details open>`, `<th scope=row>`), все подписи — текст React, без HTML-форматтеров.

**Тесты:** `tests/unit/kpi-grid.test.tsx` (все метрики `overview.json`/`partial-error.json`, нулевая база, `incomplete_baseline`, конверсия с числителем/знаменателем, определения раскрываются с клавиатуры), `tests/unit/metric-chart.test.tsx` (все 7 случаев `timeseries.json`: `ts-incomplete-today` — неполный сегмент; `ts-data-gaps` — полоса и null ≠ 0; `ts-hour-visitors` — `visitors`, без суммы в KPI; `ts-foreign-timezone-visitors` — причина `timezone_differs_from_project`; `ts-fraction-null-previous`; `ts-week-clipped`; legacy-дни), `tests/unit/report-values.test.tsx` — без изменений.

**CI:** общие. **Объём:** ~800. **Зависит от:** S1, S5 (типы URL). **Параллельно с:** S6.

### S8 — Подробный отчёт `…/reports/[dimension]`

**Цель:** первый экран, где всё собрано: состояния, chips, период, таблица; точка монтажа для mock-Playwright.

**Маршрут:** `src/app/o/[org]/p/[project]/reports/[dimension]/page.tsx` + `report-detail-screen.tsx`; измерение проверяется по `Dimension` (включая `prop:<key>`) — неверное → `notFound()` до запроса; только измерения из `listDimensions`.

**Файлы:**
- `src/components/reports/breakdown-table.tsx` (новый, общий с 4-02): все метрики строки (`visitors`, `visits`, `pageviews`, `events`, `bounce_rate`; с `goal` — `conversion_rate`, `goal_events`), строка `other` берётся из поля `other`, а не по значению `"(other)"` (G14); `not_available_for_other` → «Недоступно для остальных»; `null` по измерению: referrer — «Прямые заходы», utm/prop — «Не указано»; пометки `truncated` и `daily_tail_folded`; иконка источника; значение через `DataText`, у `path` без ссылки (ссылку на сайт строить нельзя без домена; если появится — только `SafeLink`); клик по значению = фильтр `is` (не у `null` и `other`, D15).
- Экран: `ContextBar` + `PeriodPicker` + `FilterChips` + `LifecycleGate` + `ReportBlock`; лимит 100, «Показать все» → `limit=1000` (D17); поиск — параметр `search` (≤512 байт, задержка 300 мс, в URL, D16); ссылка «Назад к обзору» с тем же контекстом (без `search`).
- `src/components/shell/sidebar-nav.tsx` — без изменений (вход из карточек обзора в S10; до этого — по URL).
- `e2e/csp-gate.spec.ts` — экран `report-detail` в `SCREENS`.

**Тесты:**
- `tests/unit/breakdown-table.test.tsx` — 3 случая `breakdown.json` + локальные измерения; `other` и `null`; враждебные значения буквально; клик добавляет фильтр.
- `tests/unit/report-block-lifecycle.test.tsx` — проводка S4 в `ReportBlock`: 409 → экран удаления/удержания, «устарело» по `isStale`.
- `tests/unit/navigation-inventory.test.ts`, `tests/unit/app-inventory.test.ts` — новый маршрут без нарушений (без изменения правил).
- `e2e/report-detail.spec.ts` (mock): открыть по URL → клик по значению добавляет chip → удалить chip → Back/Forward восстанавливают; клавиатура: Tab проходит период, chips, поиск, таблицу; axe — **ноль нарушений любого уровня** (D12).

**CI:** общие + `pnpm build:mock` + `run_e2e_in_image` (без update): новый spec зелёный, 25 эталонов не изменились. **Объём:** ~850. **Зависит от:** S2, S3, S4, S5, S6. **Параллельно с:** —.

### S9 — Mock-Playwright общих состояний (требование карточки)

**Цель:** проверки навигации, фокуса и повтора из карточки на mock-сборке.

**Файлы:** `e2e/report-states.spec.ts` (новый), при необходимости `e2e/helpers/report-mock.ts` (cookie сценария, счётчик запросов).

**Сценарии:**
- 422 `raw_not_retained` с `allowed_period` → на экране ровно одна кнопка «Показать за …» → клик → отчёт за допустимый период, URL с новыми `from`/`to`, фокус на заголовке отчёта.
- 422 `raw_not_retained` без `allowed_period` → объяснение, кнопок retry нет.
- 503 `reports_restoring` (`Retry-After: 2`) → «Отчёты восстанавливаются после сбоя», остальной кабинет (sidebar, настройки) работает, повторный запрос не раньше 2 с (`page.clock`, счётчик запросов мока).
- 429 очереди (`Retry-After: 5`) → автоповтор не раньше 5 с, после трёх — кнопка «Повторить».
- 503 `temporarily_unavailable` → не ноль и не пустой экран.
- Офлайн (`context.setOffline`) → «Нет соединения», после восстановления — данные.
- 409 `project_deleting` и удержание → свои экраны, данных сущности нет.

**CI:** общие + `pnpm build:mock` + `run_e2e_in_image`. **Объём:** ~400. **Зависит от:** S8. **Параллельно с:** S10 (разные файлы; два прогона образа подряд, не одновременно — диск и Docker).

### S10 — Сборка обзора, компактные отчёты, пересъёмка эталонов

**Цель:** основной экран по плану и закрытие визуальной части карточки.

**Файлы:**
- `src/components/reports/report-card.tsx` (новый): компактная карточка с вкладками — «Источники / Кампании» (`referrer_source`, `utm_campaign`, `utm_source`, `utm_medium`), «Страницы / Входы / Выходы» (`path`, `entry_path`, `exit_path`), «Устройства / Браузеры / ОС» (`device_type`, `browser`, `os`); грузится только активная вкладка (`limit=10`, D14); клик по значению — фильтр; «Все» → подробный отчёт с контекстом; `BreakdownTable` в компактном режиме. Карточка целей — 4-02 (D8).
- `src/app/o/[org]/p/[project]/overview/overview-screen.tsx` — сборка: строка контекста (`ContextBar` с `PeriodPicker`), chips, `KpiGrid`, `MetricChart`, две колонки карточек (одна на < 768 px), `LifecycleGate`, `ReportBlock` на каждый блок; умолчание периода обзора — `31d` (D1).
- Удалить ставшие неиспользуемыми `overview-view.tsx`/`timeseries-view.tsx`/`partial-errors.tsx`, если на них никто не ссылается (портфель использует только `MetricValue`/`timestamp`).
- Обновить тесты, которые рендерят обзор: `overview-consistency`, `overview-updating`, `reference-fixes`, `organization-access`, `error-context`, `session-error-context` — те же утверждения на новую разметку, без ослабления.
- `e2e/reference-screens.spec.ts`: тест обзора — axe без фильтра по impact; `e2e/overview.spec.ts` (новый, mock): клавиатура — chips, период, таблица значений графика; выбор KPI меняет график; клик в карточке → chip; «Все» → подробный отчёт → Back → тот же обзор.
- Пересъёмка в закреплённом образе: `METRILARK_E2E_UPDATE=changed` → затем обычный gate. Ожидаемо меняются 7 PNG обзора (`overview-{light,dark}-{desktop,mobile}`, `overview-gaps/zero/partial-light-desktop`); портфель, подключение и auth — без изменений (иначе — разбор до merge). Список с причинами — в отчёте среза, просмотр свежим ревьюером (Q-25).
- `stories/reference.stories.tsx` — обзор на новых компонентах.

**Тесты:** `tests/unit/overview-screen.test.tsx` (новый: блоки независимы; частичная ошибка одного не прячет другие; ноль только у успешного ответа; смена проекта скрывает старое сразу) + обновлённые выше.

**CI:** полный шаг `frontend` (`lint`, `typecheck`, `test`, `gen:api:check`, `build`, `build:mock`, `run_e2e_in_image`, `pnpm audit`). **Объём:** ~850 кода + 7 PNG. **Зависит от:** S3–S8. **Параллельно с:** S9.

### S11 — Живые E2E: обзор и враждебные строки

**Цель:** живые пункты карточки.

**Файлы:** `e2e-live/overview.live.spec.ts`: вход → выбор проекта → обзор с ненулевыми числами (ждать, пока `processed_until` пройдёт отправленные события) → «Все» у карточки → подробный отчёт → Back (контекст и период те же). `e2e-live/hostile-strings.live.spec.ts`: события с демо-страницы SDK с путём, `utm_*`, `referrer` и строковыми свойствами из `e2e-shared/hostile-strings.ts`; на обзоре и подробных отчётах — в DOM нет созданных из данных элементов и `on*`, ноль `securitypolicyviolation`, строки видны буквально; имя события и ключ свойства с враждебным именем — отказ приёма, в отчётах их нет. Файл расширяемый: 4-02/4-03/4-13 добавят свои экраны. Общий шаг логина/проекта — `e2e-shared/report-live-flow.ts`.

**CI:** `pnpm exec playwright test --config playwright.live.config.ts --list` в шаге `frontend`; прогон — на стенде 4-14 (`scripts/dev/staging-up.sh`, `METRILARK_LIVE_BASE_URL`); в шаг `live-e2e` (`live_stack.py`) — только когда в нём появятся ingest, worker и демо-сайт (G8, D2).

**Объём:** ~450. **Зависит от:** S10, **4-14** (ingest + worker + демо-сайт с SDK, принимающий public id проекта теста и произвольный путь/query). **Параллельно с:** —.

## Порядок и параллельность

```
S1 ─┬─ S3 ─┐
    ├─ S4 ─┤
    └─ S5 ─┼─ S6 ─┐
S2 ────────┤      ├─ S8 ─┬─ S9
           └─ S7 ─┘      └─ S10 ── S11 (ждёт 4-14)
```

Волны (≤ 3 параллельно, разные файлы): **A** S1 ∥ S2 → **B** S3 ∥ S4 ∥ S5 → **C** S6 ∥ S7 → **D** S8 → **E** S9 ∥ S10 → **F** S11. Пересечения файлов: S3 и S4 не делят файлов — S4 отдаёт `LifecycleGate`/`isStale`, проводку в `ReportBlock` делает S8. S5 трогает `transport.ts` одной строкой. S6 и S7 оба читают типы URL из S5 и не пишут в общие файлы.

## Новые случаи `errors.json` (S1)

Все проходят `checks/dto_reports.py` (`OPERATION_STATUSES`, `REPORT_ERROR_CODES`) и схему `Error`; `context` — как в файле.

| id | operation | status | Тело | Зачем |
| --- | --- | --- | --- | --- |
| `err-temporarily-unavailable` | `getOverviewReport` | 503, `Retry-After: 2` | `temporarily_unavailable` | «Временно недоступно», повтор по `Retry-After` |
| `err-reports-restoring` | `getTimeseriesReport` | 503, `Retry-After: 30` | `reports_restoring` | состояние и e2e S9 |
| `err-range-estimate-unavailable` | `getRangeEstimate` | 503, `Retry-After: 5` | `temporarily_unavailable` | оценка без ClickHouse (консилиум 3-10 Q4) |
| `err-project-deleting` | `getOverviewReport` | 409 | `project_deleting` | экран удаления/удержания |
| `err-organization-deleting` | `getBreakdownReport` | 409 | `organization_deleting` | то же для организации |
| `err-period-in-future` | `getOverviewReport` | 422 | `validation_failed`, `fields[{path: query.from, code: period_in_future}]` | G2; 4-02 тоже нужен |
| `err-history-not-retained-whole-period` | `getOverviewReport` | 422 | `history_not_retained` без `allowed_period` (`to < agg_floor_date`) | ветка «без кнопки» |
| `err-raw-not-retained-overview-filters` | `getOverviewReport` | 422 | `raw_not_retained` + `allowed_period` (мультифильтр → raw) | одна кнопка на обзоре |
| `err-range-too-large-timeseries-hour` | `getTimeseriesReport` | 422 | `range_too_large` + `allowed_period` (почасовые visitors) | ряд с `interval=hour` |

Вне контракта, только `frontend/fixtures/dto/errors.ts`: 500 `internal_error` (G1), 403 `insufficient_role` с `required_role`.

## Неясности и рекомендуемые решения

| # | Вопрос | Рекомендация | Почему (одна строка) |
| --- | --- | --- | --- |
| D1 | «31 день по умолчанию»: где и как | Пресет `31d` вместо `30d`; умолчание `31d` только у экранов проекта (обзор, подробные), портфель остаётся `7d` до 4-02; включается в S10 | ADR-0006 п. 7 про бюджет проектных отчётов; не переснимать эталоны портфеля 4-02 в 4-01 |
| D2 | Где идут живые E2E 4-01 | На стенде 4-14; S11 ждёт 4-14; в `live-e2e` — когда `live_stack.py` получит ingest | Нужны ненулевые числа и демо-страница с SDK, которых в `live_stack.py` нет |
| D3 | Когда звать `getRangeEstimate` | Перед применением периода > 31 дня, с фильтрами или `interval=hour` (`overview` + текущий ряд); блоки всё равно обрабатывают свой 422 | Очередь организации 3 + 16; 422 отчёта авторитетен (S5-2), оценка лишь «заранее» |
| D4 | Автоповтор на 503 в UI | Транспорт как есть (≤3 за 30 с); затем `temporarily_unavailable` — ещё до 3 циклов по `Retry-After`, `reports_restoring` — по `Retry-After`, пока вкладка видима; кнопка недоступна до `retryAt` | «Повтор не раньше Retry-After»; restore длится долго, временный сбой — ограничен |
| D5 | 429 очереди | `retry` react-query ≤ 3 с задержкой `Retry-After` + 0–100 мс, затем «Повторить» | Буква stage-4-screens.md |
| D6 | Как отличить удержание от удаления на 409 | Перечитать `listProjects`/сессию и смотреть `registry_hold` | В теле 409 поля нет (G3) |
| D7 | Экран удаления до 4-05 | Временный «Проект удаляется» + ссылка в настройки; 4-05 заменяет | 4-05 владеет экраном удаления |
| D8 | Цель на обзоре | `goal` в URL и KPI конверсии в 4-01; выбор цели и карточка целей — 4-02 | `listGoals`/`getGoalsReport` в таблице экранов у 4-02 |
| D9 | Иконки источников | Свои SVG-монограммы, без логотипов брендов | План запрещает брендовые assets; `img-src` без внешних хостов |
| D10 | Новые эталоны подробного отчёта | Не добавлять; axe + DOM-проверки | Карточка требует только эталоны 1-08; меньше PNG на ревью |
| D11 | Когда менять пиксели обзора | Только в S10, одна пересъёмка | Иначе каждый срез переснимает и проходит ревью PNG |
| D12 | Строгость axe | Новые spec — ноль нарушений любого уровня; тест обзора в `reference-screens.spec.ts` — тоже, в S10 | Карточка: «без нарушений AA»; сейчас фильтр serious/critical |
| D13 | Порог «устарело» | `generated_at − processed_until > 120 с` | Тот же порог, что `processing_delayed` (2× p95); в контракте порога нет (G5) |
| D14 | Сколько запросов на обзоре | Overview + ряд + 3 карточки (только активная вкладка) = 5 | Очередь отчётов организации, 429 вероятнее при нескольких вкладках |
| D15 | Клик по `null` и `(other)` | Не кликабельны | Значение фильтра 1–512 байт; свёрнутый хвост не фильтруется |
| D16 | Поиск в подробном отчёте | Серверный `search`, в URL, не переносится на обзор | Back/Forward восстанавливает экран; `search` видит только именованные значения |
| D17 | Лимит подробного отчёта | 100, «Показать все» → 1000 | Контракт: offset нет, «показать все» — тот же запрос с `limit` ≤ 1000 |
| D18 | Подпись «месяц учёта UTC против дня отчёта» | Постоянно в раскрываемом блоке определений KPI | ADR-0002 §4 требует подписи; без шума на каждом периоде |
| D19 | `metrics_v` | «Определения метрик v{n}» в определениях; дни `legacy_metrics_v_days` помечены в графике и таблице | ADR-0006 пп. 6–7, ADR-0008 п. 2 |
| D20 | Где общий набор враждебных строк | `frontend/e2e-shared/hostile-strings.ts` (S2) | Нужен 4-02/4-03/4-13/4-10, общий для mock и live |

## Пробелы контракта

- **G1. 500 `internal_error`.** stage-4-screens.md требует состояние «Ошибка сервера 500», но у операций отчётов 500 не задокументирован, а `checks/dto_reports.py` (`REPORT_STATUSES`) отвергнет такой случай в `errors.json`. Предложение: тикет-поправка — общий ответ 500 в OpenAPI отчётов и в `OPERATION_STATUSES`; до неё — локальная fixture.
- **G2. `period_in_future` не код.** stage-4-screens.md пишет «422 `period_in_future`», а в `Error.code` его нет; `FromQuery` и metrics.md называют его без формы. Предложение: зафиксировать в OpenAPI `validation_failed` + `details.fields[{path: query.from, code: period_in_future}]` (так же `from_after_to`, `period_too_long`). 4-02 (портфель) зависит от этого.
- **G3. `registry_hold` «в ответах 409».** stage-4-screens.md («Баннер удержания реестра … и ответах 409»), а у `Error` такого поля нет: 409 удержания неотличим от удаления. Предложение: поправить текст stage-4-screens.md («клиент перечитывает `Project`/`OrganizationSummary`»), либо добавить признак в 409.
- **G4. Нет текста экрана удержания проекта/организации.** lifecycle.md «Тексты для пользователя» даёт только баннер hold `property_key`. Предложение: координатор добавляет текст в lifecycle.md; до этого временный текст без слов об удалении, 4-13 сверит.
- **G5. «Устарело» у отчётов не определено.** stage-4-screens.md: «`freshness` / `Usage.stale`», но в `ReportEnvelope.freshness` нет признака и порога; неясно, двигается ли watermark у проекта без событий. Предложение: порог 120 с (D13) и уточнение в metrics.md.
- **G6. Нет DTO-fixtures:** `DimensionList` (`listDimensions` не входит в `DOC_CHECKS` verify.py), `legacy_metrics_v_days`, разбивки `device_type`/`browser`/`os`/`entry_path`/`exit_path`, `referrer_source` с `null`, проект с `registry_hold` или в `deleting.*`. «Пишет» 4-01 — только `errors.json`. Решение: локальные типизированные fixtures в `frontend/fixtures/dto`; общий корпус — отдельной поправкой, если нужен Rust.
- **G7. Клиент теряет `allowed_period` и `scope`** (`src/lib/api/errors.ts`, `errorDetailsOf`) — не контракт, а баг фронтенда; чинит S1.
- **G8. Живой стенд.** Карточка ставит `overview.live.spec.ts` в шаг `live-e2e`, а stage-4-screens.md называет «живым API» `live_stack.py` (`METRILARK__ENV=test`). В `live_stack.py` нет ingest, worker и демо-сайта, поэтому «обзор с ненулевыми числами» и враждебные строки через демо-страницу там невозможны. Шапка stage-4.md и 4-14 говорят: живые E2E 4-01 — на 4-14. Нужна одна формулировка; рекомендация — D2. Требование к демо-сайту 4-14: принимает public id проекта теста и отдаёт SDK на произвольном пути и query.
- **G9. Карточка целей на обзоре.** План (п. 5) ставит «цели» в компактные отчёты обзора, а `getGoalsReport`/`listGoals` в таблице экранов — у 4-02. Решение D8.
- **G10. `(other)` как значение.** `BreakdownRow.value` = `"(other)"` у свёрнутого хвоста; реальное значение `utm_*` или свойства может совпасть с этой строкой. Текущий `BreakdownView` различает по строке. Решение: различать по полю `other` (S8); в контракте стоит оговорить.

## Риски

- Пересъёмка S10 требует Docker и эмуляции amd64 (~3–4 мин на прогон образа, установка и сборка внутри); один прогон за раз, перед ним `df -h /`.
- Стек `run_e2e_in_image` и `--network none`: мок-сценарии не должны зависеть от сети и реального времени — только `page.clock`.
- S11 закрывается только после 4-14; остальная часть «Готово, когда» закрывается без него (шапка stage-4.md).
