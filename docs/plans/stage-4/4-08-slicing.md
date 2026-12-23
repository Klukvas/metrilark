# Предложение нарезки 4-08

Дата: **2026-12-16**. База — `main` `ee3d86177`. Ветка тикета — `t/4-08` (срезы `t/4-08-sN`).

Статус документа: **черновик исполнителя**. Карточек он не создаёт и статусов не меняет. Решения D-… — рекомендации; принимает их координатор (пет-режим), кроме пунктов раздела «Что нужно от владельца».

**Условие входа.** 4-08 зависит от 3-03, 3-04, 4-04 (done), 4-06 (в работе), 4-07 (в работе) и 4-14 (стенд готов).
- Сразу идут срезы наблюдаемости: S1–S11, S15, S17.
- Ждут 4-07:
  - S18 (`metrilark failover`) — библиотек restore 4-07 S12–S17 и S22–S23;
  - S19 (адаптеры) — общего ядра 4-07 S13–S15;
  - S16\* — 4-07 S4\* (обе правят `journal_policy.json`).
- От 4-06 нужна проводка runner удаления в `worker` (K-5).
- От 4-07 нужны textfile-метрики S7–S9 (K-6).

**Нормативный источник** — [карточка 4-08](../../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks): «Перенос», «Готово, когда» (шаги `alert-rules`/`alert-metrics`/`alert-runbooks`, проход runbooks), «Требования», передачи из 2-01 S4/S6/S7, 2-05, 2-24, 2-27, 2-28, 2-29, 2-30, 2-31, 2-33, 2-34, 2-35.

**Контракты:**
- `docs/operations/README.md`:
  - методика доступности :25-69, соответствие SLO за период :71-103;
  - перечень алертов :115-217 (73 строки) и таблица «Алерт → runbook» :219-244;
  - runbooks :331-366 (25 с владельцем 4-08, 5 — 4-07);
  - вспомогательные метрики :548-577.
- ADR:
  - ADR-0009 :51, 87-91 (стек, «Экспортёры», Grafana alerting без Alertmanager), бюджет памяти :125-128;
  - ADR-0001 §3, §4, §5, §7, §12; ADR-0003 п. 8–9; ADR-0004 п. 2а; ADR-0005 п. 4; ADR-0007 п. 13; ADR-0008 пп. 4, 7, 12, 14, 15; ADR-0010 п. 7.
- data-model:
  - строка 4-08 таблицы миграций :1124;
  - строки 4-08 сквозной 0-31 :1333-1367;
  - `email_bounce_cursor` :163; `journal_operator` :925-927.
- Таблица векторов карточки 4-07 (`stage-4.md:286-302`), колонка 4-08.

**Правило владельца для этого плана.** Покусочный CI не гоняется. Срез проверяется только офлайн-гардами своей зоны и своими названными тестами: локально, на scratch-PG (`--rm --tmpfs`) или на стенде 4-14, если срез помечен **[стенд]**. Полный `scripts/ci.sh` запускается один раз — в S22, перед prod.

## Что уже есть и не переписывается

Проверено по `main` `ee3d86177`.

- **Метрики приложения.**
  - Один рецептор `metrics-exporter-prometheus` на бинарь: `crates/server/src/metrics.rs:31`, общие бакеты :24 (включая 0.2/1/3/5 с, :21-25, проверка :134).
  - `/metrics`, `/healthz` и `/readyz` отдаются только на ops-листенере: `crates/server/src/lib.rs:41-53`, `service.rs:139,414`.
  - Так устроены `api`, `ingest` и `worker`. У CLI `metrilark`, включая `journal-guard`, рецептора нет.
- **ingest уже публикует** `ingest_responses_total`, `ingest_cp_read_failures_total`, `ingest_report_last_success_timestamp`, `ingest_outcome_dropped_total`, `ingest_outcome_last_dropped_total`, `ingest_key_touch_skipped_total`, `ingest_input_events_total`, `ingest_ack_duration_seconds`, `sdk_seen_last_success_timestamp`, 11 счётчиков `budget_sampler_quota_*`, `journal_task_events_total`.
  - Расположение: `crates/ingestion/src/http/response.rs:362`, `pg_control/counter.rs:77`, `http/outcome/flush.rs:169`, `journal_runtime/mod.rs:55,70`.
- **worker:** `journal_task_last_success_timestamp_seconds` (`journal_runtime/maintenance.rs:353`), `visitor_salt_overdue_seconds` и `salt_rotator_failures_total` (`ingestion/src/salt.rs:263,270`), `exports_stored_bytes` и `exports_keyless_object_oldest_seconds` (`worker/src/exports.rs:59-60`), `agg_day_verify_mismatch_total`.
- **api:** `metrilark_autodelete_deferred` (`api/src/billing/timer.rs:12`), `report_request_duration_seconds`, `report_queue_wait_seconds`, `report_queue_rejected_total`, `export_size_cap_total`.
- **Каталог сообщений** — `crates/core/src/telemetry/catalog.rs`: 127 литералов, `approved()` :138, двусторонняя проверка `scripts/ci/tracing-lint`.
  - Вне каталога остаются закрытые JSON-строки в stderr:
    - `journal_guard/events.rs:76-94` — 17 кодов;
    - `journal_cleanup/events.rs:39`;
    - `budget_sampler/events.rs:144` и `eprintln!` в `mirror.rs:179`;
    - `journal_runtime/mod.rs:46-75`.
- **Пауза приёма.** Колонки `environment.ingest_paused_at`, `ingest_pause_reason`, `paused_by` и CHECK их согласованности уже есть (`202611200001_ingest_plan.up.sql:145-150`).
  - Ingestion их читает: `crates/ingestion/src/decision.rs`, `pg_control/rows.rs`.
  - Колоночный U у `cp_operator_cli` уже выдан (:274; `cp_policy.json`, `grants.cp_operator_cli.environment.U`).
  - Самой команды нет.
