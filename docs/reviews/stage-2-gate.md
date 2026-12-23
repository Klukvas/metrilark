# Gate этапа 2 — тикет 2-06

- **Дата инвентаря:** 2026-12-06; вердикт фазы B — 2026-12-07.
- **База инвентаря (фаза A):** `ef3457175e5984887b9f30e3fd7e6afea5b4f5b5`.
- **Вершина свидетельств:** `8e418cc3ec29f874c3fc716bbb9862538b6e35ab` (ветка `t/2-06-stage-gate`).
- **Статус:** gate этапа 2 — вердикт после фазы B (см. ниже).
- **Метод:** фаза A — статический инвентарь; фаза B — прогоны координатора
  (логи и JSON на вершине `8e418cc3e`) плюс offline-верификация diff и тестов
  в review 2026-12-07 (CI в сессии review не запускался).

## Область этапа 2

Этап 2 должен доказать надёжный приём событий до durable journal: единый
контракт public/trusted ingestion, дедупликацию и восстановление после сбоев,
fail-closed бюджеты и квоты, изоляцию tenant/environment, ACL журнала,
совместимость N-1 × N, а также рабочие browser и server SDK. По
[правилу стадийного gate](../process/workflow.md#стадийный-gate) выход допустим
только при нуле открытых major-находок; каждую закрывает тест или проверка CI,
а не объяснение.

## Инвентарь приёмки

Статус `покрыто` означает, что в репозитории найден конкретный тест и CI-шаг,
который способен дать свидетельство. Это не означает, что тест уже прошёл на
указанном коммите. `Решено текстом` применяется только к решению владельца,
которое по смыслу не требует отдельной реализации.

| ID | Что проверить | Источник | Чем закрыто сейчас | Как запустить | Статус |
|---|---|---|---|---|---|
| G2-01 | Один `event_id` в staging и production, а также в public и trusted, не конфликтует; `is_test` и доверие типизированы, а не выводятся из имени события | [2-06, «Среды и доверие»](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/src/journal/tests_binding.rs::prepared_binding_refuses_every_changed_authorized_scope`; `crates/ingestion/tests/journal_e3/windows.rs::lookup_groups_environments_without_cartesian_or_kid_predicate`; `crates/ingestion/src/journal/tests_enrichment.rs::{bot_class_and_staging_are_typed_separately,server_is_billable_even_when_user_agent_is_a_bot}`. Нет одного live-сценария с одинаковым ID во всех четырёх областях | `bash scripts/ci.sh --only test,journal-live` | частично |
| G2-02 | Первый payload принимается, побайтный повтор становится `duplicate`, изменённый payload с тем же `event_id` получает 409 без двойного учёта | [2-06, «Конфликт event_id»](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingest/tests/real_path/main.rs::backend_event_is_stored_once_then_duplicate_then_conflict`; `scripts/ci/sdk_live.py`, SERVER_TESTS `recognizes identical event_id and byte-identical body as duplicate` и `returns terminal HTTP 409 for a changed body with the same event_id without retrying` | `bash scripts/ci.sh --only journal-live,sdk-live` | покрыто |
| G2-03 | Убийство ingestion после COMMIT до ответа не даёт ложного ACK; повтор возвращает `duplicate`, запись и начисление единственные | [2-06, «Сбой после сохранения до ответа»](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingest/tests/real_path/durability.rs::killed_ingest_in_sync_rep_has_no_ack_and_retries_as_duplicate`; `crates/ingestion/tests/journal_e3/discard.rs::process_kill_after_commit_keeps_exactly_one_record`; unit `crates/ingestion/src/journal/tests_faults.rs::cancellation_after_commit_discards_but_retry_is_duplicate` | `bash scripts/ci.sh --only test,journal-live` | покрыто |
| G2-04 | При недоступном или заполненном journal нет успешного ответа, после восстановления приём продолжается, tenant-изоляция сохраняется | [2-06, «Журнал недоступен или заполнен»](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/tests/journal_e6/fill.rs::filling_refuses_on_every_limit_with_side_pool_isolation`; `crates/ingest/tests/real_path/durability.rs::exhausted_real_writer_pool_is_transient_503_and_recovers`; `scripts/ci/sdk_live.py`, browser phases `unavailable` и `capacity` | `bash scripts/ci.sh --only journal-live,sdk-live` | покрыто |
| G2-05 | Burst на нескольких экземплярах ingestion не пропускает суммарную квоту больше допуска; отказ одного процесса не ломает учёт | [2-06, «Конкурентные квоты»](../backlog/stage-2.md#2-06-gate-этапа-2) | Unit `crates/ingestion/src/admission/tests.rs::concurrent_batches_cannot_partially_charge_the_loser` и real-path `crates/ingest/tests/real_path/quota_admission.rs::{own_commit_stops_public_before_sampler_publish_and_trusted_duplicate_survives,disconnect_before_commit_has_no_usage_then_retry_is_accepted_once_and_duplicate}` проверяют гонки в одном процессе. `scripts/ci/ingest_fixture.py` поднимает два процесса, но межпроцессного quota-burst сценария нет | — | дыра |
| G2-06 | Публичный tracker не создаёт подтверждённую покупку; backend event с действующим ключом является trusted, а отозванный ключ перестаёт приниматься | [2-06, «Доверенные события»](../backlog/stage-2.md#2-06-gate-этапа-2) | Trusted backend real-path есть в `backend_event_is_stored_once_then_duplicate_then_conflict`; неверный канал проверяют `crates/ingestion/src/http/tests/transport.rs` (`wrong_key_type`) и `scripts/ci/caddy_rust.py` (`Rust wrong key channel`). Отдельного сквозного сценария public purchase + revocation не найдено | `bash scripts/ci.sh --only test,caddy,journal-live` | частично |
| G2-07 | По итогам gate нет blocking/major-находок | [2-06, «Блокирующих находок нет»](../backlog/stage-2.md#2-06-gate-этапа-2) | Механизм — полный пакет прогонов ниже и свежий review фактических результатов. Фаза A результата ещё не даёт; уже найден открытый major G2-F1 | Выполнить весь раздел «План прогонов свидетельств», затем review | частично |
| G2-08 | Каждый смонтированный `/v1/orgs/{org}/…` возвращает одинаковый 403 `not_member` для чужой, отсутствующей и удалённой организации | [2-06, «403 not_member»](../backlog/stage-2.md#2-06-gate-этапа-2) | `tests/stage1_gate/inventory_test.py::test_every_implemented_id_route_has_specific_negative_coverage`; live `tests/stage1_gate/scenarios.py` (`foreign_org`, `outsider`) и `tests/stage1_gate/advanced.py` (`deleted-organization`). Инвентарь гарантирует specific negative coverage, но не полную матрицу из трёх состояний на каждом route | `bash scripts/ci.sh --only stage1-gate` | частично |
| G2-09 | Письма 80/100/stop и аномалий создаются ровно один раз при конкурентном запуске на двух API-инстансах | [2-06, требование о письмах квот](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/storage/tests/tenancy_persistence.rs::tenancy_quota_notices`; кейсы `crates/storage/tests/tenancy_cases/quota_notices.rs::{paid_thresholds_on_two_instances,trial_stop_is_its_hundred_letter,staging_stop_writes_nothing,anomaly_letter_once,second_instance_skips_while_locked}` | `bash scripts/ci.sh --only integration` | покрыто |
| G2-10 | Browser SDK G-27: независимые вкладки, offline без persistent queue, закрытие страницы, стабильный ID, 410 и quota; реальный ingestion | [2-06, требование G-27 browser SDK](../backlog/stage-2.md#2-06-gate-этапа-2) | `sdk/browser/e2e/tracker.spec.ts`: `multiple tabs keep independent IDs and page stop flags`, `offline retries keep ID and recover without persistence`, `real navigation pagehide sends one plain beacon, same ID within limits`, `real tab close emits a single unconfirmed beacon`, `a 410 in one tab stops that tab only; the other keeps sending`, `ten minutes offline spend no attempt; back online the same event goes out once`. `scripts/ci/sdk_live.py` даёт real-ingest phases `healthy`, `unavailable`, `capacity`, `event-race`, `rate-limited`, но не переносит всю матрицу G-27 на real ingestion | `bash scripts/ci.sh --only sdk-browser,sdk-live` | частично |
| G2-11 | Server SDK G-27: стабильный ID/байты, terminal 409/410, quota/backoff и per-event outcomes; реальный ingestion | [2-06, требование G-27 server SDK](../backlog/stage-2.md#2-06-gate-этапа-2) | `sdk/server-ts/test/client.test.ts`: `validates a whole send array ... keeps retry IDs stable`, `410 stops every client with that key...`, `quota_exceeded waits300s and reports callback before retrying same bytes`, `returns every per-event outcome and discards conflict/rejected without retry`; real HTTP suite — `sdk/server-ts/test/http.test.ts`, выбранный SERVER_TESTS в `scripts/ci/sdk_live.py`. В live-наборе нет 410 и quota-паузы | `bash scripts/ci.sh --only sdk-server-ts,sdk-live` | частично |
| G2-12 | Локальная «Перегрузка»: bounded backlog/RSS, 503 при saturation и продолжение обслуживания другого tenant | [2-06, требование «Перегрузка»](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/src/http/tests/overload.rs::{a_request_without_a_free_slot_is_shed_and_the_slot_returns_after_the_holder,a_dropped_request_gives_its_slot_back,a_panicking_request_gives_its_slot_back,the_safety_net_timeout_answers_like_a_shed_request}`; `crates/ingestion/src/http/tests/body_budget.rs::organization_budget_refuses_before_polling_and_other_organizations_continue`. Нет процессного RSS/backlog-свидетельства под длительной нагрузкой двух tenant'ов | `bash scripts/ci.sh --only test` | частично |
| G2-13 | Реальный login `cp_ingest` читает `plan`/`plan_version`, а права и row-shape не расширены | [передано из 2-20: plan/plan_version](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/cp_behavior.py::ingest_plan`, вызывается из `scripts/ci/cp_schema.py`; проверяет view, права и реальную роль | `bash scripts/ci.sh --only postgres-schema` | покрыто |
| G2-14 | Смена timezone сохраняет floor и соли при разных cache-age и после restart | [передано из 2-20: timezone floor](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/src/pg_control/tests/live/instances.rs::{caches_of_different_age_close_at_the_same_stop_instant,a_restart_after_the_zone_change_keeps_the_zone_floor_and_salt}`; SQL-контракт также в `scripts/ci/cp_behavior.py::ingest_plan` | `bash scripts/ci.sh --only integration,postgres-schema` | покрыто |
| G2-15 | Отсутствующий/несогласованный снимок plan даёт 503, а не допуск или quota 429 | [передано из 2-20: 503 вне снимка](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/src/pg_control/tests/live/loader.rs::a_started_trial_without_its_plan_version_is_a_503_snapshot` | `bash scripts/ci.sh --only integration` | покрыто |
| G2-16 | `SEED-BOTTOM-AND-STALE-CUT`: DDL допускает bottom/nullable paired cursor, запрещает неполную пару, чужой origin/operation и регресс | [передано из 2-20: isolated DDL](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/journal_fixtures.py` (DDL/settings/sessions) и `crates/ingestion/tests/journal_e6/seed_cases.rs::cp_100_suffix_110_refuses_stale_receipt_partial_null_foreign_origin_and_operation` | `bash scripts/ci.sh --only journal-live` | покрыто |
| G2-17 | Bottom: пустой suffix атомарно подтверждает paired bottom | [передано из 2-20, сценарий 1](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/tests/journal_e6/seed_cases.rs::cp_bottom_empty_suffix_atomically_verifies_paired_bottom`; дополнительно `journal_e6/r3.rs::empty_bottom_remains_bottom_with_no_accounting` | `bash scripts/ci.sh --only journal-live` | покрыто |
| G2-18 | Bottom: первые 101 строк читаются без lower/time pruning и учитываются один раз | [передано из 2-20, сценарий 2](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/tests/journal_e6/seed_cases.rs::cp_bottom_first_101_has_no_lower_or_time_pruning_and_counts_once`; дополнительно `journal_e6/r3.rs::bottom_reads_first_101_even_before_the_current_hour` | `bash scripts/ci.sh --only journal-live` | покрыто |
| G2-19 | При CP=100 и retained max=80 пустой suffix сохраняет 100 и не откатывает cursor | [передано из 2-20, сценарий 3](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/tests/journal_e6/seed_cases.rs::cp_100_retained_max_80_empty_suffix_keeps_100_and_refuses_regression` | `bash scripts/ci.sh --only journal-live` | покрыто |
| G2-20 | При CP=100 и suffix=110 stale receipt, partial null, foreign origin/operation отвергаются без частичной записи | [передано из 2-20, сценарий 4](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/tests/journal_e6/seed_cases.rs::cp_100_suffix_110_refuses_stale_receipt_partial_null_foreign_origin_and_operation` | `bash scripts/ci.sh --only journal-live` | покрыто |
| G2-21 | Crash до/после COMMIT replay не меняет CP/DML после продвижения sampler | [передано из 2-20, сценарий 5](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/tests/journal_e6/seed_cases.rs::crash_before_and_after_commit_replays_without_cp_or_dml_after_sampler_advances` | `bash scripts/ci.sh --only journal-live` | покрыто |
| G2-22 | Journal ACL проверяется реальными сессиями; запрещённые grant, membership и overload обязательно делают audit красным | [передано из 2-19: ACL-контроль](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/journal_schema.py::quick_cluster`; quick controls `grant`, `membership`, `overload`, полный live-набор — 108 red controls; offline-регрессии `scripts/ci/tests/{journal_acl_test.py,journal_catalog_acl_test.py,journal_acl_policy_test.py}` | `bash scripts/ci.sh --only journal-schema` и отдельно `bash scripts/ci.sh --only journal-live` | покрыто |
| G2-23 | R-1: trial/paid границы и тариф выбираются по ingestion/primary clock, cache-age и clock skew не меняют решение | [передано из 2-02: R-1](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/src/http/tests.rs::{plan_boundaries_use_ingestion_clock_and_fail_before_journal,entitlement_gate_is_independent_of_both_primary_clock_skews,accepted_at_keeps_primary_microseconds_and_tariff_at_acceptance}`; live `pg_control/tests/live/instances.rs::caches_of_different_age_close_at_the_same_stop_instant`; `pg_control/tests/live/loader.rs::immediate_limits_keep_the_current_tariff_and_current_window_credit` | `bash scripts/ci.sh --only test,integration` | покрыто |
| G2-24 | `ledger_restore_gap_operation` и прочая R6/R7 DDL существуют как LOGGED, но ранний login/EXECUTE и side effects запрещены | [передано из 2-03: ledger_restore_gap_operation](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/cp_behavior.py::quota_restore_denied`, вызывается `scripts/ci/cp_schema.py::behavior.quota_contract` | `bash scripts/ci.sh --only postgres-schema` | покрыто |
| G2-25 | Пакет gate содержит воспроизводимые `journal-schema.json` и `journal-live.json` с HEAD, clean-tree, policy, хешами миграций и числами тестов | [передано из 2-01: свидетельства](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/journal_evidence.py`; вызовы из `scripts/ci/journal_schema.py` создают `target/ci/evidence/{journal-schema.json,journal-live.json}` | `bash scripts/ci.sh --only journal-schema` и явно `bash scripts/ci.sh --only journal-live`; проверить JSON и `tree_clean=true` | покрыто |
| G2-26 | Переданный из 2-05 server SDK сохраняет ID/bytes, останавливается на 410, соблюдает quota и terminal outcomes на реальном ingestion | [передано из 2-05: G-27](../backlog/stage-2.md#2-06-gate-этапа-2) | Те же unit/live-свидетельства, что G2-11; в `sdk-live` нет реальных 410 и quota-паузы | `bash scripts/ci.sh --only sdk-server-ts,sdk-live` | частично |
| G2-27 | Для обоих SDK зафиксирована единая таблица retryable статусов, `Retry-After`, backoff и terminal outcomes | [передано из 2-05: решение владельца](../backlog/stage-2.md#2-06-gate-этапа-2) | Решение владельца записано в [ADR-0002 §11](../adr/0002-event-time-and-dedup.md#11-повторы-sdk), включая решение 2026-12-02 | Не требует runtime-проверки как решение; реализации проверяются G2-10/G2-11 | решено текстом |
| G2-28 | Принято поведение двух A-записей: SDK меняет адрес только после ошибки соединения, не после HTTP 503 | [передано из 2-01: A-record](../backlog/stage-2.md#2-06-gate-этапа-2) | Решение записано в [ADR-0001, «A-запись и 503»](../adr/0001-durable-ingestion-log.md) и согласовано с [ADR-0009](../adr/0009-tech-stack-hosting.md) | Не требует отдельного теста на этапе 2; failover остаётся областью 5-03 | решено текстом |
| G2-29 | Определены Retry-After 503, лимит попыток и backoff SDK, diagnostic token и limiter | [передано из 2-04: решения владельца](../backlog/stage-2.md#2-06-gate-этапа-2) | Нормы записаны в [ADR-0002 §§10–11](../adr/0002-event-time-and-dedup.md#10-ответы-api) и [ADR-0004 §§5,7](../adr/0004-quota-admission-control.md) | Не требует отдельного теста как решение; соответствие реализаций проверяют SDK/contract шаги | решено текстом |
| G2-30 | Archived worker N-1 работает с journal/control-plane схемой N | [передано из 2-31: N-1 × N worker](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/cp_compat.py::run_journal` собирает архивный N-1 и запускает `worker`; PASS-маркер `compat ingest+journal: N-1 stack test` | `bash scripts/ci.sh --only compat` | покрыто |
| G2-31 | Archived ingest N-1 работает с journal/control-plane схемой N, включая bundled config и `cp_ingest statement_timeout=1s` | [передано из 2-33: N-1 × N ingest](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/cp_compat.py::run_journal` запускает архивный `ingest` и проверяет config/timeout | `bash scripts/ci.sh --only compat` | покрыто |
| G2-32 | Случайные неизвестные `pid` ограничены per-prefix/service buckets, singleflight и negative cache, не блокируют cached project | [передано из 2-29/2-37: лимит pid](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/src/pg_control/tests/public_id_limits.rs::random_identifiers_exhaust_the_service_bucket_while_a_cached_project_is_admitted` и соседние prefix/cache/singleflight тесты | `bash scripts/ci.sh --only test` | покрыто |
| G2-33 | `window_start` отделяет старое окно квоты от нового и не переносит usage/credit через границу | [передано из 2-30/2-38: quota window](../backlog/stage-2.md#2-06-gate-этапа-2) | `crates/ingestion/src/pg_control/tests/quota.rs::{a_new_month_compares_only_the_rows_of_the_new_month,trial_to_paid_compares_only_the_rows_of_the_paid_window,old_window_snapshot_and_old_local_rows_do_not_cross_into_new_window}`; `journal_e6/quota_runtime.rs::an_expired_window_publishes_its_own_grid_clipped_by_its_end`; `scripts/ci/tests/journal_window_test.py` | `bash scripts/ci.sh --only test,journal-live` | покрыто |
| G2-34 | Приняты Caddy timeout-порядок, full duplex и `log_skip` для ingest; логирование остаётся у Rust/метрик | [передано из 2-32: Caddy](../backlog/stage-2.md#2-06-gate-этапа-2) | Решение записано в [ADR-0010, поправка 2-32](../adr/0010-http-headers-cors.md) и [ADR-0001](../adr/0001-durable-ingestion-log.md) | Как решение закрыто текстом; реализацию/регрессии проверяют `caddy` и `privacy-canary` | решено текстом |
| G2-35 | Cargo cache journal live изолирован по worktree/step; очистка не удаляет чужой cache | [передано из 2-32: отдельный cargo-кэш](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/tests/journal_s8_test.py::{test_two_roots_never_share_a_volume,test_drop_cache_removes_only_this_step_of_this_worktree}` и соседние cache tests | `bash scripts/ci.sh --only test` | покрыто |
| G2-36 | `sdk-live` действительно проверяет class-1 race/Retry-After и 429 через два реальных ingest, а не только stubs | [передано из 2-34: приёмка sdk-live](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/sdk_live.py`, phases `event-race` и `rate-limited`; fixture `scripts/ci/ingest_fixture.py` требует readiness обоих процессов | `bash scripts/ci.sh --only sdk-live` | покрыто |
| G2-37 | Принято разделение логгеров Caddy: `log_skip` у ingest не скрывает app/API и не создаёт второй источник истины для ingest | [передано из 2-35: Caddy loggers](../backlog/stage-2.md#2-06-gate-этапа-2) | Решение записано в [ADR-0010, поправка 2-32](../adr/0010-http-headers-cors.md) | Как решение закрыто текстом; утечки проверяет `privacy-canary` | решено текстом |
| G2-38 | Приёмка 2-03 содержит DDL, initial deny и fixtures, а не только unit-объяснение | [передано из 2-20: приёмка 2-03](../backlog/stage-2.md#2-06-gate-этапа-2) | `scripts/ci/cp_schema.py` вызывает `scripts/ci/cp_behavior.py::{ingest_plan,quota_contract}`; journal DDL/fixtures проходят через `scripts/ci/journal_schema.py::quick_cluster` | `bash scripts/ci.sh --only postgres-schema,journal-schema` | покрыто |

Итого по инвентарю: **24 покрыто, 8 частично, 1 дыра, 5 решено
текстом**.

## Дыры и частичные покрытия

| ID | Чего не хватает | Что добавить | Объём | Docker/live-стек |
|---|---|---|---|---|
| G2-01 | Нет одного доказательства независимости одинакового `event_id` между staging/production и public/trusted с проверкой типизированных полей | Добавить в `crates/ingest/tests/real_path/` сценарий: четыре запроса с одним UUID, все принимаются в своих scope; повтор каждого — duplicate только в том же scope; проверить `env_kind`, `source_class`, `bill_class` | M | Да, disposable CP + journal + real ingest |
| G2-05 | Нет burst-теста суммарной квоты через несколько отдельных ingest-процессов | Расширить `scripts/ci/ingest_fixture.py`/`scripts/ci/sdk_live.py`: синхронно послать burst через оба порта для одного tenant при `n_live=2`, доказать общий допуск не выше рассчитанного, корректные 429/503, затем убить один процесс и повторить без двойного начисления | L | Да, два real ingest + PostgreSQL |
| G2-06 | Есть отдельные тесты transport/trusted/revocation, но нет сквозного пользовательского сценария | Добавить real-path тест: public `purchase` остаётся `public_browser` и не попадает в trusted counter; backend key создаёт `trusted_server`; после COMMIT revocation тот же ключ не позже TTL получает 410/401 согласно контракту и ничего не пишет | M | Да |
| G2-07 | Нулевой итог по major нельзя установить статическим инвентарём; сейчас G2-F1 остаётся открытой | Новый тест не нужен для самого verdict: выполнить пакет ниже, приложить JSON/логи и провести свежий review. G2-F1 требует отдельного решения/реализации и red control до PASS gate | S для review, отдельно от исправления G2-F1 | Для review нет; для подтверждения gate — да |
| G2-08 | Route inventory не доказывает все три состояния (foreign/nonexistent/deleted) на каждом смонтированном org-route | Расширить `tests/stage1_gate/inventory_test.py` матрицей `route × foreign × nonexistent × deleted`; live runner должен для каждой клетки проверять status 403 и точный body `not_member` без различающихся деталей | M | Да, `stage1-gate` |
| G2-10 | Browser G-27 полностью проверен в Playwright с тестовым сервером, но не весь на real ingestion | В `scripts/ci/sdk_live.py` добавить browser-фазы real-ingest для two-tabs, offline→online same bytes/ID, pagehide/close one beacon, terminal 410 одной вкладки и `quota_exceeded` с `Retry-After` | L | Да, real ingest + Playwright |
| G2-11, G2-26 | Server live-suite не проводит 410 и quota/backoff/callback через real ingestion | Добавить SERVER_TESTS/fixture-фазы в `scripts/ci/sdk_live.py`: отозванный key даёт terminal 410 и останавливает клиентов; quota 429 сохраняет bytes/ID, ждёт норму и вызывает callback до повтора | M | Да |
| G2-12 | Нет локального process-level измерения bounded RSS/backlog и одновременной tenant-fairness | Добавить отдельный `scripts/ci/overload_live.py` и CI-шаг: длительная нагрузка двух tenant'ов, один насыщает slots/body budget, второй продолжает получать 202; фиксировать максимум RSS, число in-flight/queued и только контрактные 503 у перегруженного пути | L | Да, два ingest предпочтительно; внешний Docker не обязателен при disposable PG |

## План прогонов свидетельств

Перед запуском нужен clean committed HEAD: `journal_evidence.py` записывает SHA и
`tree_clean`, а dirty-свидетельство для gate неприемлемо. Шаги не
параллелить: CI использует общий lock и локальные PostgreSQL/Caddy ресурсы.
До live-пакета проверить свободное место командой `df -h /`.

1. Быстрый Rust/DDL фундамент:

   ```sh
   bash scripts/ci.sh --only test,postgres-schema,journal-schema
   ```

   Ориентир: 10–20 минут. Сразу проверить
   `target/ci/evidence/journal-schema.json`, HEAD и `tree_clean=true`.

2. Оба SDK без live-стека:

   ```sh
   bash scripts/ci.sh --only sdk-server-ts,sdk-browser
   ```

   Ориентир: 5–15 минут.

3. PostgreSQL-ignored и org-route acceptance:

   ```sh
   bash scripts/ci.sh --only integration,stage1-gate
   ```

   Ориентир: 15–30 минут.

4. Edge/response-контракты и privacy:

   ```sh
   bash scripts/ci.sh --only caddy,privacy-canary,response-schemas,schemathesis
   ```

   Ориентир: 15–30 минут.

5. Реальные SDK через два ingest:

   ```sh
   bash scripts/ci.sh --only sdk-live
   ```

   Ориентир: 10–20 минут.

6. Совместимость archived N-1 binaries со схемой N:

   ```sh
   bash scripts/ci.sh --only compat
   ```

   Ориентир: 15–30 минут.

7. Полный journal gate запускать **явно** и последним:

   ```sh
   bash scripts/ci.sh --only journal-live
   ```

   `JOURNAL_LIVE_AUTO=0` в `scripts/ci/lib.sh`, поэтому ни один обычный пакет
   его автоматически не включает. Последнее опубликованное время было около
   2617 секунд; для gate закладывать 45–60 минут. После успеха проверить
   `target/ci/evidence/journal-live.json`: тот же HEAD, `tree_clean=true`,
   полный набор red controls и ненулевые live-счётчики.

Суммарный ориентир последовательного пакета: примерно 2–3 часа без повторов и
без времени на исправления. Это план фазы B; в фазе A команды не запускались.

## Находки

### G2-F1 — major — открытое прямое право journal-ролей не имеет получателя

- **Где:** `docs/backlog/stage-2.md:70` и
  `docs/backlog/stage-2.md:695`; контрактное различие описано в
  `docs/adr/0001-durable-ingestion-log.md:1031`.
- **Доказательство:** карточка 2-01 прямо оставляет без получателя
  `ALTER ROLE … SET row_security = off` для `budget_sampler` и
  `ingest_writer`, `LOCK TABLE … ACCESS EXCLUSIVE` для `budget_sampler` на
  `budget_snapshot` и вопрос advisory-функций control plane. В journal
  migrations нет этих `ALTER ROLE` и product `LOCK TABLE`; найденный
  `row_security=off` относится к `SECURITY DEFINER`-функциям, а ADR отдельно
  говорит, что это не доказывает прямое чтение ролями.
- **Почему major:** это открытый privilege/operability контракт durable
  journal. Правило gate требует ноль открытых major, и текст карточки сам
  помечает пункт открытым. Существующие ACL red controls не могут закрыть
  требование, которого нет в policy/DDL.
- **Нужно для закрытия:** назначить владельца и либо реализовать точный DDL с
  положительными и отрицательными session-тестами, либо отдельным ADR изменить
  контракт и затем закрепить новое решение тестом. До этого gate не PASS.

## Итог gate (фаза B)

Фаза B: тесты и шаги CI по таблице «Дыры и частичные покрытия», слияние
[2-40](../backlog/stage-2.md) (права journal-ролей), пакет прогонов на чистом
дереве. Статический инвентарь выше сохранён как снимок фазы A; актуальные
статусы — в таблице ниже. Проверка: чтение diff `main...HEAD`, свидетельств
`target/ci/evidence/*.json`, хвостов логов координатора; CI в этой проверке не
запускался.

### Инвентарь G2-01…G2-38 (после фазы B)

| ID | Статус | Чем закрыто |
|---|---|---|
| G2-01 | закрыто | Real-path `same_event_id_is_independent_across_environments_and_source_classes` (`crates/ingest/tests/real_path/main.rs`), реестр `scripts/ci/ingest_real_path.py` → шаг `journal-live`; коммит `1388dcb25` |
| G2-02 | закрыто | Без изменений фазы B: `journal-live`, `sdk-live` (как в фазе A) |
| G2-03 | закрыто | Без изменений фазы B: `test`, `journal-live` |
| G2-04 | закрыто | Без изменений фазы B: `journal-live`, `sdk-live` |
| G2-05 | закрыто | `scripts/ci/ingest_fixture.py::concurrent_quota_burst` + вызов из `sdk_live.py`; offline `scripts/ci/tests/ingest_fixture_test.py`; коммит `ce488217b`, прогон `sdk-live` на `cd9522c3c` |
| G2-06 | закрыто | Real-path `public_purchase_stays_public_and_revoked_backend_key_stops_within_ttl`; `journal-live`; коммиты `1388dcb25`, `3e8c034f3` |
| G2-07 | закрыто | Пакет прогонов (таблица свидетельств) + этот review: 0 open major; G2-F1 закрыта 2-40 |
| G2-08 | закрыто | Матрица 99 клеток `route × foreign × nonexistent × deleted` (`tests/stage1_gate/inventory.json`, `scenarios.py::not_member_matrix`, offline `inventory_test.py`); шаг `stage1-gate`; коммит `89dd0defe`, фикс грантов `cd9522c3c` |
| G2-09 | закрыто | Без изменений фазы B: `integration` |
| G2-10 | закрыто | Browser G-27 на real ingest: фазы `two-tabs`, `offline-online`, `pagehide-beacon`, `gone-one-tab`, `quota-stop` в `scripts/ci/sdk_live.py` + `sdk/browser/e2e/tracker.live.ts`; коммит `ce488217b`, `sdk-live` на `cd9522c3c` |
| G2-11 | закрыто | `SERVER_TESTS` с 410 и quota в `sdk_live.py`; `sdk/server-ts/test/http.test.ts`; коммиты `ce488217b`, `cd9522c3c` |
| G2-12 | закрыто | Шаг `overload-live` (`scripts/ci/overload_live.py`, peak in-flight/RSS/503+202); unit `crates/ingestion/src/http/tests/overload.rs`, `body_budget.rs` в `test`; коммит `b56f4f8cb`, `overload-live` на `cd9522c3c` |
| G2-13 | закрыто | Без изменений: `postgres-schema` |
| G2-14 | закрыто | Без изменений: `integration`, `postgres-schema` |
| G2-15 | закрыто | Без изменений: `integration` |
| G2-16 | закрыто | Без изменений: `journal-live` |
| G2-17 | закрыто | Без изменений: `journal-live` |
| G2-18 | закрыто | Без изменений: `journal-live` |
| G2-19 | закрыто | Без изменений: `journal-live` |
| G2-20 | закрыто | Без изменений: `journal-live` |
| G2-21 | закрыто | Без изменений: `journal-live` |
| G2-22 | закрыто | Policy `2-40-role-row-security-v1`, миграция `202612060001_journal_role_row_security`, red controls в `journal-schema` / `journal-live`; merge `5a8e1593e` (2-40) |
| G2-23 | закрыто | Без изменений: `test`, `integration` |
| G2-24 | закрыто | Без изменений: `postgres-schema` |
| G2-25 | закрыто | `journal-schema.json`, `journal-live.json` на `8e418cc3e`, `tree_clean=true` |
| G2-26 | закрыто | То же live-покрытие, что G2-11 (`sdk-live`) |
| G2-27 | закрыто (решение) | ADR-0002 §11 — без отдельного runtime-теста |
| G2-28 | закрыто (решение) | ADR-0001 / ADR-0009 — без отдельного runtime-теста |
| G2-29 | закрыто (решение) | ADR-0002 §§10–11, ADR-0004 — без отдельного runtime-теста |
| G2-30 | закрыто | Без изменений: `compat` |
| G2-31 | закрыто | Без изменений: `compat` |
| G2-32 | закрыто | Без изменений: `test` |
| G2-33 | закрыто | Без изменений: `test`, `journal-live` |
| G2-34 | закрыто (решение) | ADR-0010 / ADR-0001; регрессии — `caddy`, `privacy-canary` |
| G2-35 | закрыто | Без изменений: `test` (`journal_s8_test.py`) |
| G2-36 | закрыто | Без изменений фазы B по смыслу; подтверждено на `sdk-live` вместе с G2-05/10/11 |
| G2-37 | закрыто (решение) | ADR-0010; утечки — `privacy-canary` |
| G2-38 | закрыто | Без изменений: `postgres-schema`, `journal-schema` |

Итого после фазы B: **33 закрыто тестом/CI**, **5 закрыто принятым решением
(текст ADR)**, **0 частично**, **0 дыр**.

### Находки

| ID | Severity | Статус | Суть | Получатель |
|---|---|---|---|---|
| G2-F1 | major | **закрыта** | `ALTER ROLE … SET row_security = off` для `budget_sampler` и `ingest_writer`, запрет product `LOCK TABLE` у sampler, red controls и session-проверки | Тикет [2-40](../backlog/stage-2.md) (в `main` `ca61e27d6`, в ветке gate `5a8e1593e`); policy `2-40-role-row-security-v1` в свидетельствах |
| G2-F2 | minor | **открыта** | В `docs/contracts/fixtures/dto/errors.json` для `not_member` указано «Нет доступа к этой организации.»; API отдаёт универсальное «Request could not be completed» (`crates/api/src/error.rs`). Матрица `stage1-gate` и OpenAPI требуют одинаковый код и поля, не фиксированный русский текст — продукт согласован с live-проверками, DTO-образец расходится | Координатор (отдельного тикета этапов 3–4 на выравнивание user-facing `message` в `errors.json` нет; ближайший контакт — контракты при работе над кабинетом 4-xx) |

Других blocking/major/minor по области этапа 2 в review diff и логах не
обнаружено. Принятые риски карточек 2-03/2-29 (поток незнакомых `pid`,
гистерезис квот и т.д.) остаются записанными в ADR/backlog, не как
незакрытые пункты инвентаря G2-01…G2-38.

### Свидетельства (шаги CI)

Логи — каталог scratchpad координатора (абсолютные пути сохранены для
воспроизводимости сессии gate).

| Шаг CI | Коммит | Результат | Лог / JSON |
|---|---|---|---|
| `test`, `postgres-schema`, `journal-schema`, `sdk-server-ts`, `sdk-browser`, `integration`, `caddy`, `privacy-canary`, `response-schemas`, `schemathesis`, `compat` | `8e418cc3e` | ok, failed none | `2-06-pack.log` |
| `journal-schema` (evidence) | `8e418cc3e` | ok, `tree_clean=true`, policy `2-40-role-row-security-v1`, 3 red controls | `target/ci/evidence/journal-schema.json` |
| `journal-live` | `8e418cc3e` | ok, `tree_clean=true`; counts e2 54, e3 33, e3_adapter 33, e4 16, e5 69, e6 47, e7 21, e8 14, runtime 8, ingest-stack 1, executed_red_controls 120 | `target/ci/evidence/journal-live.json`, `2-06-e5.log` |
| `sdk-live` | `cd9522c3c` | ok; G2-05 burst, G2-10/11 browser+server live | `2-06-livefix.log` |
| `overload-live` | `cd9522c3c` | ok; peak_in_flight 54, max RSS 68 MiB (бюджет 256), 46×503 и 46×202, соседний tenant 202 | `2-06-livefix.log` |
| `stage1-gate` | `cd9522c3c` | ok; HTTP 1644 pass; матрица `not_member` 99/99 | `2-06-livefix.log` |

После `cd9522c3c` менялись только `crates/ingest/tests/real_path/*`,
`crates/ingestion/tests/journal_e3/acl.rs`, `journal_e5/pairs.rs` и
`scripts/ci/journal_advisory.py`; они входят в зелёный `journal-live` на
`8e418cc3e` (включая E3 ACL под 2-40 и сетку E5).

### Вердикт

**Gate этапа 2 пройден.**

Критерий выхода ([workflow](../process/workflow.md#стадийный-gate)): 0 blocking, 0
major, каждый пункт G2-01…G2-38 закрыт тестом, шагом CI или принятым решением
ADR. Выполнено: одна прежняя major (G2-F1) закрыта 2-40; инвентарь без «дыр» и
«частично»; пакет свидетельств зелёный на `8e418cc3e` с согласованными JSON.
Единственная зафиксированная minor (G2-F2) не блокирует выход.
