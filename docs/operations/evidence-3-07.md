# Evidence 3-07: эталонный end-to-end, replay и restore

Статус: готово (3-07 S9, 2026-12-10). `e2e-golden` зелёный после исправления D1. Строки с шагом `journal-live` подтверждаются на gate 3-08. Матрицу читает [gate 3-08](../backlog/stage-3.md#3-08-gate-этапа-3).

Документ сводит пункты [карточки 3-07](../backlog/stage-3.md#3-07-эталонный-end-to-end-и-replay) с проверками, которые их доказывают. Финансовую политику он не меняет, ролей и helper не добавляет (R7). Каждая строка матрицы — одно утверждение карточки. У утверждения есть одно из двух:

- **исполняемая проверка** — тест, файл и шаг `scripts/ci.sh`, который её запускает;
- **`NOT_TESTED`** — причина и тикет-владелец.

Карточка сама помечает векторы R2–R7 и 0-37 как «Runtime/MODEL NOT_TESTED». Рантайм приёма восстановления делает [4-07](../backlog/stage-4.md#4-07-retention-backup-restore): `ledger_set_epoch` и `ledger_restore_gap` под настоящим LOGIN, `metrilark restore`, `metrilark ch restore`, rebase и promote. До 4-07 эти команды отвечают «Not implemented (4-07)» (`crates/cli/src/main.rs`), а роли `cp_restore` и `cp_failover` — `NOLOGIN`. Поэтому строки, которым нужен этот рантайм, — `NOT_TESTED` с владельцем 4-07. Обратного gate 3-07 → 2-01 нет.

## Шаги CI

| Шаг | Что запускает |
| --- | --- |
| `test` | `cargo nextest` всего workspace; `metrilark-processing --features test-hooks`; офлайн-тесты `e2e_golden::offline` |
| `integration` | `#[ignore]`-тесты на живых базах, кроме перечисленных в `step_integration` (их запускает `journal-schema`) |
| `postgres-schema` | `scripts/ci/cp_schema.py` → `cp_behavior.quota_contract` (`ledger_set_epoch_e6`, `ordinary_seal_e4`, `ordinary_seal_s5`, `ledger_s7_e7`) |
| `journal-schema` | быстрый журнал: `journal_processing.run` (в т. ч. `cas80_stays_h150_smoke`, `cas_false_leaves_no_bytes` и cycle_live processing), `journal_ledger.run_cycle_live` (cycle_live metering) |
| `journal-live` | все случаи E2 (`journal_e2_*.py`), `journal_ledger.run` под настоящим LOGIN `ledger_journal`, E3–E8 (`journal_e7.py` → `crates/ingestion/tests/journal_e7`) |
| `e2e-golden` | `tests/e2e-golden/run.py` → `e2e_golden::chain::golden_cases_through_the_real_chain` |
| `ci-lib` | `scripts/ci/tests/ci_lib_test.py` |

Строки e2e-golden — исходы прогона с такими же именами (`e2e-golden: PASS <случай> <что>`). Прогоны, на которых матрица зелёная, перечислены [в конце](#прогоны).

## Готово, когда

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| Г1 | Все golden-случаи проходят цепочку ingestion HTTP → журнал → worker → ClickHouse → query API и совпадают с ожиданиями | `report#i` каждого случая: 236 отчётов, ответ целиком без `generated_at` (`report.rs` `compare`); офлайн: `every_golden_report_uses_a_mounted_operation`, `every_filter_echo_is_the_servers` | `e2e-golden`, `test` | исполняемая |
| Г2 | Операции 3-10 без своего golden: `getRangeEstimate` и первое правило `collection.status` портфеля | `range estimate of report#i` (оценка каждого отчёта согласна с golden-ответом отчёта), `report#i with the outcome flush 180 s ago / more than 180 s ago`, итоги `getRangeEstimate agreed with …` и `collection.status check_unavailable in …` (`estimate.rs`, `collection.rs`); офлайн `a_range_estimate_agrees_with_its_report` | `e2e-golden`, `test`, `response-schemas` | исполняемая (3-07 S8). Найденный ею [дефект D1](#найдено-s8) исправлен; прогон 3 зелёный: оценки 276 разрешённых и 3 ограниченных отчётов согласны с golden. Live-тест `the_estimate_of_a_filtered_overview_plans_its_side` (`crates/api/src/reports/http_tests/filtered_budget.rs`) |
| Г3 | Повтор каждого пакета ничего не меняет | `resend[part]` (каждый вход повторно с тем же `received_at`); каждый пакет пишется в ClickHouse дважды разной нарезкой (`every accepted event written 2+ times`); `raw FINAL: one row per accepted identity, ver = …` (`replay.rs` `replay_end`); отчёты и usage после этого — те же golden | `e2e-golden` | исполняемая |
| Г4 | Полный replay журнала с начала (дважды) ничего не меняет | `full_replay_from_start_matches_reference`, `unclean_clickhouse_refuses_start_rollback_replay_no_loss` (`crates/processing/tests/cycle_live/replay.rs`) | `journal-schema` | исполняемая (4-07 S18): после отката курсора worker коммитит пакеты до covered cut как `already_covered` (0 строк, без байтов и сдвига floor); прогон — в полном CI |
| Г5 | Тест входит в `scripts/ci.sh` | `step_e2e_golden`; `ci_lib_test.py::test_heavy_steps_stay_deferred` держит шаг в списке отложенных | `ci-lib` | исполняемая |
| Г6 | SDK в цепочку не входит: тела fixtures идут в HTTP API как есть | `wire.rs` отправляет `inputs[].body` как `RawValue`; `ingest[part]` сравнивает ответ приёма каждого входа целиком | `e2e-golden` | исполняемая |

## R7 source-only PARENT ADJUDICATION

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| R7.1 | Обычное причинное доказательство сохраняет `known_clear` и `qualified_floor_p` | `case_r7_normal_causal_proof` (`scripts/ci/journal_e2_highwater.py`) | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.2 | Регресс часов: строка 11:59 после OLD B 12:00 вне фильтра → `poisoned` | `case_r7_clock_regression_1159_after_old_b12` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.3 | Пол сравнивается с OLD, ретроактивного poison ниже NEW нет | `case_r7_below_new_not_old_floor` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.4 | `poisoned` липкий: устаревший producer, истечение строк (DROP leaf), UPDATE raw тремя ролями, promote | `case_r7_poison_sticky_expiry_and_fork` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.5 | init clear / missing: поддельный INSERT H запрещён, missing и corrupt H → CLOSED, UNKNOWN не очищается здоровым циклом | `case_r7_init_clear_missing` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.6 | Полный gap guard: unavailable → UNKNOWN без записи курсора и байтов | `case_r7_full_gap_unknown` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.7 | ≥3 fork: поддельный receipt, sibling origin, missing edge → CLOSED | `case_r7_lineage_forged_sibling_missing_closed` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.8 | Атомарность повтора, учёт без certificate не идёт | `case_r7_retry_accounting_without_certificate`, `case_commit_retry_stale_rerun_after_crash` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.9 | Producer: полный позиционный префикс от среза; min-pruned shortcut и старая сигнатура запрещены | `case_commit_cas_leader_horizon`, `case_raw_rights_negatives` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.10 | CP mint: ordinary 12:34 → 12; 13, archive и bootstrap — `no_certificate` | `ordinary_seal_e4` (`scripts/ci/cp_behavior.py`) | `postgres-schema` | исполняемая |
| R7.11 | CP40h/J30h: полное почасовое покрытие J30h внутри 40h | `case_r5_cp40h_j30h_full_hourly` (`journal_e2_hourly.py`) | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R7.12 | Сбой между commit CP и зеркалом в журнал | e2e: `ledger crashed and caught up: […AfterCommit…]` + `usage[part] ledger`; `mirror_writes_only_after_commit_and_purges_old_history` (`crates/metering/tests/cycle_live`) | `e2e-golden`, `journal-schema` | исполняемая |
| R7.13 | Снимок CP до poison + истечение строк + PITR | `a_cp_snapshot_from_before_the_poison_does_not_clear_it` в `restore_r7_parent_adjudication_vectors` (`crates/ops/src/restore/core/adjudication_tests.rs`): H `poisoned` и пустой истёкший суффикс → `NotKnownClear` | `test` | исполняемая на модели решения (чистая функция `decide`); снимка и PITR control plane в стенде нет |
| R7.14 | Настоящая потеря ROW+MARKER при ≥3 fork | `a_fork_chain_needs_every_edge_proven` в `restore_r7_parent_adjudication_vectors` (`adjudication_tests.rs`): цепочка из трёх fork с одним недоказанным ребром при чистых H и суффиксе → `UnprovedEdge`; три доказанных ребра проходят | `test` | исполняемая на модели (ребро задаёт флаг; потерю ROW+MARKER тест не воспроизводит) |
| R7.15 | Recovery до шага 9 и reuse 4-08: весь сохранённый суффикс после covered cut | — | — | `NOT_TESTED`: рантайма recovery нет. Владелец 4-07 (reuse — 4-08) |
| R7.16 | FIRST HEALTHY LIVE CP40h/J30h на настоящем producer → 16 positive | `cp40h_journal30h_full_hourly_reaches_step_16` в `restore_verify_hourly_evidence_vectors` (`crates/ops/src/restore/core/hourly_evidence_tests.rs`): 40 часов поправок, `Verify15::Pass` разрешает unpause | `test` | исполняемая на модели (сертификат `NormalProducer` задан тестом, настоящего producer нет) |

## R6 four fixes

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| R6.1 | `ledger_set_epoch`: точный повтор, конфликт операции, CAS источника; `sealed_until` и usage не меняются; прямой UPDATE provenance запрещён | `ledger_set_epoch_e6` (`cp_behavior.py`; вызов через `SET SESSION AUTHORIZATION` и GRANT fixture, не настоящий LOGIN) | `postgres-schema` | исполняемая |
| R6.2 | `ledger_restore_gap`: только 7-аргументный вызов, proof обязателен, граница из хранимого `ordinary_until`, точный повтор до проверки живого счёта, без двойной корректировки, нарушенный certificate → CLOSED | `ledger_s7_e7` → `s7_restore_gap` | `postgres-schema` | исполняемая |
| R6.3 | Archive `sealed_until` никогда не выпускает ordinary bound | `ordinary_seal_e4`, `ordinary_seal_s5` | `postgres-schema` | исполняемая |
| R6.4 | `WindowConsistency` — только `VerifiedSeed` или `NotApplicable`; почасовое `Covered` обязательно | `verified_seed_requires_window_total_match_not_hourly_fold`, `not_applicable_rejects_new_seed_or_identity_drift`, `covered_hours_gate_blocks_unavailable_even_with_na` (`crates/metering/src/window_consistency.rs`); `case_r5_window_not_applicable_or_unavailable` | `test`, `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R6.5 | Итоги засева CP не почасовое доказательство; исключение restore gap на стороне ClickHouse | `cp_seed_totals_are_not_used_as_hourly_evidence_side`, `restore_gap_exclusion_applies_on_clickhouse_side` (`crates/metering/src/reconcile.rs`) | `test` | исполняемая |
| R6.6 | `organization_scope` All/One на журнальной стороне; новая активация — `folded_only` | `case_r5_scope_all_one`, `case_r5_two_seeds_generation` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R6.7 | Нижний источник ordinary CP берётся до первого restore; типизированный receipt цикла переиспользуется | `advanced_seal_requires_the_same_archive_receipt_on_capture_and_replay` (`crates/ops/tests/restore_step9_live/archive_resume.rs`, `#[ignore]`) — часть: тот же receipt при снимке и replay | `integration` (по запросу) | `NOT_TESTED` в обычном прогоне: тест идёт только по запросу. Владелец 4-07 |
| R6.8 | `seed_gap_actuals` тем же readonly-потребителем worker-host | `prearchive_seal_and_worker_actuals_require_the_same_unbroken_cursor`, `worker_reads_an_exact_hourly_cut_without_credits_or_foreign_access` (`crates/ops/tests/restore_step9_live.rs`, `#[ignore]`: снимок под логином `ledger_writer`, `cp_restore` его не читает); модельный `seed_gap_actuals` — `ordinary_tests.rs` | `integration` (по запросу) | `NOT_TESTED` в обычном прогоне: живые тесты идут только по запросу. Владелец 4-07 |
| R6.9 | `organization_scope` запроса restore: пустой B, непустой A, чужой scope CP, повтор со сменой scope, без One → All | `the_scope_is_bound_exactly` в `restore_r6_vectors` (`crates/ops/src/restore/core/ordinary_tests.rs`): пустой `One(B)` не `All`, непустой A под `One(B)`, чужой scope CP, повтор со сменой scope → отказы | `test` | исполняемая на модели |
| R6.10 | Live e1 PITR без засева → 16; смена epoch без маркера → отказ | `live_unchanged_journal_needs_no_seed_but_hours` в `restore_verify_hourly_evidence_vectors` (`hourly_evidence_tests.rs`): без засева проходит по часам; смена epoch без маркера → `NotApplicablePreconditions`; без тела → `MissingBody` | `test` | исполняемая на модели (PITR control plane в стенде нет) |
| R6.11 | `ledger_set_epoch` и `ledger_restore_gap` под настоящим LOGIN `cp_restore`/`cp_failover` | `restore_entrypoint_rebases_ledger_under_cp_failover` (`crates/ops/tests/rebase_live/main.rs`, `ledger_set_epoch` под `cp_failover`); `ledger_restore_gap_actual_login_dispatch` (`crates/ops/tests/restore_step9_live.rs`: `cp_failover` отказ 42501, `cp_restore` доходит до тела); оба `#[ignore]` | `integration` (по запросу) | `NOT_TESTED` в обычном прогоне: идут только по запросу. Владелец 4-07 |

## R4 checkpoint-only projection

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| R4.1 | Теги `bootstrap_bottom`/`known`/`restored_missing`, парные Nullable и инварианты NULL; частичный NULL, неизвестный тег, чужой origin отклоняются | `bootstrap_bottom_all_null_tuple`, `known_requires_positive_pair_and_timestamp`, `restored_missing_keeps_null_accepted_at`, `reject_partial_null_and_unknown_tag`, `foreign_origin_rejected_on_decode` (`crates/processing/src/checkpoint/mod.rs`) | `test` | исполняемая |
| R4.2 | RowBinary producer/reader без потерь | `roundtrip_row_preserves_all_tags`, `checkpoint_rowbinary_bytes_roundtrip`; на настоящем ClickHouse — `checkpoint_rowbinary_roundtrip_all_tags` (`crates/processing/tests/ch_write_live.rs`) | `test`, `integration` | исполняемая |
| R4.3 | INSERT checkpoint ≤ 5 с даже у пустого цикла, до PG CAS; сбой между checkpoint и CAS | `batch::tests::defaults_match_adr_and_validate` (`EMPTY_CHECKPOINT` = 5 с); `run_once_journal_ch_bottom_empty_advance_and_crash_replay`; `crash_between_checkpoint_and_cas_replay_keeps_sums`; e2e `worker stopped before the CAS` (остановка `Checkpoint`) и `3 days without input: empty cycles reach …` | `test`, `journal-schema`, `integration`, `e2e-golden` | исполняемая |
| R4.4 | Всё пустое → первый 101 | `case_commit_bottom_to_first101` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R4.5 | `restored_missing` без придуманного времени; следующая настоящая строка → `known` | `case_commit_restored_missing_marker`; `restored_missing_keeps_tuple_omits_time`, `bottom_shape_has_no_lower_tuple_or_time_predicate` (`crates/processing/src/journal/read.rs`) | `journal-live`, `test` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R4.6 | Restore, который порождает `restored_missing` | `restore_rollback_takes_the_ledger_when_it_is_lower_and_claims_no_time` (`crates/ops/src/restore/clickhouse/rollback_tests.rs`): ledger ниже checkpoint → `RestoredMissing`, без `accepted_at` и `processed_until` | `test` | исполняемая на плане отката (чистая функция `plan_rollback`) |

## R3 receiving E2E

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| R3.1 | 2 fork H90/S110, restore_floor 110 > H: cleanup 110 запрещён, следующий capture S110; после H 110 — разрешён | `restore_floor_above_h_blocks_until_h_catches_up` (`crates/ingestion/tests/journal_e7`; restore_floor ставит UPDATE fixture, не restore) | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R3.2 | Отстающий ledger, два fork, sibling/missing/unknown edge запрещают cleanup | `lagging_ledger_keeps_the_later_row`, `two_forks_allow_a_bounded_delete`, `sibling_edge_denies_cleanup`, `missing_edge_denies_cleanup`, `unknown_from_commit_processing_denies_cleanup` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R3.3 | NULL-safe пустой CAS | `cas_false_leaves_no_bytes` (`scripts/ci/journal_processing.py`) | `journal-schema` | исполняемая |
| R3.4 | Гранты первого потребителя журнала проверяются настоящим LOGIN | `journal_ledger.run` (LOGIN `ledger_journal`, allow/deny); точный ACL журнала | `journal-live`, `journal-schema` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R3.5 | Пустой журнал → первый цикл у worker, ledger и sampler | каждый golden-случай начинается на пустом журнале: `raw[part]`, `usage[part] ledger`, `usage[part] quota_usage` | `e2e-golden` | исполняемая |
| R3.6 | Остановленный worker, состаренная история, unpause на настоящем restore | — | — | `NOT_TESTED`: соответствие `restore_pause_gates_live.rs` строке не подтверждено. Владелец 4-07 |
| R3.7 | Pending received115 — только в образе после promote | `restore_r2_identity_vectors` (`crates/metering/src/restore_position/vectors.rs`): `suffix_covers_received` — S до promote с received115 → `SuffixMismatch`, S после promote проходит | `test` | исполняемая на модели |
| R3.8 | Порядок restore: шаг 7 hold → шаг 8 promote, H/S, reserve, CAS CP, зеркало, readback, publish → шаг 11 admission | `step8_rechecks_the_pending_lineage_and_readback_before_publish` (`crates/ops/tests/rebase_live/reservation.rs`, `#[ignore]`) — часть: шаг 8 до publish | `integration` (по запросу) | `NOT_TESTED` в обычном прогоне: порядок всех шагов одним тестом не проверен. Владелец 4-07 (runbook — 4-08) |
| R3.9 | Capture: первый 101 и негативы provenance CP под настоящим LOGIN | — | — | `NOT_TESTED`: роли restore `NOLOGIN`. Владелец 4-07 |

## R2 E2E vectors

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| R2.1 | CAS80 после restore сохраняет H150 | `case_commit_h_monotone_cursor_rewind`, `cas80_stays_h150_smoke` | `journal-live`, `journal-schema` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R2.2 | Parent fallback отклоняется | `case_evidence_v1_closed_shape` (`journal_e2_allocator.py`: `parent_inventory`, `restore_floor` как certificate, surviving ≠ H) | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R2.3 | Цепочка из ≥3 fork; конфликт цикла | `case_three_fork_chain`, `case_commit_cycle_conflict` | `journal-live` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| R2.4 | Rebase CP атомарен и повторяем, usage и sealed не меняются | `ledger_set_epoch_e6` (целевая позиция задаётся fixture, не вычисляется) | `postgres-schema` | исполняемая |
| R2.5 | Зеркало и readback журнала | `mirror_writes_only_after_commit_and_purges_old_history` | `journal-schema` | исполняемая |
| R2.6 | H150/purge100/restore J50: raw100 в ClickHouse сохраняется | `restore_r2_identity_vectors` (`crates/metering/src/restore_position/vectors.rs`): `monotone_highwater` — H150 после DROP100, J50, CAS80 → `HighwaterRegressed`; `raw_fate` — raw100 при H150 `Keep` | `test` | исполняемая на модели |
| R2.7 | После promote received115 входит, устаревший pre-S — нет | `restore_r2_identity_vectors` (`crates/metering/src/restore_position/vectors.rs`): `suffix_covers_received` (S110 без 115 → `SuffixMismatch`, S110/115 проходит) | `test` | исполняемая на модели |
| R2.8 | H90/S110, мёртвый parent, mixed100: identity replay только при доказательстве каждого ребра | `restore_r2_identity_vectors` (`crates/metering/src/restore_position/vectors.rs`): `identity_replay_allowed` — два ребра `ExactNoLoss` проходят; `DeadParentOnly`, `Unknown`, пустой список → `ExposureUnproven` | `test` | исполняемая на модели |
| R2.9 | Граница нового child > max(H, S), в том числе H > S после rewind | `seam_frontier_and_floor` в `restore_rebase_seam_vectors` (`crates/metering/src/restore_position/vectors.rs`) — часть: `check_child_frontier` по верхней позиции среза (S110 → кадр 111, пустой S при C90 → кадр 90 отказ) | `test` | `NOT_TESTED` для «H > S после rewind»: срез знает только C и S (S > C по построению), отдельной H выше C модель не хранит. Владелец 4-07 |
| R2.10 | Нет успеха полного RTO при отрицательном доказательстве | — | — | `NOT_TESTED`: restore нет. Владелец 4-07 (учения — 5-03) |

## Final review seam 0-37

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| F.1 | Rebase по кускам: C90/S110/p150 → 110; p105 → 90; p < C без изменений; worker min после независимой нормализации | `e7_restore_min_c90_s110_p150_to_110`, `e7_restore_min_p105_to_90`, `e7_worker_min_after_normalize` (`crates/processing/tests/e7_unit.rs`); `restore_rebase_seam_vectors` (p150 → 110, p105 → 90, p < C без изменений, без clamp к C), `restore_checkpoint_rebase_vectors` (worker min после независимой нормализации) (`crates/metering/src/restore_position/vectors.rs`). Чистые функции | `test` | исполняемая |
| F.2 | `restore_floor` — не processed certificate без receipts предков; зеркало после rebase берёт origin child | `seam_frontier_and_floor` (`restore_floor_requires_processed_ancestry(false)` → `RestoreFloorNotCertificate`) в `restore_rebase_seam_vectors`; `restore_checkpoint_rebase_vectors` (`mirror_after_rebase`: origin child, новая epoch, нормализованная позиция) (`crates/metering/src/restore_position/vectors.rs`) | `test` | исполняемая |
| F.3 | Негативы: clamp C с двойным ledger, поддельный CAS110 при 100 в работе, unknown/mixed coverage → CLOSED на рантайме | `restore_rebase_seam_vectors` и `seam_cut_refusals` (`crates/metering/src/restore_position/vectors.rs`) — часть: clamp C и unknown/mixed coverage → `CoverageClosed` | `test` | `NOT_TESTED` для «поддельный CAS110 при 100 в работе»: такого вектора нет. Владелец 4-07 |
| F.4 | Тела доказательств вне PGDATA: manifest, count, size, digests; полная копия до ELIGIBLE, readback до promote; hash-only, missing, corrupt, cap, no-space → CLOSED; старое тело переживает retention | `seam_cut_refusals` (`crates/metering/src/restore_position/vectors.rs`) — часть: cap, no-space, обрезанное тело, расхождение числа строк → `ProofClosed` | `test` | `NOT_TESTED`: manifest, digests, полная копия до ELIGIBLE, readback и сохранность тела при retention не проверены. Владелец 4-07 |
| F.5 | Граница next-xid child строго > max(H.txid, S.txid); ClickHouse берёт замороженный срез | `seam_frontier_and_floor` (`crates/metering/src/restore_position/vectors.rs`) — часть: кадр child строго выше верхней позиции среза | `test` | `NOT_TESTED` для «ClickHouse берёт замороженный срез» и самой H.txid. Владелец 4-07 |
| F.6 | Отрицательный контроль «min до normalization» пропускает строки и ловится | `e7_min_before_normalization_negative` (`crates/processing/tests/e7_unit.rs`) проверяет только отказ библиотеки (`min_raw_before_normalization` всегда `Err`); `restore_checkpoint_normalizes_each_side_before_min` (`crates/ops/src/restore/clickhouse/checkpoint_tests.rs`) показывает порядок «нормализация, затем min», но не вектор, где неверный порядок теряет строки | — | `NOT_TESTED`: потерю строк при min до normalization ни один тест не показывает. Владелец 4-07 |

## Review fix 0-37

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| V.1 | Кортеж checkpoint/курсора привязан к `dataset_id` + `activation_id`; чужой origin отклоняется до сравнения | `foreign_origin_rejected_on_decode`, `e7_unbound_origin_closed` (`crates/processing/tests/e7_unit.rs`), `restore_checkpoint_rebase_vectors` (чужой, sibling и child origin → `OriginClosed`) | `test` | исполняемая |
| V.2 | Unbound/foreign/sibling с одинаковыми epoch/txid/seq → CLOSED | `case_commit_unbound_foreign_sibling_closed`; `foreign_epoch_stops_without_cp_dml` | `journal-live`, `journal-schema` | исполняемая, подтверждается на gate 3-08 (`journal-live` в прогоне 2 не дошёл до случаев) |
| V.3 | Accepted identity и `ver` неизменны | `raw FINAL: one row per accepted identity, ver = INT64_MAX − journal_seq` (`replay.rs` `replay_end`) | `e2e-golden` | исполняемая |
| V.4 | До admission: заморозка fork/provenance и своя нормализация ledger; поздний restore ClickHouse не задерживает ingestion | `promote_with_unreachable_copy_opens_and_keeps_deletions_waiting` (`crates/ops/tests/failover_run_live.rs`, `#[ignore]`) — часть: недоступная копия не задерживает открытие API | `integration` (по запросу) | `NOT_TESTED` в обычном прогоне; заморозка fork/provenance и нормализация ledger — не этим тестом. Владелец 4-07 (runbook — 4-08) |

## Positive lost-tail membership/coverage

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| L.1 | Скалярный MAX не разрешает DELETE raw: рестарт от MAX уцелевших позиций теряет ровно сброшенные строки, membership это ловит | `control: restart from the raw MAX misses <day>` в 24, 35, 52 (`replay.rs` `wrong_max_control`); офлайн `raw_membership_catches_a_lost_and_an_extra_row` | `e2e-golden`, `test` | исполняемая |
| L.2 | Сохранённые строки ClickHouse на месте; нечистый старт → отказ с планом от checkpoint перекрытия; журнал от плана возвращает каждую потерянную строку | `24-dst-comparison power loss: … the worker refuses to start with the overlap checkpoint as plan, whose journal read returns every lost row …` (`faults_runtime.rs` `power_loss`); `overlap_checkpoint_plan_reads_clickhouse_rows` | `e2e-golden`, `integration` | исполняемая |
| L.3 | Применение плана: откат курсора и replay без потерь | `unclean_clickhouse_refuses_start_rollback_replay_no_loss` (`crates/processing/tests/cycle_live/replay.rs`): нечистый ClickHouse отказывает старту с планом, строка потеряна, курсор откатан, replay вернул её без двойного счёта | `journal-schema` | исполняемая; курсор откатывает harness (`rewind_cursor_to`), код отката restore проверен отдельно (`rollback_tests.rs` на модели, `restore_cursor_rollback_live` по запросу) |
| L.4 | xid100 в работе на срезе, уцелевший 110, поздний commit 100 — только потерянный хвост; prefix110/first new120 не доказательство | `restore_lost_tail_deletes_only_above_c_outside_s` (`crates/ops/src/restore/clickhouse/lost_tail_tests.rs`) — часть: при C90/S110 удаляются 100 и 150, остаются 80 и 110 | `test` | `NOT_TESTED` для «prefix110/first new120 не доказательство»: такого вектора нет. Владелец 4-07 |
| L.5 | Строка, потерянная по retention журнала 72 ч / 8 ГиБ, сохраняется; неполное покрытие → INCOMPLETE/CLOSED без успеха RTO | `restore_r2_identity_vectors` (`raw_fate`: строка ≤ C сохраняется, даже если журнал её уже сбросил), `seam_cut_refusals` (unknown/mixed coverage → `CoverageClosed`) (`crates/metering/src/restore_position/vectors.rs`) — часть | `test` | `NOT_TESTED` для «без успеха RTO» (см. R2.10). Владелец 4-07 |
| L.6 | Положительный contiguous prefix lost150 → new120 при полных замороженных inventory | `restore_rebase_seam_vectors` (`crates/metering/src/restore_position/vectors.rs`): p150 при S{110, 120} → 120; отказы при неполном покрытии — `seam_cut_refusals` (`CoverageClosed` для unknown/mixed) | `test` | исполняемая на модели |

## Обязательный receiving coverage gap 0-37

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| G.1 | Дедупликация accepted identity в ClickHouse и ledger на настоящей цепочке | `resend[part]`, `raw FINAL: one row per accepted identity …`, `every accepted event written 2+ times`, `usage[part] ledger` | `e2e-golden` | исполняемая |
| G.2 | Настоящие сбои: запись raw → checkpoint → CAS; транзакция usage + курсор ledger | `worker stopped before the CAS: {Raw, BeforeCheckpoint, Checkpoint}`, `ledger crashed and caught up: [BeforeCommit, AfterCommit…]`, итог `all cases every injection fired: …` (`faults.rs`); `stop_between_raw_checkpoint_cas_keeps_final_sums` | `e2e-golden`, `journal-schema` | исполняемая |
| G.3 | Ledger сохраняет свой транзакционный курсор и usage | `replay_of_same_tail_does_not_change_usage` | `journal-schema` | исполняемая |
| G.4 | Known без `accepted_at`: первый цикл без отсечения по времени | `e7_known_without_accepted_at_skips_time_pruning` (`crates/processing/tests/e7_unit.rs`) | `test` | исполняемая |
| G.5 | CH позади, ledger позади и равны — с обеими восстановленными позициями; rebase на каждом fork, затем worker min под leader lock | `restore_entrypoint_rebases_ledger_under_cp_failover`, `restore_entrypoint_refusals_leave_the_cursor`, `restore_entrypoint_mirrors_the_rebased_cursor_on_journal` (`crates/ops/tests/rebase_live/main.rs`, `#[ignore]`) — часть: rebase ledger | `integration` (по запросу) | `NOT_TESTED` в обычном прогоне; сторона ClickHouse и worker min под leader lock живыми тестами не проверены. Владелец 4-07 |
| G.6 | Потерянный хвост xid150 → новый xid120 | `restore_rebase_seam_vectors`: p150 при S{110, 120} → 120, не 90 и не 110 | `test` | исполняемая на модели |
| G.7 | Непокрытый retention — явный gap/restore; unknown/sibling lineage на restore → CLOSED | `restore_step14_writes_data_gap_per_break` (`crates/ops/tests/ch_restore_cp_live.rs`, `#[ignore]`: `data_gaps` по разрыву под `cp_restore`); `restore_entrypoint_refusals_leave_the_cursor` (чужой origin → `OriginClosed`) | `integration` (по запросу) | `NOT_TESTED` в обычном прогоне: идут только по запросу. Владелец 4-07 |

## Остальные пункты карточки

| № | Утверждение | Проверка | Шаг | Статус |
| --- | --- | --- | --- | --- |
| C1 | Иная нарезка пакетов не меняет точное membership, отчёты и usage; cursor/epoch не identity | пакеты 100 (до CAS) и 7 (commit) в каждом цикле `catch_up`; `raw FINAL: one row per accepted identity …`; golden-отчёты и `usage[part]` | `e2e-golden` | исполняемая |
| C2 | Два полных replay журнала | `full_replay_from_start_matches_reference`, `unclean_clickhouse_refuses_start_rollback_replay_no_loss` (`crates/processing/tests/cycle_live/replay.rs`) | `journal-schema` | исполняемая (4-07 S18): после отката курсора worker коммитит пакеты до covered cut как `already_covered` (0 строк, без байтов и сдвига floor); прогон — в полном CI |
| C3 | Отрицательный контроль wrong MAX | L.1 | `e2e-golden` | исполняемая |
| C4 | Отрицательный контроль min до normalization | `e7_min_before_normalization_negative`, `restore_checkpoint_normalizes_each_side_before_min` (см. F.6) | — | `NOT_TESTED`: см. F.6. Владелец 4-07 |
| C5 | Harness по fixtures/README: заведение в базе, часы `received_at`/worker/query, соль, `ip: null`, порядок и M | цепочка; `N visitor salts are their zone's fixed salt` в каждом случае; офлайн `clocks_never_go_back_inside_a_case`, `equal_instants_send_inputs_before_reports` | `e2e-golden`, `test` | исполняемая |
| C6 | Приём целиком, `flags` в raw, отчёты без `generated_at` | `ingest[part]`, `raw[part]`, `report#i` | `e2e-golden` | исполняемая |
| C7 | `expected.usage` против ledger и `quota_usage` по среде и месяцу UTC | `usage[part] ledger`, `usage[part] quota_usage`; офлайн `usage_compares_every_count_of_every_row`, `every_usage_month_is_read_once_after_its_last_input` | `e2e-golden`, `test` | исполняемая |
| C8 | billable по `16-populations` | `16-populations usage[0] ledger`, `usage[0] quota_usage` | `e2e-golden` | исполняемая |
| C9 | ADR-0006 «Проверка» п. 1: пакет 2–3 раза разной нарезкой | `every accepted event written 2+ times` | `e2e-golden` | исполняемая |
| C10 | п. 2: остановка после INSERT raw и после checkpoint до CAS | G.2 | `e2e-golden` | исполняемая |
| C11 | п. 2: сбой между партициями одной вставки; SIGKILL процесса worker | — | — | `NOT_TESTED`: failpoint дробления вставки нет, сбои — in-process. Владелец 5-03 («Сбой worker») |
| C12 | п. 3: рестарт ClickHouse во время INSERT; потеря питания → отказ старта | `16-populations ClickHouse restarted during repeated INSERTs: …, cursor still, startup gate clean`; `24-dst-comparison power loss: …`; итог `ADR-0006 «Проверка» runtime injections ran` | `e2e-golden` | исполняемая |
| C13 | п. 3: откат курсора и replay после потери питания | `unclean_clickhouse_refuses_start_rollback_replay_no_loss` (`crates/processing/tests/cycle_live/replay.rs`) | `journal-schema` | исполняемая: потеря питания смоделирована удалением строки мутацией, курсор откатывает harness; настоящая потеря — `24-dst-comparison` (`e2e-golden`, L.2) |
| C14 | п. 4: полный replay журнала с начала | `full_replay_from_start_matches_reference`, `unclean_clickhouse_refuses_start_rollback_replay_no_loss` (`crates/processing/tests/cycle_live/replay.rs`) | `journal-schema` | исполняемая (4-07 S18): после отката курсора worker коммитит пакеты до covered cut как `already_covered` (0 строк, без байтов и сдвига floor); прогон — в полном CI |
| C15 | п. 5: сборщик падает до, посреди и после `REPLACE PARTITION` | `day builder crashed and ran again: […]` | `e2e-golden` | исполняемая |
| C16 | п. 6: `clickhouse-backup` → DROP → `metrilark ch restore`; копия с checkpoint впереди raw | `restore_registry_pass_clears_copy_before_deletion_and_stale_cleanup`, `restore_lost_tail_rebuild_and_gap_queries_run` (`crates/ops/tests/ch_restore_live.rs`, `#[ignore]`); `restore_cursor_rollback_*` (`restore_cursor_rollback_live.rs`, `#[ignore]`) | `integration` (по запросу) | `NOT_TESTED` (две строки `faults_runtime::NOT_TESTED`): в обычном прогоне нет, сценарий «backup → DROP → `ch restore`» целиком не воспроизведён. Владелец 4-07 |
| C17 | п. 7: `SYSTEM STOP MERGES`, затем `OPTIMIZE FINAL` | `report#i after OPTIMIZE FINAL` | `e2e-golden` | исполняемая |
| C18 | п. 8: удаление проекта и ключа во время replay и пересборки | `deletion_during_ingest_then_replay_returns_nothing` (`crates/worker/tests/deletion_e2e_live/main.rs`; `#[ignore]`, идёт из `journal-schema` через `scripts/ci/deletion_e2e.py`) — часть: проект удалён, replay возвращает 0 строк | `journal-schema` | `NOT_TESTED` (две строки `faults_runtime::NOT_TESTED`): удаление посреди replay и посреди пересборки дня, удаление ключа с restore копии не проверены. Владелец 4-06 |
| C19 | п. 9: golden-снимок RowBinary при той же `mapping_v` | `journal records N−1 and N: …, raw rows are their mapping` в каждом случае и итог compat (`compat.rs`); офлайн `frozen_journal_records_map_as_in_n_minus_1` | `e2e-golden`, `test` | исполняемая |
| C20 | п. 10: два проекта с одинаковыми `event_id`/`visitor_id` | `report#i of a twin project with the same event_id and visitor_id`, `twin project: … raw rows with the case's event_id and visitor_id`, итог runtime | `e2e-golden` | исполняемая |
| C21 | п. 11: restore после promote с открытым окном деградации | — | — | `NOT_TESTED` (`faults_runtime::NOT_TESTED`). Владелец 4-07 |
| C22 | п. 12: смена `metrics_v` — замороженные дни с пометкой версии | `report#i with markers of metrics_v 0: legacy days …` в 51 и 53, итог runtime | `e2e-golden` | исполняемая |
| C23 | п. 12: настоящий rebuild `metrics_v = 2` | — | — | `NOT_TESTED` (`faults_runtime::NOT_TESTED`). Владелец 4-06 |
| C24 | п. 13: пустой цикл worker | `3 days without input: empty cycles reach …, days[part] built` | `e2e-golden` | исполняемая |
| C25 | п. 14: карантин: 3 попытки, деление пакета, предохранитель, переобработка | `bisect_quarantines_bad_row_advances_cursor`; `bisect_isolates_faulted_row_into_quarantine`, `adr0006_check_14_reprocess_matches_direct_mapping`, `reprocess_crash_after_insert_then_retry_keeps_final_sum`; `e5_*` (`crates/processing/tests/e5_unit.rs`) | `journal-schema`, `integration`, `test` | исполняемая (не через golden-цепочку) |
| C26 | Property-based против эталонной модели `fixtures/checks/` | `property seed 30709: 8 random streams, … against the reference model` | `e2e-golden` | исполняемая |
| C27 | Побайтное сравнение usage после каждой инъекции | `usage[part] ledger`/`quota_usage` каждого случая после всех инъекций S4–S5 | `e2e-golden` | исполняемая |
| C28 | Записи журнала N−1 читает worker N | C19 | `e2e-golden`, `test` | исполняемая |
| C29 | Бинарник worker N−1 против записей N | — | — | `NOT_TESTED` (`faults_runtime::NOT_TESTED`, тега релиза нет). Владелец 5-03 |

## Итог матрицы

| | Строк |
| --- | --- |
| Исполняемые | 85: 68 из прогонов (зелёные 47, Г2 — после исправления D1; 21 строка с шагом `journal-live` подтверждается на gate 3-08, см. «Прогоны»), Г4, C2, C14 (4-07 S18) и 14 строк, сверенных с существующими тестами 2026-12-20 (12 на моделях и планах в шаге `test`: R7.13, R7.14, R7.16, R6.9, R6.10, R4.6, R3.7, R2.6–R2.8, L.6, G.6; L.3 и C13 в `journal-schema`) |
| `NOT_TESTED`, владелец 4-07 | 21: у части строк названы тесты, которые идут только по запросу (`#[ignore]`, отложенный шаг) или проверяют строку частично |
| `NOT_TESTED`, владелец 4-06 | 2 |
| `NOT_TESTED`, владелец 5-03 | 2 |
| Всего | 110 |

«Исполняемая на модели» — обычный тест шага `test` на чистой функции или библиотеке модели; сама процедура restore им не запускается (у старых строк это же пишется как «Чистые функции»).

Строки `NOT_TESTED` в выводе прогона `e2e-golden` (7 штук, `faults_runtime::NOT_TESTED`) — это C16 (×2), C18 (×2), C21, C23, C29; в прогонах 1 и 3 ниже их было 8, пока C13 не закрыли; офлайн-тест `not_tested_rows_name_a_reason_and_an_owner` требует у каждой причину и владельца.

**Полный replay (Г4).** Пункт «Готово, когда» «Полный replay … ничего не меняет» исполняемо закрыт только для повтора пакетов (Г3). Полный replay журнала с начала передан 4-07 решением координатора 2026-12-10: [пункт «Передано из 3-07 S9» карточки 4-07](../backlog/stage-4.md#4-07-retention-backup-restore), тест «нечистый ClickHouse → отказ старта → откат курсора → replay без потерь».

## Найдено S8

**D1. `getRangeEstimate` разрешает период, который отчёт отклоняет (51#0, 51#3).** Обзор с фильтром `prop:variant:is:<значение>` за 2026-11-12 (раньше `raw_floor_date` 2026-11-14) по golden отвечает 422 `raw_not_retained`, а оценка с тем же запросом — `allowed: true`, `route: aggregates`. Разбивка с тем же фильтром (51#1) согласована.

- Корень: путь обзора с фильтром выбирается **по данным**. `plan_side` (`crates/api/src/reports/filtered_overview.rs`) читает `agg_dim_daily` и уходит в raw, если значение фильтра в дневном хвосте и `AggregateFilter::aggregate_day` не отвечает; день раньше `raw_floor_date` даёт `raw_not_retained`. Оценка берёт путь только **по форме** (`overview_route` → aggregates, `crates/query/src/report_route.rs`) и читает лишь маркеры `agg_day`.
- Противоречие контракта: OpenAPI `getRangeEstimate` обещает и «тот же код вернёт сам отчёт» (`RangeEstimate.limit_reason`), и «на пути `aggregates` нет `raw_not_retained`»; golden 51 требует `raw_not_retained` у обзора, который по форме идёт по агрегатам.
- **Исправлено в 3-07 (решение координатора, принцип S5-2: оценка предсказывает решение самого отчёта).** Обзор и оценка зовут одну функцию `plan_current_side` (`crates/api/src/reports/filtered_overview.rs`): план текущей стороны по маркерам `agg_dim_daily`, затем `raw_not_retained` для стороны, читаемой raw целиком, и бюджет её дней raw. Оценка зовёт её для обзора с фильтром (`crates/api/src/reports/estimate_overview.rs`). У стороны raw целиком `route = raw`. Отказ прошлого периода остаётся `errors[comparison]` отчёта и оценку не меняет. OpenAPI `getRangeEstimate` теперь говорит: «тот же `limit_reason` и `allowed_period`, что у отчёта в тот же момент»; `frontend/src/lib/api/schema.gen.ts` перегенерирован. Тесты: исходы `range estimate of report#0/#3` случая 51 (`raw_not_retained`) и live-тест `the_estimate_of_a_filtered_overview_plans_its_side`: разрешено, `range_too_large` и `raw_not_retained` на стороне raw, агрегатная сторона разрешена. Ни проверка, ни golden не ослаблялись.

## Прогоны

Все прогоны — ветка `t/3-07-s89` (от main `dd0b2360b`), 2026-12-09…10, под общим `/tmp/metrilark-ci.lock`.

**Прогон 1** (`scripts/ci.sh --only fmt,clippy,test,e2e-golden`, коммит `766ea8ee0`):

| Шаг | Итог |
| --- | --- |
| `fmt` | ok |
| `clippy` | ok |
| `test` | ok, 102 с |
| `e2e-golden` | FAILED, 594 с: 2052 passed, 2 failed, 8 not tested. Оба FAIL — новая проверка S8 `range estimate of report#0/#3` случая 51 (D1). `NOT_TESTED` — восемь строк `faults_runtime` с владельцами (см. «Итог матрицы») |

**Прогон 2** (`scripts/ci.sh --only ci-lib,postgres-schema,journal-schema,integration,journal-live`, коммит `679cf2b7e`):

| Шаг | Итог |
| --- | --- |
| `postgres-schema` | ok, 361 с |
| `journal-schema` | ok, 120 с |
| `integration` | ok, 135 с |
| `ci-lib` | FAILED, 21 с. `ci_lib_test.py` (13 тестов, строка Г5) прошёл; красный — инвентарь `scripts/ci/tests/stage1_gate` («routing composition changed; update inventory route extraction»). Он красный и на чистом main `dd0b2360b` (проверено отдельным worktree), к 3-07 не относится |
| `journal-live` | FAILED, 1893 с, до случаев E2/E3–E8 не дошёл: `journal_worker.down_up` (`scripts/ci/journal_worker.py:108`) — «down left worker_reader column/table rights: 34». Ветка не трогает ни Python, ни миграции, поэтому сбой не от неё. Вероятная причина (не проверена): `202612071001_worker_budget_snapshot.up.sql` даёт `worker_reader` SELECT на `journal.budget_snapshot`, а down `202612070001` поверх полной цепочки этот грант не снимает. Владелец — 3-02 |

Следствие для матрицы: 21 исполняемая строка ссылается на `journal-live` (R7.1–R7.9, R7.11, R6.4, R6.6, R4.4, R4.5, R3.1, R3.2, R3.4, R2.1–R2.3, V.2). Прогон 2 их не подтвердил. Строки R6.4, R3.1, R3.2, R2.1 и V.2 частично держат другие шаги (`test`, `journal-schema`), и эти шаги зелёные. Проверки не ослаблялись. `journal-live` и `ci-lib`/`stage1_gate` исправляются отдельной веткой от main (решение координатора 2026-12-10). Поэтому эти 21 строка подтверждаются на gate 3-08.

**Прогон 3** (`scripts/ci.sh --only fmt,clippy,test,openapi,response-schemas,integration,e2e-golden`, коммит `9df61fe8e`, исправление D1):

| Шаг | Итог |
| --- | --- |
| `fmt` | ok |
| `clippy` | ok |
| `test` | ok, 123 с |
| `openapi` | ok |
| `integration` | ok, 91 с |
| `e2e-golden` | ok, 535 с: 2054 passed, 0 failed, 8 not tested (с владельцами). `getRangeEstimate agreed with 276 allowed and 3 limited reports`; `collection.status check_unavailable in 6 portfolio reports` |
| `response-schemas` | ok, 474 с; в нём `reports::http_tests`, включая `the_estimate_of_a_filtered_overview_plans_its_side` и `the_raw_budget_covers_both_sides_of_an_aggregate_filter` |