- **Гранты `cp_operator_cli`** уже есть на S I `organization`, `project`, `public_identifier`, `plan_version`; S I U `membership`; S I `operator_event`, `audit_event`; S D `email_suppression`. Гранта на `project_settings` **нет**.
- **CHECK `operator_event`** — `202612160007_restore_expand.up.sql:8-10`, 20 действий, в том числе `email.unsuppress` и `failover.run`. Действий `ingest.pause`, `ingest.resume`, `org.internal_create` **нет**; шапка миграции :4 относит их к 4-08.
- **Почта.**
  - Suppression пишется только синхронным путём SMTP (`crates/storage/src/mail/queue.rs:292-298`).
  - Таблицы `email_bounce_cursor` нет. Она числится в `FUTURE_TABLES` (`scripts/ci/cp_model_parity.py:20`), а строку `fake` для неё готовит `deploy/local-staging/bootstrap/email_bounce_cursor.sql`.
  - Feature `fake-providers` есть в `core`, `api`, `cli`, `ingest`, `worker`, `billing`; `scripts/ci/release_features.py` проверяет её в обе стороны.
- **CLI** (`crates/cli/src/main.rs:48-153`).
  - Есть: `maintenance pause|resume`, `auth revoke|revoke-all|expire-tokens`, `owner assign`, `quarantine reprocess`, `registry run`, `lifecycle cancel`, `deletion run`.
  - Отвечают `command_not_implemented` (:146-148): `failover`, `restore`, `ch restore`, `registry reconcile`.
  - Нет совсем: `ingest pause|resume`, `email unsuppress`, создания служебной организации.
- **Journal.** `journal_operator` — NOLOGIN, без грантов (`migrations/journal/202611160001_journal_schema.up.sql:26,166-180`).
- **Стенд 4-14.** Профиль `observability` зарезервирован: сеть (`deploy/local-staging.yml:46-47`), тома `prometheus-data`, `loki-data`, `grafana-data` (:67-70). `scripts/dev/staging-up.sh --observability` добавляет `OBSERVABILITY_BUDGET_MIB=1280` (:83, 114). Сервисов в профиле нет.
- **Чего нет вовсе:**
  - каталога `ops/`;
  - `docs/operations/runbooks/`;
  - любого использования `promtool`;
  - шагов `alert-rules`, `alert-metrics`, `alert-runbooks` в `scripts/ci/steps.sh`.

## Принципы нарезки

S1…S22 — локальные обозначения. Срез — 400–900 изменённых строк. Звёздочка (`*`) — срез ждёт одобрения владельца.

1. **Риск первым.** S1 проверяет конвейер «правила Prometheus → promtool → Grafana alerting без Alertmanager» на стенде (K-1). Если он красный, группы правил (S8–S10) не начинаются до консилиума; метрики, CLI и runbooks идут дальше.
2. **Правила — один источник.** Это YAML в формате Prometheus в `ops/observability/rules/`. Имя правила — стабильный идентификатор строки перечня operations (D-2). Дашборды — код в `ops/observability/grafana/`.
3. **Сначала ряд, потом правило.** Правило на метрику, которой нет в бинарях или в закрытом списке экспортёров, не вливается: `alert-metrics` отказывает (D-3). Поэтому срезы метрик (S4–S7) идут раньше срезов правил, которые на них опираются.
4. **Владельцу — отдельными срезами** (S13\*, S14\*, S16\*). Каждый — один пакет ревью: миграция, `cp_policy.json`/`journal_policy.json`, parity, тест грантов. Rust в них — только то, что без гранта не работает.
5. **Без исключений в проверках.** `alert-runbooks` (в) регистрируется в полном прогоне только в S22, когда все runbooks написаны. До этого у проверки есть только self-test, а allowlist «ещё не написано» не заводится (D-7).
6. **Логи без payload и секретов.** Перенос событий в каталог `tracing` (S5, S6) не добавляет полей; Alloy — вторая линия, а не первая (S2).
7. **Миграции** — с `.down.sql`, `SET LOCAL ROLE cp_owner`, REVOKE PUBLIC, колоночные гранты буква в букву с моделью. Journal — только новые миграции, applied-миграции не правятся.
8. **Имена тестов карточки** — критерии приёмки, их не переименовывают.

## Срезы и порядок

```
конвейер и стек:   S1 → S2 ; S1 → S3
метрики в коде:    S4 ; S5 → S6 ; S7 (после проводки runner 4-06)
правила и панели:  S1+S4 → S8 ; S1+S5+S6 → S9 ; S1+S7+4-07(S7,S8,S9) → S10 ; S2+S8 → S11
CLI и почта:       S12 ; S12 → S13* ; S14* ; S15
journal:           4-07 S4* → S16*
статус и SLO:      S2+S5+S8 → S17
promote/fencing:   4-07(S3*,S5*,S6*,S12–S17,S22) → S18 ; 4-07(S13–S15) → S19
runbooks:          S12+S16*+S18+S19 → S20 ; S14*+S15+4-07(S7–S9) → S21
закрытие:          S1…S21 + 4-07 S24 → S22
* — требует владельца;  [стенд] — проверка только на живом стенде 4-14
```

### Группа «конвейер и стек»

### S1 — правила как код: promtool и доставка через Grafana (первый срез, K-1) [стенд]

- **Файлы:**
  - `ops/observability/rules/` — каркас и одно правило-образец с тестом (`ingest_report_flush_stale` по `ingest_report_last_success_timestamp`);
  - `ops/observability/grafana/provisioning/alerting/` — Grafana-managed правила, полученные из файлов Prometheus (D-1), точка контакта — Mailpit стенда;
  - `scripts/ci/alert_rules.py` — `promtool check rules` и `promtool test rules` через образ `prom/prometheus:v3.16.0` по digest (`scripts/ci/versions.sh`). Плюс проверка: у каждого правила есть ≥ 1 положительный и ≥ 1 отрицательный случай, у правил «нет ряда» — случай с рядом, отсутствующим с запуска;
  - `scripts/ci/alert_rules_convert.py` — генератор provisioning, `--check` на расхождение.
