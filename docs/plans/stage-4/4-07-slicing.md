# Предложение нарезки 4-07

Дата: **2026-12-16**. База — `main` `eb37f8a3a`. Ветка тикета — `t/4-07` (срезы `t/4-07-sN`).

Статус документа: **черновик исполнителя**. Карточек не создаёт, статусы не меняет. Решения D-… — рекомендации; принимает координатор (пет-режим), кроме пунктов разделов «Требует владельца» и «Вне кода».

**Условие входа.** 4-07 зависит от 4-04 (done), 4-06 (в работе) и 4-14 (S0–S7 влиты, стенд `--journal full`, `run_on_stand`, `operator-env`). От 4-06 нужны: копия реестра `registry/`, `lifecycle/` и её чтение GET/LIST (4-06 S13, D-12), тела `lifecycle_fence`/`lifecycle_advance` (4-06 S4/S5), состояние `export` (4-06 S1/S2). Срезы 4-07, которые на них опираются (S6, S11, S22), ждут их; остальные идут сразу.

Нормативный источник — [карточка 4-07](../../backlog/stage-4.md#4-07-retention-backup-restore) («Готово, когда», «Требования», передачи 2-01, 2-03, 2-20, 2-25, 2-28, 2-30, 2-31, 3-03, 3-07, 3-10, таблица векторов R2–R7/0-37). Контракты:
- ADR-0008 пп. 4–7, 10, 13–15, «Проверка»;
- ADR-0006 §10 (12 шагов `ch restore`) и «Дополнение 3-10 S10c»;
- ADR-0007 п. 11 и «Проверка» с меткой 4-07;
- ADR-0001 §4а, §9, §12;
- ADR-0003 п. 5, ADR-0005;
- data-model: строки `cp_failover`, `cp_restore`, `failover`, пользователи ClickHouse `backup`/`metrilark`/`maint`/`query_ro`; строки 4-07 сквозной 0-31;
- `docs/operations/README.md`: SLO и runbooks с владельцем 4-07, строки 340–343 и 355.

Обязательные решения:
- консилиум «Consilium before 4-06 S11» (`decisions.md:323`): учение 4-07 проверяет `export_keys_shred(dry_run) = 0`; копии PostgreSQL живут ≤ 35 сут (жёстко), ≤ 25 сут расчётно;
- D-2 4-12 / Q-21: первый срез — тест `clickhouse_backup_2_8_3_on_26_8`;
- 4-14 D-8: учения — на `--journal full`.

## Что уже есть и не переписывается

Проверено по `main` `eb37f8a3a`.

- **Роли PG.** `cp_failover` и `cp_restore` — `NOLOGIN` без грантов: `migrations/postgres/202611130001_cp_schema.up.sql:35,38`; в `scripts/ci/cp_policy.json:14-18` обе в `future_roles`; `cp_behavior.py:1305, 2028-2044, 2552-2564` утверждает NOLOGIN и отсутствие EXECUTE.
- **Маппинг путей.** В `scripts/ci/cp_auth_queries.py` `check()` (`:228-253`) ни один путь не ведёт на `cp_failover`/`cp_restore`, а `:259` отклоняет роль не из `login_roles`.
- **Заглушки 1-03** (`0A000`, `202611130002_cp_functions.up.sql`): `lifecycle_reconcile_apply` :160, `deletion_registry_restore` :174, `restore_notify` :188, `account_delete_reapply` :216, `export_keys_shred` :244, `salt_restore_check` :258. Проверки `session_user` у них уже есть (`cp_failover`; у `salt_restore_check` ещё и `cp_restore`).
- **Готовые тела без EXECUTE** (EXECUTE ни у кого, кроме `cp_owner`):
  - `ledger_restore_gap`, 7 аргументов: `202612080108:7`, gate `cp_restore` :53;
  - `ledger_archive_load(text,bytea,jsonb)`: `202612080112:7`;
  - `ledger_set_epoch`, 13 аргументов: `202612080107:39`, gate `cp_failover` :66.
- **CHECK.** `maintenance_pause.job` уже содержит `billing_write`, `billing_timers`, `reports` (`202612100001_billing_schema.up.sql:11-13`). В `operator_event.action` уже есть `restore.run`, `failover.run`, `registry.reconcile`, `auth.revoke_all`, `auth.expire_tokens`, `ledger.set_epoch` (`202612080402…up.sql:6`); **нет** `maintenance.pause`/`maintenance.resume`.
- **Журнал.**
  - `register_candidate` :9, `reserve_generation` :63, `publish_generation` :264 (`202611160002`) и `bootstrap_dataset` (`202611170002:301-303`) — EXECUTE ни у кого.
  - Роль `failover` — NOLOGIN без грантов (`journal_policy.json:305-307`).
  - `processing_leader_try` пускает только `session_user = 'worker_reader'` (`202611240002:104-109`).
- **CLI** — `crates/cli/src/main.rs`.
  - `restore …`, `failover`, `auth` кроме `revoke`, `deletion`, `lifecycle`, `ch restore`, `registry reconcile` отвечают `command_not_implemented` (:122-127; тесты `crates/cli/tests/command_boundary.rs:30-44`, `auth_boundary.rs:15-16`).
  - `maintenance` нет.
  - Сверка 4-04 — `api billing-reconcile --since` (`crates/api/src/billing/reconcile.rs:51`), коды 0/75.
- **Rust-ядро restore — библиотеки без вызывающих:**
  - `restore_position` в двух копиях: `crates/metering/src/restore_position.rs:74`, `crates/processing/src/restore_position/mod.rs:74`;
  - `clear_mirror_history`/`apply_restored_mirror` — moved by S12 into `crates/ops/src/restore/journal/mirror.rs` (pub(crate), takes only `LedgerRebased`);
  - `SeedProducer` (`hold_old_source` :111, `final_staged` :225, `apply_verified` :316); `SeedSink` — только тестовый `MemorySeedSink`.
- **Стенд 4-14:**
  - журнал — primary + синхронная реплика (`deploy/local-staging.journal-full.yml:33-64`);
  - control-pg — один узел, без архива WAL (`deploy/local-staging.yml:61-82`);
  - ClickHouse 26.8, Garage v2.5.0 (бакеты `exports`, `backups`, `evidence`; `scripts/dev/garage-init.sh:19,48-53`);
  - `run_on_stand` (`scripts/ci/steps.sh:487-519`), `operator-env` (`scripts/dev/stand_operator.py`).
- **CI.** Шаг `adr0008` (`scripts/ci/steps.sh:781-785`, лаборатория `scripts/ci/pgbackrest/`) проверяет исключение UNLOGGED, archive-push в оба репозитория и сброс очереди; restore не делает. Шага `restore-drill` нет.
- **Чего нет вовсе:** `scripts/backup/`, конфигурации pgBackRest вне CI, `part_log`, `staging_raw_floor`, писателя `ledger/`, `docs/operations/runbooks/`, `docs/reviews/4-07-restore-drill.md`.

## Принципы нарезки

S1…S24 — локальные обозначения. Срез — 400–900 изменённых строк, вливается в `main` с зелёным узким CI своей зоны. Полный CI — в S24 и на gate.

1. **Риск первым.** S1 — тест `clickhouse_backup_2_8_3_on_26_8` на стенде. Если он не проходит, группа ClickHouse останавливается и собирается консилиум по ADR-0008 п. 6 (карточка запрещает обход). Остальные группы при этом идут.
2. **Всё, что требует владельца, — отдельными срезами (S3–S6)**, каждый — один пакет ревью: роль и гранты, или тела функций с inventory, policy и строками `FUNCTION_SQL`, или journal-policy. Rust в них минимален.
3. **Нет полуготового поведения.** `restore run` собирается из библиотек и открывает шаги в CLI только в S22/S23. До этого подкоманды продолжают отвечать `command_not_implemented`, а `command_boundary.rs` правится по мере открытия.
4. **Роль SQL — из пути** (`cp_auth_queries.py` `check()`), D-1:
   - `crates/ops/src/restore/cp_failover/` → `cp_failover`;
   - `crates/ops/src/restore/cp_restore/` → `cp_restore`;
   - journal-SQL роли `failover` — модуль `crates/ops/src/restore/journal/` в `JOURNAL_MODULES` `cp_source_checks.py`;
   - ClickHouse под `metrilark` — `crates/ops/src/restore/clickhouse/`.

   Вызовы `SELECT public.<f>(…)` — только литералами `FUNCTION_SQL`.
5. **Миграции** — с `.down.sql`, `SET LOCAL ROLE cp_owner`, REVOKE PUBLIC, колоночные гранты буква в букву с моделью. Новые тела: DEFINER, `search_path = pg_catalog, public, pg_temp`, проверка `session_user` сохраняется (A-2), запись в `cp_ready_inventory.json`.
6. **Журнал**: только новые миграции. DDL и готовые тела 2-01 не меняются, applied-миграции не правятся.
7. **Секреты** — только стенд (`deploy/secrets/staging-local.enc.env`, `deploy/local-staging/secrets.keys`, `scripts/dev/stand_secrets.py`). Пароли restore-ролей и ClickHouse `metrilark` читает только `operator-env`. Production — владелец.
8. **Векторы R2–R7/0-37** — по имени из таблицы карточки. Имя теста — критерий приёмки; переименование запрещено.

## Срезы и порядок

```
риск/ClickHouse: S1 → S8 ; S20 (независим) ; S1+S8+S12+S18+S20 → S21
схема и роли:    S2 ; S2 → S3* ; S4* ; S3* → S5* ; S3*+4-06(S4,S13) → S6*
копии PG:        S3*+S4* → S7 ; S7 → S9
CLI оператора:   S2+S3* → S10 ; S5*+S6*+S7 → S11
ядро restore:    S3*+S4* → S12 ; S4* → S13 → S14 ; S13 → S15 ; S3*+S7+S9 → S16 ; S15+S16 → S17
worker:          S12 → S18 ; S4* → S19
сборка restore:  S5*+S10+S11+S7 → S22 ; S14+S17+S21+S22 → S23
закрытие:        S1…S23 → S24
* — требует владельца
```

### S1 — `clickhouse-backup` 2.8.3 на ClickHouse 26.8 (первый срез, D-2 4-12)

- **Файлы:**
  - `deploy/local-staging/clickhouse-backup/` — образ: `clickhouse-backup` 2.8.3 по digest, `age` 1.3.2, `tar`; сервис профиля `backup` в `deploy/local-staging.yml` монтирует том `clickhouse-data` на запись (`:ro` невозможен: clickhouse-backup делает hardlink из `shadow/` в `backup/`), разовый контейнер с read-only rootfs, uid 101, `cap_drop ALL` (консилиум 2026-12-16);
  - `scripts/backup/ch_backup.sh` — минимальная обёртка `create` (без `--rbac --configs`, консилиум 2026-12-16) → `tar | age -r` → PUT в Garage `backups/ch/` → `delete local`;
  - `scripts/backup/ch_restore_load.sh` — загрузка под `metrilark`;
  - `scripts/ci/stand_backup_checks.py` — проверка `clickhouse_backup_2_8_3_on_26_8`, вызов через `run_on_stand`;
  - отчётная строка в `docs/reviews/4-07-restore-drill.md` (файл создаётся здесь, шапка);
  - `scripts/ci/versions.sh` (digest).
- **Тесты:** `clickhouse_backup_2_8_3_on_26_8`.
  - Копию снимает настоящий `backup`, загружает `metrilark`.
  - FREEZE всех таблиц `metrilark.*`, `tar | age`, `delete local`; restore = миграции до версии копии N → сверка отпечатка схемы → `restore --data` → миграции до head (консилиум 2026-12-16, `decisions.md`).
  - После restore `count()` и `sum(cityHash64(*))` по каждой таблице совпадают.
- **Объём:** ~450–600.
- **Зависит от:** —.
- **Параллельно:** S2, S4, S20.
- **Если красный:** стоп группы S8/S21, консилиум ADR-0008 п. 6. Права `backup` (`users.xml:241-252`) могут не позволить `--rbac` — **K-3**.

### S2 — expand-схема и тексты контракта

- **Файлы:**
  - миграция `…_restore_expand.{up,down}.sql`: CHECK `operator_event.action` += `maintenance.pause`, `maintenance.resume`;
  - `schema_manifest.json`;
  - `docs/contracts/api.openapi.yaml` — только описание `raw_not_retained` для staging: «`max(raw_floor_date, пол staging)`»; пересборка `frontend/src/lib/api/schema.gen.ts`;
  - `docs/architecture/data-model.md` (`operator_event`);
  - **решение 2-25**: класс `Retry-After` 503 reconcile — запись в ADR-0002 §10 (D-7).
- **Тесты:** `operator_event_check_accepts_maintenance_actions`; up→down→up; `verify.py --require-schema`.
- **CI:** `postgres-schema`, `openapi`, `fixtures`, `frontend`, `compat`, `release-label`.
- **Объём:** ~250–400.
- **Зависит от:** —.
- **Параллельно:** S1, S4, S20.

### Группа «требует владельца»

### S3* — роли `cp_failover` и `cp_restore`: LOGIN, гранты, маппинг путей, `pg_hba`

- **Файлы:**
  - миграция `…_restore_roles.{up,down}.sql`:
    - `ALTER ROLE … LOGIN` обеих ролей;
    - гранты строго по строкам модели (`data-model.md:593,595`), включая `provider_outbox` `S(− provider_ref) U(state)` для `cp_failover` (решение 2026-12-10);
    - EXECUTE `cp_failover`: `ledger_set_epoch`, `deletion_registry_restore`, `lifecycle_reconcile_apply`, `salt_restore_check`, `export_keys_shred`, `account_delete_reapply`, `restore_notify` (пока заглушки);
    - EXECUTE `cp_restore`: `ledger_restore_gap`, `ledger_archive_load`, `salt_restore_check`.
  - `cp_policy.json` (`future_roles` → `login_roles`, `grants`, `execute`), `cp_model_parity.py`, `cp_behavior.py` (утверждения NOLOGIN → новые);
  - **`cp_auth_queries.py` `check()`: два новых маппинга путей** (D-1);
  - `FUNCTION_SQL` += литералы вызовов (10 строк);
  - `config/default.toml` (`[databases.failover]`, `[databases.restore]`, только для CLI), `crates/core/src/config.rs`;
  - стенд: правило `pg_hba` только с адреса «хоста оператора» и вторая compose-сеть `app-node` для отрицательного теста (D-2, **K-5**).
- **Тесты:**
  - `restore_roles_grants_match_model` — тест грантов 1-03 расширен на обе роли (правило 6 стадийного gate);
  - `cp_failover_path_maps_to_role` — самотест `cp_auth_queries.py`;
  - `restore_roles_refused_from_app_node` — на стенде: из сети `app-node` подключение отклонено, с адреса оператора — принято;
  - `ledger_restore_gap_has_only_7_arg_signature` — отрицательный, остаётся зелёным.
- **CI:** `postgres-schema`, `integration`, `compat`, `test`; `restore-drill` (только проверка HBA).
- **Объём:** ~700–900.
- **Зависит от:** S2.
- **Параллельно:** S4.

### S4* — journal: роль `failover`, allocator EXECUTE, замок failover, закрытие установщика

- **Файлы:**
  - `migrations/journal/…_failover_login.{up,down}.sql`:
    - `failover` LOGIN;
    - SELECT `meta`/`lineage`/`event (txid, seq, accepted_at)`; UPDATE pause-полей `meta`; SELECT/UPDATE `journal_cursor`, `ledger_position`; history S I D (ADR-0001 §12);
    - EXECUTE `quota_usage_hourly`, `register_candidate`, `reserve_generation`, `publish_generation`.
  - Новая функция `journal.processing_leader_try_failover()` — тот же ключ `(10601, 1)`, gate `session_user = 'failover'` (D-3, **K-11**).
  - **До выдачи EXECUTE `reserve_generation` — закрыть установщик** `install_generation_bounds` (S-8, **K-12**): владелец становится NOLOGIN `journal_owner` с правом на sequence (D-4); `journal_maint` теряет неявное право.
  - `journal_policy.json` (`failover` в login, `functions`, `catalog_function_execute`), `journal_acl.py`, `cp_source_checks.py` `JOURNAL_MODULES` += `crates/ops/src/restore/journal/`.
- **Тесты:**
  - `reserve_generation_refuses_tampered_installer` — под настоящим логином `journal_maint`: `ALTER FUNCTION … SET search_path`, `SECURITY INVOKER`, попытка `CREATE OR REPLACE` → отказ без записи;
  - `failover_journal_grants_match_policy`;
  - `failover_leader_lock_is_key_1_and_session_gated` — `worker_reader` и `failover` взаимно исключаются, чужая роль отклонена.
- **CI:** `journal-schema`, `integration`, `journal-live`.
- **Объём:** ~600–800.
- **Зависит от:** —.
- **Параллельно:** S1–S3.

### S5* — тела `salt_restore_check`, `export_keys_shred`, `account_delete_reapply`, `restore_notify`

- **Файлы:** миграция `…_restore_bodies_a.{up,down}.sql` с готовыми телами (ACL и `session_user` из заглушек сохраняются), `cp_ready_inventory.json`.
  - `salt_restore_check(opened_at)`: `relpersistence = 'u'`, таблица пуста, в `pg_stats` нет `salt`, `attstattarget = 0` по списку модели (тот же, что в тесте CI), при `opened_at` — `min(created_at) ≥ opened_at` без SELECT роли на таблицу.
  - `export_keys_shred(dry_run)` по ADR-0008 п. 14 шаг 5a: истёкшие; сущности реестра (подтверждённые и применённые); `property_key` в `breakdowns`/фильтре; `deleting.fenced+`. Hold и `deleting.scheduled` — не трогать.
  - `account_delete_reapply(user_id)` — транзакция удаления аккаунта ADR-0003 п. 16.
  - `restore_notify(restored_at)` — одно письмо на пользователя, повтор без дубля.
- **Тесты:**
  - `verify_fails_on_salt_older_than_step_3a` (DB-часть);
  - `salt_restore_check_detects_pg_stats_and_attstattarget`;
  - `export_keys_shred_before_open_and_dry_run_zero` (DB-часть);
  - `export_keys_shred_spares_hold_and_scheduled`;
  - `account_delete_reapply_idempotent`;
  - `restore_notify_one_mail_per_user_no_duplicates_on_retry`;
  - чужие роли без EXECUTE.
- **CI:** `postgres-schema`, `integration`, `compat`, `privacy-canary`.
- **Объём:** ~750–900.
- **Зависит от:** S3.
- **Параллельно:** S6.

### S6* — тела `deletion_registry_restore`, `lifecycle_reconcile_apply`; сирота > 7 сут (передача 4-06 D-11)

- **Файлы:** миграция `…_restore_bodies_b.{up,down}.sql`.
  - `deletion_registry_restore(record …)`: вставка с исходным `registry_seq`, повтор — no-op; `registry_seq` в control plane ≥ максимума копии.
  - `lifecycle_reconcile_apply(…)`: событие выбирается по `lifecycle_seq`, не по времени. Утерянная запись без физической очистки → `deleting.scheduled`, `purge_after + 72 ч`, письмо owner. Новый номер выше `journal_cursor.registry_seq`.
  - **D-11 4-06:** новая DEFINER-функция `registry_orphan_insert(project_id)` для сироты > 7 сут после reconcile (в модели её нет — владелец; D-9).
  - `cp_ready_inventory.json`, data-model.
- **Тесты (живой PG):**
  - `reconcile_cycle_picks_event_by_lifecycle_seq`;
  - `restore_lost_registry_record_returns_to_scheduled_plus_72h`;
  - `registry_seq_above_copy_max`;
  - `orphan_after_reconcile_becomes_registry_record_after_7_days`.
- **CI:** `postgres-schema`, `integration`, `compat`.
- **Объём:** ~700–900.
- **Зависит от:** S3; 4-06 S4 (fence), 4-06 S13 (формат копии).
- **Параллельно:** S5.

### Группа «копии»

### S7 — pgBackRest на стенде, обёртки PG, манифесты `.start`/`.done`

- **Файлы:**
  - стенд: control-pg на образе с pgBackRest 2.60.0 (по образцу `scripts/ci/pgbackrest/Dockerfile`), `archive_mode=on`, `archive_command = pgbackrest archive-push`;
  - TLS-прокси к Garage (pgBackRest говорит с S3 только по TLS); `repo1` = `backups/pg/`, `repo2` = отдельный бакет `backups-repo2` на том же Garage (D-5);
  - `config/pgbackrest/pgbackrest.conf.tmpl`: `archive-async`, `archive-copy`, `archive_timeout=60s`, `compress-type=zst`, `archive-push-queue-max=8GiB`, `repo1-retention-full-type=time`, `repo1-retention-full=14`, `repo1-retention-history=14`, `repo2-retention-full=14`, `aes-256-cbc` обоих репозиториев; `backup-standby=y` — prod, на стенде primary (D-6, **K-23**); `io-timeout` — значение выбирается здесь, проверка — 6-01;
  - `scripts/backup/pg_backup.sh` (full/diff), `scripts/backup/pg_dump.sh` (всегда `--no-unlogged-table-data`);
  - **манифесты:** `metrilark backup manifest start|done --store pg|ch|ledger` (`crates/ops/src/backup/manifest.rs`, D-8). Поля ADR-0008 п. 10: курсоры читаются под `cp_restore` (S `ledger_cursor`) и `failover` (journal SELECT meta/cursor); объекты с sha256 шифротекста; `salt_excluded: true`. Запись — в `evidence` `manifests/{store}/{id}.*.json`;
  - **разрыв PITR в `repo1`** (итог 1-12): метрика `pgbackrest_repo_archive_gap{repo}` в textfile (`pgbackrest info --output=json`); расширение `adr0008_pgbackrest.py` — после сброса очереди метрика ≠ 0 и runbook-шаг `backup --repo=1 --type=full` её обнуляет. Правило алерта — 4-08.
- **Тесты:**
  - `pg_backup_full_diff_and_archive_to_both_repos`;
  - `pg_dump_wrapper_passes_no_unlogged_table_data`;
  - `backup_manifest_start_done_fields_and_sha256`;
  - `manifest_done_missing_means_backup_unusable`;
  - `pgbackrest_retention_by_time_14` — из `pgbackrest info` самая старая full ≤ 22 сут; срок ≤ 35 сут по всем версиям — NOT_TESTED → 6-01, на Garage версий нет;
  - `pitr_gap_repo1_metric_after_queue_drop`;
  - `journal_not_in_backup_targets` — обёртки не адресуют `journal-pg`.
- **CI:** `adr0008`, `integration`, `test`; `restore-drill` (только сборка стенда с архивом).
- **Объём:** ~800–900.
- **Зависит от:** S3, S4 (чтение курсоров).
- **Параллельно:** S8 (после S1), S9.

### S8 — копии ClickHouse: ротация, `shadow/`, метрика, манифест

- **Файлы:** `scripts/backup/ch_backup.sh` (из S1 до production-формы):
  - в начале прогона удаляет остатки `shadow/` прошлого;
  - публикует `clickhouse_backup_shadow_bytes` в textfile-коллектор (каталог на стенде; `node_exporter` — 4-08);
  - ротация 7 ежедневных + 2 недельные (воскресные);
  - `.start`/`.done` через `metrilark backup manifest`: `freeze_at`, последняя строка `ingest_checkpoint`, `mapping_v`, `metrics_v`.
- **Тесты:**
  - `backup_wrapper_cleans_stale_shadow_and_exports_metric`: остаток удалён до FREEZE; метрика = байты `shadow/` и падает до 0 после `delete local`;
  - `ch_backup_rotation_7_daily_2_weekly` (подставные даты);
  - `ch_manifest_has_ingest_checkpoint`.
- **CI:** `restore-drill` (часть), `test`.
- **Объём:** ~500–700.
- **Зависит от:** S1, S7 (манифест).
- **Параллельно:** S9, S10.

### S9 — архив `ledger/`: писатель и продление lock

- **Файлы:**
  - `crates/metering/src/archive/{mod,writer,lock}.rs`: задача под `ledger_writer`, ежедневный объект запечатанных часов и корректировок (только UUID и счётчики) в `evidence` `ledger/`, `.done` с sha256 первой версии;
  - ежемесячное продление lock объектов с остатком < 60 сут; метрика `ledger_archive_min_lock_seconds` (на Garage — подставное значение);
  - регистрация задачи в worker; `crates/core/src/config/ledger_archive.rs`.
- **Тесты:**
  - `ledger_archive_daily_object_matches_sealed_hours` (Garage);
  - `ledger_archive_lock_extension_job_publishes_metric`;
  - продление на настоящем Object Lock — NOT_TESTED → 6-01.
- **CI:** `integration`, `test`, `log-canary`.
- **Объём:** ~600–800.
- **Зависит от:** S7 (манифест).
- **Параллельно:** S8, S10.

### Группа «CLI оператора»

### S10 — `maintenance pause|resume`, `auth revoke-all`, `auth expire-tokens`

- **Файлы:** `crates/cli/src/main.rs` (новые ветки), `crates/ops/src/restore/cp_failover/{maintenance,auth}.rs`.
  - `maintenance pause|resume all|deletion_runner` — S I U D `maintenance_pause`, `operator_event`.
  - `auth revoke-all`: все сессии.
  - `auth expire-tokens`: все виды токенов, NULL `new_email`/`new_email_canonical`; адреса закрытых > 30 сут приглашений. Повтор и аудит.
  - `crates/cli/tests/command_boundary.rs`, `auth_boundary.rs` — новые команды больше не `command_not_implemented`.
- **Тесты:**
  - `maintenance_pause_command_audited_under_cp_failover` — от `cp_operator_cli` отказ;
  - `auth_revoke_all_and_expire_tokens_on_any_restore`;
  - `auth_commands_idempotent_and_audited`.
- **CI:** `integration`, `test`, `log-canary`.
- **Объём:** ~600–800.
- **Зависит от:** S2, S3.
- **Параллельно:** S8, S9.

### S11 — `registry reconcile` шаги 1–6, `--confirm`, `registry_void/`, hold

- **Файлы:** `crates/ops/src/restore/cp_failover/reconcile/{mod,read,confirm,void,hold}.rs`.
  - Чтение `registry/`, `lifecycle/` через `LifecycleCopy` 4-06 (D-12), **первая версия** (`ListObjectVersions`). На Garage версий нет — путь «одна версия» плюс unit-тест выбора первой версии; настоящий — 6-01.
  - Правила `--confirm`: PITR — подтверждается весь список; promote — `scheduled` в `lifecycle/` ≥ 7 сут по `LastModified`.
  - Hold заново из копии при каждом reconcile; `--confirm` → `deletion_registry_restore`.
  - `registry_void/`: подпись офлайн-ключом, открытый ключ — константа в коде (тестовый ключ в тестах; prod-ключ — владелец).
  - Отложенный reconcile в конце вызывает `export_keys_shred()`.
- **Тесты:**
  - `reconcile_applies_copy_and_rebuilds_hold`, `reconcile_confirm_and_registry_void`, `deferred_reconcile_calls_export_keys_shred`;
  - ADR-0007 «Проверка» 4-07: restore control plane из копии до fence → ключи отозваны, чтение закрыто, `registry_seq` выше максимума копии; failover с потерей записи fence → worker стоит на регрессе `registry_seq`, reconcile восстанавливает.
- **CI:** `integration`, `test`, `log-canary`.
- **Объём:** ~800–900.
- **Зависит от:** S5, S6, S7; 4-06 S13.

### Группа «ядро restore» (векторы R2–R7, 0-37)

### S12 — общий rebase: один `restore_position`, единый entrypoint

- **Файлы:** новый модуль `crates/ops/src/restore/core/rebase.rs`.
  - Дубль `metering::restore_position` и `processing::restore_position` сводится к одной реализации с общими векторами (передача 3-03 п. 5). Оба крейта реэкспортируют её.
  - Один entrypoint ancestry → rebase → `ledger_set_epoch` (3-03 п. 4).
  - `clear_mirror_history`/`apply_restored_mirror` вызываются только отсюда (3-03 п. 3).
- **Тесты:** `restore_rebase_seam_vectors`, `restore_checkpoint_rebase_vectors`, `restore_r2_identity_vectors`, `restore_r3_purge_bound_vectors`; `restore_floor_requires_processed_ancestry` нельзя обойти.
- **CI:** `test`, `integration`, `journal-live`.
- **Объём:** ~700–900.
- **Зависит от:** S3, S4.
- **Параллельно:** S13.

### S13 — host-запись slot_a, init-предпроверка, allocator core

- **Файлы:** `crates/ops/src/restore/core/{host_record,allocator}.rs`, `crates/ingestion/src/bin/journal_init.rs`.
  - Production host-запись slot_a вне PGDATA/backup/CP PITR: эксклюзивный lock, atomic replace, fsync файла и каталога.
  - Init отказывает при существующей записи.
  - Общий idempotent allocator/lineage/local-record recovery: register → reserve → CP readback → publish; повтор без reset.
- **Тесты:** `journal_init_host_record_vectors`, `shared_core_allocator_acl_vectors`.
- **CI:** `journal-live`, `integration`.
- **Объём:** ~800–900.
- **Зависит от:** S4.
- **Параллельно:** S12.

### S14 — локальный actor promote, rejoin, матрица restore

- **Файлы:** `crates/ops/src/restore/core/{promote_actor,rejoin,matrix}.rs`.
  - Фиксированный локальный actor вызывает allowlisted `pg_ctl promote` по двум фиксированным путям.
  - До promote: durable consume/fence/drain. После — receipt (timeline, forkLSN, systemID).
- **Тесты:** `promote_local_actor_fixture_vectors`, `shared_core_rejoin_vectors`, `restore_matrix_three_cases`.
- **CI:** `journal-live`, `integration`.
- **Объём:** ~800–900.
- **Зависит от:** S13.
- **Параллельно:** S15.

### S15 — засев: настоящий `SeedSink`, `on_event`, вызов из restore

- **Файлы:**
  - `crates/ingestion/src/budget_sampler/seed/sink_actor.rs`: one-shot local actor с отдельным UID, create-once, fsync;
  - приёмник `SeedProducer::on_event` (`CpWaitingTooLong`, `RollbackFailed` → `operator_event`);
  - `crates/ops/src/restore/core/seed.rs`: `hold_old_source` → `final_staged` → `apply_verified`;
  - подтверждение допущения «`operation_id` засева = `journal_meta.operation_id`»; путь отмены held-маркера после CLOSED.
- **Тесты:** `restore_seed_bottom_stale_vectors` (пять сценариев 2-18), `restore_seed_receiving_vectors`, `restore_seed_overlap_vectors`, `restore_full_seed_cap_vectors` (полный proof 724 275 461 Б → отказ до reserve).
- **CI:** `journal-live`, `integration`, `test`.
- **Объём:** ~800–900.
- **Зависит от:** S13.
- **Параллельно:** S14.

### S16 — шаг 9, часть 1: архив `ledger/`, `ledger_restore_gap` под настоящим логином

- **Файлы:** `crates/ops/src/restore/cp_restore/ledger/{archive_load,gap}.rs`.
  - Сверка sha256 с первой `.done.json`; `ledger_archive_load` посуточно, только если архив новее.
  - Итоги архива по организациям для `restore plan`.
  - `ledger_restore_gap` через `journal.quota_usage_hourly` под `failover`.
- **Тесты:** `restore_step9_archive_load_vectors` (Garage, подставной архив: новее → грузится; старше → нет; sha256 ≠ → стоп до записи; повтор идемпотентен), `ledger_restore_gap_actual_login_dispatch`, `restore_r7_ordinary_bound_and_int64_vectors`.
- **CI:** `integration`, `journal-live`.
- **Объём:** ~700–900.
- **Зависит от:** S3, S7, S9.
- **Параллельно:** S14, S15.

### S17 — шаг 9, часть 2, и почасовое доказательство `verify`

- **Файлы:** `crates/ops/src/restore/core/{adjudication,hourly_evidence}.rs`.
  - R7 parent adjudication; R6 ordinary lower bound и `seed_gap_actuals`.
  - R5 `HourlyEvidence` Covered|Unavailable и `WindowConsistency`.
- **Тесты:** `restore_r7_parent_adjudication_vectors`, `restore_r6_vectors`, `restore_verify_hourly_evidence_vectors`.
- **CI:** `integration`, `journal-live`, `test`.
- **Объём:** ~800–900.
- **Зависит от:** S15, S16.

### Группа «worker»

### S18 — режим `already_covered` и replay ниже highwater (передача 3-07 S9)

- **Файлы:**
  - `crates/processing/src/journal/{build,cycle,cas}.rs`: режим задаётся после restore курсора; сейчас всегда `Advancing` (`build.rs:128`; `AlreadyCovered` не выставляется, `cas.rs:46`, **K-10**);
  - отказ старта worker на нечистом ClickHouse (3-02) сохраняется.
- **Тесты:** `unclean_clickhouse_refuses_start_rollback_replay_no_loss`, `full_replay_from_start_matches_reference` (строки Г4, C2, C14 матрицы 3-07).
- **CI:** `integration`, `journal-live`, `e2e-golden`.
- **Объём:** ~500–700.
- **Зависит от:** S12.
- **Параллельно:** S19.

### S19 — адаптер standby, учитывающий узел; снятие `journal_maint_rounds_unavailable` и допуска `forward_only`

- **Файлы:**
  - `crates/worker/src/main.rs:115-133`;
  - `crates/core/src/config/journal.rs:56-70` — убрать `allows_journal_forward_only` для `staging-local`;
  - адаптер standby в `crates/ingestion`, смена actor при promote; `journal_maint_standby_db` в готовности;
  - `scripts/dev/stand_services.py:394-396`;
  - staging-smoke больше не ищет WARN `journal_maint_forward_only_temporary`;
  - процедура перехода `forward_only → enabled` на журнале старше 98 ч (передача 2-30).
- **Тесты:** `worker_rounds_enabled_with_node_aware_standby`, `standby_actor_switches_on_promote`, `forward_only_refused_in_all_deployed_envs`; решение по отказам фазы standby (2-31, Q2 владельца) — записывается.
- **CI:** `integration`, `journal-live`, `staging-smoke`.
- **Объём:** ~600–800.
- **Зависит от:** S4.
- **Параллельно:** S18.
- **Снимает блокер прод-готовности** «worker не стартует в production» (`decisions.md`, 4-14 S4).

### Группа «ClickHouse»

### S20 — пол staging raw по факту удаления (передача 3-10 S10c)

- **Файлы:**
  - `config/clickhouse/server.xml`: `part_log`, TTL ≥ 30 сут (**K-4**);
  - миграция ClickHouse `staging_raw_floor` (`floor_date`, `observed_at`, `unknown_since`);
  - `users.xml`: `query_ro` — колоночный SELECT `system.part_log` и SELECT `staging_raw_floor`; `maint` — тот же колоночный SELECT `system.part_log` и INSERT `staging_raw_floor`;
  - ежесуточный перенос пола под `maint` (`crates/processing/src/staging_floor.rs`);
  - шаблоны `*.ch.sql` со `_staging`-двойником (`crates/query`), `clickhouse_schema.py` (ACL).
- **Тесты:** `staging_floor_from_part_log_ttl_drop` (live 26.8), `staging_floor_kept_without_part_log_events`; e2e-golden без изменений (08#1, 23#2, 26#7, 29#1, 40#3).
- **CI:** `clickhouse-schema`, `ch-templates`, `integration`, `e2e-golden`.
- **Объём:** ~600–800.
- **Зависит от:** S2 (описание OpenAPI).
- **Параллельно:** S1.

### S21 — `metrilark ch restore` (12 шагов ADR-0006 §10)

- **Файлы:** `crates/ops/src/restore/clickhouse/{load,registry_pass,checkpoint,lost_tail,rebuild,floors,gaps}.rs`.
  - Загрузка под `metrilark` с хоста оператора; полный проход по реестру `count()`/`mapContains`.
  - Выбор checkpoint `written_at ≤ max − 10 мин`; lost-tail только по ADR-0001 §4а; replay (S18).
  - Пересборка дней за 48 ч; `OPTIMIZE`.
  - Шаг 13: обе даты пола (`cp_restore`) и строка `staging_raw_floor.unknown_since`.
  - Шаг 14: `data_gaps`; сверка `agg_day`.
  - Trial-retention не выполняется.
  - `config/clickhouse/users.xml`: сеть `metrilark` в конфигурации выката не `::/0` (**K-3**).
- **Тесты:**
  - `restore_step13_floors_equal_min_partitions`, `restore_step14_writes_data_gap_per_break`, `staging_floor_unknown_after_restore`;
  - ADR-0007 4-07: restore ClickHouse из копии до удаления, затем replay — строк нет до открытия чтения; копия, где очистка давнего удаления (fence > 36 сут) не прошла, — полный проход удаляет строки.
- **CI:** `integration`, `clickhouse-schema`, `restore-drill` (часть).
- **Объём:** ~800–900.
- **Зависит от:** S1, S8, S12, S18, S20.

### Группа «сборка restore»

### S22 — `restore plan`, шаги 1–6, 11, 11a, 16, `restore billing-reconcile`

- **Файлы:** `crates/ops/src/restore/{plan,run,steps}.rs`, ветки CLI.
  - `plan` — выбор точек по `.done.json`.
  - Шаг 1:
    - строки `maintenance_pause` (`all`, `reports`, `billing_write`, `billing_timers`);
    - `maint_paused_at`;
    - остановка ротатора соли на обоих узлах и worker.
  - Шаг 3a — `salt_restore_check`. Шаги 4–5a: reconcile (S11), auth (S10), `account_delete_reapply`, `export_keys_shred`.
  - Шаг 6 (G6):
    - отмена писем, созданных до restore, через общий триггер terminal;
    - `provider_outbox.state = held` — сейчас его никто не ставит (**K-15**).
  - Шаг 10 — запуск `api billing-reconcile --since T − 24 ч`, код возврата; при 0 — снятие `billing_write`, `billing_timers` и `held`.
  - Шаги 11/11a: открытие ingestion; кабинет без отчётов; момент 11a — в `operator_event`.
  - Шаг 16 — снятие пауз кроме несверенного биллинга.
  - Каждый шаг пишет `operator_event` `restore.run` с `details.step`.
- **Тесты:**
  - `restore_steps_1_16_pause_and_release_jobs_except_unreconciled_billing`;
  - `restore_step11a_reports_restoring`;
  - `restore_step10_provider_down_billing_read_only`;
  - `restore_billing_reconcile_rerun_is_idempotent`;
  - `restore_cancels_pre_restore_mail_and_quarantines_provider_outbox`;
  - `restore_from_pitr_with_unavailable_copy_keeps_api_closed`.
- **CI:** `integration`, `response-schemas`, `log-canary`, `live-e2e` (503 `reports_restoring`).
- **Объём:** ~800–900.
- **Зависит от:** S5, S10, S11, S7.

### S23 — шаги 7–9, 12–15 в `restore run` и `restore verify` (10 проверок)

- **Файлы:** `crates/ops/src/restore/{run_journal,verify}.rs`.
  - Шаги 7–9 — S12–S17. Шаг 12 — `ch restore` (S21).
  - `verify`, 10 проверок ADR-0008 п. 14:
    - sha256;
    - 3a и `salt_restore_check(opened_at)`;
    - **повтор 5a и `export_keys_shred(dry_run => true) = 0`** (консилиум);
    - `count() = 0` по реестру;
    - `registry_seq`;
    - согласованность эпох;
    - ledger против Covered hourly и ClickHouse+карантин;
    - `agg_day` на 30 днях;
    - `frozen_day_digest` на 10 днях;
    - canary.
  - Аудит ACL журнала после restore — атрибуты установщика (2-31).
- **Тесты:** `restore_verify_ten_checks` (каждая проверка валится своим подставным нарушением), `restored_copy_has_no_salt` (канарейка: соль, ключи экспорта, адреса, `pg_statistic`), `journal_acl_audit_after_restore`.
- **CI:** `integration`, `journal-live`, `restore-drill`.
- **Объём:** ~800–900.
- **Зависит от:** S14, S17, S21, S22.

### Закрытие

### S24 — шаг CI `restore-drill`, учения (а)–(г), отчёт, runbooks

- **Файлы:**
  - `scripts/ci/steps.sh`, `scripts/ci.sh`: шаг `restore-drill` = `run_on_stand restore-drill restore_drill_checks full`, в `DEFERRED_STEPS` рядом с `adr0008`;
  - `scripts/ci/restore_drill.py`: сценарии (а), (б), (г), их числа — в отчёт;
  - `docs/reviews/4-07-restore-drill.md`:
    - по каждому сценарию: моменты шагов из `operator_event`, время до конца 11a и до 16, RPO, 10 проверок, объём; «локальное время, не цель»;
    - (в) — ручной прогон;
    - непокрытое — с получателем 5-03/6-01 и причиной;
  - `docs/operations/runbooks/`: PITR control plane, ClickHouse restore, согласованный restore, ledger и разрыв, hold записи реестра, «Сбой ротации копий» с разделом «Остатки FREEZE»;
  - `docs/operations/README.md` — ссылки и статусы.
- **Учения:**
  - (а) PITR на момент T, RPO ≤ 2 мин;
  - (б) копия ClickHouse + replay, потерь 0 — canary и `count()` против журнала;
  - (в) разновременные копии PG T − 3 сут / CH T − 1 сут, удаление между ними → `verify` 10/10, `count() = 0`. Подставное время копий — через выбор точек по манифесту; реальные трое суток не ждём (D-10);
  - (г) нечистый ClickHouse → отказ → откат → replay.

  Во всех сценариях `export_keys_shred(dry_run) = 0` и самая старая копия PG ≤ 22 сут расчётно (≤ 35 жёстко).
- **CI (полный, по правилу тикета):** все шаги `ci.sh`, включая `journal-live`, `adr0008`, `restore-drill`, `staging-smoke` (последним).
- **Объём:** ~700–900.
- **Зависит от:** S1–S23.

## Требует владельца

Каждый пункт — в своём срезе; отложенный срез не блокирует другие группы. Одобрение «Да, разрешаю всё» (2026-12-16) покрывает только 4-04 S14 и 4-06 S2–S7 — для 4-07 нужен свой вопрос.

| Срез | Что | Почему владелец | Что блокирует, если отложен |
| --- | --- | --- | --- |
| S3 | LOGIN и гранты `cp_failover`/`cp_restore`; два новых маппинга путей в `check()` `cp_auth_queries.py`; ~10 строк `FUNCTION_SQL`; `cp_behavior.py`; правило `pg_hba` | policy грантов, изменение checker-а, allowlist | S5, S6, S7, S10–S12, S16, S22, S23 |
| S4 | `failover` LOGIN и гранты journal; EXECUTE allocator; новая функция замка failover; смена владельца установщика; `journal_policy.json`, новый модуль `JOURNAL_MODULES` | новые SQL-функции, policy и checker журнала | S7 (курсоры), S12–S19 |
| S5 | Четыре готовых тела (`salt_restore_check`, `export_keys_shred`, `account_delete_reapply`, `restore_notify`) + inventory | тела функций | S11 (отложенный reconcile), S22, S23 |
| S6 | Два готовых тела реестра + **новая DEFINER-функция сироты** (D-11 4-06, в модели её нет) | тела и новая функция | S11, S22 |

Чувствительно, но без владельца: `config/clickhouse/users.xml`, `server.xml` (S1, S20, S21 — в «Пишет» карточки), CHECK `operator_event` (S2).

## Вне кода: инфраструктура, секреты, провайдер

**Локально (делает исполнитель, без владельца):**
- образы стенда: pgBackRest на control-pg, `clickhouse-backup` + `age`, TLS-прокси к Garage;
- бакет `backups-repo2` в `garage-init.sh`;
- сеть `app-node` для отрицательного HBA;
- секреты стенда в SOPS: пароли `cp_failover`, `cp_restore`, journal `failover`; шифр-пароли `repo1`/`repo2`; пара `age` для копий ClickHouse (приватная — только `operator-env`); тестовая пара подписи `registry_void/`.
- **Память:** стенд `--journal full` уже бюджетирует 7.1 GiB; pgBackRest и `clickhouse-backup` — разовые контейнеры профиля `backup`, не постоянные.

**Production — владелец (блокеры прод-готовности, не учений):**
1. **Второй провайдер (O-13).** Аккаунт (кандидат Scaleway One Zone с Object Lock), DPA и запись в субпроцессорах (O-6). Бакет доказательств: `registry/`, `lifecycle/`, `manifests/`, `ledger/`, `sops/` с Compliance-lock 400 сут; `repo2` pgBackRest с lock 14 сут. Новые траты и новый провайдер.
2. **Hetzner Object Storage, проект `backup` FSN1:** бакет `pg` (versioning, COMPLIANCE 14 сут, `NoncurrentVersionExpiration` 1), бакет `ch` (COMPLIANCE 8 сут, страховочное `Expiration` 22). Проект `exports`: бакет без версий и lock, `Expiration` 7 сут (из консилиума).
3. **Секреты:**
   - шифр-пароли `repo1`/`repo2` (SOPS);
   - пара `age` для копий ClickHouse: приватная — офлайн у двух хранителей (bus factor), на узле — только публичная;
   - офлайн-ключ подписи `registry_void/`: его открытая часть — константа в коде (S11), до production её нужно заменить;
   - пароли `cp_failover`, `cp_restore`, journal `failover`, ClickHouse `metrilark` — только на хосте оператора;
   - ключ узла у второго провайдера — по возможности «только запись».
4. **Хост оператора и WireGuard** — адрес для `pg_hba` restore-ролей (вместе с 4-09).
5. **Расписания** (systemd timers на узлах): pgBackRest full вс 04:30, diff ежедневно 04:30; ClickHouse 03:30; архив `ledger/` — ежедневно, продление lock — ежемесячно. Конфиг — 4-07, выкатка — 4-09.

Проверки lock, версий, delete markers, ≤ 35 сут по всем версиям, полосы до FSN1, времени restore 64 ГБ на CCX33 — **6-01** (Garage их не умеет, ADR-0008:513).

## Расхождения с ADR-0007/0008 и текущим кодом

| № | Что | Где | Предложение |
| --- | --- | --- | --- |
| K-1 | Тикет перечисляет EXECUTE «их функций» обеих ролей одним списком; в модели `cp_restore` получает только `ledger_restore_gap`, `ledger_archive_load`, `salt_restore_check`; gate заглушек — `cp_failover` (у `salt_restore_check` — обе) | `stage-4.md:253`; `202611130002:165,179,193,221,249,263`; `data-model.md:593,595` | Гранты строго по модели (S3); расхождения нет, только чтение списка |
| K-2 | Нет `maintenance.pause`/`.resume` в CHECK | `202612080402_operator_event_quarantine_reprocess.up.sql:6` | Expand в S2 (так и задумано) |
| K-3 | `backup` — только SELECT + FREEZE; `--rbac --configs` у `clickhouse-backup` может требовать большего. У `backup` и `metrilark` сеть `::/0`; тикет требует для `metrilark` не `::/0` | `config/clickhouse/users.xml:114-122, 241-252`; `data-model.md:1087-1088` | S1 проверяет под настоящим `backup`; нехватка прав → консилиум, не расширение без решения. Сеть `metrilark` сузить в S21 (конфиг выката) |
| K-4 | `part_log` выключен | `config/clickhouse/server.xml` (48 строк, только `query_log` :31) | S20 |
| K-5 | Стенд без сетевого разделения, `pg_hba` по адресу `all` — отрицательный тест S-13 невозможен как есть | `deploy/local-staging.yml:9-14`; `docker-compose.dev.yml:76-87` | Сеть `app-node` + правило CIDR только на стенде (S3, D-2); prod — 4-09 |
| K-6 | control-pg стенда без архива WAL и без pgBackRest; pgBackRest только в лаборатории CI | `deploy/local-staging.yml:61-82`; `scripts/ci/pgbackrest/Dockerfile:1-17` | S7 |
| K-7 | В ADR-0008 §7 ключ экспорта был X25519; консилиум выбрал `age::pq` (правка влита в 4-06 S8b, `818a94ea4`) | `docs/adr/0008-retention-backup-restore.md:179` | 4-07 не зависит от алгоритма (`export_keys_shred` обнуляет колонку); сверить текст после S8b |
| K-8 | ADR называет бакеты `pg`/`ch`/доказательства у второго провайдера; на стенде `backups` и `evidence` в одном Garage | `scripts/dev/garage-init.sh:19,48-53` | Префиксы `backups/pg`, `backups/ch`, бакет `backups-repo2`, `evidence/{registry,lifecycle,manifests,ledger}` (D-5); имена prod — 4-09 |
| K-9 | Worker в deployed-окружении: `rounds=enabled` всегда отказ; временный `forward_only` для staging-local | `crates/worker/src/main.rs:115-123,133`; `crates/core/src/config/journal.rs:56-70`; `scripts/dev/stand_services.py:394-396` | S19 (вместе с 4-09) |
| K-10 | Полный replay недостижим: режим всегда `Advancing` | `crates/processing/src/journal/build.rs:128`; `cas.rs:46`; `cycle.rs:436,501` | S18 |
| K-11 | `processing_leader_try` пускает только `worker_reader`, failover нужен тот же ключ | `migrations/journal/202611240002…:104-109` | Отдельная функция (S4, D-3) |
| K-12 | Установщик `install_generation_bounds` принадлежит `journal_maint`, у которого LOGIN, — сможет менять то, что исполняет | `migrations/journal/202611160002…:659,708`; `202611171001:14` | Закрыть до EXECUTE `reserve_generation` (S4, D-4) |
| K-13 | Дубль piecewise rebase | `crates/metering/src/restore_position.rs:74`; `crates/processing/src/restore_position/mod.rs:74` | Одна реализация (S12) |
| K-14 | `SeedSink` только тестовый, `SeedProducer` без вызывающего | `crates/ingestion/src/budget_sampler/seed/stream.rs:105`, `fixtures.rs:62`, `mod.rs:63-316` | S15 |
| K-15 | Карантин `provider_outbox` = `state = 'held'`, но его никто не ставит и не снимает | `migrations/postgres/202612100001_billing_schema.up.sql:96,104`; `crates/storage/src/billing/outbox.rs:185-192` | Ставит шаг 6, снимает шаг 10 (S22) |
| K-16 | Карточка пишет CLI в `crates/ops`, а разбор команд — в `crates/cli`; путь `crates/ops/` сейчас = `cp_operator_cli` | `crates/cli/src/main.rs:122-127`; `cp_auth_queries.py:228-253` | Подкаталоги `crates/ops/src/restore/{cp_failover,cp_restore,journal,clickhouse}/` с новым маппингом (S3/S4, D-1) |
| K-17 | Отправитель писем не читает `maintenance_pause` (только SMTP backoff) | `crates/storage/src/mail/mod.rs:98-151` | Не меняем: ADR отменяет письма до restore триггером (шаг 6), worker и API стоят до 11 — отмечено, не дефект |
| K-18 | Справка CLI всё ещё «billing-reconcile — Not implemented (4-07)», хотя команда есть в `api` | `crates/cli/src/main.rs:21` | Правка в S22 |
| K-19 | `backup-standby=y` в ADR; на стенде у control-pg нет реплики | ADR-0008 п. 4; `deploy/local-staging.yml:61-82` | Стенд снимает с primary с канарейкой после остановки сервера (оговорка ADR-0008:509); со standby — 5-03/6-01 (D-6) |

## Решения (рекомендация → координатор)

- **D-1 (S3, S4, S12–S23).** Где SQL restore. → `crates/ops/src/restore/{cp_failover,cp_restore,journal,clickhouse}/`, новые маппинги путей на роли. Почему: роль литерала выводится из пути, а `crates/ops/` уже означает `cp_operator_cli`.
- **D-2 (S3).** Отрицательный тест HBA. → На стенде вторая compose-сеть `app-node` и правило CIDR; prod-правило — 4-09. Почему: без разделения сети тест S-13 ничего не доказывает.
- **D-3 (S4).** Замок failover. → Новая `journal.processing_leader_try_failover()` с тем же ключом `(10601, 1)`. Почему: проверка `worker_reader` у существующей функции не ослабляется.
- **D-4 (S4).** Закрытие установщика (S-8, выбор первым срезом). → Владельцем становится NOLOGIN `journal_owner` с правом на sequence, а не проверка digest. Почему: убирает класс атаки, а не обнаруживает его; digest-проверку легко забыть обновить.
- **D-5 (S7).** Репозитории на стенде. → `repo1` = `backups/pg`, `repo2` = отдельный бакет `backups-repo2` в том же Garage. Почему: сценарий 1-12 «недоступный `repo2`» требует отдельной цели.
- **D-6 (S7).** `backup-standby` на стенде. → Копия с primary, канарейка соли после остановки сервера; копия со standby — 5-03/6-01. Почему: реплика control-pg на стенде — ещё ≈ 1 GiB без нового знания для 4-07.
- **D-7 (S2).** `Retry-After` 503 reconcile (передача 2-25). → 15 с (действующее). Почему: reconcile идёт минуты; 5 с утроит повторы без пользы.
- **D-8 (S7–S9).** Манифест. → Rust-подкоманда `metrilark backup manifest start|done`, shell-обёртки её вызывают. Почему: курсоры читаются типизированным SQL под ролями модели, sha256 считается в одном месте.
- **D-9 (S6).** Сирота > 7 сут (4-06 D-11). → Новая DEFINER-функция `registry_orphan_insert` у `cp_failover`, вызов из reconcile. Почему: сирот порождает только reconcile; прямого INSERT в реестр нет ни у одной роли (N3-01).
- **D-10 (S24).** Сценарий (в) «PG T − 3 сут». → Подставное время по манифесту и `recovery_target_time` внутри доступного PITR, без ожидания суток. Почему: проверяется логика разновременных копий, а не календарь.

## Оценка объёма и критический путь

Тикет **≈ 17–20 тыс. строк**, 24 среза (4 — пакеты владельца, S3–S6).

**Критический путь:** S4\* → S13 → S15 → S17 → S23 → S24 (рядом S3\* → S5\*/S6\* → S11 → S22).

**Без владельца сразу:** S1, S2, S20 и образы стенда для S7. Всё остальное ждёт S3\* или S4\*: S18 — через S12, S19 — через S4.

**Режим «3 параллельно»:**
1. (S1, S2, S20) + подготовка S3–S6 к ревью владельца;
2. после S3/S4: (S7, S12, S13);
3. (S5, S6, S19);
4. (S8, S9, S10);
5. (S14, S15, S16), затем (S11, S18);
6. (S17, S21, S22);
7. S23;
8. S24.

Если отложены S3/S4, стоят всё ядро и сборка restore; S1, S2, S20 и подготовка образов стенда продолжаются.

## Матрица покрытия

### «Готово, когда»

| Пункт | Тест | Срез |
| --- | --- | --- |
| скрипты бэкапа PG в Garage | `pg_backup_full_diff_and_archive_to_both_repos`, `pg_dump_wrapper_passes_no_unlogged_table_data`, `backup_manifest_start_done_fields_and_sha256` | S7 |
| скрипты бэкапа ClickHouse в Garage | `clickhouse_backup_2_8_3_on_26_8`, `backup_wrapper_cleans_stale_shadow_and_exports_metric`, `ch_backup_rotation_7_daily_2_weekly` | S1, S8 |
| у журнала бэкапов нет | `journal_not_in_backup_targets` | S7 |
| restore с checkpoints | `restore_checkpoint_rebase_vectors`, `restore_rebase_seam_vectors` | S12, S21 |
| повторное применение реестра удалений | `reconcile_applies_copy_and_rebuilds_hold`, полный проход `count() = 0` в `ch restore` | S11, S21 |
| сверка ledger | `restore_step9_archive_load_vectors`, `restore_verify_hourly_evidence_vectors`, проверка 7 `restore_verify_ten_checks` | S16, S17, S23 |
| (а) PITR, RPO ≤ 2 мин | `restore_drill_pitr_rpo` (шаг `restore-drill`) | S7, S22, S24 |
| (б) ClickHouse + replay, потерь 0 | `restore_drill_ch_replay_zero_loss` (canary, `count()` против журнала) | S21, S24 |
| (в) разновременные копии, `verify` 10/10, `count() = 0` | ручной прогон, отчёт; автоматическая часть — `restore_verify_ten_checks` | S23, S24 |
| (г) нечистый ClickHouse → отказ → откат → replay | `unclean_clickhouse_refuses_start_rollback_replay_no_loss`, `restore_drill_unclean_clickhouse` | S18, S24 |
| поля отчёта по сценарию (моменты шагов, 11a, 16, RPO, 10 проверок, объём) | `restore_drill.py` собирает их из `operator_event` | S22, S24 |
| консилиум: `export_keys_shred(dry_run) = 0` в учении | проверка 3 `restore_verify_ten_checks` + утверждение в `restore_drill.py` | S23, S24 |
| консилиум: копии PG ≤ 35 сут | `pgbackrest_retention_by_time_14` (≤ 22 сут расчётно); по всем версиям — NOT_TESTED → 6-01 | S7, S24 |
| непокрытые локально — в отчёте с получателем | раздел отчёта | S24 |

### «Требования» и передачи

| Требование | Срез |
| --- | --- |
| `maintenance pause\|resume` под `cp_failover` | S2, S10 |
| `SEED-BOTTOM-AND-STALE-CUT`, `PROOF-FULL-SEED-SUPPORT` | S15 |
| 500 EPS не меняет ёмкость и RTO | без изменений; строка в отчёте S24 |
| Векторы R2–R7, 0-37, allocator, матрица, rejoin, checkpoint, bootstrap e1 | S12–S17 (таблица ниже) |
| Роли `cp_failover`/`cp_restore`, `restore_roles_refused_from_app_node`, тест грантов 1-03 | S3 |
| `auth revoke-all`, `expire-tokens` (G2) | S10 |
| G6: отмена писем, первый terminal | S22 |
| pgBackRest: расписание, async, copy, retention 14, standby, шифр, `repo2`; `pg_dump` | S7 (расписание — конфиг; выкатка — 4-09) |
| ClickHouse: полные копии, 7+2, `ch restore` 12 шагов, `shadow/` и метрика | S1, S8, S21 |
| Манифесты, бакет доказательств, `registry reconcile` 1–6, `--confirm`, `registry_void/`, hold | S7, S11 |
| Шаги 3a, 5, 5a; `min(created_at) ≥ 3a` | S5, S22, S23 |
| `restore plan\|run\|verify`, 19 шагов, 10 проверок | S22, S23 |
| Шаг 13 (обе даты пола) | S21 |
| Шаг 9 (архив, `ledger_restore_gap`) | S16, S17 |
| Шаг 11a, `reports_restoring` | S22 |
| Шаг 10, `billing_write`, `billing-reconcile` | S22 |
| Отложенный reconcile → `export_keys_shred` | S11 |
| Разрыв PITR в `repo1` (1-12) | S7 |
| Canary, `restored_copy_has_no_salt` | S23, S24 |
| Тесты restore-функций (0-31) | S5, S6, S11, S21 |
| Архив `ledger/` и продление lock | S9 |
| 2-20: runtime `ledger_restore_gap`, LOGIN restore | S3, S16 |
| 2-25: класс `Retry-After` | S2 (D-7) |
| 2-01 S2: host-запись slot_a, init | S13 |
| 2-01 S7, 2-28, 2-30, 2-31 (standby, замок, установщик, аудит ACL) | S4, S12, S19, S23 |
| 2-03: засев из CLI | S15 |
| 3-03 пп. 1–5 | S9, S3, S12, S16 |
| 3-07 S9: полный replay | S18 |
| 3-10 S10c: пол staging raw | S20, S21 |
| 4-06 D-11: сирота > 7 сут | S6 |

### Таблица векторов карточки → срез

| Тест | Срез |
| --- | --- |
| `restore_seed_bottom_stale_vectors`, `restore_full_seed_cap_vectors`, `restore_seed_overlap_vectors`, `restore_seed_receiving_vectors` | S15 |
| `restore_r7_parent_adjudication_vectors`, `restore_r6_vectors`, `restore_verify_hourly_evidence_vectors` | S17 |
| `restore_r7_ordinary_bound_and_int64_vectors`, `ledger_restore_gap_actual_login_dispatch` | S16 |
| `restore_r3_purge_bound_vectors`, `restore_rebase_seam_vectors`, `restore_r2_identity_vectors`, `restore_checkpoint_rebase_vectors` | S12 |
| `promote_local_actor_fixture_vectors`, `restore_matrix_three_cases`, `shared_core_rejoin_vectors` | S14 |
| `shared_core_allocator_acl_vectors`, `journal_init_host_record_vectors` | S13 |

Адаптеры 4-08 (`operator_adapter_full_seed_cap`, `provider_fence_adapter_vectors`, `operator_rejoin_adapter`) — не здесь.

### Строки 4-07 сквозной 0-31 (колонка «Тест»)

| Тест | Срез |
| --- | --- |
| `restore_steps_1_16_pause_and_release_jobs_except_unreconciled_billing` | S22 |
| `reconcile_applies_copy_and_rebuilds_hold`, `reconcile_confirm_and_registry_void` | S11 |
| `shared_core_*` | S13, S14 |
| `verify_fails_on_salt_older_than_step_3a` | S5, S23 |
| `auth_revoke_all_and_expire_tokens_on_any_restore` | S10 |
| `export_keys_shred_before_open_and_dry_run_zero`, `deferred_reconcile_calls_export_keys_shred` | S5, S11 |
| `restore_notify_one_mail_per_user_no_duplicates_on_retry` | S5 |
| `restore_cancels_pre_restore_mail_and_quarantines_provider_outbox` | S22 |
| `restore_step9_archive_load_vectors` | S16 |
| `restore_step13_floors_equal_min_partitions`, `restore_step14_writes_data_gap_per_break` | S21 |
| `restore_verify_ten_checks`, шаг `restore-drill` | S23, S24 |
| `ledger_archive_daily_object_matches_sealed_hours` | S9 |
| `maintenance_pause_command_audited_under_cp_failover` | S10 |
| `restore_step10_provider_down_billing_read_only`, `restore_billing_reconcile_rerun_is_idempotent` | S22 |
| пол staging raw (`staging_floor_*`) | S20, S21 |
| restore ClickHouse (`restore-drill` (а), (б), (г); (в) — отчёт) | S21, S24 |

### Тесты ADR-0007 «Проверка» с меткой 4-07

| Пункт | Срез |
| --- | --- |
| restore ClickHouse из копии до удаления, затем replay — строк нет | S21 |
| restore control plane из копии до fence, затем reconcile | S11 |
| failover с потерей записи fence → стоп на регрессе `registry_seq`, reconcile | S11 |
| пропуск окна: бэкап ждёт lock 30 мин, `KILL MUTATION`, повтор (4-06, 4-07) | S8 (сторона бэкапа: ожидание lock и отказ FREEZE во время мутации) |
| цикл «запланировано → отменено → запланировано» по `lifecycle_seq` | S6 |
| потеря записи реестра, которой нет в копии → `deleting.scheduled` + 72 ч | S6 |
| копия, где давняя очистка (fence > 36 сут) не прошла, — полный проход | S21 |
| promote при недоступной копии / PITR при недоступной копии не открывает API (4-07, 4-08) | S22 (сторона 4-07) |
