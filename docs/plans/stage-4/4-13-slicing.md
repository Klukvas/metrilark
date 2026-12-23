# Предложение нарезки 4-13 «Frontend: служебные экраны»

Дата: **2026-12-16**. База: `main` `5155a3419` (чистое дерево; 4-01, 4-02, 4-03 влиты; 4-05 S1–S8 влиты, S9 ждёт 4-04 S15; 4-06 S1 и S8 влиты, S9 в работе). Статус: **черновик планировщика**. Карточек он не создаёт и статусов не меняет. S1…S10 — локальные обозначения срезов, не тикеты. Номера срезов 4-06 — по [4-06-slicing.md](4-06-slicing.md): S9 — `createExport`/`listExports`/`getExport`, S10 — CSV и архив, S11 — задание экспорта, **S12 — `downloadExport`** (в сообщении координатора скачивание названо S11; здесь — нумерация документа 4-06).

Нормативные источники:
- [карточка 4-13](../../backlog/stage-4.md#4-13-frontend-служебные-экраны) (строки 153–179);
- [stage-4-screens.md](../../frontend/stage-4-screens.md): общие состояния и разделы «Экспорт», «Реестр ключей свойств», «Аудит», «Realtime», «Баннер удержания реестра»;
- [lifecycle.md](../../contracts/lifecycle.md), «Тексты для пользователя»: диалог и текст удаления ключа свойства, баннер hold `property_key`, экран удержания проекта и организации;
- [metrics.md](../../contracts/metrics.md), «Realtime»: окно 30 целых минут до watermark, ось, top-10, `data_gaps`;
- OpenAPI: `createExport`, `listExports`, `getExport`, `downloadExport`, `listPropertyKeys`, `approvePropertyKey`, `denyPropertyKey`, `requestPropertyDeletion`, `getPropertyDeletion`, `listAuditEvents`, `getRealtimeReport`; `registry_hold` в `Organization`, `OrganizationSummary`, `Project`;
- `tests/stage1_gate/inventory.json`: все операции, кроме четырёх операций экспорта, — `implemented: true`. Экспорт — `implemented: false` до 4-06 S9/S12;
- DTO: `docs/contracts/fixtures/dto/exports.json` (4-06 S1, 13 случаев: 5 состояний, все 6 `error_code`, `exports-page`, `export-created`), `property-keys.json` (2), `realtime.json` (2). DTO аудита и удаления ключей нет; ошибок экспорта, реестра и аудита в `errors.json` нет.

## Что уже есть и что с этим делать

| Есть | Где | Решение |
| --- | --- | --- |
| Экран удержания проекта и организации на 409 с перечитыванием `registry_hold`; тексты `HOLD_TEXT`; mock-cookie `mlk_registry_hold`; Playwright в `report-states.spec.ts` | `src/components/reports/lifecycle-gate.tsx`, `src/mocks/reports.ts`, `e2e/report-states.spec.ts` (4-01 S0, D6, G4) | Не переписывать. Новые экраны идут через `DataBlock`/`LifecycleGate` и получают экран удержания даром. S7 добавляет mock-проверку на новых страницах |
| `DataBlock<T>`, `FailureView` (`title`), `failureTitle` | `src/components/reports/data-block.tsx`, `failure-view.tsx` | Все чтения 4-13: состояния, 409 удаления/удержания, 503 `reports_restoring`, 429 с `Retry-After`. Своих спиннеров и текстов ошибок нет |
| `useAction`: двойная отправка, cooldown по `Retry-After`, step-up по 403 `reauth_required` с повтором, `loseAccess` | `src/lib/actions/use-action.ts`, `step-up.tsx`, `messages.ts` | Все мутации 4-13 (создать экспорт, approve/deny, удалить ключи) — через него |
| `Dialog`, `Field`, `ActionFeedback`, `QueryState` | `src/components/management/ui.tsx` | Переиспользовать |
| Запрос реестра `listPropertyKeys` с ключом `queryKeys.propertyKeys(scope)`; мок-маршрут `/properties` | `src/lib/settings/settings-queries.ts:84`, `src/mocks/reports.ts:78` | Тот же запрос и тот же ключ: инвалидация после approve/deny обновит и «Разрешённые свойства» событий |
| `property_policy` (`open`/`allowlist`), denylist и allowlist в настройках проекта | `src/components/management/project-config.tsx`, `getProjectSettings` | Режим реестра берётся оттуда. approve/deny повышают `config_version` → инвалидировать настройки проекта |
| `useProjectRole`, `useOrganizationRole` | `src/lib/session/project-role.ts` | viewer — без действий в реестре; аудит — owner. Пока роль `null`, кнопок нет |
| Пункт sidebar «Настройки и ключи» → `…/settings`; «Настройки организации» → `/o/<org>/settings` | `src/components/shell/sidebar-nav.tsx` | Добавить только `sectionPrefix`: подсвечивает подстраницы, на эталонах ничего не меняет (R2) |
| Типизированные обёртки контрактных JSON; локальные добавки к ошибкам «рядом с файлом» | `frontend/fixtures/dto/*.ts`, `fixtures/dto/errors.ts` | Новые обёртки `exports.ts`, `realtime.ts`, `audit.ts`, `property-deletions.ts` |
| Выбор случая ошибки мока `mlk_report_error=<case-id>`; `OWN_ROUTE_OPERATIONS` | `src/mocks/error-cases.ts`, `transport.ts`, `state.ts` | Новые операции входят в `OWN_ROUTE_OPERATIONS`: ошибка одной операции не ломает соседние блоки |
| `hostile-strings.live.spec.ts`, `e2e-shared/hostile-strings.ts` | `e2e-live/` | Realtime (путь, источник) добавляется в существующий spec |
| Инвентарь stage1 (страницы, `read_operations`) | `tests/stage1_gate/inventory.json`, `inventory_test.py` | В S7: 4 новые страницы → 30 страниц, 90 вызовов страниц, 60 RSC, 30 prefetch; `python3 -I tests/stage1_gate/inventory.py`, затем `--check` |

## Принципы нарезки

1. **Один срез — один вливаемый инвариант.** Узкий CI зоны зелёный после merge.
2. **Контрактные DTO первыми.** Аудит и удаление ключей — новые DTO в `docs/contracts/fixtures/dto/` (карточка «Пишет»), с проверкой схемы и правил, до компонентов (R1).
3. **Mock и компоненты до живого.** S2–S6 работают на DTO-fixtures и mock-сборке. Экспорт стартует на `dto/exports.json` 4-06 S1 и не ждёт backend.
4. **Компоненты без монтирования до S7.** S3–S6 дают компоненты и тесты, страниц не монтируют. До S7 не меняются ни эталоны, ни инвентарь, ни sidebar.
5. **R9: sidebar меняется в одном срезе с одной пересъёмкой** — S7. Новых эталонов нет: на новых экранах axe + DOM + тесты компонентов (как 4-05 R8).
6. **Живые срезы последними** и разделены по блокерам: то, что не ждёт 4-06, идёт раньше экспорта.
7. **«Пишет» карточки — `frontend/` и `docs/contracts/fixtures/dto/`.** Backend, OpenAPI и стенд в срезы не входят, см. «Нужно вне frontend». Исключения — регенерируемый `tests/stage1_gate/inventory.json` и новые проверки DTO в `docs/contracts/fixtures/checks/` (только добавление, без ослабления, R1).
8. **Строки из данных приёма — только текст** (`DataText`, S-7): пути и источники realtime, ключи реестра.
9. **Стиль — как вокруг:** плотный JSX, Tailwind-токены, `readonly`-пропсы, файлы < 400 строк, числа — `tabular-nums`, даты — `<time dateTime>`.

### Общие проверки каждого среза (узкий CI)

На хосте: `cd frontend && pnpm install --frozen-lockfile && pnpm lint && pnpm typecheck && pnpm test`. S1 — `bash scripts/ci.sh --only fixtures` вместо frontend-шагов.

Полный шаг `bash scripts/ci.sh --only frontend` — только в S7 (режим скорости). Живые срезы — `bash scripts/ci.sh --only live-e2e`. Перед образом — `df -h /`; два прогона образа одновременно не запускать.

## Срезы

### S1 — Контрактные DTO: аудит, удаление ключей, ошибки служебных операций

**Цель:** у каждого состояния экранов 4-13 есть проверенный по OpenAPI DTO-случай; компоненты не пишут ответы API руками.

**Файлы:**
- `docs/contracts/fixtures/dto/audit.json` (новый, `AuditEventPage`): страница с курсором и последняя страница; пустой журнал; `ActorRef` всех четырёх `kind`; `user_deleted: true`; действия с закрытыми `details` (`member.role_changed`, `member.removed`, `project.updated`, …) и без них; `export.requested`, `property.deletion_requested`.
- `docs/contracts/fixtures/dto/property-deletions.json` (новый, `PropertyDeletion`): `requestPropertyDeletion` 202 (`hidden`), `getPropertyDeletion` в `purging`, `verifying`, `completed` (с `completed_at` и `backups_expire_by`).
- `docs/contracts/fixtures/dto/errors.json` — новые случаи:
  - `createExport` 429 `rate_limited` с `Retry-After` (2 идущих; 20 за 24 ч), 503 `reports_restoring`, 422 поля периода;
  - `getExport`/`downloadExport` 409 `export_not_ready`, 410 `export_expired`, 404;
  - `requestPropertyDeletion` 429 `deletion_rate_limited`, 403 `reauth_required`;
  - `listAuditEvents` 403 `insufficient_role` (admin);
  - `getRealtimeReport` 503 `reports_restoring`.
- `docs/contracts/fixtures/checks/dto_audit.py` (новый) и регистрация в `dto.py` (`SCREENS` + `DOC_CHECKS`): новые сначала, `next_cursor` = null только на последней странице, `details` только у действий со схемой, `name` null у `user_deleted`.
- `docs/contracts/fixtures/checks/dto_errors.py`: `OPERATION_CODES` и `REQUIRED_ROLES` для операций экспорта, реестра, аудита (`owner`) и realtime; дрейф против `x-required-role` уже проверяет `check_required_roles`.
- Негативные случаи (`negative_cases`) на каждое новое правило.

**Тесты:** `python3 -I docs/contracts/fixtures/verify.py --require-schema`; новые негативы падают на мутации.

**CI:** `bash scripts/ci.sh --only fixtures`. **Объём:** ~550–700. **Зависит от:** —. **Параллельно с:** — (S2 импортирует эти файлы).

### S2 — Слой данных и мок служебных экранов

**Цель:** запросы и мутации 4-13 с правильным scope, ролью и опросом; мок проходит все DTO-случаи экспорта, реестра, аудита и realtime.

**Файлы:**
- `src/lib/exports/export-queries.ts` (новый): `useExports(org)` (курсор, `useInfiniteQuery`); `useExportJob(org, id)` — опрос, пока `queued`/`running`: 10 с, пауза при скрытой вкладке, стоп на финальном состоянии (R5); `createExport` через `useAction`; `exportFileHref(org, id)` — `/api/v1/orgs/<org>/exports/<id>/file`.
- `src/lib/settings/property-registry.ts` (новый): `approvePropertyKey`, `denyPropertyKey` (без step-up), `requestPropertyDeletion` (step-up, `useAction`), `usePropertyDeletion(org, project, id)` — опрос до `completed`; инвалидация `propertyKeys` и настроек проекта.
- `src/lib/audit/audit-queries.ts` (новый): `useAuditEvents(org)` — `enabled` только при роли `owner`; курсор.
- `src/lib/reports/realtime-query.ts` (новый): `useRealtime(scope)` — 60 с, пауза при скрытой вкладке, `placeholderData` предыдущего ответа (обновление не перемонтирует блок), `Retry-After` уважается.
- `src/lib/query/keys.ts` — `exports.*` (scope организации), `audit.*` (scope организации), `realtime` (scope проекта и среды), `propertyDeletion`.
- `src/lib/actions/messages.ts` — тексты `createExport` (лимит организации, 413, период), `approvePropertyKey`, `denyPropertyKey`, `requestPropertyDeletion` (`deletion_rate_limited`).
- `fixtures/dto/{exports,realtime,audit,property-deletions}.ts` — типизированные обёртки.
- `src/mocks/exports.ts` (новый): задания в `MockState`; `createExport` → `queued`, `getExport` по счётчику опросов `queued → running → ready`; третье идущее → 429 с `Retry-After`; `downloadExport` отвечает zip-байтами только через `page.route` в e2e (ссылка — навигация, не `fetch`, R4).
- `src/mocks/property-registry.ts` (новый): approve/deny меняют статус ключа; удаление → `reauth_required` без свежего step-up, затем `hidden → purging → verifying → completed`; 10 удалений в сутки → 429.
- `src/mocks/audit.ts` (новый), realtime — маршрут в `src/mocks/reports.ts`; `transport.ts` — по строке; `error-cases.ts` — новые операции в `OWN_ROUTE_OPERATIONS`.

**Тесты:**
- `tests/unit/service-queries.test.tsx`: admin и viewer — ни одного `listAuditEvents`; 403 `not_member` → `loseAccess` и очистка `exports.*`/`audit.*`; опрос экспорта и удаления останавливается на финальном состоянии; realtime при обновлении не теряет данные; approve/deny инвалидируют реестр и настройки.
- `tests/unit/mock-service-screens.test.ts`: каждый `id` четырёх DTO-файлов и новых случаев `errors.json` достижим; переходы экспорта и удаления.

**CI:** общие проверки. **Объём:** ~800–900. **Зависит от:** S1. **Параллельно с:** —.

### S3 — Экспорт: форма, список, статусы, скачивание (компонент)

**Цель:** экран экспорта на `dto/exports.json` 4-06 S1 во всех состояниях из stage-4-screens.md.

**Файлы:**
- `src/components/exports/export-form.tsx`: проект — текущий, среда — из контекста, период (`from`/`to` даты, timezone проекта по умолчанию), наборы (`overview`, `timeseries_day`, `breakdowns`, `goals`, ≥ 1), фильтры — текущие фильтры отчёта из URL чипами с удалением (≤ 10, R6). Ошибки полей 422 — в `Field`.
- `src/components/exports/export-list.tsx`: свои задания организации, новые сначала, колонка проекта (имя из кеша `listProjects`, удалённый — «Удалённый проект»), «Показать ещё» по `next_cursor`, пустой список (R3).
- `src/components/exports/export-status.tsx`: `queued`, `running`, `ready` со сроком `expires_at` и размером `size_bytes`, `failed` по каждому из 6 `error_code`, `expired` (по времени и после удаления ключа — один текст).
- `src/components/exports/export-download.tsx`: ссылка на API (`exportFileHref`, атрибут `download`) только у `ready` с `expires_at > now`; перед показом — свежий `getExport`; 409 `export_not_ready` и 410 `export_expired` превращаются в состояние строки (R4). Presigned-ссылок нет.
- `src/lib/exports/export-texts.ts` — тексты состояний и `error_code` (закрытая таблица `satisfies Record<…>`).

**Тесты:** `tests/unit/export-screen.test.tsx` — по одному на каждый случай `exports.json` (13) и ошибки S1 (429 с cooldown кнопки, 503, 410, 409); курсор; форма не уходит без набора; повторный клик не создаёт второе задание; axe-core компонента.

**CI:** общие проверки. **Объём:** ~650–800. **Зависит от:** S2. **Параллельно с:** S4, S6.

### S4 — Реестр ключей свойств: список, approve/deny, удаление со step-up (компонент)

**Цель:** реестр в режимах `open` и `allowlist`, действия admin, удаление задним числом с дословными текстами lifecycle.md.

**Файлы:**
- `src/components/properties/property-registry.tsx`: таблица (`key` через `DataText`, `status`, `value_types`, `events_7d`, `max_daily_cardinality`, флаги `probable_identifier`/`high_cardinality`, `redacted_values_7d`, даты), `registry_updated_at` (null — «время обновления неизвестно»), `over_project_limit`, `removed_keys` без значений, пусто.
- `src/components/properties/property-actions.tsx`: approve («Одобрить» в `allowlist`, «Снять запрет» у `denied`), deny («Запретить», без окна пароля); `deleted` не одобряется; viewer — без кнопок.
- `src/components/properties/property-deletion-dialog.tsx`: выбор 1–20 ключей; текст диалога «Имя ключа … заблокировано навсегда …» и последствия «Ключ скрыт из отчётов сразу …» — дословно из lifecycle.md (константы с тестом на точное совпадение); step-up через `useAction`.
- `src/components/properties/property-deletion-status.tsx`: `hidden`, `purging`, `verifying`, `completed` с `live_purge_deadline`, `backups_expire_by`; `requested_by` (удалённый пользователь — «Удалённый пользователь»); id операции в URL `?deletion=<id>`, чтобы состояние пережило перезагрузку (R7).
- `src/components/properties/property-key-hold-banner.tsx`: текст hold `property_key` дословно из lifecycle.md, без имени ключа. Показ — по сигналу контракта, которого пока нет (C1); до него компонент не подключается к данным.

**Тесты:** `tests/unit/property-registry.test.tsx` — оба DTO реестра, оба режима, все статусы, viewer без действий, deny без окна пароля, удаление: `reauth_required` → окно → повтор → `hidden` → `completed`, 429 `deletion_rate_limited`; тексты lifecycle.md побайтно; баннер без имени ключа и без слова «удал…» в тексте hold; axe-core.

**CI:** общие проверки. **Объём:** ~700–850. **Зависит от:** S2. **Параллельно с:** S3, S6.

### S5 — Аудит организации (компонент)

**Цель:** журнал owner с закрытыми текстами всех 38 действий и без IP/User-Agent.

**Файлы:**
- `src/components/audit/audit-log.tsx`: список, «Показать ещё» по `next_cursor`, пусто; не owner — «Недостаточно прав» (`FailureView`, запроса нет).
- `src/lib/audit/audit-texts.ts`: подписи 38 значений `AuditAction` и типов `target.type` (`satisfies Record<AuditAction, …>` — новое значение enum ломает typecheck); `details` по действию (`from_role`/`to_role`, `reason`, `fields`, …).
- `src/components/audit/actor-label.tsx`: `user` → имя; `user_deleted` → «Удалённый пользователь»; `system` → «Система»; `operator` → «Оператор Metrilark»; `provider` → «Платёжный провайдер». Цель — подпись типа и имя проекта из кеша, если известно; сырые id не показываются (R8).

**Тесты:** `tests/unit/audit-log.test.tsx` — все случаи `audit.json`, admin и viewer без запроса, «Удалённый пользователь», курсор; в DOM нет полей IP/UA (их нет и в схеме — тест на рендер всех ключей `details`); axe-core.

**CI:** общие проверки. **Объём:** ~450–600. **Зависит от:** S2. **Параллельно с:** S3/S4/S6 (не больше трёх одновременно — волна C или D).

### S6 — Realtime (компонент)

**Цель:** поминутные просмотры за 30 минут по странице и источнику, без ленты событий; обновление без сброса фокуса и среды.

**Файлы:**
- `src/components/realtime/realtime-view.tsx`: `DataBlock` над `useRealtime`; ось 30 минут (`minutes`), `pageviews: null` + `data_unavailable` — разрыв с подписью, не ноль; `data_gaps`; нет watermark (`window.from = window.to`, пустые массивы) — «Данных пока нет»; отставание `generated_at − window.to` подписью.
- `src/components/realtime/realtime-chart.tsx`: столбцы по минутам (`role="img"` + таблица-альтернатива), время по UTC-минутам в часовом поясе проекта.
- `src/components/realtime/realtime-tops.tsx`: top-10 страниц и источников (`DataText`; `null` источник — подпись как в разбивке `referrer_source`).
- Обновление: без перемонтирования, без `aria-live` на графике; одна вежливая строка «Обновлено ЧЧ:ММ».

**Тесты:** `tests/unit/realtime-view.test.tsx` — `realtime-window`, `realtime-no-watermark`, 503, 429; после refetch фокус на том же элементе и среда та же; враждебные строки — текстом; axe-core.

**CI:** общие проверки. **Объём:** ~450–600. **Зависит от:** S2. **Параллельно с:** S3, S4.

### S7 — Сборка: страницы, навигация, удержание, mock Playwright, пересъёмка

**Цель:** экраны доступны из навигации, сценарии карточки на mock-сборке и axe на четырёх экранах, одна пересъёмка (R9).

**Файлы:**
- Страницы (R2):
  - `src/app/o/[org]/p/[project]/realtime/page.tsx` — «Недавняя активность»;
  - `src/app/o/[org]/p/[project]/settings/properties/page.tsx` — «Ключи свойств»;
  - `src/app/o/[org]/p/[project]/settings/exports/page.tsx` — «Экспорт»;
  - `src/app/o/[org]/settings/audit/page.tsx` — «Журнал аудита».
- `src/components/settings/settings-tabs.tsx` (новый): подразделы настроек проекта («Основные», «Ключи свойств», «Экспорт»); ссылка «Журнал аудита» в настройках организации — только owner.
- `src/lib/settings/settings-routes.ts` — заголовки и href в обычном модуле (урок 4-05 S8: `metadata` не импортирует из `"use client"`).
- `sidebar-nav.tsx` — пункт «Недавняя активность» после «Обзор»; `sectionPrefix` у «Настройки и ключи» и «Настройки организации».
- Обновить: `tests/unit/sidebar-nav.test.tsx`, `navigation-inventory.test.ts`, `app-inventory.test.ts`; `e2e/csp-gate.spec.ts` (4 страницы); инвентарь stage1 и счётчики `inventory_test.py` (30/90/60/30).
- `e2e/service-screens.spec.ts` (новый, mock-сборка):
  1. экспорт: создать → `queued` → `running` → `ready` → скачать (`page.route` отдаёт zip, проверка `download` события и длины); третье → 429 с `Retry-After`, кнопка в cooldown; 410 → «срок истёк»; курсор;
  2. реестр: запретить → одобрить без окна пароля; удалить → окно пароля → диалог lifecycle.md → `hidden` → `completed`; viewer без действий;
  3. аудит: owner видит список и «Удалённый пользователь»; admin — «Недостаточно прав»;
  4. realtime: обновление не сбрасывает фокус и выбранную среду;
  5. удержание: `mlk_registry_hold` на проекте — realtime, реестр и экспорт показывают экран удержания без данных и без слов об удалении; на организации — аудит;
  6. axe AA, ноль нарушений: четыре экрана, светлая и тёмная темы.
- Пересъёмка `METRILARK_E2E_UPDATE=changed`: 9 desktop PNG (таблица «Эталоны»), просмотр каждого.

**Тесты:** перечисленные выше. Затронутые тесты обновить без ослабления.

**CI:** полный шаг `bash scripts/ci.sh --only frontend`; `python3 -I tests/stage1_gate/inventory.py --check`; stage1_gate. **Объём:** ~650–800 + 9 PNG. **Зависит от:** S3–S6. **Параллельно с:** —.

### S8 — Живые аудит и realtime, враждебные строки realtime

**Цель:** пути карточки, которые не ждут ни 4-06, ни новых рычагов стенда.

**Файлы:**
- `e2e-live/audit.live.spec.ts`: owner приглашает участника → в журнале `member.invited` от его имени; admin открывает журнал → «Недостаточно прав»; axe.
- `e2e-live/realtime.live.spec.ts`: просмотры с тестовой страницы → поминутный ряд показывает их не позже watermark (ожидание с дедлайном по `window.to`); обновление сохраняет фокус и среду; axe.
- `e2e-live/hostile-strings.live.spec.ts` — путь и источник realtime в существующем наборе.

**CI:** `--list` в шаге `frontend`; прогон — `bash scripts/ci.sh --only live-e2e`. **Объём:** ~400–550. **Зависит от:** S7; стенд 4-14 (`live-e2e`). **Параллельно с:** S9 (разные spec-файлы).

### S9 — Живой реестр ключей и удержание

**Цель:** реестр и баннеры удержания на настоящем API.

**Файлы:**
- `e2e-shared/registry-live-flow.ts`: событие с новым ключом с тестовой страницы; запуск задания реестров рычагом стенда (B1); вставка `registry_hold` рычагом стенда (B2).
- `e2e-live/property-keys.live.spec.ts`: ключ появился → запретить → одобрить; удаление со step-up, диалог lifecycle.md, состояние операции; viewer действий не видит; баннер hold `property_key` (после C1); axe.
- `e2e-live/registry-hold.live.spec.ts`: проект и организация на удержании → экран удержания, данные скрыты; снятие → данные вернулись.

**CI:** как S8. **Объём:** ~450–600. **Зависит от:** S7, **B1, B2**; баннер ключа — **C1**. **Параллельно с:** S8.

### S10 — Живой `exports.live.spec.ts` (последний)

**Цель:** экспорт на настоящем API: создание, лимит, скачивание, истечение.

**Файлы:**
- `e2e-shared/export-live-flow.ts`: ожидание `ready` с дедлайном; проверка файла скачивания: длина = `size_bytes`, сигнатура zip и запись конца центрального каталога (без новых зависимостей).
- `e2e-live/exports.live.spec.ts`:
  - экспорт → `queued`/`running` → `ready` → скачать;
  - два задания удержаны в `running` рычагом стенда (B3) → третье → 429 с `Retry-After`;
  - истёкший экспорт → 410 `export_expired` рычагом времени (B4);
  - axe.

**CI:** как S8. **Объём:** ~400–550. **Зависит от:** S7, **4-06 S9** (create/list/get), **S10** (архив), **S11** (задание до `ready`), **S12** (`downloadExport`), **S2\*** (`export_open`, владелец); **B3, B4**. **Параллельно с:** —.

## Порядок и параллельность

```
S1 ── S2 ─┬─ S3 ─┐
          ├─ S4 ─┤
          ├─ S5 ─┼─ S7 (9 PNG, полный frontend) ─┬─ S8 (стенд 4-14)
          └─ S6 ─┘                               ├─ S9 (B1, B2; баннер ключа — C1)
                                                 └─ S10 (4-06 S2*, S9–S12; B3, B4)
```

Волны (не больше 3 параллельно, разные файлы):
- **A:** S1;
- **B:** S2;
- **C:** S3 ∥ S4 ∥ S6;
- **D:** S5;
- **E:** S7;
- **F:** S8 ∥ S9 (S9 — когда есть B1/B2);
- **G:** S10, когда 4-06 дошёл до S12 и есть B3/B4.

Пересечения:
- `keys.ts`, `messages.ts`, `transport.ts`, `error-cases.ts` правит только S2;
- `sidebar-nav.tsx`, страницы, инвентарь, `csp-gate.spec.ts` — только S7;
- S3–S6 — каждый в своей папке `src/components/<экран>/`.

## Зависимости от 4-06

| Срез 4-13 | Нужно из 4-06 | Состояние на 2026-12-16 |
| --- | --- | --- |
| S1–S7 | S1: OpenAPI экспорта, `dto/exports.json` | влит |
| S10 | S9: `createExport`, `listExports`, `getExport` | в работе |
| S10 | S10: CSV и архив (zip открывается) | не начат |
| S10 | S11: задание экспорта (`queued → running → ready`) | не начат |
| S10 | S12: `downloadExport` (Range, 410, 409) | не начат |
| S10 | S2\*: `export_open` и гранты (требует владельца) | не начат |
| S5 | ничего: `export.requested`/`export.downloaded` — значения enum, подписи есть заранее | — |

Ни один срез до S10 не ждёт 4-06 сверх влитого S1.

## Покрытие карточки

| Критерий / требование | Срез |
| --- | --- |
| Экраны экспорта, реестра, аудита, realtime и баннер удержания на настоящем API | S7 (mock), S8–S10 (живые) |
| Тест компонента на DTO-fixture на каждое состояние | S3 (exports ×13 + ошибки), S4 (реестр, удаление), S5 (аудит), S6 (realtime ×2 + ошибки) |
| DTO экспорта, реестра и аудита, которых нет | S1 (аудит, удаление ключей, ошибки); экспорт — 4-06 S1 |
| `exports.live`: `queued`/`running` → `ready` → скачать (длина = `size_bytes`, zip открывается) | S10 |
| … третье одновременное → 429 с `Retry-After`, два удержаны в `running` | S10 (+B3); mock — S7 п. 1 |
| … истёкший → 410 `export_expired` | S10 (+B4); mock — S7 п. 1 |
| `property-keys.live`: ключ появился → запретить → одобрить; задание запускает harness | S9 (+B1) |
| … удаление со step-up, диалог lifecycle.md, состояние операции; viewer без действий | S4, S7 п. 2, S9 |
| `audit.live`: owner видит `member.invited`, admin — «Недостаточно прав» | S5, S7 п. 3, S8 |
| Realtime живьём: просмотры видны не позже watermark; mock: обновление без сброса фокуса и среды | S8; S6, S7 п. 4 |
| Баннер удержания: компонент + mock Playwright без имени ключа и слов об удалении, данные скрыты; живьём — вставка harness | 4-01 (есть), S4 (баннер ключа), S7 п. 5, S9 (+B2) |
| Враждебные строки в realtime; в реестре — только текст | S6, S8; S4 |
| axe AA на каждом экране | S3–S6 (компонент), S7 (mock), S8–S10 (живой) |
| Экспорт: форма, свои задания с курсором, скачивание только через API, место — настройки проекта | S3, S7 |
| Реестр: тексты дословно; deny без step-up, удаление со step-up | S4 |
| Аудит: только owner, «Удалённый пользователь», без IP и UA | S5 |
| Realtime: только поминутно за 30 минут, по странице и источнику, без ленты | S6 |
| Новых операций API нет | все; пробелы — C1 |

## Эталоны

**Новых эталонов нет.** Переснимается **9 PNG**, один раз, в S7. Причина у всех одна: в разделе проекта sidebar появляется пункт «Недавняя активность».

| PNG | Срез |
| --- | --- |
| `overview-{light,dark}-desktop`, `overview-gaps/zero/partial-light-desktop` (5) | S7 |
| `integration-{light,dark}-desktop`, `integration-rejected/unavailable-light-desktop` (4) | S7 |

Без изменений ожидаются: `portfolio-*`, `auth-*` (на них нет раздела проекта; аудит не в sidebar, R2) и все `*-mobile` (drawer закрыт). `sectionPrefix` меняет только `aria-current` на подстраницах настроек, которых в эталонах нет. Если в `changed` попало что-то сверх 9 — стоп и разбор, без пересъёмки вслепую.

## Нужно вне frontend и OpenAPI (не в срезах; решение координатора)

Живой стенд 4-14 — `staging-local` **без `test-hooks`** (4-14 D-5, принцип 4: SQL только bootstrap-строки). Карточка 4-13 просит рычаги, которые там сейчас запрещены или отсутствуют. Нужен один из путей: рычаги стенда без `test-hooks` (CLI в release-бинарнике или harness-команда `staging-up.sh`) либо отдельный стенд с `test-hooks` для этих spec.
- **B1. Запуск задания реестров по команде.** Ключ должен появиться в реестре без ожидания расписания (A2-19). Сейчас CLI `registry reconcile` — `command_not_implemented` (`crates/cli/src/main.rs`), задание — `crates/processing/src/registry_jobs/`. Нужна команда «прогнать реестры сейчас» для harness. Владелец — 3-04 / 4-14. Блокирует S9.
- **B2. Вставка и снятие `registry_hold` на стенде.** Карточка: «строку `registry_hold` вставляет harness, 4-07 не нужен». На стенде это SQL вне bootstrap — нужно разрешение координатора или команда harness. Владелец — 4-14 / 4-06 S19 (hold). Блокирует удержание в S9.
- **B3. Удержание экспортов в `running`.** Без него маленькие экспорты заканчиваются раньше третьего запроса (A2-19). Карточка называет крючок `test-hooks` — на стенде его нет. Варианты: рычаг паузы задания экспорта для `staging-local` или стенд с `test-hooks`. Владелец — 4-06 S11 / 4-14. Блокирует 429 в S10.
- **B4. Истечение экспорта.** Управляемые часы `test-hooks` или сдвиг `expires_at` harness-ом. Владелец — 4-06 S12 / 4-14. Блокирует 410 в S10.
- **B5. Поставка 4-06 S2\*, S9–S12** — см. «Зависимости от 4-06». Блокирует S10.
- **C1. Сигнал hold `property_key` в контракте.** `listPropertyKeys` скрывает ключ на удержании полностью (OpenAPI: «не показывается совсем»), а `PropertyKeyList` не несёт признака удержания. Баннер lifecycle.md «один ключ свойства скрыт …» клиенту показать не из чего. Предложение — тикет-поправка контракта: поле `property_key_hold: RegistryHoldInfo | null` в `PropertyKeyList` (без имени ключа), реализация в `listPropertyKeys`. Это поле, не новая операция. Владелец — координатор / 3-04. Блокирует только баннер ключа (S4 подключение, S9 проверка).
- **Сделано (срез «Registry stand levers and C1»).** B1: CLI `metrilark registry run` — проход задания реестров сейчас, тем же кодом `registry_jobs` и логинами worker (`cp_collector`, ClickHouse `worker`); harness — `live_stack.py registry-run` (только стенд `staging-local`: у лёгкого стека нет worker). Имя `registry reconcile` не занято: ADR-0007 п. 11 и ADR-0008 п. 7 закрепили его за шагом restore 4-07 (копия реестра удалений, `--confirm`), это другая команда. B2: `live_stack.py registry-hold` / `registry-release --project --key` — открытый `registry_hold` вида `property_key` и его снятие, запись harness от суперпользователя, без новых функций SQL. C1: `property_key_hold` обязателен в `PropertyKeyList`, `listPropertyKeys` отдаёт самое раннее `held_at` открытых удержаний ключей проекта. 4-02 `hostile-strings` после прохода всегда открывает «Значения» и проверяет удержание ключа на стенде.
- **C2 (не блокирует). Список операций удаления ключей.** Операции `listPropertyDeletions` нет; после перезагрузки состояние берётся из `?deletion=<id>` (R7), а ключи видны со статусом `deleted`. Если нужен список идущих удалений — поправка контракта.

Остальное OpenAPI покрывает: все 11 операций и `registry_hold` описаны; новых операций frontend не требует.

## Открытые решения (рекомендация планировщика)

| # | Вопрос | Рекомендация | Почему (одна строка) |
| --- | --- | --- | --- |
| R1 | DTO аудита и удаления ключей | В контракт (`dto/audit.json`, `dto/property-deletions.json`, ошибки в `errors.json`) с новой проверкой `dto_audit.py` и расширением таблиц `dto_errors.py` — только добавление | Карточка «Пишет» прямо называет DTO аудита; закрытые `details` 38 действий стоит проверять схемой, а не typecheck |
| R2 | Маршруты и навигация | Realtime — `…/p/<project>/realtime`, пункт sidebar «Недавняя активность»; реестр и экспорт — подстраницы `…/settings/properties` и `…/settings/exports` с вкладками; аудит — `/o/<org>/settings/audit`, ссылка в настройках организации только у owner | План: экспорт в настройках проекта, «ключи» уже в названии пункта; аудит в sidebar переснял бы все 16 PNG ради экрана одного owner |
| R3 | Чей список экспортов на экране проекта | Все свои задания организации (`listExports` — на организацию) с колонкой проекта; форма создаёт для текущего | Фильтр по проекту на клиенте ломает курсор; операция фильтра нет |
| R4 | Скачивание | Обычная ссылка на `/api/v1/orgs/<org>/exports/<id>/file` с `download` после свежего `getExport`; без `fetch` в blob | Браузер сам докачивает по `Range`, 1 ГиБ не держится в памяти; presigned-ссылок нет; в mock — `page.route` |
| R5 | Опросы | Экспорт и удаление ключей — 10 с, пауза в скрытой вкладке, стоп на финальном состоянии; realtime — 60 с с сохранением прежних данных | Минутная гранулярность realtime; экспорт длится минуты, не секунды |
| R6 | Фильтры в форме экспорта | Брать текущие фильтры отчёта из URL чипами с удалением, без нового редактора | Повторяет то, что пользователь видит в отчёте; лимит 10 совпадает |
| R7 | Состояние операции удаления ключей после перезагрузки | id в `?deletion=<id>`, как `?checkout=` 4-05 | Операции списка нет (C2) |
| R8 | Цель события аудита | Подпись типа + имя проекта из кеша, если известно; сырые id не показываются | Схема даёт только `type` и `id`; id пользователю ничего не говорит |
| R9 | Пересъёмка | Все изменения sidebar 4-13 — в S7, одна пересъёмка 9 PNG; 4-05 S8 уже переснял свои 16 | Правило R9 4-05; аудит вне sidebar (R2) сужает пересъёмку |
| R10 | Живые рычаги без `test-hooks` | Рычаги стенда отдельной командой harness (B1–B4), не `test-hooks` в стенде | 4-14 D-5 запрещает `test-hooks` в `staging-local`; второй стенд дороже |

## Риски

- **S10 заблокирован** до 4-06 S12 и S2\* (требует владельца) и рычагов B3/B4. Без него карточка не закрывается: «Готово, когда» требует настоящего API.
- **Рычаги стенда (B1–B4)** конфликтуют с принципом 4-14 «без `test-hooks`, SQL только bootstrap» — нужно решение координатора до S9/S10.
- **Баннер hold `property_key`** невозможен без C1; без поправки этот пункт stage-4-screens.md останется непокрытым.
- **S2 крупный** (~800–900): четыре экрана в одном слое данных. Если превысит 900 — делить на «экспорт и realtime» и «реестр и аудит», с `keys.ts`/`messages.ts` за первым.