- **Тесты:** self-test `alert_rules.py` (правило без отрицательного случая → отказ); на стенде правило-образец срабатывает и письмо доходит до Mailpit.
- **Объём:** ~500–700.
- **Зависит от:** —.
- **Параллельно:** S4, S5, S12.
- **Если красный:** Grafana не исполняет правила из формата Prometheus с нужной семантикой (`for`, `absent`, `keep_firing_for`). Тогда стоп S8–S10 и консилиум: Alertmanager (меняет ADR-0009 :90 и бюджет памяти) против собственного конвертера.

### S2 — compose-профиль `observability` стенда и конфиги [стенд]

- **Файлы:**
  - `deploy/local-staging.yml`, профиль `observability`: Prometheus 3.16.0, Loki 3.7.9, Grafana 13.3.1, Alloy 1.21.3, `node_exporter` 1.12.1 с textfile-каталогом, `postgres_exporter` 0.20.1, cAdvisor 0.60.6, `blackbox_exporter`. Все по digest, слушают только loopback или адрес сети стенда;
  - `ops/observability/prometheus.yml`: scrape-конфиг; prod-значения `retention.time = 13 мес`, `retention.size = 15GB` в `ops/observability/prod/`; стенд — уменьшенные (D-10);
  - `ops/observability/loki.yml`: 14 сут;
  - `ops/observability/alloy/`:
    - сброс запрещённых полей по `docs/contracts/privacy.md`;
    - `stage.replace` для IP-литералов в `msg` Caddy (вторая линия к 2-02);
    - части canary «Данные» для Loki;
  - Grafana: анонимный доступ выключен, пароль администратора стенда — в `deploy/secrets/staging-local.enc.env`;
  - blackbox: модуль `ingest_202` на оба A-адреса раз в 30 с (`probe_ingest_success`), взаимная проверка узлов;
  - `docs/adr/0009-tech-stack-hosting.md` :89 — версия `blackbox_exporter` (K-14);
  - проверка Caddy: access-лог хоста `ingest.` выключен, в access-логах нет client IP (тест конфигурации).
- **Тесты:** `observability_compose_binds_only_loopback_or_wg` (в шаге `alert-rules`); log-canary Loki: запрещённые поля не доходят до хранилища; стенд с `--observability` укладывается в 1280 MiB.
- **Объём:** ~700–850.
- **Зависит от:** S1 (формат provisioning).
- **Параллельно:** S6, S12.

### S3 — проверки `alert-metrics` и `alert-runbooks`

- **Файлы:**
  - `scripts/ci/alert_metrics.py` — имена метрик из правил против (а) литералов `counter!`/`gauge!`/`histogram!` в `crates/` (литерал обязателен, проверка через syn-обход по образцу `tracing-lint`) и (б) закрытого списка `ops/observability/exporters.json`: префиксы экспортёров ADR-0009 :89 и явный список textfile-имён с файлом-источником (D-3);
  - `scripts/ci/alert_runbooks.py` — пункты (а) правило ↔ перечень operations по идентификатору (D-2), (б) `runbook_url` правил «пейджинг» и «стоп» → существующий файл и якорь по таблице «Алерт → runbook», (в) runbooks с владельцем 4-07/4-08 существуют и содержат «Признаки», «Проверить», «Действия», «Когда эскалировать»;
  - `docs/operations/README.md` — колонка идентификатора алерта во всех трёх таблицах перечня; развёрнутые строки «см. ADR» (ADR-0007 п. 13, ADR-0003 п. 8; K-17).
- **Тесты:** self-test обоих скриптов (мутации: лишнее правило, отсутствующая метрика, битый якорь, runbook без раздела).
- **Объём:** ~600–800.
- **Зависит от:** S1.
- **Параллельно:** S7, S15.
- **Регистрация в `steps.sh`:** `alert-rules` и `alert-metrics` — сразу; `alert-runbooks` — в S22 (D-7).

### Группа «метрики в коде»

### S4 — метрики SLO и процессов, нулевая инициализация, `/readyz` при дренаже

- **Файлы:**
  - `crates/server/src/metrics.rs` — RSS процесса из `/proc/self/status` (D-8), `process_open_fds`/`process_max_fds` для правил fd;
  - worker — gauge свежести `time() − processed_until` (README :82);
  - нулевая инициализация рядов, по которым есть алерты «нет ряда» (D-6). Пример — `journal_task_last_success_timestamp_seconds{task}`: ряд со значением 0 с запуска, а не появление после первого успеха (передача приёмки 2-30). Сюда же событие `budget_sampler_stopping` на любой остановке;
  - `crates/server/src/service.rs` — состояние дренажа: по SIGTERM `/readyz` отвечает 503 до закрытия листенера (K-3).
- **Тесты:** юнит на 503 `/readyz` до закрытия; ряды присутствуют в `/metrics` сразу после старта (для каждого бинаря).
- **Объём:** ~500–700.
- **Зависит от:** —.
- **Параллельно:** S1, S5, S12.

### S5 — события `journal-guard` в каталог `tracing`, `/metrics` guard

- **Файлы:**
  - `crates/core/src/telemetry/catalog.rs` += 17 кодов `journal_guard_*` и фатальные коды подкоманды; `journal_guard/events.rs` — переход с JSON-строк stderr на `tracing` (K-8);
  - guard публикует `/metrics` на loopback (D-4): возраст heartbeat `guard_disk`, длительность пустого `synchronous_standby_names`, gauge деградации по `durability_log` (источник для S17);
  - `scripts/ci/release_features.py` += бинарь `metrilark` (G-26).
- **Тесты:** `tracing-lint` в обе стороны; юнит guard: каждое событие — запись каталога; `release_features.py` отказывает на `metrilark` с `test-hooks`.
- **Объём:** ~600–850.
- **Зависит от:** —.
- **Параллельно:** S1, S4, S12.

### S6 — sampler, `journal_runtime_*`, `journal_cleanup_*` в каталог

