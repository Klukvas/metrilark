# 4-06 — экспорт и удаление: отчёт

- **Тикет:** [4-06](../backlog/stage-4.md#4-06-экспорт-и-удаление). План срезов — [4-06-slicing.md](../plans/stage-4/4-06-slicing.md), решения — [decisions.md](../plans/stage-4/decisions.md).
- **Контракт проверок:** [ADR-0007 «Проверка»](../adr/0007-deletion-lifecycle.md#проверка); у каждого пункта с меткой 4-06 ниже — имя теста.
- **Состояние на S21:** runner зарегистрирован в `worker`; сквозные тесты написаны и собраны, но ещё не запускались — их первый прогон входит в полный CI перед production (правило владельца 2026-12-16: на срезах полный CI не запускается).

## Runner в worker (S21)

`crates/worker/src/deletion.rs` собирает `metrilark_processing::deletion::cycle::DeletionCycle`:

- логины: `deletion_runner_db` (только `cp_deletion_runner`, иначе `deletion_runner_db_user` на старте), `journal_maint_db` (свой пул шагов журнала), `clickhouse_maint` (вход не `maint` — worker останавливается с `deletion_runner_refused`), копия `lifecycle/` из `lifecycle_copy`, бакет `exports`;
- шаги в порядке ADR-0007 п. 13: `journal_purge` (S7, теперь `Step`) → `exports_purge` → ClickHouse (S17) → `control_plane_purge`, затем verifying (S18);
- раз в минуту runner и очередь мутаций работают в одном ходе лидерской сессии `worker_reader`, общей с processing и сборщиком дня: дренирование `copy_outbox` и fence — только под этим lock (S13, S14);
- `rebuild_explicit` для `take_rebuild()` вызывается после конца хода: сборщик берёт тот же lock по дню (S17);
- цикл сборщика пишет `BuilderCycles::finished()` с часами ClickHouse, взятыми до прохода; проход на паузе или при чужом лидере не считается (S18);
- `RunReport.alerts` и коды упавших частей цикла уходят в лог WARN `deletion runner alert` / `deletion cycle part failed` с `code` и `job` (K-5 4-08; метрика — 4-08 S7);
- перенос пола staging `staging_raw_floor` (4-07 S20) идёт в том же цикле клиентом `maint`, раз в ночь в окне 01:00–03:00 UTC.

## Строки отчёта

| Что | Риск или факт | Владелец |
| --- | --- | --- |
| Удаление ключа свойства через `mapFilter` (ADR-0006 п. 9) | Время мутации на объёме крупнейшего проекта не измерено: функциональные тесты идут на малом объёме ClickHouse 26.8. Запасной путь `INSERT … SELECT` + `REPLACE PARTITION` в этапе 4 не реализован (D-2 4-12) | 5-02 (вместе с 3-00) |
| Отказ `createExport` при 20 ГБ (D-4) | В коде: `STORAGE_BUDGET_BYTES` (`crates/storage/src/export/limits.rs`), 503 `temporarily_unavailable` + `Retry-After: 3600`; в [capacity.md](../architecture/capacity.md) «Экспорты» записан | — |
| Агрегаты до первого боевого использования | Стендов с данными вне тестов нет: локальный стенд 4-14 пересобирается с нуля, production не запущен | — |
| Секрет PG `cp_deletion_runner` для стенда `staging-local` | Worker теперь требует `deletion_runner_db`; у стенда нет секрета `control-pg-cp-deletion-runner` (`deploy/local-staging/secrets.keys`, SOPS), поэтому `staging-smoke` не стартует worker, пока секрет не добавлен. Prod — K-7 | владелец (секреты) |

## Тесты по ADR-0007 «Проверка» (метка 4-06)

| Пункт «Проверки» | Тесты |
| --- | --- |
| Удаление во время приёма: событие окна кеша принято, billable, скрыто, удалено мутацией; после отмены сохранено | `deletion_during_ingest_then_replay_returns_nothing`, `cancel_in_window_restores_keys_without_snippet_change` (worker, S21); `project_in_deletion_answers_410_for_both_keys` (ingestion, S19) |
| Пакет worker в полёте до fence: `fence_ack` ждёт; после мутации `count() = 0` | `fence_ack_waits_for_in_flight_batch` (S14), `project_deletion_end_to_end_reaches_deleted_within_window` (S21) |
| Сборка дня, начатая до fence: мутация ждёт lock | `mutation_waits_for_day_build_lock` (S17) |
| Replay журнала после очистки не возвращает строк | `deletion_during_ingest_then_replay_returns_nothing` (S21) |
| Неизвестный `project_id` через 7 суток удаляется как сирота | `e5_orphan_tracker_seven_days` (3-02), `orphan_ready_after_seven_days` |
| `journal_purge` при break-glass не удаляет строки выше `ledger_position` | `journal_purge_respects_ledger_position`, `journal_purge_batches_under_5s_and_recounts_keys`, `journal_purge_idle_under_maint_pause` (S7) |
| Удаление ключа: `mapContains` = 0 в raw и staging, ключа нет в `agg_dim_daily` | `property_key_purge_leaves_no_values` (S18), `runner_writes_diag_purge_with_generation` (S17) |
| Пропуск окна: бэкап ждёт lock, `KILL MUTATION`, дневной повтор дочищает | `missed_window_backup_kill_mutation_day_retry` (S17) |
| Отмена в окне: ключи снова работают без смены сниппета, данные на месте, реестр без записи | `cancel_in_window_restores_keys_without_snippet_change` (S21) |
| Письма окна отмены и завершения с датами; копия реестра на каждое событие | `deletion_letters_have_dates_and_copy_has_every_event` (S21), `deletion_letters_name_the_window_and_the_account_letter_has_no_link`, `project_deletion_letters_quote_names_and_explain_the_window` (шаблоны), `deleted_letter_reaches_owners_without_memberships` (S5), `registry_copy_outbox_writes_registry_and_lifecycle_objects` (S13) |
| Отмена при недоступном хранилище — 503; PUT прошёл, COMMIT нет — отмена применяется | `runner_applies_cancel_from_copy_put_without_commit`, `cancel_from_copy_keeps_original_lifecycle_seq` (S4, S14) |
| INSERT прежнего лидера после ack: ожидание или снятие; иначе проверка возвращает задание к мутации | `maint_waits_zombie_insert_and_kills_old_worker_query` (S16), `zombie_insert_after_ack_returns_job_to_purging` (S18) |
| Сбой PUT отмены: 503, `cancel_pending_at`, fence отложен на 72 ч | `fence_rejects_before_purge_after_and_with_cancel_pending` (S4) |
| Одновременные отмена и fence: побеждает первый, взявший строку задания | `cancel_and_fence_serialize_on_job_row` (S4) |

Прочие требования карточки: автоудаление как обычное удаление — `autodelete_job_runs_as_ordinary_deletion` (письмо «удалено» только owner); путь проекта до `deleted` в одном окне — `project_deletion_end_to_end_reaches_deleted_within_window`; удалённый проект отвечает 410 на приём — `purged_project_ingest_returns_410` (S19b).

## Как запускаются сквозные тесты

`crates/worker/tests/deletion_e2e_live/` — свежий control plane из общего шаблона, клон журнала (`METRILARK_PURGE_JOURNAL_*`), ClickHouse окружения, копия и бакет в памяти. Запуск — `scripts/ci/deletion_e2e.py` из шага `journal-schema` (по одному тесту на клон: тесты выдают мутации и ждут их); из шага `integration` бинарь исключён.

Один тест или весь набор отдельно от шага: `python3 -I scripts/ci/journal_schema.py --live-only deletion-e2e [--test <имя>]`. Селектор сам поднимает одноразовый ClickHouse 26.8 (`metrilark-deletion-e2e-ch-*`; образ с digest читается из `docker-compose.dev.yml`, без него селектор отказывает; `--pull never`; контейнер удаляется по заданному заранее имени, даже если `docker run` упал после создания) с `config/clickhouse/server.xml`, `users.xml` и тестовым `crates/worker/tests/deletion_e2e_live/clickhouse_fast_parts.xml`, задаёт `METRILARK__CLICKHOUSE*` и удаляет контейнер в конце; от окружения нужны `METRILARK__CONTROL_DB__*` и остальные переменные CI-env. Шага `ci.sh` для него нет: `scripts/ci.sh` и `scripts/ci/lib.sh` вне пакета хвоста.

Тестовый конфиг ClickHouse (только для e2e): заменённые мутацией части уходят за секунды, а не через `old_parts_lifetime` 480 с плюс задержку очистки. verifying продукта по-прежнему ждёт эти части — меняется только сервер теста. Файл монтирует только `e2e_clickhouse()` в `journal_schema.py`; `fast_parts_stays_in_tests()` (в `--live-only` и в selftests) падает, если имя файла встретится в `docker-compose*.yml`, `config/`, `infra/`, `deploy/`, `scripts/dev/`, `scripts/ci/*.sh` или `.github/`, и если `docker-compose*.yml`, `config/`, `infra/`, `deploy/` или `scripts/dev/` задают `old_parts_lifetime`, `cleanup_delay_period`, `max_cleanup_delay_period` или `merge_tree_clear_old_parts_interval_seconds` вообще — так ловится и копия под другим именем. Самотест `fast_parts_guard_selftest()` подкладывает во временное дерево шесть утечек (копия с настройкой в `config/clickhouse/` и `deploy/`, имя в `scripts/dev/`, `scripts/ci/lib.sh`, `.github/`, compose) и проверяет, что чистое дерево проходит.

## Хвост 2026-12-19

| Пункт | Итог |
| --- | --- |
| Селектор `deletion_e2e_live` | `journal_schema.py --live-only deletion-e2e [--test NAME]`: свой мигрированный журнал, проверка полного списка тестов и `1 passed` на тест, без остальных проверок шага |
| Найдено живым прогоном | `remaining_rows.ch.sql`: на ClickHouse 26.8 скалярный подзапрос — `Nullable(UInt64)`, разбор в `u64` падал (`maint_clickhouse`), задание проекта не выходило из `deleting.purging`. Исправлено `ifNull(…, 0)`, как в запросах verifying |
| Первый прогон (раунд 1) | `project_deletion_end_to_end_reaches_deleted_within_window` не прошёл за 636 с: задание ждало в `deleting.verifying`, пока ClickHouse уберёт заменённые части (8–12 мин). Продукт ждёт правильно; решение — тестовый конфиг ClickHouse выше, пауза 5 с в verifying убрана |
| Сквозные тесты, раунд 2 | По одному через `--live-only deletion-e2e --test NAME`, каждый под `timeout 240`: `project_deletion_end_to_end_reaches_deleted_within_window` 6,0 с (прогон 47 с); `deletion_during_ingest_then_replay_returns_nothing` 8,2 с (50 с); `deletion_letters_have_dates_and_copy_has_every_event` 5,0 с (44 с); `cancel_in_window_restores_keys_without_snippet_change` 0,9 с (44 с); `autodelete_job_runs_as_ordinary_deletion` 5,0 с (44 с). Затем весь набор одним вызовом: 5 из 5, 69 с |
| Ошибки тестов, найденные прогоном | (1) `registry` хранит в `id` задание, а не проект (`deletion_registry_insert(job.id, …)` в миграции fence) — ожидание поправлено на задание, как в `lifecycle_fence_live`. (2) В тесте писем журнал ни разу не обрабатывался: `journal_purge` отвечал `Waiting`, вердикт `bottom` (у `processing_highwater` нет txid) — добавлены события и `process_all`, как в соседних тестах, и проверка нуля строк журнала. (3) Отмена шла через SQL `lifecycle_cancel`, а событие `cancelled` попадает в копию не через outbox, а записью API до COMMIT (ADR-0007 п. 11, `cancel_project_deletion`) — помощник `cancel_with_copy` повторяет этот порядок с тем же `CopyEvent` |
| Два слабых теста | `deletion_during_ingest_then_replay_returns_nothing`: соседний проект той же организации с журналом и строками ClickHouse, ключи дедупликации в журнале; нули удалённого проекта рядом с нетронутыми строками соседа. `deletion_letters_have_dates_and_copy_has_every_event`: окно `purge_after − requested_at` ровно 7 сут у обоих запросов, у отменённого задания нет письма «удалено» и `completed_at`, письмо «удалено» после окна, события копии по порядку с именем и моментом из `lifecycle_event`. Оба проходят (строка выше) |
| Раунд 3: replay и реестр | Шаг replay вернулся в `deletion_during_ingest_then_replay_returns_nothing`. Буквально (`world.process_all()` после удаления) он не мог пройти, и дело не в продукте: (а) после первого цикла ключ лидера `(10601, 1)` держит сессия лидера воркера, как в проде, и отдельная сессия `worker_reader` фикстуры его не берёт — проход теперь идёт на сессии лидера стека (`Stack::replay`, `process_all_on`); (б) очистка забрала события проекта, последние в журнале, и `commit_processing` верно отказывает «next cursor regresses» — перед проходом сосед присылает 2 новых события, курсор идёт через весь журнал, у удалённого проекта 0 строк ClickHouse и журнала. `process_all` фикстуры двигает курсор (`commit_processing`), в ClickHouse не пишет. Реестр: кроме `id` = задание, проверяется `project_id` = проект. Оба теста: 6,0 с (прогон 44 с) и 6,0 с (43 с) |
| Регрессия `remaining_rows` | `maint_live::remaining_rows_decode_for_absent_and_present_projects` (ClickHouse 26.8, роль `maint`): `remaining` для неизвестного проекта = 0, для проекта с одной строкой = 1; 0,2 с. На тексте до `9cf5b7daa` падает: `Nullable(UInt64) as u64 which is not compatible` |
| Стенд | Стенд, собранный до `9cf5b7daa`, держит задания удаления в `deleting.purging` (`last_error` `maint_clickhouse`); после пересборки с исправлением шаг повторяется в следующем цикле. На самом стенде не проверялось |
| Шаг `journal-schema` в `ci.sh` (5-07) | `deletion_e2e.py` из шага берёт compose ClickHouse без тестового конфига: verifying там ждёт заменённые части 8–12 мин на тест, окно теста 120 циклов по 1 с — тесты не уложатся. Нужно монтировать тот же файл в CI-ClickHouse или звать селектор; `lib.sh`, compose и `deletion_e2e.py` вне пакета — на этап полного CI (5-07) |
| `project_deletion.rs` через `auth_ci` | Уже в списке `auth_ci.py`; прогон на собственной PG как у `auth_ci`: 14 passed, 12 с |
| R-22 и литералы runner | Литералы записаны под R-22 в `owner-actions.md`; `deletion_purge_live` под настоящими грантами: 7 из 7 passed по одному, мутация `runner_redact_filter` (отключение записи) роняет `property_export_verification_covers_redacted_filters_keys_and_late_uploads` |
