# Предложение нарезки 4-05 «Frontend: потребление, подписка, удаление»

Дата: **2026-12-15**. База: `main` `70c033a60` (чистое дерево; 4-01, 4-02, 4-03 влиты; 4-04 S1–S13 влиты, S14/S15 запаркованы у владельца). Статус: **черновик планировщика** (scratchpad). Карточек он не создаёт и статусов не меняет. S1…S9 — локальные обозначения срезов, не тикеты.

Нормативные источники:
- [карточка 4-05](../../backlog/stage-4.md#4-05-frontend-потребление-подписка-удаление) (строки 127–152);
- [stage-4-screens.md](../../frontend/stage-4-screens.md): общие состояния и разделы «Потребление», «Подписка», «Удаление»;
- [lifecycle.md](../../contracts/lifecycle.md): «Тексты для пользователя», «Автоудаление неоплаченной организации», «Учёт и оплата»;
- OpenAPI `getUsage`, `listPlans`, `getSubscription`, `createCheckout`, `getCheckout`, `previewPlanChange`, `changePlan`, `request|get|cancel{Organization,Project}Deletion`, `keepOrganizationData`. Все они в `tests/stage1_gate/inventory.json` с `implemented: true`;
- DTO 4-04: `docs/contracts/fixtures/dto/{usage,plans,subscription,checkout,plan-change-preview}.json` — 10 + 1 + 26 + 19 + 11 случаев;
- векторы `docs/contracts/fixtures/vectors/quota_thresholds.json` (11 векторов).

## Что уже есть (1-07, 4-01, 4-02, 4-04) и что с этим делать

| Есть | Где | Решение |
| --- | --- | --- |
| Пункт «Потребление и подписка» с `href: null` и подписью «скоро» | `src/components/shell/sidebar-nav.tsx` (`organizationItems`) | Включить ссылку только в S8. Это меняет все desktop-эталоны с оболочкой, см. «Эталоны» |
| `DataBlock<T>` (общий каркас состояний для любого DTO), `FailureView`, `classifyReportFailure` | `src/components/reports/data-block.tsx`, `failure-view.tsx`, `lib/reports/report-failure.ts` | Брать для `Usage`, `Subscription`, `PlanList`, `Deletion`. Своих спиннеров и текстов ошибок не делать |
| `useAction`: защита от двойной отправки, cooldown на 429/503 по `Retry-After`, step-up по 403 `reauth_required` с окном пароля и повтором того же действия, `loseAccess` | `src/lib/actions/use-action.ts`, `step-up.tsx`, `messages.ts` | Все мутации 4-05 идут через него. В `messages.ts` добавить тексты операций биллинга и удаления |
| `Dialog`, `Field`, `ActionFeedback`, `QueryState` | `src/components/management/ui.tsx` | Переиспользовать |
| Удаление организации и проекта 1-07: запрос, отмена, `purge_after`, `cancel_pending_at`, `DELETION_WARNING` | `components/management/organization-settings.tsx`, `project-list.tsx`, `organization-queries.ts` | Не дублировать. S7 выносит общий `DeletionPanel` и подключает его в оба места |
| Временный экран «Проект/Организация удаляется» (4-01 D7: «до 4-05») | `components/reports/lifecycle-gate.tsx` (`EntityScreen`, ветка `deleting`) | S7 заменяет ветку `deleting` на `DeletionPanel`. Ветку hold не трогать (это 4-13) |
| Потеря доступа: 403 `not_member`/401 → очистка кеша организации → выбор организации | `src/lib/session/access-loss.ts`, `useServices().loseAccess` | Переиспользовать без изменений. Тест S2 подтверждает, что ошибки биллинга идут через тот же путь |
| `useOrganizationRole` | `src/lib/session/project-role.ts` | Блок платежа и `getSubscription` — только при роли `owner`. Пока роль `null`, запроса нет |
| Конфигурация web-процесса на сервере: `METRILARK_INGEST_ORIGIN`, проверка zod, запасное значение только в mock | `src/lib/integration/ingest-origin.ts`, `app/o/[org]/p/[project]/integration/page.tsx` | Тот же шаблон для списка origin провайдеров оплаты (S1, решение R2) |
| Типизированные обёртки контрактных JSON | `frontend/fixtures/dto/*.ts` (`@fixtures/dto/<name>.json` + `components["schemas"]`) | 5 новых обёрток DTO 4-04. DTO удаления — локальная fixture (R6) |
| Мок: маршруты в отдельных файлах, ошибки по cookie `mlk_report_error=<case-id>`, состояние в `MockState` | `src/mocks/*.ts`, `transport.ts`, `management.ts` (`deletion()`) | Новый `src/mocks/billing.ts` и одна строка в `transport.ts`. `deletion()` расширяет S7 |
| Fake-провайдер 4-04: страница `…/checkout/<ref>` с кнопками «Оплатить» и «Отклонить», без ссылки возврата | `crates/testkit/src/fake_provider/page.rs` | Живой spec возвращается в кабинет сам: `page.goto` на URL с `?checkout=` (R4) |
| Инвентарь stage1 (страницы, `read_operations`) | `tests/stage1_gate/inventory.json` | В S8, где монтируются страницы: `python3 -I tests/stage1_gate/inventory.py`, затем `--check` |

## Принципы нарезки

1. **Один срез — один вливаемый инвариант.** Узкий CI зоны зелёный после merge.
2. **Чистая логика первой.** Шкала квоты и проверка `Checkout.url` — самые рискованные места. Они идут отдельным срезом на векторах, до UI.
3. **Компоненты без монтирования до S8.** S3–S7 дают компоненты и тесты на DTO-fixtures, страниц не монтируют. Поэтому до S8 не меняются ни эталоны, ни инвентарь, ни sidebar.
4. **Каждый эталон переснимается ровно один раз** — в S8 (16 desktop PNG из-за sidebar). Новых эталонов нет, как 4-01 D10 и 4-02 п. 3: на новых экранах axe + DOM (R8).
5. **Только mock-сборка и DTO до S9.** Живой стенд с fake-провайдером нужен только S9.
6. **«Пишет» карточки — `frontend/`.** Контракт, backend и стенд в срезы не входят, см. «Нужно вне frontend». Исключение — `tests/stage1_gate/inventory.json`, который регенерирует скрипт, как в 4-02.
7. **Стиль — как вокруг:** плотный JSX, Tailwind-токены, `readonly`-пропсы, файлы < 400 строк, имена проектов из API — через `DataText`, числа — `tabular-nums`.
8. **Мутации только через `useAction`.** Двойная отправка, cooldown, step-up и потеря доступа — одной реализацией.

### Общие проверки каждого среза (узкий CI)

На хосте: `cd frontend && pnpm install --frozen-lockfile && pnpm lint && pnpm typecheck && pnpm test`.

Полный шаг `bash scripts/ci.sh --only frontend` (`gen:api:check`, `build`, `build:mock`, `run_e2e_in_image`, `pnpm audit`) — только в S8, по правилу режима скорости. Перед образом e2e — `df -h /`. Два прогона образа одновременно не запускать.

Rust, OpenAPI и `scripts/ci/*` ни один срез не трогает.

## Срезы

### S1 — Чистая логика: шкала квоты и допуск `Checkout.url`

**Цель:** правила порогов и перехода к провайдеру зафиксированы тестами до UI.

**Файлы:**
- `src/lib/billing/quota-scale.ts` (новый). `quotaScale({ kind, included, stopPointEvents, credits, billable })` → `{ marks: {50?, 80, 100}, stopMark, level: "none"|"50"|"80"|"100", stopPct }`:
  - отметка = `floor(included × pct / 100) + credits`, достигнута при `billable ≥ отметки`;
  - у trial отметки и уровня 50 нет;
  - `stopMark = stopPointEvents + credits`;
  - `stopPct = round(stopPointEvents × 100 / included)` — процент берётся из плана, в текст не зашит;
  - `kindOf(usage)`: `window.kind === "trial"` → trial, `calendar_month` → paid; `plan.included_events === null` (internal) → `null`, шкалы нет;
  - факта остановки функция не вычисляет: тип результата его не содержит, он читается только из `stop_state`.
- `src/lib/billing/provider-origins.ts` (новый): `METRILARK_BILLING_PROVIDER_ORIGINS` — список `https://<host>[:port]` через запятую, проверка zod по образцу `ingest-origin.ts`. В mock-сборке без переменной — `https://fake-provider.metrilark.localhost` (как `context.fake_provider_origin` в `checkout.json`). Пустая или битая переменная вне mock — ошибка запуска страницы подписки, не тихий пустой список.
- `src/lib/billing/checkout-url.ts` (новый). `checkoutTarget(url, origins)` → `{ ok: true, href } | { ok: false, reason }`:
  - разбор только через `new URL`;
  - `protocol === "https:"`;
  - `origin` совпадает с элементом списка по схеме, хосту и порту;
  - без userinfo;
  - отказ для `javascript:`, `data:`, относительных, `http:`, чужого хоста и похожего хоста (`fake-provider.metrilark.localhost.evil`), для иного порта.

**Тесты:**
- `tests/unit/quota-thresholds.test.ts` — все 11 векторов: marks, `stop_point_events`, `stop_mark`, `level`. `stop_point_events` вектора = `floor(included × stop_point_pct / 100)`. Поле `letters` — серверное, тест его не проверяет (R3).
- `tests/unit/checkout-url.test.ts` (находка S-17) — таблица допуска и отказа.
- `tests/unit/provider-origins.test.ts`.

**CI:** общие проверки. **Объём:** ~350–450. **Зависит от:** —. **Параллельно с:** S2.

### S2 — Слой данных и мок биллинга

**Цель:** запросы и мутации биллинга с правильным scope, ролью и `Idempotency-Key`; мок проходит все случаи DTO 4-04.

**Файлы:**
- `src/lib/billing/billing-queries.ts` (новый):
  - `useUsage(org)`;
  - `usePlans()`;
  - `useSubscription(org)` — `enabled` только при `useOrganizationRole(org) === "owner"`;
  - `useCheckoutStatus(org, id)` — опрос `getCheckout`, пока `pending`: интервал 3 с, пауза при скрытой вкладке, остановка на `completed`, `failed` или `expired`, после 10 мин — «Проверить ещё раз» (R5);
  - `usePlanPreview(org, planId)`.
- `src/lib/billing/billing-actions.ts` (новый): `createCheckout` и `changePlan` с заголовком `Idempotency-Key`. Один UUID на одно намерение: живёт в `ref`, повтор после 503 или сети идёт с тем же ключом, смена тарифа даёт новый ключ. `keepOrganizationData`.
- `src/lib/query/keys.ts` — ключи `billing.*` со scope организации, чтобы потеря доступа их очищала.
- `src/lib/actions/messages.ts` — тексты операций `createCheckout`, `changePlan`, `keepOrganizationData`, `requestOrganizationDeletion`, `requestProjectDeletion`:
  - `billing_restoring` → «Оплата временно недоступна: идёт восстановление»;
  - `invalid_state` по операции;
  - `deletion_rate_limited`;
  - 503 `temporarily_unavailable` у превью → «Провайдер оплаты недоступен» (A2-14).
- `fixtures/dto/{usage,plans,subscription,checkout,plan-change-preview}.ts` — типизированные обёртки.
- `src/mocks/billing.ts` (новый). Состояние подписки и checkouts в `MockState`:
  - `createCheckout`: тот же тариф → тот же `pending`; другой тариф → старый `expired`;
  - `getCheckout` с переходом `pending → completed` по счётчику опросов (детерминированно);
  - `previewPlanChange`, `changePlan` (`reauth_required` для upgrade и cancel без свежего step-up — как в `management.ts`), `keepOrganizationData`;
  - любой случай DTO-fixture — по cookie `mlk_report_error=<case-id>`;
  - вызов из `transport.ts` одной строкой.

**Тесты:**
- `tests/unit/billing-queries.test.tsx`:
  - admin и viewer — ни одного запроса `getSubscription`;
  - owner — один запрос;
  - 403 `not_member` → `loseAccess` и очистка ключей `billing.*`;
  - тот же ключ идемпотентности при повторе, новый — при смене тарифа;
  - опрос checkout останавливается на финальном состоянии.
- `tests/unit/mock-billing.test.ts` — каждый `id` пяти DTO-файлов достижим, переходы checkout.

**CI:** общие проверки. **Объём:** ~650–800. **Зависит от:** —. **Параллельно с:** S1.

### S3 — Потребление: экран-компонент и шкала (без монтирования)

**Цель:** состояния раздела «Потребление» и требования порогов в компонентах.

**Файлы:**
- `src/components/billing/usage-view.tsx`: `DataBlock<Usage>`; тариф; период (`window`); включённый объём; политика превышения (`overage: none` → «Сверх точки остановки события не принимаются, доплаты нет»).
  - Счётчики подписаны раздельно: «Принято» (`accepted`), «Тарифицируется» (`billable`), «Серверные (доверенные)» (`trusted_billable`), «Боты» (`bot`). Staging и диагностика — отдельным блоком «Не тарифицируется».
  - Время счётчика — `updated_at`. `stale` → «данные устарели» и время. `updated_at = null` → «Счётчик ещё не обновлялся».
  - `window = null` — причина по `subscription.state`.
  - `sealed` — «Закрыто по <until>».
- `src/components/billing/quota-meter.tsx`: шкала на `quotaScale` (S1).
  - Отметки 50/80/100 (у trial без 50) и отметка остановки с процентом из плана.
  - Баннер уровня 50/80/100 и баннер «Приём остановлен» — только при `stop_state.stopped`. Отдельно `trusted_stopped` («Серверные события остановлены») и `staging_stopped`.
  - Шкала — `role="meter"` с `aria-valuenow`/`aria-valuemax` и текстом, не только цветом.
  - internal → шкалы нет.
- `src/components/billing/usage-projects.tsx`: разбивка по проектам. `deleted` или `name = null` → «Удалённый проект». Имя через `DataText`.
- `src/components/billing/next-payment.tsx`: только owner; дата, цена, валюта из `getSubscription`. Цена `null` (O-5) → «Цена уточняется». У admin и viewer компонент не рендерится и хук не вызывается.
- `src/components/billing/subscription-facts.tsx`: состояние подписки, `ingest_stops_at`, `auto_deletion_at` из `Usage.subscription`. Нужно всем ролям: даты остановки и автоудаления видны и admin.

**Тесты:** `tests/unit/usage-view.test.tsx`:
- по одному на каждый из 10 случаев `usage.json`;
- роль admin/viewer — нет блока и нет запроса;
- `usage-paid-stopped` — баннер остановки из `stop_state`, а при `billable ≥ stopMark` и `stopped: false` баннера нет;
- axe компонента (`tests/unit/support/axe.ts`).

**CI:** общие проверки. **Объём:** ~600–750. **Зависит от:** S1, S2. **Параллельно с:** S4, S7.

### S4 — Подписка: состояния и каталог тарифов (без монтирования)

**Цель:** раздел «Подписка» — состояния и выбор тарифа. Действия — слоты, их наполняют S5 и S6.

**Файлы:**
- `src/components/billing/subscription-view.tsx`: `DataBlock<Subscription>`, по одному виду на каждое состояние:
  - `none`: trial доступен / истёк, сохранено;
  - `trialing` до `trial_ends_at`;
  - `pending` из живого checkout / хранимый («Оплата принята, ждём подтверждения провайдера»);
  - `active`;
  - `active` с `cancel_at_period_end` («Доступ до <current_period_end>», кнопка «Возобновить»);
  - `active` с `scheduled_plan_id` («С <дата> — <тариф>», кнопка «Оставить текущий тариф»);
  - `past_due` с `ingest_stops_at`;
  - `canceled` с `retention_reduces_at` и `auto_deletion_at`;
  - `internal`.
  - Не owner → «Недостаточно прав», без запроса.
- `src/components/billing/plan-catalog.tsx`: `listPlans`, только `self_serve`, без trial. Цена или «уточняется».
- `src/lib/billing/plan-action.ts`: `planActionOf(subscription, plan)` → `checkout | change | resume | keep | current | unavailable`. Чистая функция:
  - `none`, `trialing`, `canceled` → checkout;
  - `active` → change;
  - `past_due` → только cancel;
  - живой `pending` другого тарифа → `pendingOther`.

**Тесты:**
- `tests/unit/subscription-view.test.tsx` — по одному на 11 случаев `sub-*`, роль не-owner;
- `tests/unit/plan-action.test.ts` — таблица.

**CI:** общие проверки. **Объём:** ~550–700. **Зависит от:** S2. **Параллельно с:** S3, S7.

### S5 — Смена и отмена тарифа: превью и `changePlan` (компонент)

**Цель:** до любой смены видны цена, дата действия и сроки хранения. Апгрейд и отмена — со step-up, «Оставить текущий тариф» — без него.

**Файлы:**
- `src/components/billing/plan-change-dialog.tsx`: `usePlanPreview`.
  - Показывает вид (`upgrade`, `downgrade`, `cancel`, `resume`), цену, `effective_at`.
  - `retention.current` → `retention.after` с `changes_at` — «История: <срок> → <срок> с <даты>».
  - `consequences` — фиксированные тексты на каждый код перечня.
  - Подтверждение → `changePlan` через `useAction`. 403 `reauth_required` → окно пароля → то же действие.
  - 202 → инвалидация `billing.subscription` и `billing.usage`, сообщение «Ждём подтверждения провайдера».
  - Ошибки:
    - 409 `invalid_state` → текст и «Обновить»;
    - 422 `not_allowed`;
    - 429 — cooldown;
    - 503 `billing_restoring` — объяснение без автоповтора, кнопка заблокирована до `Retry-After`;
    - 503 `temporarily_unavailable` у превью — «провайдер недоступен».
- `src/components/billing/keep-current-plan.tsx`: превью `kind: resume` и `changePlan` с текущим `plan_id`. Окна пароля нет, потому что сервер step-up не требует; клиент его не форсирует.

**Тесты:** `tests/unit/plan-change-dialog.test.tsx`:
- 11 случаев `plan-change-preview.json`;
- случаи `change-*` из `subscription.json` (202 ×4, 403 reauth ×2 с повтором после пароля, 409 ×3, 422, 503 ×2, 429, 403 ×2);
- «Оставить текущий тариф» — нет диалога пароля;
- двойной клик — один запрос.

**CI:** общие проверки. **Объём:** ~550–700. **Зависит от:** S2, S4 (`planActionOf`). **Параллельно с:** S6.

### S6 — Оформление: checkout, переход к провайдеру, возврат и статус (компонент)

**Цель:** оплата без двойной отправки, переход только на разрешённый origin, возврат показывает `pending` до подтверждения backend.

**Файлы:**
- `src/components/billing/checkout-start.tsx`: «Оплатить <тариф>» → `createCheckout` через `useAction`. Затем `checkoutTarget` (S1):
  - отказ → «Адрес страницы оплаты не прошёл проверку», перехода нет, в лог — причина без URL;
  - допуск → `history.replaceState` с `?checkout=<id>`, затем `location.assign(href)`.
- `src/components/billing/pending-other-plan.tsx`: живой `pending` другого тарифа (A2-5, A2-13) → «Оплата другого тарифа не завершена».
  - «Продолжить оплату» → `createCheckout(<тариф pending>)` → тот же checkout (`create-same-plan-live`, лимит не тратится) → переход.
  - «Оплатить выбранный» → `createCheckout(<выбранный>)` → старый `expired`.
- `src/components/billing/checkout-status.tsx`: по `?checkout=` — `useCheckoutStatus`:
  - `pending` → «Ждём подтверждения оплаты» (`role="status"`) и «Открыть страницу оплаты» (повторный `checkoutTarget`);
  - `completed` → инвалидация подписки и потребления;
  - `failed` по `error_code`: `payment_failed` → «Оплата отклонена», `provider_error` → «Ошибка провайдера оплаты». Не маскируется общей ошибкой;
  - `expired` → «Сессия оплаты истекла» и «Оплатить снова»;
  - 404 → «Оплата не найдена»;
  - «Проверить статус» — ручной повтор с защитой от двойного запроса.
- Ошибки `createCheckout`: 503 `billing_restoring`, 422 ×2, 409 `invalid_state` → «Подписка уже есть — смените тариф», 429, 503 провайдера, 403 ×2.

**Тесты:** `tests/unit/checkout-flow.test.tsx`:
- 19 случаев `checkout.json`;
- `Checkout.url` с `http:` и с чужим хостом — `location.assign` не вызван, ошибка видна (S-17, вторая линия поверх S1);
- двойной клик — один `createCheckout`;
- возврат с `?checkout=` при `pending` → опрос → `completed`.

**CI:** общие проверки. **Объём:** ~600–750. **Зависит от:** S1, S2, S4. **Параллельно с:** S5.

### S7 — Удаление: баннер, отмена, `cancel_pending_at`, «Сохранить данные» (компоненты)

**Цель:** UI удаления по lifecycle.md для организации и проекта, вместо временного экрана 4-01.

**Файлы:**
- `src/components/deletion/deletion-panel.tsx` (новый, общий для организации и проекта). `DataBlock<Deletion>`:
  - дата `purge_after`;
  - «Отменить удаление» — owner для организации, admin+ для проекта, только в `deleting.scheduled` и до `purge_after`;
  - `cancel_pending_at` → «Отмена не завершена…» и повтор;
  - `fenced_at` или состояние после `scheduled` → отмены нет, «Удаление идёт; резервные копии истекут не позже <backups_expire_by>»;
  - `requested_by.kind === "system"` → «Автоудаление неоплаченной организации» и «Сохранить данные» (это `DELETE …/deletion`, lifecycle.md).
- `src/components/deletion/deletion-banner.tsx`: баннер в оболочке организации при `OrganizationSummary.deletion` (сессия), ссылка на `DeletionPanel`. Монтирование в `app-shell.tsx` — в S8.
- `src/components/deletion/request-deletion-dialog.tsx`:
  - текст — дословно `DELETION_WARNING` (lifecycle.md);
  - для организации у owner — «Подписка не продлится: следующего списания <next_payment_at> не будет» (lifecycle «Учёт и оплата»; `useSubscription`);
  - запрос через `useAction` — step-up по 403 `reauth_required`;
  - 429 `deletion_rate_limited` с `Retry-After`.
- `src/components/billing/keep-data.tsx`: «Сохранить данные» → `keepOrganizationData`, когда у подписки есть `auto_deletion_at` и удаление ещё не запланировано. Ответ (`Subscription`) кладётся в кеш.
- `organization-settings.tsx`, `project-list.tsx` — заменить свои куски на `DeletionPanel` и `RequestDeletionDialog`, разметку экранов эталонов не менять (R7).
- `lifecycle-gate.tsx` — ветка `deleting` рендерит `DeletionPanel`; hold не трогать.
- `src/mocks/management.ts` (`deletion()`):
  - cancel → 503 и `cancel_pending_at` по cookie-случаю;
  - `deletion_rate_limited`;
  - system-автоудаление;
  - fenced;
  - keep-data.
- `fixtures/dto/deletion.ts` (новый, локальный, тип `components["schemas"]["Deletion"]`; R6).

**Тесты:**
- `tests/unit/deletion-panel.test.tsx`: `scheduled`; `cancel_pending_at`; fenced без отмены; `system` с «Сохранить данные»; 429; step-up на запросе; viewer без кнопок.
- `lifecycle-gate.test.tsx` — обновить ветку `deleting` без ослабления.
- `mock-management.test.ts` — новые случаи.

**CI:** общие проверки. **Объём:** ~650–800. **Зависит от:** S2. **Параллельно с:** S3, S4.

### S8 — Сборка: страницы, sidebar, баннер, mock Playwright, пересъёмка

**Цель:** экраны доступны из навигации, четыре mock-сценария карточки и axe на трёх экранах, одна пересъёмка.

**Файлы:**
- `src/app/o/[org]/billing/page.tsx` — потребление, `next-payment` и `keep-data` для owner, ссылка «Тариф и оплата».
- `src/app/o/[org]/billing/plan/page.tsx` — подписка, каталог, диалог смены, checkout, статус по `?checkout=`. Серверный компонент читает `METRILARK_BILLING_PROVIDER_ORIGINS` (R1, R2).
- `sidebar-nav.tsx` — «Потребление и подписка» → `/o/<org>/billing` с `sectionPrefix` `/o/<org>/billing/`.
- `app-shell.tsx` — `DeletionBanner`.
- Обновить: `tests/unit/sidebar-nav.test.tsx`, `navigation-inventory.test.ts`, `app-inventory.test.ts`; `e2e/csp-gate.spec.ts` (две страницы); `python3 -I tests/stage1_gate/inventory.py` и `--check`.
- `e2e/billing.spec.ts` (новый, mock-сборка):
  1. отмена удаления → 503 → после перечитывания виден `cancel_pending_at`;
  2. `changePlan` → 503 `billing_restoring` → «идёт восстановление», счётчик запросов не растёт за `Retry-After`;
  3. живой `pending` другого тарифа → «Продолжить оплату» и «Оплатить выбранный». Хост провайдера перехвачен `page.route`, проверяется URL перехода; старый checkout → `expired`;
  4. запланированное понижение → «Оставить текущий тариф» → окна пароля нет, `scheduled_plan_id` снят;
  5. возврат с `?checkout=` → `pending` → `completed`;
  6. апгрейд → окно пароля → то же действие;
  7. axe AA, ноль нарушений: потребление, подписка, экран удаления организации (светлая и тёмная темы).
- Пересъёмка `METRILARK_E2E_UPDATE=changed`: 16 desktop PNG (таблица ниже) со списком причин. Просмотр свежим ревьюером (Q-25).

**Тесты:** перечисленные выше. Затронутые тесты обновить без ослабления.

**CI:** полный шаг `bash scripts/ci.sh --only frontend`. **Объём:** ~550–700 + 16 PNG. **Зависит от:** S3–S7. **Параллельно с:** — (порядок пересъёмки с 4-13 — R9).

### S9 — Живой `billing.live.spec.ts` на fake-адаптере (последний)

**Цель:** пути карточки на настоящем API.

**Файлы:**
- `e2e-shared/billing-live-flow.ts` (новый):
  - вход владельца и второго участника (как `auth-management-flow.ts`);
  - страница fake-провайдера: «Оплатить» и «Отклонить»;
  - возврат в кабинет через `page.goto(…/billing/plan?checkout=<id>)` (R4);
  - ожидание `active` с дедлайном.
- `e2e-live/billing.live.spec.ts`:
  - оформить → `pending` → `active`; повторный возврат с тем же `?checkout=` (`completed`, без второго checkout); «Отклонить» → `failed`/`payment_failed` видна;
  - превью и апгрейд со step-up; отмена со step-up → `cancel_at_period_end` → возобновление;
  - удаление организации со step-up → баннер → отмена; удаление проекта → отмена; «Сохранить данные» (ждёт B3);
  - отозванный доступ: owner удаляет участника, у которого открыто потребление → 403 → кеш очищен → экран выбора организации;
  - axe AA на трёх экранах живьём.

**CI:** `pnpm exec playwright test --config playwright.live.config.ts --list` в шаге `frontend`; прогон — `bash scripts/ci.sh --only live-e2e`. **Объём:** ~450–600. **Зависит от:** S8, **4-04 S15** (fake-provider и `fake-providers` в живом стенде), **B1, B2** (ниже); «Сохранить данные» — ещё **B3**. **Параллельно с:** —.

**Решения S9 (2026-12-16):**
- **Своя организация, не демо.** Владелец регистрируется формой (подтверждение открывает сессию без `login`), его первая организация с проектом — trial. Оплата, отмена, удаление и неоплаченность демо-организации сломали бы соседние journeys.
- **Бюджет входов** (`e2e-shared/live-session.ts`): step-up — тоже попытка `check_login`. Участник приходит по приглашению (сессия без `login`). Spec тратит 1 попытку: step-up повышения; сессия свежа 10 минут, и отмена подписки, удаление проекта и организации проходят без окна пароля (`answerStepUpIfAsked`; на медленном прогоне окно вернётся, +2). Весь прогон live-e2e — 7 из 10, писем — 4 из 5 в час.
- **«Сохранить данные» и баннер автоудаления (B3):** spec зовёт `live_stack.py unpaid --days 61` через `e2e-live/unpaid-lever.ts` (`METRILARK_LIVE_STATE_DIR` из `run_on_stand`); ошибки psql в отчёт не попадают. Порядок: неоплаченный trial → «Сохранить данные» → оплата, потому что рычаг принимает только trial без подписки.
- **`pending` без гонки:** после второго `createCheckout` владелец сначала возвращается в кабинет без оплаты («Ждём подтверждения оплаты.»), затем «Открыть страницу оплаты» → «Оплатить».
- **Отозванный доступ:** участник на «Потребление и подписка», владелец удаляет его; без перезагрузки за 60 с участник уходит на `/organizations/new`, `getUsage` — 403 `not_member` (как gate-context).

## Порядок и параллельность

```
S1 ─┬───────────────┬─ S6 ─┐
S2 ─┼─ S3 ──────────┼──────┤
    ├─ S4 ─┬─ S5 ───┼──────┼─ S8 (16 PNG, полный frontend) ── S9 (ждёт 4-04 S15, B1–B3)
    │      └────────┘      │
    └─ S7 ─────────────────┘
```

Волны (не больше 3 параллельно, разные файлы):
- **A:** S1 ∥ S2;
- **B:** S3 ∥ S4 ∥ S7;
- **C:** S5 ∥ S6;
- **D:** S8;
- **E:** S9, когда разблокирован.

Пересечения:
- `messages.ts` правит только S2;
- `management.ts` (мок) — только S7, `billing.ts` (мок) — только S2;
- S5 и S6 не трогают файлы S4: действия получают через пропсы, связывает S8.

## Покрытие карточки

| Критерий / требование | Срез |
| --- | --- |
| Экраны потребления, подписки, удаления на настоящем API с fake-адаптером | S8 (mock), S9 (живой) |
| Тест компонента на DTO-fixture 4-04 на каждое состояние | S3 (usage ×10), S4 (sub ×11, plans), S5 (preview ×11, change ×15), S6 (checkout ×19), S7 (удаление, локальная fixture) |
| `billing.live.spec.ts`: подписка → `pending` → `active`, повторный return, ошибка оплаты | S9 |
| … превью и апгрейд со step-up; отмена со step-up и возобновление | S9 (mock — S8 п. 6) |
| … удаление организации со step-up → баннер → отмена; удаление проекта → отмена; «Сохранить данные» | S9 (+B3) |
| … отозванный доступ: 403 → очистка кеша → выбор организации | S2 (unit), S9 |
| Mock: отмена удаления 503 → `cancel_pending_at` | S7 (мок), S8 п. 1 |
| Mock: `changePlan` 503 `billing_restoring` → «идёт восстановление», без автоповтора | S5, S8 п. 2 |
| Mock: живой `pending` другого тарифа → «Продолжить» / «Оплатить выбранный» | S6, S8 п. 3 |
| Mock: запланированное понижение → «Оставить текущий тариф» без окна пароля | S5, S8 п. 4 |
| Unit шкалы и баннеров на `quota_thresholds.json` (trial/paid, с кредитами и без) | S1 (+ S3 рендер) |
| `Checkout.url` чужой хост или не `https` — ошибка без перехода (S-17) | S1, S6 |
| axe AA на трёх экранах | S3/S4/S7 (компонент), S8 (mock), S9 (живой) |
| Потребление: тариф, период, включённый/тарифицируемый объём, разбивка, время счётчика, политика превышения | S3 |
| Принятые и billable раздельно; staging и диагностика отдельно; «данные устарели» | S3 |
| Следующий платёж, цена, валюта — только owner; у admin/viewer нет блока и запроса | S2 (запрос), S3 (блок) |
| Остановка только из `stop_state`; отметки `included × pct / 100 + credits`; без 50 у trial; точка остановки `stop_point + credits`; процент из плана | S1, S3 |
| До смены/отмены: цена, дата действия, глубина истории из `retention`; состояние, даты остановки и автоудаления | S5, S4, S3 |
| Возобновление — `changePlan`; апгрейд и отмена со step-up | S5 |
| Checkout return → `pending` до подтверждения; повтор и статус без двойной отправки; `error_code` не маскируется | S6 (+ `Idempotency-Key` S2) |
| Переход только `https` и только на хост провайдера из конфигурации сборки | S1, S6, S8 (чтение конфигурации) |
| Удаление по lifecycle.md: баннер, отмена, `cancel_pending_at`, «Сохранить данные», диалоги, дата следующего списания, step-up | S7, S8 (баннер в оболочке) |
| Отозванный доступ: forbidden, очистка, переход | S2, S9 |
| Общие состояния (загрузка, 500 без частичных данных, офлайн, 503, 409 удаления) | S3, S4, S7 (через `DataBlock`) |

## Эталоны

**Новых эталонов нет** (R8). Переснимается **16 PNG**, один раз, в S8. Причина у всех одна: у пункта sidebar «Потребление и подписка» исчезает подпись «скоро».

| PNG | Срез |
| --- | --- |
| `overview-{light,dark}-desktop`, `overview-gaps/zero/partial-light-desktop` (5) | S8 |
| `integration-{light,dark}-desktop`, `integration-rejected/unavailable-light-desktop` (4) | S8 |
| `portfolio-{light,dark}-desktop`, `portfolio-error-light-desktop` (3) | S8 |
| `auth-keys-{light,dark}-desktop` (2) | S8 |
| `auth-team-{light,dark}-desktop` (2) | S8 |

Без изменений ожидаются: все `*-mobile` (drawer закрыт) и `auth-login-*`. S8 подтверждает это фактическим списком `changed`. Если что-то из «без изменений» поменялось — стоп и разбор, без пересъёмки вслепую.

## Нужно вне frontend (не в срезах; решение координатора)

- **B1. Fake-провайдер по `https` на стенде.** Сейчас `BILLING__FAKE__URL` = `http://127.0.0.1:<port>` (`scripts/dev/stand_services.py:296`), а `Checkout.url` строится из этого origin (`crates/billing/src/fake/mod.rs:86`). По S-17 кабинет обязан отказать `http`, так что живой S9 не пройдёт. Нужен публичный `https` origin fake-страницы на стенде: сайт Caddy, например `fake-provider.<хост стенда>`, как в `checkout.json` `context`. Нужно и разделение «адрес API → fake» и «адрес страницы для браузера», если origin различаются. Владелец — 4-04 S15 / 4-14. Блокирует S9.
- **B2. Список провайдеров в web-процессе стенда.** Переменная `METRILARK_BILLING_PROVIDER_ORIGINS` = origin из B1 в `start_web` живого стенда (`scripts/dev/live_stack.py`, `stand_services.py:497`, фильтр переменных) и в `deploy/*` для staging и prod (для prod — когда появится настоящий провайдер, O-5). Владелец — 4-04 S15 / 4-14. Блокирует S9.
- **B3. Рычаг «неоплаченная организация» на живом стенде.** «Сохранить данные» и баннер автоудаления от `system` требуют `unpaid_since` или `auto_deletion_at`. Ни test-hook, ни SQL-хелпера в живом harness нет. Нужен рычаг под `test-hooks` (команда или крючок, сдвигающий trial или `unpaid_since`) либо harness-запись, как у 4-13 для `registry_hold`. Владелец — 4-04 / 4-14. Блокирует только этот путь S9.
- **B1–B3 закрыты в 4-04 S15** (решения D-20, D-21 в `4-04-slicing.md`): страница fake — `https://fake-provider.metrilark.localhost:<порт стенда>` через Caddy стенда и лёгкого живого стека, `METRILARK_BILLING_PROVIDER_ORIGINS` — этот origin в web-процессе обоих, рычаг «неоплаченная» — `live_stack.py unpaid --state-dir … --organization org_… [--days N]` (контейнер PostgreSQL — `METRILARK_LIVE_PG_CONTAINER` из stack.env).
- **B4 (не блокирует). Возврат с настоящего провайдера.** У fake-страницы нет ссылки назад, у `CheckoutRequest` нет `return_url`. Для fake живой spec возвращается сам (R4). Для настоящего провайдера (O-5) понадобится `success_url` и `cancel_url` на `…/billing/plan?checkout=<id>` — правка OpenAPI и адаптера при выборе провайдера.
- **C1 (не блокирует). DTO удаления в контракте.** В `docs/contracts/fixtures/dto/` нет `deletion.json`, а в `errors.json` нет случаев удаления (`cancel` 503, `deletion_rate_limited`). 4-05 обходится локальной типизированной fixture (R6). Если координатор хочет проверку по OpenAPI — отдельный контрактный срез у владельцев 1-05 и 1-06.

Новых операций OpenAPI frontend не требует. `Subscription` без id живого checkout покрывается `createCheckout` того же тарифа: он возвращает тот же `pending` и лимит не тратит.

## Открытые решения (рекомендация планировщика)

| # | Вопрос | Рекомендация | Почему (одна строка) |
| --- | --- | --- | --- |
| R1 | Маршруты | `/o/<org>/billing` — потребление (пункт sidebar); `/o/<org>/billing/plan` — подписка и оплата (owner); возврат — `…/billing/plan?checkout=<id>` | Один пункт меню, `sectionPrefix` подсвечивает оба; подписка не мешает admin/viewer |
| R2 | Откуда список провайдеров | `METRILARK_BILLING_PROVIDER_ORIGINS` читается на сервере страницы, как `METRILARK_INGEST_ORIGIN`; mock-запасное значение — origin из `checkout.json` | Проверенный шаблон 4-03 R5; «конфигурация сборки» без пересборки образа на каждый стенд |
| R3 | Поле `letters` векторов | Не проверять во frontend: письма шлёт сервер (2-03/4-04 S10). Баннеры 80/100 совпадают с `level` | В UI писем нет; совпадение баннера с `level` и есть требование Q-10 |
| R4 | Возврат из fake в живом spec | `page.goto` на `…/billing/plan?checkout=<id>`, id из ответа `createCheckout` (перехват `page.waitForResponse`) | Страница fake не ведёт назад (B4); так же поведёт себя пользователь с кнопкой «Назад» |
| R5 | Опрос checkout | 3 с, пауза в скрытой вкладке, стоп на финальном состоянии, через 10 мин — «Проверить ещё раз» | Webhook fake приходит за секунды; бесконечный опрос не нужен |
| R6 | DTO удаления | Локальная `fixtures/dto/deletion.ts` с типом из `schema.gen.ts` (typecheck = проверка формы) | «Пишет» — `frontend/`; так решили 4-01 G6 и 4-02 п. 6 |
| R7 | Удаление в настройках организации и списке проектов | Переиспользовать `DeletionPanel` и `RequestDeletionDialog`, тексты и разметку в состоянии `active` не менять | Эталоны `auth-*` не должны поменяться из-за S7 |
| R8 | Новые эталоны для потребления и подписки | Нет: axe + DOM + тесты компонентов | Как 4-01 D10 и 4-02 п. 3; шкала проверена векторами и `role="meter"` |
| R9 | Пересъёмка и 4-13 | Если 4-13 тоже меняет sidebar организации (аудит), — менять пункты sidebar обоих тикетов в одном срезе с одной пересъёмкой; иначе второй тикет переснимает поверх после rebase | 16 PNG дважды подряд — лишний просмотр |

## Риски

- **S9 заблокирован** до 4-04 S15 и B1/B2. Без них тикет не закрывается: «Готово, когда» требует настоящего API.
- **Пересъёмка 16 PNG** — самый долгий шаг S8. Прогон образа — один за раз.
- **`Idempotency-Key`** — новый для клиента заголовок. Ошибка в жизни ключа даёт или двойной checkout, или 422 `reused`; тест S2 обязателен.