- **Файлы:**
  - `budget_sampler/events.rs`, `mirror.rs:179`, `journal_runtime/mod.rs`, `journal_cleanup/events.rs` → каталог;
  - `journal_task_events_total` сохраняет метки;
  - дедупликация `budget_sampler_exit` и gauge отказов (D-9, расхождение консилиума 2-30).
- **Тесты:** `tracing-lint`; юниты событий; счётчик `budget_sampler_exit` растёт на каждый отказ, лог — один раз на смену состояния.
- **Объём:** ~500–750.
- **Зависит от:** S5 (образец переноса).
- **Параллельно:** S2, S12.

### S7 — метрики писем, квот, удаления и соли

- **Файлы:**
  - `quota_notice_pass_last_success_timestamp` рядом с warn `quota_notice_pass_failed` (2-35);
  - счётчики предохранителя синхронной записи в suppression (> 100 в час на экземпляр, 1-04) и синхронных 5xx «не по адресу»;
  - `deletion_runner_alerts_total{code}` из `RunReport.alerts` (`processing/src/deletion/runner.rs:67-86`; K-5);
  - метрика ротатора «соль на завтра не создана» (`salt_rotator_next_salt_ready_timestamp_seconds`).
- **Тесты:** юниты: каждая метрика меняется на своём событии.
- **Объём:** ~400–600.
- **Зависит от:** проводки runner 4-06 в `worker` (иначе метрика без источника — K-5).
- **Параллельно:** S3, S15.

### Группа «правила и панели»

### S8 — SLO: записывающие правила, доступность, соответствие за период

- **Файлы:** `ops/observability/rules/slo.yml` и `slo_test.yml`:
  - группировка 52 `reason` у 503 по `UnavailableReason::code()` и справочная таблица (2-29); алерт на `reason="other"` > 0;
  - эталонная таблица классов ответов: 408 и 499 — вне учёта, любой 504 хоста `ingest.` — плохой, «нет 202 ни с одного адреса за минуту → плохая», «нет серверных данных → судит зонд»;
  - burn-rate 14.4× и 6× на 28 сутках; исключение окон обслуживания;
  - соответствие за период: ACK по `le="0.2"` без `histogram_quantile`, свежесть, отчёты по `report_class`; пометка «мало данных».
- **Тесты:** `promtool test rules` на эталонных окнах и таблице.
- **Объём:** ~700–900.
- **Зависит от:** S1, S4.
- **Параллельно:** S9, S17.

### S9 — правила «Журнал и приём» (36 строк перечня и передачи)

- **Файлы:** `ops/observability/rules/journal_ingest.yml` и тест. Правила:
  - chrony: offset > 100 мс и потеря синхронизации (node_exporter `timex`) — privacy-инцидент;
  - lifecycle-алерты «Переноса»; tombstone > 2×checkpoint_timeout, pending-detach > 30 мин, запас партиций < 48 ч;
  - guard (2-01 S4); sampler (`budget_sampler_size_mismatch`, отставание курсора > 5 мин, лаг горизонта 60/180 с, пауза > 6/24 ч);
  - runtime: «нет лидера», `journal_runtime_step_failed`, «раунды выключены», отказ старта `journal_maint_rounds_*`;
  - CP read failures > 15 с по `record`/`record_queue`/`record_background`;
  - возраст `ingest_report_last_success_timestamp` без пейджинга;
  - `ingest_outcome_dropped_total`, `ingest_key_touch_skipped_total{reason="busy"}`;
  - fd Caddy (2-34); соль `visitor_salt_overdue_seconds > 900` (максимум по экземплярам) и `salt_rotator_failures_total`;
  - backlog и глубина replay, worker ≥ 2000 EPS (O-7/2-14).
- **Тесты:** `promtool test rules` — по положительному и отрицательному случаю на правило.
- **Объём:** ~800–900.
- **Зависит от:** S1, S5, S6.
- **Параллельно:** S8, S17.

### S10 — правила «Обработка и учёт», «Копии, удаление, auth»

- **Файлы:** `ops/observability/rules/processing.yml`, `backup_deletion_auth.yml` и тесты. Правила:
  - WAL отдельно по `repo1` и `repo2` (`pgbackrest_repo_archive_gap{repo}`, 4-07 S7), рост `pg_wal` при недоступном `repo2` (`pg_stat_archiver`);
  - `clickhouse_backup_shadow_bytes` > 6 ч — пейджинг; `ledger_archive_min_lock_seconds` < 30 сут; `exports_stored_bytes` > 15 ГБ; `export_object_overdue`;
  - hold реестра (проект/организация — сразу; `user`/`property_key` — по правилу копии);
  - «окно закрыто > 48 ч без `quota_window_close`»; «задача писем квот не отработала > 15 мин»;
  - предохранитель suppression; опрос отказов > 2 ч; «всплеск отказов»;
  - «Автоудаление отложено» (три прогона → алерт, один → тихо);
  - cAdvisor 80 % `mem_limit`; проекты вне allow-list; ежедневные проверки копий (ADR-0008 пп. 4, 7, 12, 15).
- **Тесты:** `promtool test rules`, включая случаи карточки для автоудаления.
- **Объём:** ~800–900.
- **Зависит от:** S1, S7, 4-07 S7–S9 (textfile-метрики; K-6).
- **Параллельно:** S11, S13.

### S11 — дашборды как код

- **Файлы:**
  - `ops/observability/grafana/dashboards/` — SLO, приём, журнал, обработка, копии и удаление;
  - генератор `scripts/ci/dashboards.py` с `--check`;
  - ссылки панелей на runbooks.
- **Тесты:** `--check` — дашборды совпадают с генератором; запросы ссылаются только на имена из `alert-metrics`.
- **Объём:** ~600–800.
- **Зависит от:** S2, S8.
- **Параллельно:** S10.

### Группа «CLI оператора и почта»

### S12 — `metrilark ingest pause|resume` (передача 2-24) [стенд]

