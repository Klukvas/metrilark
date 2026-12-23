# Предложение нарезки 4-04

Дата: **2026-12-10**. База — `main` `adca310a9` (чистый). Ветка тикета — `t/4-04` (срезы `t/4-04-sN`).

Статус документа: **черновик исполнителя** (scratchpad, не `docs/reviews`). План не создаёт карточек и не меняет статусы. Решения в разделе «Открытые решения» — рекомендации исполнителя; принимает координатор (пет-режим, без вопросов владельцу).

**Условие входа:** этап 4 открывается, когда 3-08 = `done` (stage-4-entry-gate.md «Вердикт входа»). На `adca310a9` строка 3-08 в backlog — `todo`. S1 (только тексты контракта) можно готовить сразу, но вливать — после открытия этапа (решение D-0).

Нормативный источник — [карточка 4-04](../../backlog/stage-4.md#4-04-billing-backend-на-fake-адаптере). Решения входа — [stage-4-entry-gate.md](../../reviews/stage-4-entry-gate.md) (fake только в `test`/`staging-local`; `billing_write` в CHECK — 4-04; `api billing-reconcile` 0/75; `billing_rate` в строках `cp_api`/`cp_janitor` и `FUTURE_TABLES`).

Контракты и модель: OpenAPI `listPlans`, `getSubscription`, `createCheckout`, `getCheckout`, `previewPlanChange`, `changePlan`, `receiveBillingWebhook`, `getUsage` (+ `Plan`, `Subscription`, `Checkout`, `PlanChangePreview`, `RetentionTerms`, `RateLimited`, `IdempotencyKey`); [data-model](../../architecture/data-model.md) `organization` (`autodelete_warned_at`), `subscription`, `plan_version`, `organization_billing_state`, `webhook_inbox`, `checkout`/`provider_outbox`, `billing_rate`, строки ролей `cp_api`/`cp_janitor`/`cp_operator_cli`, строка 4-04 «Владельцев миграций», строки 4-04 сквозной таблицы 0-31 (колонка «Тест»); ADR-0004 пп. 2, 2а, 9, 10, 11; ADR-0007 пп. 6 (G4), 15; ADR-0008 пп. 13, 14 (шаги 1, 10, 16); ADR-0003 пп. 2, 11; threat-model «Оплата» (поддельный/повторный webhook).

## Что уже есть и не переписывается

- `subscription`, `plan`, `plan_version`, `plan_window_credit`, `organization_billing_state`, `organization_plan_view` — 2-02/2-03 (`202611200001_ingest_plan`, `202611300001_quota_billing`); у `cp_api` уже S I U колонок 2-03 `subscription`, S I `plan_version`, S `plan`; U `unpaid_since` у `cp_api` уже есть (`202611130003_cp_grants`).
- `maintenance_pause` (CHECK `retention, deletion_runner, billing_timers, reports, all`) — 1-03; janitor уже читает паузу (`crates/storage/src/janitor.rs::paused`).
- `deletion_job.subscription_cancel_by_deletion` + CHECK — 1-03; `lifecycle_subscription_resumed` — fail-closed сигнатура без EXECUTE (1-03, `DEFERRED_EXECUTE` в `cp_model_parity.py`).
- `lifecycle_schedule` (тело `202611130010`) — `actor_user_id = NULL` уже пишет `requested_by = system` и аудит `organization.auto_deletion_scheduled`, но условие автоудаления не перепроверяет.
- `PlanInterface`/`StubPlan`/`SubscriptionCall` — `crates/control/src/plan.rs` (1-05); вызовы `on_deletion_requested`/`on_deletion_cancelled` уже стоят в `crates/storage/src/tenancy/deletion.rs` (результат сейчас игнорируется).
- `getUsage` и блок подписки — 3-11/2-35: `crates/metering/src/usage_screen/`, `crates/storage/src/tenancy/usage.rs`, `crates/api/src/tenancy/{usage,views}.rs` (`views::subscription` — функция `getSubscription`, маршрут не смонтирован).
- `usage_adjustment_insert` (cp_operator_cli, аудит, отказ `restore_gap`) — 3-03 S7; CLI `usage credit` отвечает `command_not_implemented`.
- Письма квот 2-03/2-35 — `crates/storage/src/quota_notices.rs`, пороги — `crates/metering/src/notice.rs`; фоновые задачи API — `crates/api/src/main.rs::{quota_notice_job, every_until_shutdown}`.
- Защита `test-hooks` — `crates/core/src/deploy.rs` (`DeployEnv`, `check_test_hooks`), маркер `MLK_TEST_HOOKS_BUILD`, `scripts/ci/release_features.py` (BINARIES без `metrilark`).
- Обход «чужая/несуществующая/удалённая → один 403 `not_member`» по смонтированным `/v1/orgs/…` — 3-10 S8 (`crates/api/src/authz/http_tests.rs`); MATRIX↔routes — `crates/api/src/tenancy/routes.rs`.

## Принципы нарезки

S1…S15 — локальные обозначения, не тикеты. Каждый срез 300–900 изменённых строк, вливается в `main` с зелёным CI своей зоны.

1. **Контракт первым.** S1 — только тексты (OpenAPI «поля провайдера», DTO-fixtures, векторы порогов); с его merge стартует 4-05 (находка Q-9). S2 — схема без поведения: с его merge 4-06 пишет тело `lifecycle_fence` (строка `provider_outbox`), 4-07 — `billing_write`.
2. **Нет полуготового включаемого поведения.** Операция монтируется целиком. Мутации до S8/S9 не смонтированы (ни 503-заглушек, ни нулей): в OpenAPI у `getSubscription`/`getCheckout` нет 503.
3. **Одна реализация правил.** Состояние оплаты и метки — только `organization_billing_state` (SQL, 2-03). Правила переходов, `effective_from`, дата автоудаления, лимиты — чистые функции `crates/billing` с табличными тестами; SQL их не дублирует, кроме перепроверки в `lifecycle_schedule` (требование карточки).
4. **Размещение по ролям CI.** Роль запроса в `scripts/ci/cp_auth_queries.py` выводится из пути: `crates/storage/src/janitor.rs` → `cp_janitor`, `crates/storage/src/operator.rs`/`crates/ops/` → `cp_operator_cli`, остальное → `cp_api`. Поэтому: SQL `cp_api` — `crates/storage/src/billing/*.rs` (как 380 из 461 литералов каталога; там же `enter`/guard и `FOR UPDATE` tenancy), чистка — в `janitor.rs`, CLI — в `operator.rs`. `crates/billing` — домен, трейт адаптера и HTTP-клиент fake, без SQL (решение D-3).
5. **SQL control plane** — `sqlx::query!` с `/*cp:<tag>*/`, по одному отношению на литерал (классификатор каталога однотабличный; JOIN в каталоге один на 461). Каждый новый литерал — строка в `scripts/ci/cp_auth_queries.json` (роль по пути, reads/writes) и дескриптор `.sqlx/`. Новый лог-код — в статическом каталоге `tracing-macros`.
6. **Миграции:** каждая с `.down.sql`; `SET LOCAL ROLE cp_owner`; `REVOKE ALL … FROM PUBLIC`; гранты только колоночные, буква в букву со строкой роли модели (нотация 0-31); новые объекты — в `migrations/postgres/schema_manifest.json`, `scripts/ci/cp_policy.json` (+ `additive_tables` в `cp_policy.py`), `cp_model_parity.py`; `SET STATISTICS 0` на ссылках провайдера. Схема и гранты меняются только в S2 и S4 (+ D-9 при необходимости).
7. **Fake-only.** Ни одного настоящего провайдера, ключа, URL или цены. Адаптер `fake` и процесс `fake-provider` существуют только с cargo-feature `fake-providers`; release-граф их не содержит (проверка `release-features` с обеих сторон). Release-сборка без провайдеров: мутации billing — 503 `temporarily_unavailable` (D-11), webhook `/{provider}` — 404.
8. **Файлы < 800 строк.** Новые обработчики — `crates/api/src/billing/*.rs` (отдельный модуль, не `tenancy/`).

### Общие проверки (narrow CI по памяти проекта: срез — lint + тесты своей зоны; полный CI — на gate/merge тикета)

- Всегда: `fmt`, `clippy` (`--all-features`, значит и `fake-providers`), `test` (`cargo nextest -p` тронутых крейтов), `tracing-macros`, tracing-lint pre-commit.
- Миграции: `postgres-schema` (точные гранты, `search_path`, stats 0, отрицательные чтения), `compat` (бинарники N-1 на миграциях N), `integration` (`#[ignore]` на живом PostgreSQL).
- HTTP: `openapi`, `fixtures`, `response-schemas`, `schemathesis` (новые операции — в `scripts/ci/auth_operations.json` и счётчиках шагов), `get-safety` (GET billing не меняет состояние), `log-canary`, `privacy-canary` (webhook-тело и URL checkout не в логах).
- Gating: `release-features`. Caddy: `caddy`. Frontend-типы: `frontend` (только `schema.gen.ts`).

## Срезы и порядок

```
S1 ─┐
S2 ─┼─ S3 ── S5 ── S6 ── S12
    ├─ S4 ───────┘  │
    ├─ S7 ── S8 ── S9
    │        S10 (после S4, S6, S7)    S11 (после S4, S5)
    ├─ S13 (параллельно)  S14 (параллельно)
    └──────────────────────────────── S15 (последний)
```

### S1 — контрактный срез (только тексты) → разблокирует 4-05

**Цель:** закрепить сторону Metrilark контракта billing в fixtures и уточнить в OpenAPI только поля провайдера.

**Закрывает:** требование «Первый срез — контрактный»; «Готово, когда → Пороги» (fixtures-часть); поля провайдера `receiveBillingWebhook`.

**Файлы:**
- `docs/contracts/fixtures/dto/{plans,subscription,checkout,plan-change-preview,usage}.json` — каждое значение `SubscriptionState` (`none`, `trialing`, `pending` из живого checkout, `pending` хранимый, `active`, `active`+`cancel_at_period_end`, `past_due`, `canceled`, `internal`), `Usage.window = null`, план `internal` (в `listPlans` отсутствует, в `getUsage` — `internal`), `Checkout` во всех четырёх состояниях (URL null вне `pending`, `error_code` закрытый), превью `upgrade/downgrade/cancel/resume` + отмена запланированного понижения, каждый код отказа операций (`billing_restoring`, `invalid_state`, `validation_failed` `/plan_id not_allowed`, `rate_limited` c `Retry-After`, `reauth_required`, `insufficient_role`, `not_member`, `temporarily_unavailable`).
- `docs/contracts/fixtures/vectors/quota_thresholds.json`: вход (Q, `credits`, `billable`, вид плана, `stop_point_pct`) → пороги писем 80/100 % (`included × pct / 100 + credits`), 50 % только у paid, точка остановки `stop_point_events + credits`, состояние шкалы; векторы trial/paid × с кредитами/без, граница «ровно на пороге».
- `docs/contracts/fixtures/checks/dto_billing.py` (новый, `dto.py` → 800-строчный порог), `checks/vectors.py` (+ `check_quota_thresholds`), самопроверки-мутации: `_trial_has_50pct`, `_credits_ignored`, `_url_after_terminal`, `_error_code_on_pending`.
- `docs/contracts/api.openapi.yaml` — только: схема тела webhook провайдера `fake` (`FakeBillingWebhook`, D-5) и описание подписи/заголовка в `receiveBillingWebhook`; формат `Checkout.url` fake (origin процесса `fake-provider`). Ничего вне «полей провайдера» (иначе — поправка через координатора).
- `frontend/src/lib/api/schema.gen.ts` — пересборка `openapi-typescript` 7.13.0.

**Тесты:** `verify.py --require-schema` (DTO по схемам + арифметика векторов + мутации красные).
**CI:** `openapi`, `fixtures`, `frontend` (typecheck/типы), `release-label`.
**Объём:** ~600–850 (в основном JSON). **Зависит от:** — . **Параллельно:** с S2.
**Примечание:** Rust-тест писем 2-03 на этих векторах — в S10 (он нужен «Готово, когда → Пороги», но трогает `crates/storage`; S1 остаётся чистым текстом).

### S2 — схема billing (миграция-скелет) → разблокирует 4-06, 4-07

**Цель:** все таблицы, колонки, CHECK и гранты строки 4-04 «Владельцев миграций», кроме тел функций.

**Миграция `2026121?0001_billing_schema.{up,down}.sql`:**
- expand `subscription`: `provider text NULL`, `provider_ref text NULL` (stats 0), `scheduled_plan_id text NULL REFERENCES plan(id)`; `cp_api` S I U этих колонок (дописать к строке 2-03), `cp_readonly` S(− `provider_ref`).
- expand `plan`: `price_minor bigint NULL`, `currency text NULL CHECK (char_length = 3)`, `provider_price_ref text NULL` (заглушки O-5: значения NULL, D-6); сид платных ступеней `paid_100k`, `paid_1m`, `paid_5m`, `paid_10m` (D-7): `stop_point_pct 120`, `trusted_stop_pct 150`, `tolerance 20000`, `staging_limit = max(Q/10, 10000)`, `self_serve true`. `cp_api` S новых колонок.
- expand `organization.autodelete_warned_at timestamptz NULL`; `cp_api` S U(`autodelete_warned_at`) (грант колоночный — у `organization` гранты по колонкам), `cp_readonly` S.
- CHECK `maintenance_pause.job` += `billing_write` (DROP/ADD CONSTRAINT в одной транзакции; down — возврат, если строк `billing_write` нет, иначе отказ down с понятной ошибкой).
- `webhook_inbox` (PK `(provider, provider_event_id)`, `received_at`, `processed_at`, `payload_hash bytea`): `cp_api` S I U, `cp_janitor` S(`provider`, `provider_event_id`, `processed_at`) D.
- `checkout` (перечень колонок A2-17, D-10): `id uuid` PK, `organization_id`, `plan_id`, `state` CHECK 4 значения, `provider`, `provider_session_ref` (stats 0), `url text NULL` + CHECK `state = 'pending' OR url IS NULL`, `error_code` CHECK (`payment_failed`, `provider_error`) только при `failed`, `created_at`, `expires_at` CHECK `≤ created_at + 24 h`, `terminal_at` NULL CHECK (`state = 'pending'` ⇔ `terminal_at IS NULL`); частичный UNIQUE `(organization_id) WHERE state = 'pending'`. `cp_api` S I U, `cp_janitor` S(`id`, `state`, `terminal_at`) D.
- `provider_outbox` (D-10): `id`, `organization_id`, `deletion_job_id NULL`, `kind` CHECK (`cancel_now`, `cancel_at_period_end`, `resume`), `provider`, `provider_ref`, `state` CHECK (`pending`, `done`, `failed`, `held`), `attempts`, `next_attempt_at`, `last_error_code NULL`, `created_at`, `done_at NULL`; UNIQUE `(deletion_job_id, kind) WHERE deletion_job_id IS NOT NULL` (идемпотентность fence по заданию). `cp_api` S I U, `cp_janitor` S(`id`, `state`, `done_at`) D. Гранты `cp_failover` U(`state`) — 4-07, `cp_deletion_runner` прямого I нет (только через DEFINER 4-06).
- `billing_rate` (`organization_id`, `kind` CHECK `mutation|preview`, `created_at`; индекс `(organization_id, kind, created_at)`): `cp_api` S I, `cp_janitor` S(`created_at`) D.
- `billing_idempotency` — **только если координатор примет D-8** (`organization_id`, `key uuid`, `operation`, `request_hash bytea`, `checkout_id NULL`, `created_at`; PK `(organization_id, key)`): `cp_api` S I, `cp_janitor` S(`created_at`) D, срок 24 ч.
- `cp_readonly` S таблиц тикета без ссылок провайдера и URL.

**Сопутствующее:** `schema_manifest.json`; `cp_policy.json` + `additive_tables` в `cp_policy.py`; `cp_model_parity.py` (`billing_rate` и при D-8 `billing_idempotency` — из `FUTURE_TABLES` в модель); `docs/architecture/data-model.md`: строки ролей `cp_api`/`cp_janitor`/`cp_readonly` для `billing_rate` (и D-8), перечень колонок `checkout` и `provider_outbox` (A2-17 «записанного здесь при её merge»).

**Тесты:** `billing_schema_columns_match_model` (A2-17: колонки `checkout`/`provider_outbox` ровно из перечня модели; `crates/storage` integration); `checkout_url_null_outside_pending_by_check` (CHECK отвергает URL у `completed/failed/expired`); `checkout_one_pending_per_org`; `maintenance_pause_accepts_billing_write`; тест грантов 1-03 (расширение на новые таблицы, отрицательные чтения `provider_ref`/`url` у `cp_readonly`); up→down→up.
**CI:** `postgres-schema`, `compat`, `integration`, `fixtures` (модель), `clippy`/`test` (если тронут код).
**Объём:** ~550–800. **Зависит от:** — . **Параллельно:** S1. **Разблокирует:** 4-06 (формат строки `provider_outbox` для `lifecycle_fence`), 4-07 (`billing_write`).

### S3 — gating `fake-providers` и крейт `billing` (домен, трейт адаптера)

**Цель:** крейт `crates/billing` в workspace (решение 0-29, N-09) с чистым доменом и защитой fake как у `test-hooks`.

**Файлы:**
- `crates/core/src/deploy.rs`: `DeployEnv::StagingLocal` (`staging-local`), `FAKE_PROVIDERS_COMPILED`, `check_fake_providers(env, signing_key) -> Result<(), FakeProvidersRefused>` (разрешено только `Test | StagingLocal`; `None`/`production`/прочее — отказ; ключ отсутствует или < 32 байт — отказ), `check_test_hooks` для `StagingLocal` — отказ (D-2); `crates/core/src/fake_providers.rs` — маркер `MLK_FAKE_PROVIDERS_BUILD`. Согласовать с 4-14 (D-1).
- `crates/billing/{Cargo.toml,src/lib.rs,catalog.rs,state.rs,plan_change.rs,dates.rs,limits.rs,webhook.rs,adapter.rs}`: `ProviderAdapter` (create_checkout, revoke_checkout, change_plan, cancel_at_period_end, cancel_now, resume, fetch_subscription, verify_webhook) — async-трейт; модель событий webhook; правило переходов (событие + хранимая строка → новая строка, `past_due_since` очищается при `active` — передано из 2-03); `effective_from` апгрейда (час, до которого ≥ 60 с) и downgrade (начало следующего окна); `auto_deletion_at = max(база + 90 сут, warned + 30 сут)`; классификация `upgrade/downgrade/cancel/resume/cancel_scheduled_downgrade`; константы лимитов 10/30 в час, 24 ч checkout, 64 КиБ, ±5 мин.
- Конфигурация провайдеров: `METRILARK__BILLING__PROVIDERS` (список), `…__FAKE__URL`, `…__FAKE__SIGNING_KEY[_FILE]` (тип `Secret` из `core/secret.rs`, не логируется); сборка без feature с `fake` в списке — отказ старта.
- `crates/api/Cargo.toml`: feature `fake-providers = ["metrilark-billing/fake-providers", "metrilark-core/fake-providers"]`; `crates/api/src/main.rs` — проверка при старте до любых пулов.
- `scripts/ci/release_features.py`: обобщить на две features (`test-hooks`, `fake-providers`), BINARIES += `metrilark` (cli); маркер `fake-providers` в debug-сборке с feature есть, в release-бинарниках `api`, `ingest`, `worker`, `metrilark` — нет; release-граф `cargo tree` не включает feature.

**Тесты:** `fake_providers::refuses_to_start_outside_test_env` (`production`, `staging`, `development`, не задано), `fake_providers::refuses_to_start_without_signing_key` (нет; 31 байт), `fake_providers::release_build_refuses_fake_in_provider_list`, `test_hooks::refuses_staging_local` (D-2), unit-таблицы домена (`plan_change_kind_table`, `effective_from_upgrade_needs_60s`, `auto_deletion_at_table`), процессные `api::process fake_providers::*`.
**CI:** `release-features`, `clippy`, `test`, `deny` (новые зависимости `hmac`/`sha2` уже в workspace).
**Объём:** ~700–900. **Зависит от:** — (S2 не нужен). **Параллельно:** S2, S4.

### S4 — тела функций lifecycle (миграция)

**Цель:** готовые `lifecycle_subscription_resumed` и новое тело `lifecycle_schedule`; без кода API.

**Миграция `2026121?0002_billing_lifecycle.{up,down}.sql`:**
- `lifecycle_subscription_resumed(organization_id uuid, deletion_job_id uuid) → boolean` — тело по ADR-0007 п. 6 G4: cp_owner DEFINER, `search_path = pg_catalog, public, pg_temp`, REVOKE PUBLIC, `session_user = 'cp_api'`; тот же advisory xact lock lifecycle и row lock задания, что `lifecycle_cancel`/`lifecycle_fence`; проверки «задание этой организации, `kind = organization`, текущий цикл, `deleting.scheduled`»; только `true → false`; `GRANT EXECUTE … TO cp_api`. `DEFERRED_EXECUTE` в `cp_model_parity.py` пустеет. Down — fail-closed тело 1-03 и REVOKE.
- `lifecycle_schedule` — новое тело (ACL, DEFINER, `search_path`, `session_user` сохраняются): при `actor_user_id IS NULL` сам перепроверяет по `organization_billing_state`/`organization`: нет активной подписки и не `internal`, `база + 90 сут ≤ now()`, `autodelete_warned_at ≥ база AND now() ≥ autodelete_warned_at + 30 сут`, нет живого `pending` checkout; иначе отказ кодом `MLK01`-семейства (D-12). Для организации с живой подпиской и `cancel_at_period_end = false` ставит `deletion_job.subscription_cancel_by_deletion = true` и вставляет строку `provider_outbox` `cancel_at_period_end` (D-9: у `cp_api` нет U `deletion_job`, флаг ставит только DEFINER в транзакции запроса).

**Тесты (живой PostgreSQL, `crates/storage` integration):** `subscription_resumed_flag_cases` — DB-часть: повтор (false), stale `resumed` предыдущего цикла, чужая организация, терминальное задание, гонка с `lifecycle_cancel`/`lifecycle_fence` (два соединения), чужие роли (EXECUTE только `cp_api`); `autodelete_system_schedule_rechecks` — функция отклоняет NULL-актора для оплаченной организации, до 30 сут после письма, при живом `pending` checkout, для `internal`; `deletion_request_flags_only_live_uncancelled_subscription` (флаг + одна строка outbox; owner уже отменил — флага и строки нет).
**CI:** `postgres-schema`, `integration`, `compat`.
**Объём:** ~500–750. **Зависит от:** S2 (`checkout`, `provider_outbox`, `autodelete_warned_at`). **Параллельно:** S3, S7, S13, S14.

### S5 — процесс `fake-provider` и адаптер `fake`

**Цель:** отдельный процесс-провайдер (A2-4) и HTTP-клиент к нему в API.

**Файлы:**
- `crates/testkit/src/bin/fake-provider.rs` + `crates/testkit/src/fake_provider/*.rs`, `[[bin]] required-features = ["fake-provider"]` (D-4: lib testkit остаётся без axum). Ручки: страница checkout по `Checkout.url` с кнопками «Оплатить»/«Отклонить» (никаких полей карты/имени/адреса); состояние подписки (`GET /subscriptions/{ref}`); мутации (checkout create/revoke, change, cancel, resume); подписанные webhooks на `METRILARK__…__WEBHOOK_URL`; управляющие ручки `/control/{delay,repeat,reorder,drop,unavailable}`; слушает только `127.0.0.1`/сеть стенда; ключ ≥ 32 байт из окружения, без значения по умолчанию.
- `crates/billing/src/fake.rs` (`#[cfg(feature = "fake-providers")]`): `FakeAdapter: ProviderAdapter` через `reqwest`/`hyper` клиент с таймаутом (D-13), проверка подписи по сырым байтам + окно ±5 мин (constant-time `subtle`).

**Тесты:** unit процесса (`signature_matches_reference_vector`, control-ручки меняют порядок/теряют/повторяют), `fake_adapter_roundtrip` (testkit спавнит процесс, адаптер проходит checkout→pay→webhook), `fake_adapter_unavailable_maps_to_provider_down`.
**CI:** `clippy`, `test`, `release-features` (testkit не в release-графе), `log-canary`.
**Объём:** ~700–900. **Зависит от:** S3. **Параллельно:** S4, S7.

### S6 — webhook: приём и применение

**Цель:** `receiveBillingWebhook` целиком: отдельный router, inbox, применение в одной транзакции.

**Файлы:** `crates/api/src/billing/{webhook.rs,router.rs}` — router вне CSRF-слоя и без чтения сессии; `provider` из закрытого списка конфигурации (иначе 404); `Content-Type` ≠ `application/json` → 415; тело > 64 КиБ → 413 (лимит до чтения); подпись/окно → одинаковый 401; строка `webhook_inbox` только после подписи; `ON CONFLICT DO NOTHING` → повтор = 200 без действия; неизвестный тип с верной подписью → 200 + строка inbox без действия; применение: `subscription` upsert (`provider`, `provider_ref`, `state`, `past_due_since` NULL при `active`), checkout `completed/failed` (URL → NULL, `terminal_at`), `plan_version` при подтверждённом апгрейде/даунгрейде (правило из S3), `organization.unpaid_since = NULL` при оплате; устаревшее событие (по `created` провайдера против `subscription.updated_at`) → `fetch_subscription` у провайдера и запись его состояния; `resumed` при флаге текущего задания → `lifecycle_subscription_resumed` в той же транзакции, `cancel_scheduled`-эхо флаг не трогает. `crates/storage/src/billing/{inbox,apply}.rs`. `config/caddy/Caddyfile` — маршрут `/api/v1/billing/webhooks/*`: `request_header -Cookie -Authorization`, тот же лимит тела. `scripts/ci/auth_operations.json`, `caddy_contract.py`.

**Тесты:** `webhook_replay_reorder_loss` — повтор = одна операция; `active` раньше `checkout.completed` → `active`; устаревший `past_due` после `active` → итог по fake-провайдеру (потеря — в S12); `webhook_rejects_bad_signature_and_stale_timestamp_401`, `webhook_body_over_64k_413`, `webhook_non_json_415`, `webhook_unknown_type_200_noop`, `webhook_cookie_ignored_without_signature_401`, `subscription_resumed_flag_cases` (API-часть: эхо `cancel_scheduled` флаг сохраняет, `resumed` сбрасывает), `active_clears_past_due_since`; caddy-контракт срезает `Cookie`/`Authorization`.
**CI:** `integration`, `caddy`, `response-schemas`, `schemathesis`, `privacy-canary` (тело webhook не пишется: только `payload_hash`), `log-canary`, `postgres-schema` (каталог запросов).
**Объём:** ~800–900. **Зависит от:** S4, S5. **Параллельно:** S7/S8.

### S7 — чтения billing, `getUsage`, строки MATRIX

**Цель:** `listPlans`, `getSubscription`, `getCheckout` смонтированы; `getUsage` с настоящей подпиской; роли.

**Файлы:** `crates/control/src/authz.rs` — строки `listPlans` (authenticated), `getSubscription`, `getCheckout` (owner); строки `createCheckout` — в S8, `previewPlanChange`/`changePlan` (`StepUp::PlanUpgradeOrCancel`, новое условие матрицы, D-11 4-12) — в S9: тест `tenancy::routes::every_route_has_exactly_one_matrix_row_and_back` требует равенства маршрутов и строк, поэтому строка вливается вместе со своим маршрутом. Новый список `crate::billing::BILLING_OPERATIONS` добавляется в объединение этого теста и в `authz::http_tests::organization_operations` (обход `not_member`). `crates/control/src/plan.rs` — `RealPlan: PlanInterface` (standing `Subscribed`, 20 приглашений/сутки; `on_deletion_*` возвращают вызовы — отправка в S11). `crates/api/src/billing/{read.rs,routes.rs}`, `crates/storage/src/billing/read.rs`: каталог без `internal` и не self-serve? (self-serve `false` показывается как «по запросу»); `getSubscription` — без вызова провайдера (D-7b): `pending` из живого checkout, `next_payment_at = current_period_end` у `active` без `cancel_at_period_end`, цена — из `plan` (NULL до O-5), `auto_deletion_at` по `autodelete_warned_at`; `getCheckout` отдаёт `expired` при `expires_at ≤ now()` до таймера; `getUsage` — `subscription.state`, `ingest_allowed`, `past_due_since`, `ingest_stops_at`, `auto_deletion_at` вместо заглушки, без цены/даты платежа.

**Тесты:** `billing_role_matrix_follows_openapi` (по `x-required-role`: viewer/admin → 403 `insufficient_role` на каждой `/subscription…`; не член/несуществующая/удалённая → один 403 `not_member` — обход 3-10 S8 расширяется сам), `get_checkout_expired_before_timer`, `get_subscription_pending_from_live_checkout`, `get_usage_has_no_price`, `list_plans_hides_internal`, DTO-fixtures S1 = вывод (через `response-schemas`).
**CI:** `response-schemas`, `schemathesis`, `get-safety`, `integration`, `fixtures`.
**Объём:** ~650–850. **Зависит от:** S2, S3. **Параллельно:** S4, S5, S6.

### S8 — `createCheckout`, лимиты, идемпотентность, `billing_write`

**Цель:** `createCheckout` по семи ситуациям OpenAPI в порядке, под `FOR UPDATE` строки организации.

**Файлы:** `crates/api/src/billing/checkout.rs`, `crates/storage/src/billing/{checkout,rate,idempotency,pause}.rs`, `crates/billing/src/limits.rs`. Порядок: (1) `maintenance_pause.job = billing_write` → 503 `billing_restoring` + `Retry-After`; (2) каталог/self-serve → 422; (3) живой `pending` того же плана → 201 тот же, без провайдера и лимита; (4) хранимая `active/past_due/pending` → 409 `invalid_state`; (5) `billing_rate` ≥ 10 мутаций/час → 429 `rate_limited` `scope: organization`, `Retry-After` = до выхода старейшей строки; (6) другой план → старый `expired` (адаптер `revoke_checkout`), новый; (7) новый. Перед проверками — свой `pending` с `expires_at ≤ now()` → `expired`. Строка `billing_rate` — на каждый вызов провайдера, в т.ч. неуспешный; провайдер недоступен → 503 `temporarily_unavailable`, строка пишется (D-13). `Idempotency-Key` (D-8): тот же ключ и тело → исходный checkout (текущее состояние строки); тот же ключ и другое тело → 422. `expires_at = min(сессия провайдера, создание + 24 ч)`. В release без провайдеров — 503 (D-11).

**Тесты:** по тесту на каждую ситуацию из описания OpenAPI (`create_checkout_billing_restoring_503`, `…_not_self_serve_422`, `…_same_plan_returns_live_pending`, `…_stored_active_409`, `…_rate_limited_429`, `checkout_pending_replaced_on_other_plan`, `…_new_201`), `checkout_pending_expires_after_24h` (часть `createCheckout`), `billing_rate_limits` (11-я мутация → 429 с `Retry-After`; 409/422/503 не тратят; возврат живого `pending` не тратит; гонка двух `createCheckout` → один `pending`; счёт переживает рестарт API), `idempotency_key_replay_and_conflict`, «Биллинг только на чтение»: `createCheckout` 503, `getSubscription` 200.
**CI:** `integration`, `response-schemas`, `schemathesis`, `log-canary`.
**Объём:** ~800–900. **Зависит от:** S5, S7. **Параллельно:** S10, S11.

### S9 — `previewPlanChange`, `changePlan`, step-up

**Цель:** обе операции по описаниям OpenAPI; step-up `plan-upgrade-or-cancel`.

**Файлы:** `crates/api/src/billing/{change.rs,preview.rs}`, `crates/storage/src/billing/change.rs`, `crates/billing/src/plan_change.rs`. Апгрейд — адаптер `change_plan`, затем `plan_version` при подтверждении webhook (D-14); downgrade — `scheduled_plan_id` + будущая версия на начале следующего окна; `cancel` → `cancel_at_period_end`; `resume`; отмена запланированного понижения (`plan_id` = текущий) → `kind: resume`, без step-up и без денег; повторный `cancel`/тот же downgrade → 202 без провайдера; превью: 30/час, `retention` (у `cancel` `changes_at = current_period_end + 30 сут`), провайдер недоступен → 503 `temporarily_unavailable`; `changePlan` при `billing_write` → 503 `billing_restoring` (превью — без этого 503).

**Тесты:** по тесту на каждую ситуацию `changePlan`/`previewPlanChange` из OpenAPI; step-up: апгрейд и `cancel` без свежего step-up → 403 `reauth_required`, downgrade, `resume`, отмена понижения — проходят; `billing_rate_limits` (31-е превью → 429); «Биллинг только на чтение»: `changePlan` 503.
**CI:** `integration`, `response-schemas`, `schemathesis`.
**Объём:** ~800–900. **Зависит от:** S8. **Параллельно:** S10–S14.

### S10 — таймеры подписки и автоудаление (фон API)

**Цель:** один таймер API под `cp_api` (D-15), каждые 5 мин, один экземпляр по advisory lock; при `maintenance_pause` `billing_timers`/`all` — ничего.

**Делает:** checkout `pending` с `expires_at ≤ now()` → `expired` (URL NULL); материализация `unpaid_since` по правилам п. 2а (включая `min(past_due_since + 14 сут, canceled_at)` при `canceled` после `past_due`; `internal` — никогда); письмо дня 60 (одно за цикл по `autodelete_warned_at`, в одной транзакции со строками outbox); день 90 → `lifecycle_schedule(..., NULL)` не больше 20 за прогон, остаток → `metrilark_autodelete_deferred`; письмо `scheduled` ставит сама функция. Файлы: `crates/api/src/billing/timer.rs`, `crates/api/src/main.rs` (job), `crates/storage/src/billing/timer.rs`, `crates/storage/src/mail/` (шаблон дня 60), `crates/storage` — тест писем порогов 2-03 на `vectors/quota_thresholds.json`.

**Тесты:** `subscription_state_table` (строка на каждое состояние таблицы п. 2а и правило `unpaid_since`; ожидаются `billing_state`, `ingest_allowed_from`, `ingest_stops_at`, `unpaid_since`, `auto_deletion_at`; время — сдвигом меток), переходы карточки («trial кончился без оплаты», «`pending` прав не даёт», `past_due` → 14 сут + 1 с → `ingest_stops_at` пройден, «Сохранить данные» сдвигает отсчёт, checkout `failed/expired` → прежнее состояние и новый `createCheckout`), `autodelete_day60_letter_once_per_cycle` (один раз каждому owner; пропущенный день 60 — одно позже; новый цикл — снова; письмо на дне 85 → удаление не раньше 115), `autodelete_system_schedule_rechecks_and_caps_run` (день 90 → `deleting.scheduled` от `system`; 21-я организация ждёт, метрика = 1), `subscription_timers_idle_under_maintenance_pause`, `quota_letters_follow_shared_threshold_vectors`.
**CI:** `integration`, `log-canary`, `privacy-canary` (письмо), `tracing-macros`.
**Объём:** ~800–900. **Зависит от:** S4, S6, S7. **Параллельно:** S8, S9, S11.
**Замечание:** если `subscription_state_table` найдёт расхождение `organization_billing_state` с п. 2а — исправление вью отдельной миграцией в этом срезе (expand, колонки не меняются).

### S11 — отправка `provider_outbox` и подписка при удалении

**Цель:** вызовы провайдера после COMMIT с повтором; удаление организации трогает подписку по ADR-0007 п. 6.

**Файлы:** `crates/api/src/billing/outbox.rs` (фоновая задача: `pending` → адаптер → `done`/`attempts++`, backoff, `last_error_code`; `held` не трогает; пауза `billing_timers`/`all`), `crates/storage/src/billing/outbox.rs`; `crates/storage/src/tenancy/deletion.rs` — на отмену удаления при флаге — строка `resume` в той же транзакции (`cp_api` I `provider_outbox`); `RealPlan::on_deletion_*` больше не игнорируются. Формат строки `cancel_now` для `lifecycle_fence` 4-06 — тот же, отправка — здесь.

**Тесты:** `provider_outbox_sends_after_commit_and_retries` (откат транзакции — вызова нет; недоступность — повтор), `deletion_cancel_resumes_only_what_deletion_set` (owner сам отменил продление до запроса — отмена удаления не возобновляет), `outbox_held_rows_wait_for_reconcile`, `outbox_idle_under_maintenance_pause`.
**CI:** `integration`, `log-canary`.
**Объём:** ~500–700. **Зависит от:** S4, S5. **Параллельно:** S8–S10.

### S12 — сверка: `api billing-reconcile` и ежедневная сверка

**Цель:** подкоманда бинарника `api`: `api billing-reconcile --since <RFC 3339>` под `cp_api`, HTTP не поднимает.

**Файлы:** `crates/api/src/main.rs` (разбор аргументов: подкоманда до сборки сервера), `crates/api/src/billing/reconcile.rs`, `crates/storage/src/billing/reconcile.rs`. Перечитывает у провайдера подписки организаций с событиями/изменениями с `--since` (и все живые подписки), выставляет `subscription`/checkout/`plan_version` той же функцией применения, что webhook (S6); `internal` исключён; строку `billing_write` не трогает; карантин `held` не снимает (4-07). Выход: 0 — сверено всё; 75 — провайдер недоступен, ничего не изменено (вся сверка в одной транзакции или проверка доступности до записи — D-16); иное — ошибка. stdout — одна строка JSON со счётчиками. Тот же код — ежедневная сверка в фоне API (D-17).

**Тесты:** `billing_reconcile_command_exit_codes` (0 при сверке; 75 при недоступном fake и без изменений; повтор ничего не меняет; `billing_write` на месте), `webhook_replay_reorder_loss::lost_webhook_reconciled_in_one_pass`, процессный тест stdout = одна строка JSON.
**CI:** `integration`, `test` (процессный), `log-canary`.
**Объём:** ~500–700. **Зависит от:** S6. **Параллельно:** S8–S11.

### S13 — ночная чистка billing (`cp_janitor`, worker)

**Файлы:** `crates/storage/src/janitor.rs` (+ `Sweep` для `webhook_inbox` 90 сут после `processed_at`, `provider_outbox` 30 сут после `done_at`, `checkout` 90 сут после `terminal_at` — не по `created_at`, `pending` не трогается, `billing_rate` старше 1 ч, при D-8 `billing_idempotency` старше 24 ч); пауза `retention`/`all` — уже есть (`paused`). Janitor 426 строк — новые sweep-описания в `crates/storage/src/janitor_billing.rs`, если файл подойдёт к 600.

**Тесты:** `billing_tables_purged_by_age_and_idle_under_pause`.
**CI:** `integration`, `postgres-schema` (каталог запросов `cp_janitor`).
**Объём:** ~300–450. **Зависит от:** S2. **Параллельно:** всё после S2.

### S14 — CLI `usage credit` и `usage correction`

**Файлы:** `crates/cli/src/main.rs` (разбор, HELP), `crates/storage/src/operator.rs` (роль `cp_operator_cli` по пути): `usage credit --organization --window --units --reason` → `usage_adjustment_insert('credit', …)` + INSERT `plan_window_credit` в одной транзакции (D-18); `usage correction …` → `usage_adjustment_insert('correction', …)`; аудит пишет функция. `operator.rs` 190 строк — в пределах.

**Тесты:** `usage_credit_and_correction_write_adjustment_and_audit` (строка корректировки, `operator_event`, сдвиг точки остановки в `organization_plan_view.window_credit`, отказ чужой роли — тест грантов 1-03), `usage_correction_rejects_restore_gap`.
**CI:** `integration`, `test` (процессный CLI), `postgres-schema`.
**Объём:** ~300–500. **Зависит от:** S2 (только версия схемы; функции уже есть). **Параллельно:** всё после S2.

### S15 — живой стенд и закрытие карточки

**Файлы:** `scripts/dev/live_stack.py` (процесс `fake-provider`; сборки `api` с `test-hooks,fake-providers` в отдельном `target/live-fake`; ключ подписи генерируется на прогон, в файл с 0600 в state-dir, не в env-лог), `scripts/ci/steps.sh` (live-шаг), `crates/api` live-тест.

**Тесты:** `billing_upgrade_at_stop_point_accepts_within_60s` (сквозной с ingestion на compose-стеке живого CI: организация на точке остановки → апгрейд через fake → 202 приёма не позже 60 с), финальная сверка матрицы покрытия, `release-features` полный.
**CI (полный, по правилу тикета):** все шаги `ci.sh` из «Общих проверок» + `live-e2e`, `e2e-golden` не нужен.
**Объём:** ~400–600. **Зависит от:** S1–S14.

## Матрица покрытия «Готово, когда» / «Требования» → срез

| Пункт карточки | Срез |
| --- | --- |
| настоящий план, ступени (заглушки цен O-5) | S2 (сид), S7 (`listPlans`) |
| trial, подписки, интерфейс адаптера | S3, S6, S7 |
| fake-адаптер, подписанные webhooks | S3 (gating), S5 |
| идемпотентный inbox | S6 |
| сверка с «провайдером» | S6 (устаревшее событие), S12 |
| pending после checkout return | S7, S8 |
| `subscription_state_table`, переходы | S10 (+ S6/S8/S9 переходы своих операций) |
| `webhook_replay_reorder_loss` | S6 (повтор, порядок, устаревший), S12 (потеря) |
| сквозной с ingestion ≤ 60 с | S15 |
| отказы `createCheckout`/`previewPlanChange`/`changePlan`, `checkout_pending_*` | S8, S9, S10 (таймер) |
| `billing_rate_limits` | S8 (+ превью S9) |
| step-up | S7 (матрица), S9 |
| роли (матрица по `x-required-role`, `not_member`) | S7 |
| fake gating + `release_features.py` | S3, S5, S15 |
| автоудаление (день 60/90, кап 20, метрика) | S4 (функция), S10 (таймер) |
| `usage credit`/`correction` | S14 |
| биллинг только на чтение (`billing_write`) | S2 (CHECK), S8, S9 |
| `billing_reconcile_command_exit_codes` | S12 |
| ночная чистка | S13 |
| без ПД: колонки и URL NULL | S2 (схема/CHECK), S6/S8/S10 (переходы) |
| пороги: векторы + `verify.py` + тест писем 2-03 | S1, S10 |
| контрактный срез, DTO | S1 |
| `authz::admit` на каждом `/v1/orgs/…` | S7 (строки), обход 3-10 S8 |
| `lifecycle_subscription_resumed` (G4) | S4 (DB), S6 (API) |
| `cancel_at_period_end`/resume/формат `provider_outbox` | S2 (формат), S4 (флаг), S11 (отправка, resume) |
| таймеры читают паузу | S10, S11 |
| webhook: router, 415, 64 КиБ, ±5 мин, Caddy | S6 |
| `getUsage` с настоящей подпиской | S7 |
| гранты таблиц тикета + тест грантов 1-03 | S2, S4 |

## Деньги, провайдеры, секреты — только fake

- **Ни одного настоящего провайдера** в коде, конфигурации, тестах и CI. Трейт `ProviderAdapter` — единственная точка; реализация одна — `fake` за `fake-providers`. Настоящий адаптер, цены и валюта — вне тикета (O-5, решение владельца).
- **Release-артефакт** не содержит ни `fake`, ни `fake-provider`: проверка маркера во всех четырёх бинарниках и `cargo tree` (S3, S15). Release без провайдеров: мутации — 503, webhook — 404 (D-11).
- **Ключ подписи fake**: только окружение стенда (CI — генерация на прогон; `staging-local` — SOPS 4-14), ≥ 32 байт, без значения по умолчанию, тип `Secret` (не в логах, не в `Debug`), не коммитится. Никаких ключей в fixtures, кроме синтетического тестового вектора подписи в `crates/testkit`/`crates/billing` тестах (литерал явно тестовый).
- **Страница checkout fake** — две кнопки, без полей карты/ПД. `checkout`/`provider_outbox`/`webhook_inbox` — без email, имени, адреса, данных карты, тела ответа провайдера (S2 CHECK + тест схемы; `privacy-canary`, `log-canary`).
- **Caddyfile** (S6) — изменение конфигурации в репозитории в рамках «Пишет» карточки; деплоя и инфраструктуры тикет не трогает.

## Открытые решения (рекомендация исполнителя → координатор)

- **D-0 (S1).** Вливать S1 до `done` 3-08? → Готовить сразу, вливать после открытия этапа: так требует вердикт входа 4-12.
- **D-1 (S3).** `DeployEnv::StagingLocal`, feature `fake-providers` и `release_features.py` пишут и 4-04, и 4-14. → Кто влит первым, тот вводит; форма фиксирована здесь (`staging-local`, `check_fake_providers`, маркер `MLK_FAKE_PROVIDERS_BUILD`, обобщённый скрипт); второй переиспользует. Почему: один код проверки, без конфликта двух вариантов.
- **D-2 (S3).** `test-hooks` при `staging-local`? → Отказ старта. Почему: стенд по B2-2 — release-профиль без hooks; fail-closed.
- **D-3 (все).** SQL billing в `crates/billing` или `crates/storage/src/billing/`? → В storage, `crates/billing` без SQL. Почему: роль литерала в CI выводится из пути, а транзакции/guard/`FOR UPDATE` tenancy уже в storage.
- **D-4 (S5).** Бинарник `fake-provider` в testkit тянет HTTP-сервер. → `[[bin]] required-features = ["fake-provider"]` в testkit. Почему: обычные dev-зависимости testkit не растут; release-граф testkit не видит.
- **D-5 (S1).** Тело и подпись webhook fake не заданы. → Форма `{id, type, created, data:{…}}`, заголовок `Metrilark-Fake-Signature: t=<unix>,v1=<hex HMAC-SHA256(key, "t.body")>`, типы `checkout.completed|failed|expired`, `subscription.updated|resumed|cancel_scheduled|canceled`. Почему: форма распространённых провайдеров, будущий адаптер ляжет на тот же трейт.
- **D-6 (S2).** Цены ступеней (O-5). → Колонки NULL, `Plan.price = null`; fake-провайдер цену не придумывает. Почему: цены — решение владельца; контракт допускает null.
- **D-7 (S2).** Id ступеней не заданы. → `paid_100k`, `paid_1m`, `paid_5m`, `paid_10m`. Почему: читаемо и согласуется с `plan_kind = paid`. **D-7b (S7):** `getSubscription` без вызова провайдера — из хранимых колонок; почему: GET работает при недоступном провайдере и в `billing_write`.
- **D-8 (S2, S8).** Хранение `Idempotency-Key` (24 ч, «тот же ключ + другое тело → 422») в модели не описано. → Новая таблица `billing_idempotency` (без тела ответа; повтор отдаёт текущее состояние checkout/подписки), строки ролей `cp_api` S I, `cp_janitor` S D, запись в модель в S2. Почему: снимок ответа хранил бы URL checkout после выхода из `pending` (нарушение S-15), а у `changePlan` своей строки нет.
- **D-9 (S4).** Флаг `subscription_cancel_by_deletion` ставит кто? У `cp_api` нет U `deletion_job`. → Новое тело `lifecycle_schedule` (DEFINER) в транзакции запроса + строка `provider_outbox`; resume при отмене — API сам (I `provider_outbox` есть). Почему: ADR-0007 п. 6 «в транзакции запроса удаления», без нового гранта.
- **D-10 (S2).** Перечень колонок `checkout`/`provider_outbox` задаёт 4-04. → Как в S2, включая `held` в CHECK `provider_outbox.state` сразу. Почему: карантин 4-07 без ещё одного expand CHECK.
- **D-11 (S3, S8).** Поведение release-сборки без провайдеров. → Чтения работают; `createCheckout`/`previewPlanChange`/`changePlan` — 503 `temporarily_unavailable` с `Retry-After`; webhook — 404. Почему: коды уже есть в контракте, ничего не придумывается.
- **D-12 (S4).** Код отказа перепроверки NULL-актора. → Отдельный `MESSAGE = 'auto_deletion_not_due'` под `MLK01`. Почему: таймер отличает «не пора» от ошибки и не алертит на нём.
- **D-13 (S5, S8).** Вызов провайдера под `FOR UPDATE` строки организации. → Да, с таймаутом адаптера 10 с и `lock_timeout`; таймаут = 503 `temporarily_unavailable`, строка `billing_rate` пишется. Почему: карточка требует проверку и вставку под одним lock (гонка → один `pending`).
- **D-14 (S9).** `plan_version` апгрейда — при 202 `changePlan` или при webhook? → При подтверждении провайдера (webhook/сверка). Почему: «тариф меняет только подписанный webhook или сверка»; 60-секундный сквозной тест S15 это проверяет.
- **D-15 (S10).** «Ночное задание `unpaid_since`» (ADR-0004) против «таймера в фоне API» (карточка, строка `cp_api`). → Таймер API каждые 5 мин, advisory lock. Почему: U `unpaid_since` есть только у `cp_api`; у `cp_janitor` его нет.
- **D-16 (S12).** «75 — ничего не изменено» при частичной недоступности. → Сначала прочитать всё у провайдера, затем одна транзакция записи; любая ошибка чтения → 75 без записи. Почему: атомарность кода 75 без компенсаций.
- **D-17 (S12).** Ежедневная сверка (ADR-0007 п. 6) в «Готово, когда» не названа. → Та же функция раз в сутки в фоне API, под паузой `billing_timers`. Почему: дёшево на fake и закрывает расхождения лагов webhook.
- **D-18 (S14).** `usage credit` пишет и `usage_adjustment(credit)`, и `plan_window_credit`? → Обе в одной транзакции. Почему: первая — учёт и аудит (п. 9), вторая — сдвиг точки остановки, который требует тест.
- **D-19 (S7–S9, выяснено).** Тест `every_route_has_exactly_one_matrix_row_and_back` требует равенства MATRIX и маршрутов. → Строка MATRIX вливается в том же срезе, что маршрут; billing-маршруты — отдельный список `BILLING_OPERATIONS` в объединении теста. Почему: иначе срез красный.
- **D-20 (S15, B1).** Сайт страницы fake на стенде — в общем `config/caddy/Caddyfile`? → Нет: `deploy/local-staging/stand.Caddyfile` импортирует его без изменений и добавляет `https://fake-provider.metrilark.localhost` (только `GET/POST /checkout/<ref>[/pay|/decline]`; `/checkouts`, `/subscriptions`, `/control` — только loopback). API зовёт процесс по `billing.fake.url` (http, loopback), `Checkout.url` строится от нового `billing.fake.page_url`. Почему: у staging и prod этого сайта нет и быть не должно; прод-конфиг не меняется.
- **D-21 (S15, B3).** Рычаг «неоплаченная организация»: test-hook или запись harness? → Запись harness `live_stack.py unpaid --organization org_… --days N` (суперпользователь PostgreSQL, одна транзакция: свежий trial без подписки уезжает в прошлое на `30+N` дней вместе со своими `plan_version`, `unpaid_since` = конец trial, как его записал бы таймер). Почему: меньше кода (без нового обработчика и его гейтинга в Rust), работает на обоих профилях, а стенд — release-сборка без `test-hooks` (D-2, решение 4-13 R10: рычаги стенда — команды harness).
- **D-22 (S15).** Где сквозной тест `billing_upgrade_at_stop_point_accepts_within_60s`? → `scripts/ci/stand_billing.py` на стенде шага `live-e2e` (после journeys), а не `#[ignore]` в `crates/api`. Почему: только стенд собирает вместе настоящие `api` с `fake-providers`, `fake-provider`, `ingest` с журналом и сэмплером и Caddy; в процессе теста `crates/api` ingestion и журнала нет (живой CI = стенд, 4-14 D-10).

## Сверка матрицы покрытия (S15)

Каждая строка «Готово, когда» / «Требования» закрыта тестом в `main` (имена — функции тестов):

| Пункт | Тесты |
| --- | --- |
| план, ступени, `listPlans` | `list_plans_hides_internal`; сид S2 в `postgres-schema` |
| trial, подписки, адаптер | `subscription_state_table`, `get_subscription_pending_from_live_checkout`, `fake_adapter_roundtrip` |
| fake, подписанные webhooks | `signature_matches_reference_vector`, `webhook_rejects_bad_signature_and_stale_timestamp_401`, `webhook_cookie_ignored_without_signature_401` |
| inbox, повтор/порядок/потеря | `webhook_replay_reorder_loss`, `billing_reconcile_command_exit_codes` |
| pending после return | `get_subscription_pending_from_live_checkout`, `get_checkout_expired_before_timer`, `checkout_pending_replaced_on_other_plan`, `checkout_pending_expires_after_24h` |
| отказы и лимиты | `change_plan_invalid_state_409`, `change_plan_not_self_serve_422`, `billing_rate_limits`, `billing_rate_limits_race_one_pending`, `billing_rate_limits_preview_and_mutation` |
| step-up | `change_plan_upgrade_202_after_step_up` |
| роли, `authz::admit` | `every_route_has_exactly_one_matrix_row_and_back` (D-19), get-safety/response-schemas/schemathesis по `auth_operations.json` |
| автоудаление | `autodelete_system_schedule_rechecks`, `autodelete_day60_letter_once_per_cycle`, `autodelete_system_schedule_rechecks_and_caps_run` |
| `usage credit`/`correction` | `usage_credit_and_correction_write_adjustment_and_audit`, `usage_correction_rejects_restore_gap`, `usage_boundary` |
| `billing_write`, паузы таймеров | `change_plan_billing_restoring_503`, `subscription_timers_idle_under_maintenance_pause`, `outbox_idle_under_maintenance_pause` |
| ночная чистка | `billing_tables_purged_by_age_and_idle_under_pause` |
| resumed (G4), outbox | `subscription_resumed_flag_cases` (storage и api), `deletion_request_flags_only_live_uncancelled_subscription`, `provider_outbox_sends_after_commit_and_retries` |
| webhook: 415, 64 КиБ | `webhook_non_json_415`, `webhook_body_over_64k_413`, `webhook_unknown_type_200_noop` |
| `getUsage` без цены | `get_usage_has_no_price` |
| fake gating | `release-features` (маркеры, `cargo tree`, артефакт стенда) |
| сквозной ≤ 60 с | `billing_upgrade_at_stop_point_accepts_within_60s` (S15, `live-e2e`) |

## Оценка объёма

Тикет **≈ 9–11 тыс. строк**, 15 срезов. Критический путь: S2 → S3 → S5 → S6 → S10 → S15; после S2 при режиме «3 параллельно» идут (S3, S4, S7), затем (S5, S13, S14), затем (S6, S8, S11), затем (S9, S10, S12). 4-05 стартует после S1, живые E2E 4-05 — после S15 и 4-14; 4-06 — после S2 (и S11 для отправки `cancel_now`); 4-07 — после S2 и S12.

