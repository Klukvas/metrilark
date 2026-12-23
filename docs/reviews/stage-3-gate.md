# Gate этапа 3 — тикет 3-08

Дата: 2026-12-10. База: `main` `adca310a9`. Карточка — [3-08](../backlog/stage-3.md#3-08-gate-этапа-3).

## Кто проверял

- QA — независимый проверяющий без контекста разработки этапа 3. Проверил сценарии карточки по коду и логам полного CI на `20191a69a`.
- Полный CI на `20191a69a` оборвался: Docker Desktop VM упала по OOM в `vpnkit-bridge`. По решению владельца Docker перезапущен, остатки прогона убраны.
- Исправления находок M1 и M2 и красного `ci-lib` слиты в `main` merge-коммитом `adca310a9`. Повторный полный CI прошёл на нём, остаток исправлен merge `f1f046057` (см. «Свидетельства»).

## Сценарии карточки

| Сценарий | Итог | Доказательство |
| --- | --- | --- |
| Время и период (без тарифной части — она в 4-10) | pass | golden 03, 05, 13, 15, 24, 28 (`e2e-golden`); `late_row_into_sealed_hour_writes_adjustment`; r7 clock-regression |
| Сбой worker между записями | pass | `crash_between_checkpoint_and_cas_replay_keeps_sums`, `stop_between_raw_checkpoint_cas_keeps_final_sums` (`crates/processing/tests/cycle_live`); повтор ledger AfterCommit; faults `e2e-golden` |
| Replay и поздняя доставка | pass с передачей | повтор пакета (матрица Г3), `replay_of_same_tail_does_not_change_usage`; полный replay журнала с начала (Г4/C2/C14) передан в 4-07 решением координатора (3-07) |
| ClickHouse недоступен: 503 `temporarily_unavailable` + `Retry-After` | pass | каждый конструктор 503 ставит `retry` (`error.rs`, `reports/refusals.rs`, `authz.rs`); `reports/http_tests/{routes,realtime,estimate,portfolio,breakdown_goal}`; автотест — 3-04, gate только принимает (QA2-2) |
| Повреждённое событие | pass после M2 | бисекция и повторы маппинга (`ch_write_live.rs`, `cycle_live`, `resilience.rs`); путь crash-restart — исправление M2 |
| Данные | pass после M1 | канарейки журнала, ответов, stdout Rust и Caddy; raw и quarantine — исправление M1 |
| `/v1/orgs/{org}/…`: чужая, несуществующая и удалённая организация — один 403 `not_member` до хендлера | pass | `authz::http_tests::organization_reads_and_writes_hide_nonmember_existence_through_dispatch` обходит все операции `http::all_operations()` (в том числе `REPORT_OPERATIONS` и `getUsage`); `the_walk_covers_every_organization_scoped_matrix_row` привязывает обход к `MATRIX`; `usage_admission_hides_foreign_missing_and_deleted_organizations` |

## Находки и исправления

### M1 — major — канарейка «Данные» для raw и quarantine была пустой (исправлено)

`check_clickhouse_raw_and_quarantine` создавала маркер, который никуда не отправлялся, и проверяла `count() == 0`, а это верно всегда. Канарейка приёма не запускала worker, поэтому PII канарейки не доходил до raw и quarantine (`privacy.md` «Канарейка»).

Исправление (`ce004ccb8`, `a65dd5152`, `b0d43c81a`, `bb30f3337`):
- канарейка запускает настоящий worker, маркерные события доходят до `events_raw`, `events_raw_staging` и `quarantine`;
- двойник quarantine создаётся с `config_version` 2^32;
- у каждой таблицы есть положительный контроль;
- запросы к ClickHouse передают `METRILARK__CLICKHOUSE__DATABASE`;
- проверка вынесена в `scripts/ci/privacy_canary_raw.py`.

Остаток — follow-up: путь отчётов (уникальные значения фильтров и поиска через настоящий отчёт, `privacy.md`) пока проверяется синтетическим запросом. Для настоящего пути нужен процесс API, сессия и построенный день. Это делает стенд 4-14; канарейку переносит 4-14 S2 или 4-01 S11.

### M2 — major — запись, роняющая worker, не уходила в quarantine (исправлено)

ADR-0006 §9 требует: после 3 рестартов на одной позиции worker идёт по одной записи, и запись, на которой он падает, уходит в quarantine. Раньше `maybe_single_row` только обрезал пакет до одной строки, а `map_or_quarantine` работал без `catch_unwind`. Одна запись с паникой в маппинге давала бесконечный цикл падений на курсоре.

Исправление (`9b1ce2864`, `a29836170`, `9d3adbb36`):
- маппинг обёрнут в `catch_unwind` (`telemetry::catch_unwind_logged`, WARN `mapping_panic_caught`); 3 попытки, затем quarantine `mapping_panic`;
- 3 рестарта процесса на позиции включают поштучный режим до конца упавшего пакета; конец диапазона хранится в позиции строки `journal.worker_restart`;
- два падения на одной записи внутри диапазона — quarantine `worker_crash`; правило записано в ADR-0006 §9 и в runbook;
- `RestartTracker` (`journal/restart_tracker.rs`) считает один старт на процесс и позицию, idle-старты не считаются.

Ревью нашло major: здоровая запись уходила в quarantine после посторонней смерти процесса. Его закрыло правило «два падения на запись».

### Красный `ci-lib` и `stage1-gate` (исправлено)

`inventory.py` читал композицию маршрутов по идентификатору `route` и не видел цепочку `REPORT_OPERATIONS`. По решению владельца переименованы переменные (`read_plan`, `timeseries_plan`, `side_route`, `route_kind`); строгость guard не менялась. `implemented_routes()` разбирает все цепочки таблиц. `inventory.json` перегенерирован: 96 операций контракта, 80 реализованы; 24 операции из `scenarios.py` переведены из FUTURE в KNOWN. `CP_INGEST_GRANTS` дополнен 5 функциями диагностики из миграции `202612080301`; сверено с `GRANT EXECUTE … TO cp_ingest` этой миграции.

### Minor (приняты, без блокировки)

- m1: тесты 503 рядов и воронки (`http_tests/timeseries.rs`, `funnel.rs`) не проверяют `Retry-After`. Заголовок всё равно гарантирован, потому что каждый 503 строится с `retry`.
- m2: `worker_restart` растёт в начале каждого неidle-цикла, поэтому три временных сбоя ClickHouse подряд тоже включают поштучный режим на один цикл. Страдает только пропускная способность.
- m3 (M2): диапазон поштучного режима сбрасывается, если он вне окна выборки.
- m4: 422 approve/deny ключа свойства не описан в OpenAPI.

## Свидетельства

Полный CI `scripts/ci.sh --full` на `adca310a9` (лог в scratchpad координатора, 2026-12-10):

- **passed (30):** ci-lib, fmt, clippy, test, doctest, deny, release-features, release-label, workflows, openapi, fixtures, tzdata, ch-templates, clickhouse-schema, tracing-macros, log-canary, postgres-schema, journal-schema, journal-live, sdk-live, overload-live, live-e2e, stage1-gate, stage1-enumeration, integration, e2e-golden, caddy, privacy-canary, response-schemas, schemathesis, adr0008.
- **failed (5), продукт не затронут:** frontend, sdk-server-ts, sdk-browser, get-safety, compat. Исправления влиты merge `f1f046057` (ветка `t/3-08-gate-fix`). После них все пять шагов зелёные: `--only frontend,sdk-server-ts,sdk-browser,get-safety` и `--only compat,ci-lib`.
  - frontend: `pnpm audit` нашёл новые advisories в dev-цепочках storybook и eslint (glob, minimatch, ws). Зависимости обновлены, исключений нет.
  - sdk-server-ts, sdk-browser: тесты ждали 506 golden-ответов приёма, а их 508 — 3-10 S4 добавил два staging pageview в golden 26. Счётчик обновлён, новые ответы проходят проверки по каждому ответу.
  - get-safety: живым тестам отчётов из `auth_ci.py` нужен ClickHouse `query_ro`, а его готовил только response-schemas. Подготовка вынесена в `prepare_report_clickhouse` и вызывается в get-safety, response-schemas и schemathesis.
  - compat: харнесс не передавал N-1 api и worker секции `clickhouse_query`, `journal_ledger_db`, `ledger_db` и `clickhouse_builder`, которые бинарники требуют с 3-02…3-04. Теперь N-1 api отвечает `/api/me` и `/api/session` 200, N-1 worker стартует, в логе PostgreSQL control plane 0 ERROR/FATAL.
    - Строки N-1 worker об отсутствующих ClickHouse и журнале допускаются по строгому правилу с негативными образцами: соединение с мёртвым эндпоинтом отказано до и после окна, `log_statement=all` для ролей worker, 0 ERROR/FATAL/PANIC.
    - Остаточный риск: ошибка декодирования строки control plane на стороне клиента N-1 этим шагом не ловится. N-1 SQL к ClickHouse и журналу не покрыт — follow-up в 4-07: фикстура compat с ClickHouse и журналом схемы N.
- **Строки журнала матрицы 3-07:** все 21 подтверждены. Это R7.1–R7.9, R7.11, R6.4, R6.6, R4.4, R4.5, R3.4, R2.1–R2.3, V.2, а также R3.1 и R3.2 — тесты очистки E7: `lagging_ledger_keeps_the_later_row`, `*_denies_cleanup` и другие.
- **Живые `#[ignore]`-тесты** (realtime, timeseries_gaps, foreign_tz_goal, authz и usage HTTP) прошли в response-schemas на `main`; до этого был только старый прогон в `evidence-3-07.md`.
- **privacy-canary** с исправлением M1 и **e2e-golden** (faults, worker crash) прошли.

## Вердикт

**Gate 3-08 пройден.** Сценарии карточки подтверждены кодом и полным CI. Обе major-находки QA (M1, M2) исправлены и проверены, блокирующих находок нет. Красные шаги полного прогона относились к харнессу и зависимостям, исправлены и прогнаны повторно.

Передано дальше:
- канарейка «Данные» на настоящем пути отчётов — 4-14 S2 / 4-01 S11;
- compat с ClickHouse и журналом схемы N — 4-07;
- полный replay журнала с начала (Г4/C2/C14) — 4-07;
- minor m1–m4 — без срока, берутся при касании файлов.

Этап 4 открыт: 4-12 переходит в `done` вместе с этим gate.