- **Файлы:**
  - миграция `…_operator_event_4_08.{up,down}.sql` — expand CHECK `operator_event` на `ingest.pause`, `ingest.resume`, `org.internal_create` (находка A-9; одна миграция на все три, без гранта);
  - `crates/ops/src/ingest_pause.rs` и разбор в `crates/cli`: `--env`, закрытый код `--reason`; изменение, `operator_event` и `audit_event` организации — одна транзакция под `cp_operator_cli`;
  - `.sqlx/`;
  - `command_boundary.rs`.
- **Тесты:**
  - `ingest_pause_resume_audit_rollback` (scratch PG): сбой аудита откатывает изменение; снятие паузы не трогает deletion/restore-hold и `suspended_at`;
  - на стенде: пауза вступает и снимается ≤ 60 с; 429 `quota_exceeded` с `Retry-After: 300` до тела, на обоих `pid`.
- **Объём:** ~600–800.
- **Зависит от:** —.
- **Параллельно:** S1, S4, S5.

### S13\* — служебная организация зонда SLO (A-7, A-8) [стенд]

- **Файлы:**
  - миграция: грант `cp_operator_cli` I `project_settings`;
  - `cp_policy.json`, `cp_model_parity.py`, тест грантов;
  - `metrilark org internal-create --owner <user_id>`: план `internal` без квоты, `created_by`, owner в `membership`, `trial_eligible = false`, строка `project_settings` по умолчанию, `org.internal_create` в `operator_event`.
- **Тесты:** `probe_org_create_internal_plan_idempotent` (scratch PG; на стенде — зонд получает 202).
- **Объём:** ~500–700.
- **Зависит от:** S12 (CHECK); одобрение владельца.
- **Параллельно:** S14\*, S10.

### S14\* — опрос API отказов провайдера (асинхронный путь suppression, N3-15)

- **Файлы:**
  - миграция `email_bounce_cursor` (`provider` PK, `cursor`, `polled_at`, `last_error`) с грантом `cp_api` S U, без строк;
  - снятие из `FUTURE_TABLES`; `cp_policy.json`; parity;
  - трейт адаптера в `crates/storage/src/mail/bounce/` и fake-адаптер за feature `fake-providers`;
  - задача в процессе API раз в 15 мин: ключ только на чтение в `SecretString`, адрес → HMAC сразу, ответ не логируется, идемпотентный upsert с продлением срока, предохранитель 1000 записей за цикл;
  - метрики: всплеск, возраст последнего успешного опроса.
- **Тесты:** `bounce_poll_vectors` (fake):
  - HMAC без лога (log-canary);
  - повтор страницы не дублирует записи;
  - 1001-я запись уходит в следующий цикл и поднимает метрику;
  - курсор переживает рестарт;
  - нет строки курсора или 2 ч без успеха → метрика алерта;
  - `release_features.py`: fake-адаптер есть в сборке стенда и отсутствует в release.
- **Объём:** ~800–900.
- **Зависит от:** одобрение владельца.
- **Параллельно:** S13\*.

### S15 — `email unsuppress`, письма обслуживания и устаревания SDK

- **Файлы:**
  - `metrilark email unsuppress` под `cp_operator_cli` (S D `email_suppression` уже есть), запись `email.unsuppress`;
  - задание рассылки об устаревании SDK в процессе API под `cp_api` (S `sdk_version_seen`, `sdk_release`, `sdk_seen_flush` — гранты есть) → outbox 1-04;
  - письмо о плановом обслуживании;
  - виды писем в `MAIL_KINDS` и шаблоны.
- **Тесты:** `email unsuppress` пишет `operator_event`; одно письмо на организацию при повторе задания; виды писем без шаблона не попадают в `MAIL_KINDS`.
- **Объём:** ~600–800.
- **Зависит от:** —.
- **Параллельно:** S3, S7.

### Группа «journal»

### S16\* — активация `journal_operator` [стенд]

- **Файлы:**
  - новая journal-миграция: LOGIN, CONNECT, USAGE, column-level SELECT строго по allowlist модели (data-model :927), таймауты ADR-0001 §7;
  - `journal_policy.json`, `journal_acl.py`;
  - правило `pg_hba` только с адреса сети оператора на стенде (prod-адрес WireGuard — 4-09);
  - пароль стенда — в SOPS стенда, только `operator-env`.
- **Тесты:** `journal_operator_acl_audit` (имя-предложение; карточка теста не называет), positive/negative по фактическим сессиям и effective ACL:
  - разрешённые SELECT проходят;
  - соседние колонки, `SELECT *`, leaves, прикладные функции, запись и SET ROLE в привилегированные роли — отказ;
  - memberships и ownership отсутствуют;
  - вход с адреса приложения отклоняется HBA (на стенде).
- **Объём:** ~500–700.
- **Зависит от:** 4-07 S4\* (одни и те же policy-файлы); одобрение владельца.
- **Параллельно:** S19.

### Группа «статус и SLO-отчёт»

### S17 — страница статуса и ежемесячный отчёт SLO

- **Файлы:**
  - `ops/status-page/` — статический сборщик из Prometheus API: окна деградации по gauge guard (S5; D-5), анонс обслуживания за 72 ч, никаких данных клиентов. Не публикуется до O-12;
  - `ops/observability/slo_report.py`: доступность по минутам; по задержке, свежести и отчётам — числитель и знаменатель с пометкой «мало данных»; окна деградации; этапы promote; отказы > 15 мин.
- **Тесты:** `status_page_records_degradation_within_15m` (поддельный ряд деградации → окно на странице ≤ 15 мин); отчёт на эталонных окнах совпадает с `promtool`-окнами S8.
- **Объём:** ~600–800.
- **Зависит от:** S2, S5, S8.
- **Параллельно:** S9.

### Группа «promote и fencing» (переиспользуют ядро 4-07)

### S18 — `metrilark failover` [стенд]

