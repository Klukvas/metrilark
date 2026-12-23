# Предложение нарезки 4-06

Дата: **2026-12-15**. База — `main` `a5843e654` (чистый). Ветка тикета — `t/4-06` (срезы `t/4-06-sN`).

Статус документа: **черновик исполнителя** (scratchpad, не `docs/reviews`). Карточек не создаёт, статусы не меняет. Решения D-… — рекомендации; принимает координатор (пет-режим), кроме пунктов раздела «Требует владельца».

**Условие входа.** 4-06 зависит от 3-02 (done), 3-03 (done), 4-04 (in progress). Нужное от 4-04 уже на `main`: формат `provider_outbox` (`202612100001`), тело `lifecycle_schedule` с NULL-актором и флагом `subscription_cancel_by_deletion` (`202612100002`), таймер автоудаления (`crates/storage/src/billing/timer.rs`). Ждать закрытия 4-04 не нужно; тест `autodelete_job_runs_as_ordinary_deletion` (S21) опирается на таймер 4-04.

Нормативный источник — [карточка 4-06](../../backlog/stage-4.md#4-06-экспорт-и-удаление) (нарезка Q-29: «экспорт», «runner и функции переходов», «ClickHouse: мутации, verifying, trial-retention», «чистки и hold»). Контракты: ADR-0007 (пп. 2–15, «Проверка»), ADR-0001 §9, ADR-0006 §9, ADR-0008 п. 7; data-model `deletion_job`, `export`, `lifecycle_event`/`registry_copy_outbox`, `registry_hold`, строки ролей `cp_api`/`cp_janitor`/`cp_operator_cli`/`cp_deletion_runner`, «Переходы lifecycle», строка 4-06 «Владельцев миграций», строки 4-06 сквозной 0-31; OpenAPI `createExport`, `listExports`, `getExport`, `downloadExport`; остаток входа 4-12 (поправка `downloadExport`, `too_large`, 20 ГБ — первым срезом).

## Что уже есть и не переписывается

- Заглушки 1-03 (`202611130002`, ошибка `0A000`) — **готовых тел нет** у `lifecycle_fence`, `lifecycle_advance`, `lifecycle_cancel_from_copy`, `lifecycle_cancel_operator`, `lifecycle_fence_break_glass`, `export_open` (тикет 4-06), а также `lifecycle_reconcile_apply`, `deletion_registry_restore`, `export_keys_shred`, `account_delete_reapply`, `restore_notify`, `salt_restore_check` (4-07). В `cp_ready_inventory.json` их нет; `fail_closed_functions` пуст (заглушки проверяются веткой «stub» `cp_catalog.py`).
- Готовы: `lifecycle_apply` (ядро, ставит строку `registry_copy_outbox`), `lifecycle_schedule` (4-04), `lifecycle_cancel`, `lifecycle_cancel_failed` (1-05), `lifecycle_subscription_resumed` (4-04), `property_keys_delete_request` с немедленным `exports_purge` по ключам (1-06, `202611130009`), `account_delete_request` (обнуление ключей экспортов), `deletion_registry_insert` (внутренняя).
- EXECUTE уже выдан: `cp_api` → `export_open`; `cp_operator_cli` → `lifecycle_cancel_operator`, `lifecycle_fence_break_glass`. `cp_deletion_runner` — в `future_roles` `cp_policy.json`, NOLOGIN, без грантов (тесты `cp_behavior.py` это утверждают).
- Запрос/отмена удаления проекта и организации, PUT `cancelled` в копию до COMMIT — `crates/storage/src/{tenancy/deletion.rs, projects/{deletion,cancellation}.rs}`, `crates/storage/src/lifecycle_copy/` (трейт `LifecycleCopy`, только PUT, aws-sdk-s3), настройки `crates/core/src/config/lifecycle_copy.rs` (валидация только для API).
- Worker: снимок реестра (`processing/src/registry.rs`, `cp_collector`), `journal_cursor.registry_seq`, лидерский lock `journal.processing_leader_try` (сборщик берёт его на день), retention 3-01 уже пропускает hold. Sampler пересчитывает закрытые часы `key_usage` по кругу — это и есть «пересчёт после `journal_purge`» (`budget_sampler/keys.rs`), нового механизма не нужно.
- ClickHouse: пользователь `maint` (ALTER DELETE/UPDATE на raw/staging/visits/агрегаты/diag/quarantine, INSERT `diag_purge`, SELECT `system.mutations`, `system.parts`) — нет `system.processes`, `KILL QUERY`, `system.detached_parts`. Профиль `maint` есть, Rust-настроек `maint` нет.
- CSV: `docs/contracts/fixtures/csv/cells.json` + `checks/csv_cells.py` (часть опасных символов); эталонных CSV нет. Строка capacity «Экспорты» уже записана (4-12).
- Ни одного SQL-литерала по `export` в `cp_auth_queries.json`; маршрутов экспорта и строк MATRIX нет; CLI `deletion`/`lifecycle` отвечает `command_not_implemented`.
- Garage dev: `garage-init.sh` создаёт `exports`, `backups`, `evidence`; стенд `staging-local` (`stand_services.py`) — только `evidence`.

## Принципы нарезки

S1…S21 — локальные обозначения. Срез 400–900 изменённых строк, вливается в `main` с зелёным CI своей зоны (narrow CI: lint + тесты зоны; полный CI — S21/gate).

1. **Контракт и схема первыми.** S1 — тексты контракта + expand-схема без функций и грантов; с его merge стартуют все группы.
2. **Всё, что требует владельца, — в отдельных срезах** (S2–S7), каждый — один пакет ревью (тело функции + inventory + policy + строки `FUNCTION_SQL`), Rust-код в них минимален. Остальные срезы можно писать параллельно и вливать после своего owner-среза.
3. **Нет полуготового поведения.** Runner собирается библиотекой (S14, S16–S19) и регистрируется в worker только в S21 (как 3-02 S4/S5). Маршруты экспорта монтируются целиком своими срезами.
4. **SQL control plane** — `sqlx::query!` с `/*cp:<tag>*/`, по одному отношению на литерал, каждая строка — в `scripts/ci/cp_auth_queries.json`; роль — из пути (`check()` в `cp_auth_queries.py`): `crates/storage/src/janitor.rs` (ровно этот файл) → `cp_janitor`; `crates/storage/src/operator.rs`, `crates/ops/` → `cp_operator_cli`; `crates/processing/` → `cp_collector`; `crates/metering/` → `ledger_writer`; остальное → `cp_api`. Вызов `SELECT public.<f>(…)` допустим, только если литерал есть в `FUNCTION_SQL`.
5. **Размещение по ролям:** экспорт (задание и выдача) — `crates/storage/src/export/*` → `cp_api` (фоновая задача API по модели); чистки экспорта — в `janitor.rs` (477 строк, после S20 ≈ 700 — укладывается; вынос в другой файл = изменение маппинга); CLI — `operator.rs`/`crates/ops/`; runner CP — новый путь `crates/storage/src/deletion_runner/` → `cp_deletion_runner` (маппинга нет — S3, владелец); ClickHouse и журнал runner — `crates/processing/src/deletion/` (там **нет** CP-SQL: путь → `cp_collector`).
6. **Миграции** — с `.down.sql`, `SET LOCAL ROLE cp_owner`, REVOKE PUBLIC, колоночные гранты буква в букву с моделью; новые тела — ACL, DEFINER, `search_path = pg_catalog, public, pg_temp`, проверка `session_user` сохраняются (A-2); каждое тело — запись в `cp_ready_inventory.json` (`source_sha256`, `relations`, `sensitive_access`).
7. **Секреты и ключ экспорта:** ключ `age` только в строке `export` (stats 0) и в памяти API; `Debug`/логи/DTO его не видят (тест).

## Срезы и порядок

```
экспорт:   S1 → S8, S9, S10 (параллельно) ; S2* → S11 (S2,S8,S9,S10), S12 (S2,S8,S9)
runner:    S1 → S3* → S4* → S6* → S15 ;  S3* → S5* ;  S3* → S13 ;  S4*+S13 → S14
ClickHouse: S16 → S17 ;  S14+S16 → S18
чистки:    S14+S8 → S19 ;  S2*+S8+S14 → S20 ;  S1 → S7*
закрытие:  S1…S20 → S21
* — требует владельца
```

### S1 — контракт и expand-схема → разблокирует всё

**Файлы:**
- `docs/contracts/api.openapi.yaml` (поправка входа 4-12, через координатора): `downloadExport` — заголовки `Range`, `If-Range`, ответы 206 (`Content-Range`), 416, 429 `rate_limited` `scope: user` (третий одновременный поток), `Accept-Ranges: bytes`, сильный `ETag`; `createExport` — предел 13 мес в описании `range_too_large`, предел файла 1 ГиБ, `Retry-After` 60 при двух идущих заданиях, отказ 20 ГБ (D-4); `ExportJob.error_code` += `too_large`. `frontend/src/lib/api/schema.gen.ts` — пересборка.
- `docs/contracts/README.md` — раздел «Состав архива экспорта» (Q-13): файлы, колонки по порядку, тип, источник (`getOverviewReport`, `getTimeseriesReport`, `getBreakdownReport` по каждому измерению, `getGoalsReport`), формат дат/чисел, top-1000 + `(other)`; принимается консилиумом до кода.
- `docs/contracts/fixtures/csv/cells.json` — по кейсу на каждый опасный символ (`= + - @`, `\t`, `\r`, `\n`, `＝ ＋ － ＠`, ведущие пробелы) и отрицательное число в числовой колонке; `checks/csv_cells.py` + мутация-самопроверка (`_numeric_prefixed`, `_fullwidth_missed`). DTO-fixtures `docs/contracts/fixtures/dto/export*.json` (все состояния `ExportJob`, каждый `error_code`, `size_bytes` = plaintext).
- Миграция `20261215xxxx_export_deletion_schema.{up,down}.sql`: CHECK `export.error_code` += `too_large` (expand, D-5); индексы `export (organization_id, created_at)`, `export (state, created_at)` (лимит, очередь, janitor); CHECK `notification_outbox`: `recipient_limit_hmac` может быть NULL только у `kind IN ('project.deleted','organization.deleted')` (D-3). `schema_manifest.json`, `docs/architecture/data-model.md` (`export.error_code`, `notification_outbox`, D-3).

**Тесты:** `verify.py --require-schema` (CSV-ячейки, DTO), `export_error_code_check_accepts_too_large`, `deleted_letter_rows_may_omit_budget_hmac_only` (`crates/storage` integration), up→down→up.
**CI:** `openapi`, `fixtures`, `frontend`, `release-label`, `postgres-schema`, `compat`.
**Объём:** ~700–850. **Зависит от:** —. **Параллельно:** —.

### Группа «требует владельца» (тела функций, policy, маппинг)

### S2* — `export_open` и гранты экспорта

**Файлы:** миграция `…_export_open.{up,down}.sql` — готовое тело `export_open(id, user_id) → bytea`: DEFINER, `session_user = 'cp_api'`, `FOR SHARE` строки, `state = 'ready' AND expires_at > now()`, действующее членство и роль `user_id` в `export.organization_id`, `requested_by = user_id` (чужое — отказ «не найдено»), hold `property_key`, затрагивающий экспорт → отказ «истёк» (410); единственное чтение `enc_identity`. Гранты: `cp_api` U(`expires_at`), `cp_janitor` U(`finished_at`) (A-1) и по D-6 `cp_janitor` S(`size_bytes`) U(`object_key`). `cp_ready_inventory.json` (`export.enc_identity:read_projection`), `cp_policy.json`, `cp_model_parity.py`, data-model (строки `cp_api`/`cp_janitor`, D-6), `FUNCTION_SQL` += `SELECT public.export_open($1,$2) AS identity`; тест грантов 1-03 (отрицательные: `cp_janitor` не читает `enc_identity`).
**Тесты:** `export_open_returns_key_only_to_creator_member` (не член, исключённый, чужой создатель, `expired`, `expires_at ≤ now`, held key), `export_open_execute_only_cp_api` (чужие роли), `export_grants_match_model`.
**CI:** `postgres-schema`, `integration`, `compat`. **Объём:** ~450–600. **Зависит от:** S1. **Параллельно:** S3–S7, S8–S10.

### S3* — роль `cp_deletion_runner`: LOGIN, гранты, маппинг пути

**Файлы:** миграция `…_deletion_runner_grants.{up,down}.sql` — `ALTER ROLE cp_deletion_runner LOGIN`, гранты строго по строке модели (S `deletion_registry`, `registry_hold`, `project`, `organization`, `environment`, `maintenance_pause`, `deletion_job`; U `deletion_job`(`fence_acked_at`, `attempts`, `last_error`, `verification`); S D `registry_copy_outbox`; `export` S(`id`,`organization_id`,`project_id`,`state`,`request`) U(`enc_identity`,`state`,`error_code`,`request`) D; перечень `control_plane_purge`, включая U(`ingest_paused_at`,`ingest_pause_reason`,`paused_by`) `environment` из 2-02), EXECUTE `lifecycle_fence`, `lifecycle_advance`, `lifecycle_cancel_from_copy` (пока заглушки). `cp_policy.json` (`future_roles` → `login_roles`, `grants`, `execute`), `cp_model_parity.py`, `cp_behavior.py` (утверждения NOLOGIN → новые), **`cp_auth_queries.py` `check()`: `crates/storage/src/deletion_runner/` → `cp_deletion_runner`** (D-1), `FUNCTION_SQL` += `SELECT public.lifecycle_fence($1) AS registry_seq`, `SELECT public.lifecycle_advance($1,$2) AS lifecycle_seq`, `SELECT public.lifecycle_cancel_from_copy($1,$2,$3)`. `config/default.toml` (`[databases.deletion_runner]`), `crates/core/src/config.rs`.
**Тесты:** `deletion_runner_grants_match_model` (точные гранты, отрицательное чтение `export.enc_identity` при U-обнулении — правило 6 gate), `deletion_runner_path_maps_to_role` (самотест `cp_auth_queries.py`), `deletion_runner_login_and_session_user`.
**CI:** `postgres-schema`, `integration`, `compat`, `test`. **Объём:** ~600–800. **Зависит от:** S1. **Параллельно:** S2, S4–S7.

### S4* — тела `lifecycle_fence`, `lifecycle_cancel_from_copy`

**Файлы:** миграция `…_lifecycle_fence.{up,down}.sql`. `lifecycle_fence(job)`: тот же advisory lock lifecycle, `FOR UPDATE` задания; отказ при `purge_after > now()`, `cancel_pending_at`, не `deleting.scheduled`, held-сущности; `deletion_registry_insert`; `deleting.fenced`; ключи и идентификаторы `revoked_at` + `revoke_reason` удаления (`secret_hash` остаётся); активные задания `property_keys` проекта/организации → `cancelled`; `notify_user_ids` = owner на момент fence + инициатор (у `requested_by = system` — только owner), `target_name`; у организации с живой подпиской — одна строка `provider_outbox` `cancel_now` (UNIQUE по заданию, формат 4-04); аудит fence; строка `registry_copy_outbox`; порядок блокировок как у `lifecycle_schedule` (организация, затем подписка). `lifecycle_cancel_from_copy(job, seq, at)`: только из `deleting.scheduled`, событие `cancelled` с исходным `lifecycle_seq`, повтор — no-op. `cp_ready_inventory.json`.
**Тесты (живой PG):** `fence_org_queues_subscription_cancel_once` (повтор и гонка — одна строка), `fence_rejects_before_purge_after_and_with_cancel_pending`, `fence_cancels_active_property_key_jobs`, `fence_fixes_letter_recipients` (автоудаление — только owner), `cancel_and_fence_serialize_on_job_row` (два соединения), `cancel_from_copy_keeps_original_lifecycle_seq` (DB-часть), чужие роли без EXECUTE.
**CI:** `postgres-schema`, `integration`, `compat`. **Объём:** ~750–900. **Зависит от:** S3. **Параллельно:** S5, S6, S7.

### S5* — тело `lifecycle_advance` и письма «удалено»

**Файлы:** миграция `…_lifecycle_advance.{up,down}.sql`: `fenced → purging → verifying → deleted` только вперёд; переход в `purging` из `verifying` разрешён (находка проверки, ADR-0007 п. 12 — «возвращают задание в `deleting.purging`»); на `deleted` — `lifecycle_event` `deleted`, аудит `project.deleted`/`organization.deleted`, tombstone (обнуление имени и настроек — по строке `cp_deletion_runner` делает `control_plane_purge`, функция — только состояние), строки `notification_outbox` по `notify_user_ids` (`user_id`, `deletion_job_id`, без `recipient`, без hmac — D-3), обнуление списка, строка `registry_copy_outbox`. `cp_ready_inventory.json`. Rust: шаблоны `project.deleted`/`organization.deleted` в `crates/storage/src/mail/` (`MAIL_KINDS`, текст ADR-0007 п. 12 с датами, название — из `deletion_job.target_name` при отправке).
**Тесты:** `advance_forward_only_deleted_mail_to_fixed_recipients` (0-31), `deleted_letter_reaches_owners_without_memberships`, `advance_verifying_back_to_purging_only`.
**CI:** `postgres-schema`, `integration`, `compat`, `privacy-canary` (письмо). **Объём:** ~550–750. **Зависит от:** S1 (D-3), S3. **Параллельно:** S4, S6, S7.

### S6* — тела `lifecycle_cancel_operator`, `lifecycle_fence_break_glass`

**Файлы:** миграция `…_lifecycle_operator.{up,down}.sql`: `lifecycle_cancel_operator(job, reason)` — как `lifecycle_cancel`, плюс `operator_event`, `session_user = 'cp_operator_cli'`, повтор без эффекта; `lifecycle_fence_break_glass(kind, id, request_ref)` — fence без окна (`request_ref` обязателен), `operator_event`, та же строка `provider_outbox` `cancel_now`, тот же код фиксации получателей (общий внутренний helper с S4, без нового EXECUTE). `cp_ready_inventory.json`; `FUNCTION_SQL` += `SELECT public.lifecycle_cancel_operator($1,$2) AS lifecycle_seq`, `SELECT registry_seq FROM public.lifecycle_fence_break_glass('project',$1,$2)` и `…('organization',$1,$2)` (литерал вида — как у `lifecycle_schedule`).
**Тесты:** `break_glass_fence_queues_subscription_cancel` (DB-часть), `break_glass_requires_request_ref`, `operator_cancel_once_and_audited` (DB-часть).
**CI:** `postgres-schema`, `integration`, `compat`. **Объём:** ~450–650. **Зависит от:** S4 (helper). **Параллельно:** S5, S7.

### S7* — `journal_purge`: функции `journal-pg`

**Файлы:** `migrations/journal/…_journal_purge.{up,down}.sql` — `journal.purge_count(scope …)` и `journal.purge_batch(scope …, limit)` SECURITY DEFINER (owner `journal_maint`/`journal_owner` по образцу `cleanup_*`), граница — та же `cleanup_bound` (`min(journal_cursor, ledger_position ≤ now − 15 мин, курсор sampler, H)` в текущей эпохе), пакет ≤ 5000 строк по конкретной партиции, таблицы ключей — по `environment_id`; пауза `maint_paused_at` → ничего. `scripts/ci/journal_policy.json` (`functions`, `catalog_function_execute`, новый список `purge_queries`), `scripts/ci/cp_source_checks.py` `JOURNAL_MODULES` += `crates/processing/src/deletion/journal/` → `purge_queries`, `journal_acl.py`. Rust: `crates/processing/src/deletion/journal/{mod,sql}.rs` (шаг `journal_purge`, без регистрации).
**Тесты:** `journal_purge_respects_ledger_position` (ADR «Проверка»: break-glass не удаляет выше `ledger_position`; ledger после promote не недосчитывает), `journal_purge_batches_under_5s_and_recounts_keys` (повторный счёт = 0; `key_usage` пересчитан sampler-sweep), `journal_purge_idle_under_maint_pause`.
**CI:** `journal-schema`, `integration` (`journal-live` — в S21). **Объём:** ~600–800. **Зависит от:** S1. **Параллельно:** всё.

### Группа «экспорт»

### S8 — хранилище экспортов и шифрование `age`

**Файлы:** `crates/storage/src/export_store/{mod,s3,crypto}.rs` (по образцу `lifecycle_copy/s3.rs`): PUT, GET диапазона, LIST/DELETE по префиксу `exports/{org}/{project}/`, ключ объекта `…/{export_id}.age` (D-13); `age::pq` (ML-KEM-768 + X25519) на экспорт, STREAM-чанки 64 КиБ, расшифровка произвольного диапазона чтением только нужных чанков (D-10); тип ключа без `Debug`/`Display`, zeroize. `crates/core/src/config/exports.rs` (`METRILARK__EXPORTS__{ENDPOINT,BUCKET,REGION,…}`, секреты `AuthSecret`). `deny.toml` при новой зависимости `age`.
**Тесты:** unit `range_decrypt_reads_only_needed_chunks`, `tampered_chunk_fails`, `export_key_never_in_debug_or_logs`; Garage: `export_store_put_range_list_delete`, `bucket_has_no_versions` (проверка конфигурации бакета на старте).
**CI:** `clippy`, `test`, `deny`, `integration`, `log-canary`. **Объём:** ~650–800. **Зависит от:** S1 (только константы). **Параллельно:** всё.

### S9 — `createExport`, `listExports`, `getExport`: права, лимиты, валидация

**Файлы:** `crates/api/src/exports/{routes,create,read,views}.rs`, `crates/storage/src/export/{create,read,limits}.rs`, `crates/control/src/authz.rs` (строки MATRIX трёх операций; `EXPORT_OPERATIONS` в объединении `every_route_has_exactly_one_matrix_row_and_back` и обходе `not_member`, как `BILLING_OPERATIONS` 4-04). Под `FOR UPDATE` организации: ≤ 2 `queued`/`running` (429, `Retry-After` 60), ≤ 20 за скользящие 24 ч (`Retry-After` = до выхода старейшей), повтор идущего с теми же параметрами → он же без траты лимита; отказ 20 ГБ (D-4); диапазон ≤ 13 мес и не раньше `raw_floor_date`/`agg_floor_date` → 422 `range_too_large`/`raw_not_retained`/`history_not_retained`; timezone — allow-list `config/timezones.allow`, алиас → каноническое имя в `export.request`, иначе 422 `timezone_unsupported` без эха; `deleting.*` → 409, после restore до шага 16 → 503 `reports_restoring`; строка `export` (`generation` проекта). `scripts/ci/auth_operations.json`, счётчики `response-schemas`/`schemathesis`.
**Тесты:** `export_limit_vectors` (гонка двух созданий; третье при двух идущих — 429 + `Retry-After` 60; 21-е — число секунд; повтор не тратит; `failed`/`ready` освобождают), `export_routes_admit_matrix` (по `x-required-role`; не член/удаляемая/удалённая — один 403 `not_member`; чужое задание той же организации — 404), `create_export_timezone_allowlist_alias_no_echo`, `create_export_range_and_floor_refusals`, `create_export_refused_over_20gb_budget`.
**CI:** `response-schemas`, `schemathesis`, `get-safety`, `integration`, `tzdata`, `fixtures`. **Объём:** ~800–900. **Зависит от:** S1. **Параллельно:** S8, S10.

### S10 — CSV и состав архива, эталонные CSV

**Файлы:** `crates/query/src/export/{csv,archive,compose}.rs` — кодировщик CSV (BOM, RFC 4180, префикс `'`, замена `\r\n`, числовые колонки без изменений), сборка zip по таблице README из тех же функций `crates/query`, что отвечают отчётам (D-14), top-1000 + `(other)`. `docs/contracts/fixtures/csv/golden/{with_filter,no_filter}/*.csv` — эталоны на golden-наборе 3-07; `checks/csv_golden.py` в `verify.py` (структура, порядок колонок, сумма `(other)` = итог − top).
**Тесты:** `csv_cells_match_fixtures` (Rust против `cells.json`), `export_matches_reports_golden` (golden 3-07, два случая: файлы = ответы `getOverview`/`getTimeseries`/`getBreakdown`/`getGoals` за тот же период, среду, timezone, фильтры), `verify.py --require-schema`.
**CI:** `fixtures`, `test`, `ch-templates`, `e2e-golden`. **Объём:** ~800–900. **Зависит от:** S1 (таблица README). **Параллельно:** S8, S9.

### S11 — задание экспорта (фон API, `cp_api`)

**Файлы:** `crates/api/src/exports/job.rs`, `crates/api/src/main.rs` (фоновая задача), `crates/storage/src/export/job.rs`. Два слота на сервис — `pg_try_advisory_lock` (уже в `FUNCTION_SQL`), выбор следующего задания SQL-ом: от организации одно — самое старое по `created_at`, FIFO, второй слот организации — только если других нет (D-9); запросы к ClickHouse — через `ReportQueue` (`query_ro`, слот организации и сервиса); `running` → сборка (S10) → шифрование (S8) → перепроверка состояния задания и проекта → PUT → в одной транзакции перепроверка и `ready` + `expires_at = finished_at + 7 сут` + `plaintext_size`/`size_bytes`; ушло в `failed` — файл не публикуется, объект удаляется; > 1 ГиБ → `failed` `too_large`, объект удаляется, `export_size_cap_total`; ошибка — `internal_error`.
**Тесты:** `export_job_sets_expires_at_on_ready`, `export_queue_is_fair_across_organizations` (10 орг × 2, затем 11-я стартует ≤ 10 завершений; ни одна не держит 2 слота, пока ждут другие), `export_jobs_do_not_starve_reports` (3 орг × 2 экспорта не вытесняют отчёт четвёртой), `export_key_never_in_dto_or_logs`, `export_job_does_not_publish_failed_or_deleting`, `export_over_1gib_fails_too_large_and_deletes_object`.
**CI:** `integration`, `log-canary`, `privacy-canary`, `tracing-macros`, `ch-templates`. **Объём:** ~800–900. **Зависит от:** S2, S8, S9, S10. **Параллельно:** S12.

### S12 — `downloadExport`: Range, `export_open`, 410

**Файлы:** `crates/api/src/exports/download.rs`, `crates/storage/src/export/open.rs` (литерал `export_open`). Порядок: сессия → `authz::admit` → `export.organization_id` = организация пути (иначе 404, B2-13) → создатель (иначе 404) → состояние проекта/организации → не `ready` — 409 `export_not_ready` → held `property_key`, затрагивающий экспорт, или нет ключа/`expires_at ≤ now` — 410 `export_expired` → `export_open`. `Content-Length` = `plaintext_size`; `Accept-Ranges`, сильный `ETag`; один `Range` → 206 + `Content-Range`, вне файла — 416; `If-Range` с чужим `ETag` → 200 целиком; ошибка до первого байта — 500 + алерт-код, посреди — обрыв; ≤ 2 одновременных потоков на пользователя (счётчик процесса, освобождается при закрытии) → 429 `scope: user`. Строка MATRIX `downloadExport`. `scripts/ci/caddy_contract.py` — Range/`If-Range`/206/`ETag` проходят через Caddy (конфиг не меняется, B2-10).
**Тесты:** `download_export_range_resume_and_concurrency` (части 8 МиБ на минимальной скорости — sha256 совпал; обрыв на 55 с без `Range` → докачка `If-Range` в тот же файл; чужой `ETag` → 200; третий поток → 429), `export_open_rejects_foreign_org_path` (A по пути B — 404; исключённый из A — 403 `not_member`), `download_export_content_length_equals_plaintext_size` (три числа), `download_export_held_property_key_410`, `download_export_decrypt_error_before_first_byte_500`.
**CI:** `response-schemas`, `schemathesis`, `get-safety`, `integration`, `caddy`, `log-canary`. **Объём:** ~750–900. **Зависит от:** S2, S8, S9. **Параллельно:** S11.

### Группа «runner и функции переходов»

### S13 — писатель копии реестра (`registry_copy_outbox`)

**Файлы:** `crates/storage/src/lifecycle_copy/` — объекты `registry/{registry_seq}-{kind}-{id}.json` (без ПД: id, generation, время, имя ключа), GET/LIST префиксов `registry/`, `lifecycle/` (D-12), PUT с `If-None-Match` (повтор — сверка содержимого, не второй объект); `crates/storage/src/deletion_runner/copy_outbox.rs` (S, D `registry_copy_outbox`; строки `user`/`property_key`, накопленные с этапа 1, тоже); `crates/core/src/config/lifecycle_copy.rs` — валидация для worker и CLI.
**Тесты:** `registry_copy_outbox_writes_registry_and_lifecycle_objects` (Garage: объекты появились, строка удалена после подтверждённого PUT, повтор не создаёт второй объект), `copy_objects_have_no_personal_data`.
**CI:** `integration`, `log-canary`, `privacy-canary`. **Объём:** ~550–750. **Зависит от:** S3. **Параллельно:** S4–S7, S8–S12.

### S14 — ядро runner (библиотека, без регистрации)

**Файлы:** `crates/processing/src/deletion/{mod,runner,steps,ack}.rs` + `crates/storage/src/deletion_runner/{jobs,fence,advance}.rs`. Цикл раз в минуту: пауза `deletion_runner`/`all` → ничего; сверка копии с открытыми заданиями (`cancelled` новее CP → `lifecycle_cancel_from_copy` + алерт-код); fence: в копии есть `scheduled` с текущим `lifecycle_seq` и нет более позднего `cancelled` → `lifecycle_fence`; дальше физика только после записи реестра в копии; `fence_ack`: `journal_cursor.registry_seq ≥ s` и задание держит `processing_leader_try`, `fence_acked_at` + момент по часам ClickHouse; трейт шага (`journal_purge` → `exports_purge` → мутации → `control_plane_purge` → verify) с `attempts`/`last_error`; held-записи пропускаются; `lifecycle_advance`.
**Тесты:** `fence_requires_scheduled_in_copy` (нет `scheduled` / есть более поздний `cancelled` — fence нет), `runner_applies_cancel_from_copy_put_without_commit` (PUT прошёл, COMMIT нет → отмена с исходным `lifecycle_seq`, алерт), `fence_ack_waits_for_in_flight_batch`, `runner_step_resumes_after_restart`, `runner_skips_held_entities`.
**CI:** `integration`, `test`, `log-canary`. **Объём:** ~800–900. **Зависит от:** S3, S4, S13. **Параллельно:** S16–S17.

### S15 — CLI `lifecycle cancel` и `deletion run --now`

**Файлы:** `crates/cli/src/main.rs` (разбор, HELP; снять `deletion`/`lifecycle` из `command_not_implemented`), `crates/storage/src/operator.rs` (`cp_operator_cli`): `metrilark lifecycle cancel --job <id> --reason <text>` — `FOR UPDATE`, номер, PUT `cancelled` в копию, COMMIT (как 1-05; сбой PUT — откат, код выхода); `metrilark deletion run --now --skip-grace --project|--organization <id> --request-ref <ref>` → `lifecycle_fence_break_glass`. `operator.rs` 190 строк — в пределах.
**Тесты:** `operator_cancel_writes_copy_event_and_audit_once` (событие `cancelled` в копии, `operator_event`, повтор без эффекта), `break_glass_fence_queues_subscription_cancel` (процессный CLI), `deletion_run_requires_request_ref`.
**CI:** `integration`, `test`. **Объём:** ~500–700. **Зависит от:** S6, S13. **Параллельно:** S14, S16–S20.

### Группа «ClickHouse: мутации, verifying, trial-retention»

### S16 — `maint`: гранты, клиент, зомби-INSERT, примитивы мутаций

**Файлы:** `config/clickhouse/users.xml` — `maint` SELECT `system.processes` (видимость запросов `worker`), `KILL QUERY`, SELECT `system.detached_parts` (A-10); `scripts/ci/clickhouse_schema.py` (ожидания и отрицательные); `crates/core/src/config` — учётка `maint` для worker; `crates/processing/src/deletion/ch/{client,zombie,mutation}.rs` + `.ch.sql`: ожидание ≥ 2 × `receive_timeout` (120 с) от момента ack по часам ClickHouse, проверка `system.processes` (INSERT `worker` с `query_start_time` < ack → `KILL QUERY`, повтор); `DELETE IN PARTITION` с `project_id IN (…)`; `mapFilter` по raw/staging со ссылкой на ключ **хешем** (К-32); `is_done`/ошибка/висит > 2 ч → `KILL MUTATION` и повтор.
**Тесты (live ClickHouse 26.8, настоящий `maint`):** `maint_waits_zombie_insert_and_kills_old_worker_query`, `delete_in_partition_on_replacing_merge_tree`, `kill_mutation_and_retry`, `property_key_mutation_references_key_by_hash` (имени нет в `system.mutations` и файлах мутаций).
**CI:** `clickhouse-schema`, `ch-templates`, `integration`. **Объём:** ~650–800. **Зависит от:** — (S1 для порядка). **Параллельно:** всё.

### S17 — очередь мутаций, окна, trial-retention, `diag_purge`

**Файлы:** `crates/processing/src/deletion/ch/{queue,window,retention}.rs`: окна 01:00–03:00 и 10:00–12:00 UTC, к 03:00/12:00 новые пачки не выдаются, начатые доводятся; одна мутация на партицию за окно по всем ожидающим; порядок: ключи → удаления по возрасту `fence_ack` → trial-retention; trial-retention — `DELETE IN PARTITION` по партициям `analytic_date ≤ D − 92` (raw, `visits`, агрегаты) по полам 3-01 (D-7); под тем же lock, что сборщик (ожидание сборки дня); запись `diag_purge` (с `generation`) для проекта; пересборка дней после `mapFilter` (ADR-0006 §9).
**Тесты:** `mutation_batches_respect_windows_and_order`, `mutation_waits_for_day_build_lock`, `missed_window_backup_kill_mutation_day_retry` (часть 4-06: после 03:00 пачек нет, `KILL MUTATION` по запросу бэкапа, дневное окно дочищает), `trial_retention_deletes_partitions_below_d_minus_92`, `runner_writes_diag_purge_with_generation`, `rebuilt_day_pageview_visitor_days_matches_raw` (3-10 S10d).
**CI:** `clickhouse-schema`, `ch-templates`, `integration`. **Объём:** ~750–900. **Зависит от:** S16. **Параллельно:** S14, S18–S20.

### S18 — verifying: полный перечень и доказательство

**Файлы:** `crates/processing/src/deletion/verify/{ch,journal,store,cp}.rs` + `crates/storage/src/deletion_runner/verify.rs`: ClickHouse — `count() = 0` по `project_id` во всех таблицах и партициях (включая `diag_purge`), для ключа — `mapContains`, `redacted_keys`/`removed_keys`, `dimension = 'prop:<key>'` в `agg_dim_daily`, `diag_daily` по хешу; мутации `is_done = 1` без ошибок; нет неактивных и detached-частей; журнал и обе таблицы ключей — 0; префикс экспортов пуст, ключей экспортов сущности нет, для ключа — `request` без значений фильтра; CP-перечень п. 12. Проверка после отпускания lock и хотя бы одного цикла сборщика; найдено → задание назад в `purging` + алерт-код, повтор — пейджинг-код; JSON в `deletion_job.verification`.
**Тесты:** `maint_verifying_full_list` (live под `maint`, каждый пункт перечня ловит подложенную строку), `zombie_insert_after_ack_returns_job_to_purging`, `property_key_purge_leaves_no_values`, `verification_proof_json_shape`.
**CI:** `clickhouse-schema`, `integration`. **Объём:** ~750–900. **Зависит от:** S14, S16. **Параллельно:** S17, S19.

### Группа «чистки и hold»

### S19 — `exports_purge`, `control_plane_purge`, hold, передача 2-29

**Файлы:** `crates/storage/src/deletion_runner/{exports_purge,cp_purge}.rs` (`cp_deletion_runner`): `exports_purge` — сначала одна транзакция: `enc_identity = NULL`, `ready → expired`, `queued/running → failed` `entity_deleted`; затем удаление объектов по префиксу (S8) после записи реестра в копии, проверка пустого префикса; `control_plane_purge` — перечень ADR-0007 п. 12 (дочерние таблицы, `sdk_version_seen`, `ingest_outcome_hourly`, `ingest_last`, `event_name_registry`, `frozen_day_digest`, `data_gaps`, `diagnostic_token`, членство, приглашения; у организации `quota_state`, `quota_state_project`, `quota_notice`, `quota_window_close`; `name`/`created_by` ключей и идентификаторов; имя/timezone/настройки; атомарное обнуление паузы `environment`), повтор идемпотентен; held — пропуск. `crates/ingestion/src/pg_control/rows.rs` — `timezone` как `Option`, проект не `active` — зону не разбирать (передача 2-29).
**Тесты:** `exports_purge_shreds_keys_before_objects` (объект, загруженный в гонке после листинга, нечитаем), `control_plane_purge_clears_adr0007_p12_list` (включая `event_name_registry`, `sdk_version_seen`, `name`/`created_by` ключей; строки ключей остаются revoked), `held_records_skipped_by_runner_and_exports_purge`, `purged_project_ingest_returns_410` (живой PG, очищенный проект — 410 `project_unavailable`, не 503).
**CI:** `integration`, `postgres-schema` (каталог), `privacy-canary`. **Объём:** ~800–900. **Зависит от:** S3, S8, S14. **Параллельно:** S17, S18, S20.

### S20 — ночное задание экспортов (`cp_janitor`) и метрика

**Файлы:** `crates/storage/src/janitor.rs` (+ `Sweep`): `ready → expired` по `expires_at` с обнулением ключа; `queued`/`running` > 24 ч от `created_at` → `failed` `timeout`, `finished_at = now()`; объекты без ключа (`state IN ('expired','failed') AND object_key IS NOT NULL`) — DELETE объекта, затем `object_key = NULL` (D-6), ≤ 48 ч; строки старше 30 сут от `finished_at`; `deletion_job.target_name = NULL`, когда все строки outbox задания терминальны; пауза `retention`/`all` — ничего. `crates/worker/src/main.rs` — клиент S3 экспортов в janitor, метрика `exports_stored_bytes` (сумма `size_bytes` строк с объектом) в `/metrics` worker.
**Тесты:** `janitor_expires_ready_and_times_out_stuck_exports` (включая `finished_at` у `timeout`), `export_objects_without_key_deleted_within_48h`, `exports_stored_bytes_counts_rows_with_objects`, `deletion_target_name_cleared_after_letters_terminal`, `runner_and_janitor_idle_under_maintenance_pause` (0-31; runner-часть — через библиотеку S14).
**CI:** `integration`, `postgres-schema`, `log-canary`. **Объём:** ~550–750. **Зависит от:** S2, S8, S14. **Параллельно:** S17–S19.

### Закрытие

### S21 — регистрация runner в worker, сквозные тесты, отчёт

**Файлы:** `crates/worker/src/main.rs` (задача runner под лидерским lock, `cp_deletion_runner` + `journal_maint` + `maint` + копия), `crates/worker/tests/deletion_*.rs`; встраивание шагов S7, S16–S19 в трейт S14; `docs/architecture/capacity.md` «Экспорты» (отказ 20 ГБ по D-4); строка отчёта: риск `mapFilter` на объёме крупнейшего проекта — владелец 5-02 (D-2 4-12); перечень имён тестов.
**Тесты (ADR-0007 «Проверка», метка 4-06):** `deletion_during_ingest_then_replay_returns_nothing` (событие окна кеша принято, billable, скрыто, удалено мутацией; replay журнала строк не возвращает), `cancel_in_window_restores_keys_without_snippet_change` (данные на месте, реестр без записи), `autodelete_job_runs_as_ordinary_deletion` (письмо «удалено» — только owner), `deletion_letters_have_dates_and_copy_has_every_event`, `project_deletion_end_to_end_reaches_deleted_within_window`.
**CI (полный, по правилу тикета):** все шаги `ci.sh`, включая `journal-live`, `e2e-golden`, `clickhouse-schema`, `adr0008`, `staging-smoke` (последним).
**Объём:** ~700–900. **Зависит от:** S1–S20.

## Требует владельца

Каждый пункт — в своём срезе; срез можно отложить, не блокируя срезы других групп.

| Срез | Что | Почему владелец | Что блокирует, если отложен |
| --- | --- | --- | --- |
| S2 | Новое тело `export_open`; запись в `cp_ready_inventory.json` (единственное чтение `export.enc_identity`); гранты `cp_api` U(`expires_at`), `cp_janitor` U(`finished_at`) + по D-6 S(`size_bytes`) U(`object_key`) в `cp_policy.json`; `FUNCTION_SQL` += `SELECT public.export_open($1,$2) AS identity` | тело функции, policy грантов, новая строка `FUNCTION_SQL` | S11, S12, S20 (S8–S10 идут) |
| S3 | LOGIN и все гранты `cp_deletion_runner` (`future_roles` → `login_roles`, `grants`, `execute`); **новый маппинг пути** `crates/storage/src/deletion_runner/` → `cp_deletion_runner` в `check()` `cp_auth_queries.py`; `FUNCTION_SQL` += `lifecycle_fence`, `lifecycle_advance`, `lifecycle_cancel_from_copy`; правка `cp_behavior.py` (NOLOGIN) | policy грантов, изменение checker-а, `FUNCTION_SQL` | вся группа runner (S13, S14, S18–S21) |
| S4 | Новые тела `lifecycle_fence`, `lifecycle_cancel_from_copy` (+ inventory) | тела функций | S14 → S18, S19, S21 |
| S5 | Новое тело `lifecycle_advance` (+ inventory) | тело функции | переход в `deleted` (S21) |
| S6 | Новые тела `lifecycle_cancel_operator`, `lifecycle_fence_break_glass` (+ inventory); `FUNCTION_SQL` += 3 строки (`cancel_operator`, `fence_break_glass` для `project`/`organization`) | тела функций, `FUNCTION_SQL` | только S15 |
| S7 | Новые функции `journal-pg` `journal.purge_count`, `journal.purge_batch`; `journal_policy.json` (функции, EXECUTE, список `purge_queries`); новый модуль в `JOURNAL_MODULES` `cp_source_checks.py` | новые SQL-функции, policy и checker журнала | шаг `journal_purge` в S21 (остальное идёт) |
| D-11 | Если координатор оставит в 4-06 «сирота > 7 сут → запись реестра `project`» — нужна новая DEFINER-функция (в модели её нет) | новая функция | ничего (рекомендация — передать 4-07) |

Не требует владельца, но чувствительно: `config/clickhouse/users.xml` (S16 — права `maint`, в «Пишет» карточки), CHECK `notification_outbox` (S1, D-3).

## Инфраструктура

- **Бакет `exports`:** dev Garage уже создаёт (`garage-init.sh`); стенд `staging-local` — добавить в `scripts/dev/stand_services.py` (сейчас только `evidence`); prod — бакет без версий и без Object Lock (O-1/O-9, владелец). Проверка «версий нет» — при старте (S8).
- **Бакет доказательств `evidence`:** ключ worker — GET/LIST/PUT префиксов `registry/`, `lifecycle/`, без DELETE и обхода lock (B2-9); ключ CLI оператора — PUT `lifecycle/` (S15). Prod — второй провайдер с Compliance-lock (O-13, владелец); Garage локально Object Lock не умеет — проверка политики в 6-01.
- **Секреты (SOPS `deploy/secrets/staging-local.enc.env`, `deploy/local-staging/secrets.keys`, `scripts/dev/stand_secrets.py`; prod — владелец):** пароль PG `cp_deletion_runner` (worker); пароль ClickHouse `maint` для worker; S3-ключи `exports` для API и worker; ключ `evidence` для worker и CLI.
- **Compose:** `docker-compose.dev.yml`, `deploy/local-staging.yml` — окружение worker (runner, `maint`, S3) и API (экспорты).
- **Caddy:** без изменений таймаутов и маршрутов (`write 55s`, отдельного listener нет — B2-10); только контрактный тест прохождения `Range`/`If-Range`/206/`ETag` (S12).
- **DNS, домены, CI/CD-пайплайн:** не затрагиваются.

## Решения (рекомендация → координатор)

- **D-1 (S3, S14).** Где SQL runner. → `crates/storage/src/deletion_runner/` с новым маппингом на `cp_deletion_runner`; ClickHouse и журнал — `crates/processing/src/deletion/` без CP-SQL. Почему: роль литерала выводится из пути; `crates/processing/` уже значит `cp_collector`, писать CP-запросы runner туда нельзя.
- **D-2 (S14, S21).** Runner регистрируется в worker последним срезом. Почему: без всех шагов задание застряло бы в `purging`, а частичный runner — полуготовое поведение.
- **D-3 (S1, S5).** Письма «удалено» ставит `lifecycle_advance`, но `recipient_limit_hmac` NOT NULL, а ключ HMAC есть только у приложения. → Expand CHECK: NULL разрешён только для `project.deleted`/`organization.deleted`; бюджет адреса на эти письма не действует. Почему: модель требует, чтобы письма ставила функция; альтернативы (I `notification_outbox` у runner, постановка из `cp_api` с U `deletion_job`) — новые гранты против модели.
- **D-4 (S1, S9).** Бюджет 20 ГБ (B2-16). → Отказ `createExport` 503 `temporarily_unavailable` + `Retry-After` 3600 при сумме `size_bytes` живых объектов > 20 ГБ. Почему: принять риск нельзя — 20 заданий/сутки × 1 ГиБ × 7 сут даёт до 140 ГиБ на одну организацию; код 503 в контракте уже есть, нового кода нет.
- **D-5 (S1).** `too_large` — expand CHECK и enum OpenAPI в одном срезе с меткой релиза. Почему: клиент не должен повторять заведомо большой экспорт.
- **D-6 (S2, S20).** У `cp_janitor` нет S(`size_bytes`) и U(`object_key`), а чтение `enc_identity` в предикате запрещено всем. → Добавить оба гранта (модель + policy); «объект без ключа» = `state IN ('expired','failed') AND object_key IS NOT NULL`. Почему: без них janitor не отметит удалённый объект и не посчитает `exports_stored_bytes` по строкам. Запасной путь, если владелец откажет: метрика по LIST бакета, повторные DELETE до удаления строки.
- **D-7 (S17).** Какие партиции trial-retention удалять. → Ниже полов `raw_floor_date`/`agg_floor_date`, которые поднял 3-01. Почему: один источник правды, runner не читает состояние оплаты (S `project` у него есть, `subscription` — нет).
- **D-8 (S7).** `journal_purge` — через новые DEFINER-функции с той же границей `cleanup_bound`, пересчёт `key_usage` — существующим круговым sweep sampler. Почему: граница очистки одна (ADR-0001 §9); `journal_maint` в `key_usage` не пишет.
- **D-9 (S11).** Слоты и очередь экспорта — в БД (`pg_try_advisory_lock`, выбор SQL-ом). Почему: работает при нескольких экземплярах API, литерал уже в `FUNCTION_SQL`.
- **D-10 (S8).** `age` STREAM, докачка — чтение и расшифровка только нужных чанков 64 КиБ. Почему: ключ не покидает API, presigned невозможны (ADR-0007 п. 9).
- **D-11 (S21).** Сирота > 7 сут после reconcile (ADR-0007 п. 4, тест «3-02, 4-06»). → Передать 4-07: сирот порождает только reconcile, функции вставки для runner в модели нет. Мутация по записи `project` любого происхождения покрыта S17/S18.
- **D-12 (S13, S14).** Чтение копии перед fence — GET/LIST через расширенный `LifecycleCopy`. Почему: проверку «есть `scheduled`, нет более позднего `cancelled`» функция сделать не может (модель).
- **D-13 (S8).** Ключ объекта `exports/{org}/{project}/{export_id}.age`. Почему: `exports_purge` удаляет по префиксу сущности (ADR-0007 п. 9).
- **D-14 (S10).** CSV строится теми же функциями `crates/query`, что отвечают отчётам, без HTTP. Почему: одна реализация чисел; `export_matches_reports_golden` сверяет с ответами API.
- **D-15 (S12).** Счётчик скачиваний — на процесс API (как в карточке). Почему: ограничение нагрузки процесса; общий счётчик не нужен.

## Оценка объёма и критический путь

Тикет **≈ 14–16 тыс. строк**, 21 срез (6 из них — пакеты владельца, S2–S7). Критический путь: **S1 → S3\* → S4\* → S14 → S18 → S21** (рядом S19). Не зависят от владельца и идут сразу после S1: S8, S9, S10, S16, S17. Режим «3 параллельно»: (S8, S9, S16) → (S10, S17, + подготовка S2–S7 на ревью владельца) → после S2/S3/S4: (S11, S12, S13) → (S14, S15, S20) → (S18, S19) → S21. Если отложены S3/S4, стоит вся группа runner; экспорт, ClickHouse-примитивы, CSV и S7 продолжаются.

## Матрица покрытия

### «Готово, когда»

| Пункт | Срез |
| --- | --- |
| асинхронный экспорт, права при старте и выдаче | S9 (старт), S11 (задание), S12 (выдача) |
| lifecycle по ADR-0007: fence, дренирование, финальная проверка | S4, S14 (fence, ack), S16 (зомби), S18 (проверка), S21 |
| `deletion_during_ingest_then_replay_returns_nothing` | S21 |
| тесты требований, 0-31 и ADR «Проверка» 4-06; имена в отчёте | все; перечень — S21 |
| `verify.py`: CSV-fixtures и эталонные CSV | S1, S10 |

### «Требования»

| Требование | Срез |
| --- | --- |
| Права `cp_deletion_runner`, EXECUTE runner, тест грантов 1-03; `cp_api` U `expires_at`, `cp_janitor` U `finished_at` (A-1) | S3, S2 |
| Тела функций переходов (A-2), аудит/письма в функциях, runner читает `maintenance_pause` | S4, S5, S6, S14, S20 (`runner_and_janitor_idle…`) |
| Письмо «удалено» по списку, зафиксированному на fence | S4, S5, S20 (`target_name`), S21 |
| Runner в worker: fence, `fence_ack`, зомби 60 с, `journal_purge`, `key_usage`, verification, письма | S14, S16, S7, S18, S21 |
| ClickHouse: окна, пачки `maint`, `is_done`/`count()=0`, `mapFilter`, карантин, `users.xml`, функциональные тесты 26.8, trial-retention | S16, S17, S18 |
| Экспорт: строка до PUT, `age`, бакет без версий, 410, 500/обрыв, crypto-shred, `export_open`, foreign org, 30 сут, `timeout`, CSV, CSV-fixtures | S1, S2, S8, S11, S12, S19, S20 |
| Удаление ключа свойства: шаг 1-06 (есть), объекты ≤ 48 ч, пауза, hold, 410 скачивания | S20, S19, S12 |
| Timezone экспорта из allow-list, алиас; закрытый `error_code` | S9, S1 |
| `control_plane_purge` (п. 12), ключи revoked без имён, задания ключей → `cancelled` на fence, `diag_purge` | S19, S4, S17 |
| Лимит экспортов + `export_limit_vectors` | S9 |
| Потолок нагрузки: лимитер, 2 на сервис, справедливая очередь, 13 мес, полы, 1 ГиБ, `too_large`, 20 ГБ, метрики | S1, S9, S11, S20 |
| Состав архива + `export_matches_reports_golden` | S1, S10 |
| `authz::admit` на маршрутах экспорта, `export_routes_admit_matrix` | S9, S12 |
| Состояния экспорта: перепроверка до PUT и `ready`, `ready → expired` | S11, S20 |
| Ключ хешем в мутациях; `sdk_version_seen` в purge | S16, S19 |
| Копия реестра: писатель, чтение перед fence, тесты | S13, S14 |
| Break-glass и `lifecycle cancel` | S6, S15 |
| Немедленная отмена подписки на fence | S4, S6, S15 |
| Автоудаление как обычное удаление | S21 |
| `Content-Length` = `plaintext_size` = `size_bytes` | S12 |
| Докачка Range, 2 потока, поправка OpenAPI | S1, S12 |
| Агрегаты до первого боевого использования (стенды пересобираются) | S21 (в отчёте: стендов вне тестов нет) |
| 3-10 S10d: `rebuilt_day_pageview_visitor_days_matches_raw` | S17 |
| Передано из 2-29: `timezone` как `Option`, 410 | S19 |

### Тесты ADR-0007 «Проверка» с меткой 4-06

| Пункт | Тест | Срез |
| --- | --- | --- |
| удаление во время приёма; отмена сохраняет | `deletion_during_ingest_then_replay_returns_nothing`, `cancel_in_window_restores_keys_without_snippet_change` | S21 |
| пакет в полёте до fence | `fence_ack_waits_for_in_flight_batch` | S14 |
| сборка дня до fence | `mutation_waits_for_day_build_lock` | S17 |
| replay после очистки | `deletion_during_ingest_then_replay_returns_nothing` | S21 |
| сирота > 7 сут | — (D-11, 4-07) | — |
| `journal_purge` ≤ `ledger_position` | `journal_purge_respects_ledger_position` | S7 |
| удаление ключа: `mapContains` = 0, `agg_dim_daily` | `property_key_purge_leaves_no_values` | S18 |
| пропуск окна | `missed_window_backup_kill_mutation_day_retry` | S17 |
| отмена в окне | `cancel_in_window_restores_keys_without_snippet_change` | S21 |
| письма с датами; копия каждого события | `deletion_letters_have_dates_and_copy_has_every_event` | S21 |
| PUT прошёл, COMMIT нет | `runner_applies_cancel_from_copy_put_without_commit` | S14 |
| INSERT прежнего лидера после ack | `maint_waits_zombie_insert_and_kills_old_worker_query`, `zombie_insert_after_ack_returns_job_to_purging` | S16, S18 |
| одновременные отмена и fence | `cancel_and_fence_serialize_on_job_row` | S4 |

### Строки 4-06 сквозной 0-31 (колонка «Тест»)

| Тест | Срез |
| --- | --- |
| `runner_applies_cancel_from_copy_put_without_commit`, `fence_requires_scheduled_in_copy` | S14 |
| `operator_cancel_writes_copy_event_and_audit_once` | S15 (DB — S6) |
| `break_glass_fence_queues_subscription_cancel` | S6, S15 |
| `fence_org_queues_subscription_cancel_once` | S4 |
| `advance_forward_only_deleted_mail_to_fixed_recipients` | S5 |
| `exports_purge_shreds_keys_before_objects`, `control_plane_purge_clears_adr0007_p12_list` | S19 |
| `runner_and_janitor_idle_under_maintenance_pause`, `janitor_expires_ready_and_times_out_stuck_exports` | S20 |
| `registry_copy_outbox_writes_registry_and_lifecycle_objects` | S13 |
| `export_job_sets_expires_at_on_ready`, `export_key_never_in_dto_or_logs` | S11 |
| `maint_waits_zombie_insert_and_kills_old_worker_query`, `maint_verifying_full_list` | S16, S18 |
| `export_open_rejects_foreign_org_path`, `download_export_range_resume_and_concurrency` | S12 |
| `autodelete_job_runs_as_ordinary_deletion` | S21 |