- **Файлы:** `crates/ops/src/failover/`.
  - Шаги 3–6 ADR-0001 §4 с проверкой предусловий и fencing.
  - Шаги ADR-0008 п. 14 с 1 по 11a в порядке ADR-0001 §4:
    - ротатор соли останавливается на шаге 1, запускается на 11;
    - 3a `salt_restore_check()` сразу после verified local promotion;
    - 5a `export_keys_shred()` после reconcile и auth (G2: `auth revoke-all`/`expire-tokens` 4-07 с очисткой `new_email` и адресов старых приглашений);
    - 11a — открытие API кабинета.
  - Недоступная копия (ADR-0007:212): promote не ждёт её — API и ingestion открываются, deletion runner остаётся на паузе до `registry reconcile --deferred`, оператору уходит WARN `failover_reconcile_deferred`; PITR и базовая копия ждут копию, API закрыт.
  - Только библиотеки и литералы `FUNCTION_SQL` 4-07 S3. Новый литерал — стоп и вопрос владельцу.
- **Тесты:**
  - `failover_step_3a_detects_planted_salt` — `failover.run` с `details.step = 3a` до открытия приёма;
  - `promote_deleted_project_export_not_downloadable`.
- **Объём:** ~800–900.
- **Зависит от:** 4-07 S3\*, S5\*, S6\*, S12–S17, S22.
- **Параллельно:** S19, S21.

### S19 — адаптер оператора, provider fencing, rejoin, full-seed cap

- **Файлы:** `crates/ops/src/fencing/`, `.sqlx/`.
  - Используют общий allocator/lineage core и локальный actor 4-07 (fixed command, без произвольных путей; SQL не вызывает `pg_promote`).
  - Durable consuming, fence и drain выполняются до physical promotion.
  - Закрытие приложений и пулов, terminate кешированных сессий.
  - Fresh rejoin — только wipe и `pg_basebackup` от latest active.
  - Выше cap → CLOSED до reserve/publish/admission.
  - Без своих векторов R2–R7.
- **Тесты:** `operator_adapter_full_seed_cap`, `provider_fence_adapter_vectors`, `operator_rejoin_adapter` — на owned local fixture и fake adapter (до O-1/O-9 это не proof production-инфраструктуры).
- **Объём:** ~800–900.
- **Зависит от:** 4-07 S13–S15.
- **Параллельно:** S16\*, S18.

### Группа «runbooks»

### S20 — runbooks журнала, приёма и promote

- **Файлы:** `docs/operations/runbooks/*.md` — по 4 обязательных раздела в каждом:
  - журнал заполняется; очистка стоит; ClickHouse недоступен; поддельный трафик; компрометация backend key;
  - promote control plane и журнала (шаги 3a/5a/11a, G2);
  - `privacy_reopen` (2-31, 2-33: повторное закрытие после рестарта, манифесты с инцидентом);
  - смена `journal.allow_degraded` (запрет второго guard и ручного возврата `synchronous_standby_names`);
  - пауза приёма окружения; readback через native actor; fencing и rejoin провайдера; простой standby > 72 ч;
  - `runbook_url` в правилах S9 и `docs/operations/README.md` (ссылки списка и таблицы «Алерт → runbook»).
- **Тесты:** `alert_runbooks.py` (а)–(в) локально.
- **Объём:** ~800–900 (документы).
- **Зависит от:** S12, S16\*, S18, S19.
- **Параллельно:** S21.

### S21 — runbooks копий, почты, секретов и инфраструктуры

- **Файлы:** `docs/operations/runbooks/*.md`:
  - отказы писем и suppression; потеря бакета копий; потеря аккаунта Hetzner; сбой ротации копий;
  - офлайн-ключи: ротация SOPS/age, ключа подписи `registry_void/`, паролей restore-ролей, единое место хранения ADR-0008:213 и ADR-0009:86 (`decisions.md:348`);
  - автоудаление отложено; архивация WAL не проходит (рост `pg_wal` при недоступном `repo2`); расхождение ledger с провайдером; откат релиза; LUKS/Tang/смена IP/CCX33; удаление просрочено, ручное удаление, owner; потерян pepper, ротация секретов; плановое обслуживание;
  - `runbook_url` в правилах S10.
- **Тесты:** `alert_runbooks.py` локально.
- **Объём:** ~800–900 (документы).
- **Зависит от:** S14\*, S15, 4-07 S7–S9 (тексты копий).
- **Параллельно:** S20.

### Закрытие

### S22 — проход runbooks, замер 504, полный прогон перед prod [стенд]

- **Файлы:**
  - `docs/reviews/4-08-runbook-rehearsal.md` — один проход на `--journal full` для исполнимых локально: promote, PITR, restore ClickHouse, пауза приёма, очистка журнала, переобработка карантина. Неисполнимые локально — с получателем 5-03 или 6-01;
  - замер доли 504 зависшего тела (если 2-02 на запасном пути с тремя ответами) — в отчёт SLO как известный шум;
  - регистрация `alert-runbooks` в `scripts/ci/steps.sh`;
  - строки `docs/operations/README.md` :406, :493-495 (стенд теперь с наблюдаемостью).
- **Тесты:** полный `scripts/ci.sh`, единственный за тикет; все тесты колонки «Тест» строк 4-08 сквозной 0-31.
- **Объём:** ~400–600.
- **Зависит от:** S1–S21, 4-07 S24.

## Расхождения и риски

| № | Что | Где | Предложение |
| --- | --- | --- | --- |
| K-1 | ADR-0009 выбирает Grafana alerting без Alertmanager, а карточка требует `promtool test rules`. promtool проверяет только файлы Prometheus | ADR-0009:90; README:63,97; карточка «Готово, когда» | D-1; проверка первым срезом S1 |
| K-2 | Ряды появляются после первого события; при 42501 или неактивном журнале `/readyz` = 200, ряда нет, алерт по возрасту молчит | `journal_runtime/maintenance.rs:353`; передача приёмки 2-30 | Нулевая инициализация и правила «нет ряда» (S4, D-6) |
| K-3 | Нет состояния дренажа: `/readyz` 200 до закрытия листенера | `crates/server/src/service.rs:31,36,414-470` | S4 |
| K-4 | `ops/` нет; профиль `observability` стенда пуст; бюджет ADR (Prom 1 GiB + Loki 1 GiB + Grafana 256 + Alloy/экспортёры 384 MiB ≈ 2.6 GiB) больше бюджета стенда 1280 MiB | `deploy/local-staging.yml:46-70`; `staging-up.sh:83`; ADR-0009:125-128 | D-10 |
| K-5 | `RunReport.alerts` удаления никуда не уходят; runner не подключён в `worker` | `processing/src/deletion/runner.rs:67-86`; `worker/src/main.rs` | Проводка — 4-06; метрика — S7 после неё |
| K-6 | `pgbackrest_repo_archive_gap`, `clickhouse_backup_shadow_bytes`, `ledger_archive_min_lock_seconds` ещё не публикуются | 4-07-slicing :211, 229, 245 | Правила S10 после 4-07 S7–S9; имена в `exporters.json` с файлом-источником |
| K-7 | У CLI-демона `journal-guard` нет `/metrics`; heartbeat и деградацию не видно Prometheus | `crates/cli` | D-4 |
| K-8 | События guard, sampler, runtime и cleanup — JSON-строки в stderr вне каталога; перенос меняет формат логов и разбор в тестах | `journal_guard/events.rs:76-94`; `journal_runtime/mod.rs:46-75` | S5, S6; тесты, читающие stderr, переводятся на `tracing`-подписчика |
| K-9 | Нет действий `ingest.pause`, `ingest.resume`, `org.internal_create` в CHECK | `202612160007_restore_expand.up.sql:4,8-10` | Одна expand-миграция в S12 |
| K-10 | Наличие API отказов у провайдера неизвестно (O-3); без него N3-15 пересматривается | data-model :158; owner-actions A-4 | S14\* только на fake; решение — владелец и консилиум |
| K-11 | Страница статуса строится по `durability_log`, а чтение journal-БД новой ролью — новый грант | карточка, «Страница статуса» | D-5: источник — gauge guard |
| K-12 | `failover` — заглушка; шаги 3a/5a/11a зависят от тел и библиотек 4-07 | `crates/cli/src/main.rs:146-148` | S18 после 4-07 S22 |
| K-13 | Бинаря `promtool` в окружении нет | — | Образ `prom/prometheus:v3.16.0` по digest в `versions.sh` (S1) |
| K-14 | Версия `blackbox_exporter` в ADR не закреплена | ADR-0009:89 | S2 вписывает версию |
| K-15 | RSS процесса не публикуется: у `metrics-exporter-prometheus` нет process-коллектора | `crates/server/src/metrics.rs` | D-8 |
| K-16 | `minimatch` (moderate) в dev-зависимостях `sdk/server-ts` через ESLint | передача 2-05 | Наблюдение, не срез: снять при обновлении ESLint |
| K-17 | Строки «см. ADR» и «см. условие» перечня не задают имени и порога | README:178, 210, 211 | S3 разворачивает их в строки с идентификатором |
| K-18 | Перечень алертов — прозой, без машинного ключа; проверка (а) «правило ↔ перечень» не на чем сопоставлять | README:115-217 | D-2 |

## Решения (рекомендация → координатор)

- **D-1 (S1).** Формат правил. → Источник — YAML Prometheus (`promtool check/test`). Grafana получает Grafana-managed правила, сгенерированные из него (`alert_rules_convert.py --check`), доставка — точки контакта Grafana. Почему: так выполняются и ADR-0009 (без Alertmanager), и требование promtool. Если семантика `for`/`absent` не переносится — консилиум, а не тихая замена.
- **D-2 (S3).** Ключ алерта. → Колонка идентификатора `snake_case` в трёх таблицах перечня; имя правила равно ей. Почему: проверка (а) без ключа превращается в сравнение прозы.
- **D-3 (S3).** Источник имён для `alert-metrics`. → Литералы макросов `metrics` в `crates/` (литерал обязателен) плюс закрытый `exporters.json`; сверка с живым `/metrics` стенда — в S22. Почему: ряд может появиться только после события (K-2), офлайн-скан ловит опечатку без запуска бинарей.
- **D-4 (S5).** Метрики `journal-guard`. → Свой `/metrics` на loopback через тот же рецептор, не textfile. Почему: список ADR-0009 отдаёт textfile скриптам копий; guard — долгоживущий бинарь, его ряды попадают под проверку «/metrics собранных бинарников».
- **D-5 (S17).** Источник окон деградации. → Gauge guard из Prometheus, без чтения `durability_log` новой ролью. Почему: не нужен новый грант journal; задержка scrape много меньше 15 мин.
- **D-6 (S4).** Отсутствующие ряды. → Нулевая инициализация при старте для всех рядов с алертами возраста и отдельные правила «нет ряда» с тестом «ряд отсутствует с запуска». Почему: передача приёмки 2-30 и требование `alert-rules`.
- **D-7 (S3, S22).** `alert-runbooks` до готовности runbooks. → Скрипт и self-test в S3, регистрация в `steps.sh` — в S22. Почему: правило «без исключений в проверках»; полный CI всё равно один, в S22.
- **D-8 (S4).** RSS. → Свой модуль чтения `/proc/self/status` (Linux; на macOS ряда нет), без новой зависимости. Почему: ~60 строк против нового крейта под `cargo deny`.
- **D-9 (S6).** `budget_sampler_exit` (расхождение 2-30). → Счётчик на каждый отказ, лог — один раз на смену состояния, gauge «сессия отказана сейчас»; алерт по росту счётчика. Почему: перезапуск раз в 30 с иначе засоряет Loki и делает метрику единственным надёжным признаком.
- **D-10 (S2).** Бюджет стенда. → На стенде лимиты Prometheus 384, Loki 256, Grafana 128, Alloy и экспортёры 512 MiB (итого 1280). Prod-лимиты ADR — в `ops/observability/prod/`, выкатка — 4-09. Почему: стенд проверяет поведение, а не ёмкость.

## Оценка объёма и критический путь

Тикет **≈ 14–17 тыс. строк**, 22 среза. Три из них — пакеты владельца: S13\*, S14\*, S16\*.

**Критический путь** (внешний, через 4-07): 4-07 S4\* → S13 → S15 → S17 → S22/S23 → **4-08 S18 → S20 → S22**, рядом 4-07 S15 → S19.

Своя цепочка 4-08: S1 → S8 → S17 и S1 → S9/S10; она короче и в критический путь не входит, если S1 зелёный.

**Только на стенде [стенд]:** S1, S2, S12 (≤ 60 с и 429), S13 (зонд получает 202), S16\* (HBA), S18, S22. Остальные срезы проверяются офлайн-гардами, юнитами и scratch-PG.

**Режим «3 параллельно»:**
1. (S1, S4, S5) + пакет владельца S13/S14/S16;
2. (S2, S6, S12);
3. (S3, S7, S15);
4. (S8, S9, S17);
5. (S10, S11), затем S13\*, S14\* после одобрения;
6. S16\* (после 4-07 S4\*), S19 (после 4-07 S15), S21;
7. S18 (после 4-07 S22–S23), S20;
8. S22.

Если владелец отложит пакет, стоят только S13\* (зонд SLO — тогда SLO остаётся «предварительно»), S14\* (асинхронный suppression) и S16\* (runbook readback). Наблюдаемость и правила идут дальше.

## Матрица тестов

| Тест | Срез |
| --- | --- |
| `observability_compose_binds_only_loopback_or_wg` | S2 |
| `promtool test rules`: эталонная таблица доступности, burn-rate, соответствие за период, случаи зонда | S8 |
| `promtool test rules`: журнал, приём, соль, guard, sampler | S9 |
| `promtool test rules`: копии, удаление, auth, автоудаление (3 прогона / 1 прогон) | S10 |
| `ingest_pause_resume_audit_rollback` | S12 |
| `probe_org_create_internal_plan_idempotent` | S13\* |
| `bounce_poll_vectors` | S14\* |
| `journal_operator_acl_audit` (имя-предложение) | S16\* |
| `status_page_records_degradation_within_15m` | S17 |
| `failover_step_3a_detects_planted_salt`, `promote_deleted_project_export_not_downloadable` | S18 |
| `operator_adapter_full_seed_cap`, `provider_fence_adapter_vectors`, `operator_rejoin_adapter` | S19 |
| `alert-rules`, `alert-metrics`, `alert-runbooks`; проход runbooks | S1, S3, S22 |

## Что нужно от владельца

Каждый пункт — с причиной. Одобрения R-1…R-4 (4-07) на 4-08 не распространяются.

**Одобрения в репозитории (новые гранты, таблицы, роли, policy):**

| Срез | Что | Почему владелец | Что блокирует, если отложен |
| --- | --- | --- | --- |
| S13\* | Грант `cp_operator_cli` I `project_settings`; `cp_policy.json`, parity, тест грантов | новый грант (модель :1347 его предусматривает, но policy меняется) | зонд SLO → SLO остаётся «предварительно»; S20 частично |
| S14\* | Новая таблица `email_bounce_cursor` и грант `cp_api` S U; снятие из `FUTURE_TABLES` | новая таблица и грант | асинхронный suppression, алерт «опрос > 2 ч», runbook писем |
| S16\* | `journal_operator`: LOGIN, CONNECT, USAGE, column SELECT allowlist, правило `pg_hba`, `journal_policy.json`, `journal_acl.py` | новая LOGIN-роль journal и policy | runbook readback, учения 5-03 |
| S18 | Только если `failover` понадобится литерал `FUNCTION_SQL` или грант вне R-1 | правило R-пакетов | S18, S20, S22 |

**Аккаунты и платные сервисы:**
- **O-12 (A-5)** — внешний heartbeat (dead-man's switch), зонд SLO из ≥ 2 точек раз в 30 с, хостинг страницы статуса вне Hetzner. Это новый провайдер и, вероятно, платный. Без него SLO помечается «предварительно», а страница собирается, но не публикуется.
- **Канал пейджинга.** ADR задаёт тяжесть «пейджинг», но не канал, который будит ночью; на стенде — Mailpit. Нужен выбор владельца: push или SMS сервиса O-12 либо отдельный сервис. Это новый провайдер, возможны траты.
- **O-3 (A-4)** — провайдер писем с API отказов и ключ API только на чтение. Без API отказов N3-15 пересматривается, S14\* остаётся на fake.
- **O-2 (I-1)** — поддомен страницы статуса, DNS.

**Секреты production:**
- пароль администратора Grafana (SOPS prod);
- учётные данные SMTP для точки контакта алертов;
- ключ API отказов провайдера (`SecretString`, только на чтение);
- пароль `journal_operator` — только на хосте оператора.

Секреты стенда исполнитель кладёт сам в `deploy/secrets/staging-local.enc.env`.

**Production-данные и сообщения людям:**
- запуск `metrilark org internal-create` на prod — запись в prod-БД (организация, план `internal`);
- первое включение писем о плановом обслуживании и об устаревании SDK реальным пользователям;
- публикация страницы статуса (публичный контент).

**Инфраструктура** (вместе с 4-09):
- выкатка стека наблюдаемости на узлы;
- адреса WireGuard для привязки Grafana, Prometheus, Loki и `/metrics`;
- адрес хоста оператора для `pg_hba` `journal_operator` (I-4).

**Без владельца:**
- CHECK `operator_event` (S12);
- версия `blackbox_exporter` в ADR-0009 (S2);
- новые CI-шаги (усиливают проверку, не ослабляют);
- образы стенда.

Если S1 потребует Alertmanager, это решает консилиум, а не владелец: изменение ADR-0009 и бюджета памяти, без трат.
