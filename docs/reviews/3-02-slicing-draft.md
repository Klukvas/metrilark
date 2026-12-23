# Предложение нарезки 3-02

Дата: **2026-12-07**. Срез текущего `main` / worktree: **`62ac19e00`**. Ветка: **`t/3-02-worker`**.

Статус документа: **принят координатором 2026-12-07** (решения — в разделе «Решения координатора»). План не создаёт новые карточки и не меняет их статусы. Кода в этом шаге нет.

Авторы: Исполнитель (по выбору владельца 2026-12-06).

Нормативный источник — [карточка 3-02](../backlog/stage-3.md#3-02-worker). Зависимости карточки: **2-01**, **3-01** (оба уже влиты на срезе). Образец формата — [нарезка 2-01](2-01-slicing-draft.md).

Исходные контракты: [ADR-0001 §4а](../adr/0001-durable-ingestion-log.md#4а-диапазоны-seq-и-полномочие-на-следующую-генерацию), [§8](../adr/0001-durable-ingestion-log.md#8-чтение-журнала-workerом), [§9](../adr/0001-durable-ingestion-log.md#9-очистка-журнала-и-бюджеты), [§12](../adr/0001-durable-ingestion-log.md#12-роли-и-доступы), [«Решения 2-31»](../adr/0001-durable-ingestion-log.md#решения-2-31), [«Дополнение 2-40»](../adr/0001-durable-ingestion-log.md#решения-2-31); [ADR-0006 пп. 1–3, 9, 10](../adr/0006-clickhouse-dedup-aggregates.md), [«Дополнение 3-01»](../adr/0006-clickhouse-dedup-aggregates.md#дополнение-3-01-консилиум-2026-12-07); [data-model](../architecture/data-model.md) (`worker_reader`, `processing_highwater`, `commit_processing`, `ingest_checkpoint`, `events_raw`, `quarantine`, реестры); [capacity §2](../architecture/capacity.md#2-бюджеты-памяти-rss); [privacy.md](../contracts/privacy.md) (карантин без лишних данных); [workflow](../process/workflow.md#правила-для-всех-исполнителей) и [стадийный gate](../process/workflow.md#стадийный-gate).

Что уже есть в коде на срезе и **не** переписывается без нужды: `crates/processing` — только night retention 3-01; `crates/worker` — janitor, journal maint (2-30), retention; тела `commit_processing` / `processing_leader_try` / `standby_flush_lsn` — готовы в `migrations/journal/*` (2-01/2-31), EXECUTE/`LOGIN` `worker_reader` ещё закрыты; DDL ClickHouse и пользователь `worker` — 3-01; `scripts/ci/journal_policy.json` + `journal_schema.py` держат красный контроль `leader_processing_worker`; `journal_e3.py` — двухузловая fixture.

## Принципы нарезки

S1…S7 — локальные обозначения плана, не новые тикеты. Порядок слияний: **S1 → S2 → S3 → S4 → S5 → S6 → S7**. Отдельное слияние не означает `done` для 3-02.

1. **Один срез — один вливаемый инвариант.** После merge `main` остаётся зелёным на обычном CI (`postgres-schema`, `journal-schema`, unit/integration). Новые тесты регистрируются в шаге своей поставки; SKIP не маскирует PASS.
2. **Нет полуготового включаемого поведения.** Цикл чтения журнала → ClickHouse → CAS **не** регистрируется в бинарнике `worker`, пока нет идемпотентной записи raw/staging/quarantine/`dirty_days`, tagged `ingest_checkpoint` **до** PG CAS и вызова готового `journal.commit_processing` под `processing_leader_try`. До этого момента бинарник остаётся как сейчас: janitor + retention + journal maint (+ salt-rotator). Библиотечный код в `crates/processing` до включения в бинарник гоняется только тестами.
3. **First-consumer ACL отделён от runtime.** S1 активирует полный existing base `worker_reader` (LOGIN + allowlist ADR-0001 §12) и переносит красный контроль `leader_processing_worker` в policy как разрешение. DDL/ready bodies helpers остаются у 2-01; новых ролей и смежных grants нет.
4. **Граница с получателями.** Интеграционное evidence accepted-identity / полный restore-replay — [3-07](../backlog/stage-3.md#3-07-эталонный-end-to-end-и-replay) → [3-08](../backlog/stage-3.md#3-08-gate-этапа-3). Ledger-задача и CP mint — [3-03](../backlog/stage-3.md#3-03-usage-ledger). Переобработка карантина CLI — [3-13](../backlog/stage-3.md#3-13-переобработка-карантина). Recovery LOGIN/CLI — [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) / [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks). Замер ≥2000 EPS и полный список неповторяемых кодов CH 26.8 (3-00 отложен) — [5-02](../backlog/stage-5.md) вместе с отложенным 3-00. Срезы 3-02 закрывают **свою** часть тестом/CI и явно передают остаток.
5. **Зелёный main.** Каждая S расширяет `journal_policy.json` / grant-тесты 1-03 / селекторы cargo только своими объектами. Обычный прогон — по [workflow](../process/workflow.md#правила-для-всех-исполнителей); `journal-live` (~60 мин) запускает только координатор (см. § «Оценка journal-live»).

Ниже E1…E7 — наборы будущих проверок соответствующей S, а не уже полученные результаты.

### Общие проверки и регистрация в CI

- Обязательный **`journal-schema`** уже в `STEPS`: каждая journal-S расширяет policy и actual LOGIN/negative ACL в той же поставке.
- CP-миграции и гранты реестров расширяют существующий тест грантов 1-03 / `postgres-schema` ([правило 6 стадийного gate](../process/workflow.md#стадийный-gate)).
- Rust unit/process — в `test`; ignored database — в `integration` или узком runner внутри `journal-schema` / `postgres-schema`, как у 2-01 E-наборов. Feature `test-hooks` (1-11) подключается явным селектором, если обычный `test` его не видит.
- **Ни один новый тест не остаётся незарегистрированным к слиянию своей S.**
- Условие «можно слить»: E-набор выполнен, обновлённый `journal-schema` / `postgres-schema` зелёные без SKIP, отрицательные ACL-контроли краснеют на внесённом запрещённом grant; для срезов с runtime CH — инвариант «курсор PG ≤ checkpoint ≤ raw∪quarantine» доказан хотя бы crash-boundary тестом своей S.

## Предлагаемые подзадачи и порядок

### S1

**First-consumer journal ACL и секция `worker_reader`. После:** открытая 3-02, зависимости 2-01 и 3-01.

**Цель:** включить полный existing base `worker_reader` без запуска обработки; закрыть передачи ACL из 2-01/2-31/2-30.

**Закрывает:** «Передано из 2-01 S2», «Передано из 2-01 S3», «Передано из 2-31», «Передано из 2-30» (секция/проба под `worker_reader`, не `journal_db`), «R3 full grant first consumer» (LOGIN + allowlist + positive/negative), ACL-часть «Передача 0-37 / ADR-0001 §8» (2-01 NOLOGIN → 3-02 FULL base; DDL/ready bodies остаются у 2-01).

**Файлы (в пределах «Пишет»):** `migrations/journal/*` (LOGIN `worker_reader`; CONNECT/USAGE; SELECT event/meta/cursor/H/lineage; EXECUTE `commit_processing`, `standby_flush_lsn`, `processing_leader_try`; S/I/U `org_processed_bytes`, `worker_restart` — таблицы уже есть с 2-01 S1); `scripts/ci/journal_policy.json`, `journal_schema.py` / ACL-тесты (красный `leader_processing_worker` → разрешённый grant); `crates/worker` и/или shared config — секция потребителя журнала под `worker_reader`, отказ при логине `journal_db` / чужой роли (по образцу `journal_maint_db` / `collector_db`); без регистрации цикла обработки.

**E1:** actual LOGIN positive на каждый разрешённый объект/функцию; negative — direct cursor/H/event DML, keys/seq/meta writes, memberships/CREATE/TEMP, чужой ключ advisory, сессия без leader lock и с другим exposure key → отказ `commit_processing`; exact retry цикла → false без записей; повтор из сессии с иными DateStyle/TimeZone → false; E на двухузловой fixture `journal_e3.py` — worker_reader видит LSN реплики, NULL при остановленной standby; аудит `journal-schema` находит ровно новый грант `standby_flush_lsn` / `processing_leader_try`; definer с `SET row_security = off` (2-31 / 2-40) не регрессирует.

**Зависит от:** —. **Риски:** слишком широкий grant (нарушение approved full-base); случайное подключение processing job; смешение с `journal_maint` login в readiness.

**Можно слить:** E1 зелёный, бинарник по-прежнему без цикла обработки, policy/audit точны.

### S2

**CP: `event_name_registry` и гранты обоих реестров. После:** S1 (порядок с journal не жёсткий по runtime, но в плане — после ACL, чтобы 3-02 шёл одним потоком).

**Цель:** DDL владельца 3-02 и гранты ролей control plane без заданий, пишущих в реестры.

**Закрывает:** «Гранты на `property_key_registry` и `event_name_registry`» (DDL/grants; задания — S6); миграционную часть «Миграция `event_name_registry`…» (таблицу `property_key_registry` **не** пересоздаёт).

**Файлы:** `migrations/postgres/*` (`event_name_registry`; гранты `cp_api` / `cp_collector` / `cp_janitor` / `cp_readonly` по строкам «Ролей control plane»; `cp_deletion_runner` — только если уже введён, иначе NOLOGIN без новых grants до 4-06); расширение теста грантов 1-03 / `postgres-schema`.

**E2:** migrate с нуля и повтор; positive/negative гранты на обе таблицы; `cp_collector` не может менять/удалять строки `property_key_registry` со `status = deleted` (если это уже закреплено ACL/триггером 1-03 — регрессия).

**Зависит от:** S1 по порядку плана. **Риски:** повторное создание `property_key_registry`; выдача grants ролям будущих этапов сверх правила 6.

**Можно слить:** E2 зелёный; заданий реестров в worker ещё нет.

### S3

**Библиотека: маппинг g(j), идемпотентная запись CH, tagged checkpoint. После:** S1, S2; DDL CH уже от 3-01.

**Цель:** чистая функция журнала → raw/staging/quarantine + lossless checkpoint RowBinary **без** включения цикла в бинарник.

**Закрывает:** «R4 checkpoint-only projection» (producer-часть: tagged bootstrap_bottom/known/restored_missing, paired NULL, INSERT checkpoint ≤5 с даже empty **до** PG CAS, roundtrip all-empty→first101 / restored_missing / no invented time; DDL остаётся 3-01, restore/replay — 3-07); часть «`ver`, `mapping_v`, `t_raw`… `payload_format` f и f−1» (кодирование/декодирование и детерминизм колонок); идемпотентность записи из «Готово, когда» на уровне библиотеки; privacy-форма карантина без текста исключения и без лишних ПД ([privacy.md](../contracts/privacy.md)).

**Файлы:** `crates/processing` (modules mapping/write/checkpoint; тесты); при необходимости тонкие helpers в storage-клиенте ClickHouse **только** если уже в зоне влияния processing (не расширять «Пишет» новыми crate-путями). Бинарник `worker` **не** регистрирует job.

**E3:** RoundBinary/RowBinary roundtrip checkpoint всех tag/NULL инвариантов; reject partialNULL/unknown tag/foreign origin; повтор INSERT тех же строк не меняет `FINAL`-множество; `ver = INT64_MAX − journal_seq`; `t_raw` из `day_start`; staging vs production таблицы; карантинная строка без exception text.

**Зависит от:** S1 (для последующего CAS-стыка), S2 не блокирует CH-путь. **Риски:** изобретение `accepted_at`; запись в raw до готовности фильтра удалений (фильтр — S5; до S5 библиотека принимает registry snapshot аргументом или пишет только в тестах с пустым реестром).

**Можно слить:** E3 зелёный; processing job в бинарнике отсутствует.

### S4

**Библиотека: протокол чтения §8, пакет, CAS/`commit_processing`, receipt, backpressure. После:** S1, S3.

**Цель:** полный цикл «снимок → барьер LSN → CH write (S3) → checkpoint → CAS» как библиотека/harness; typed cycle receipt (R6/R7) через существующий H/helper; **всё ещё без** product job в бинарнике.

**Закрывает:** «Цикл и пакет»; «Протокол чтения ADR-0001 §8»; «R2 producer» (вызов ready `commit_processing`, monotone H, атомарность с `org_processed_bytes`/`worker_restart`, CAS false без побочных записей, векторы J150/purge100/restoreJ50/CAS80→H150 и atomic crash на уровне harness); producer-часть «R7» / «R6» (in-process cycle receipt, полный advancing prefix / compare OLD floor / same txn H/cursor/exposure/newP; без новых ролей/helper); «Review fix 0-37» (checkpoint/cursor tuple binds dataset_id+activation_id в той же CH-записи и CAS; trusted ancestor **до** clamp; negative unbound/foreign/sibling → CLOSED); runtime-часть «R4 worker_restart» (S/I/U/reset; cold start oldepoch inert; **без** startup DELETE); backpressure при медленном CH (≤2 пакета в полёте, таймауты профиля worker 60 с); watermark `processed_until = T_k − 31 с`; empty-cycle checkpoint ≥ раз в 5 с.

**Файлы:** `crates/processing` (cycle/leader/read/CAS); тесты с journal fixture + CH; config types для батча. Бинарник без job.

**E4:** bottom-aware query (all-empty/first101/missing timestamp/empty CAS); LSN barrier / NULL LSN fail-closed (degraded bypass только при опубликованной деградации — поведение согласовано с ADR-0001 §8); CAS false → нет H/bytes; exact retry → false; crash между CH checkpoint и CAS → повтор не меняет суммы (локальный harness); H cleanup 2fork restorefloor110>H90 denied until H advance (producer/H side); ≤2 in flight; пакет 50k/32MiB/2s (жёстко ≤5 с).

**Зависит от:** S1, S3. **Риски:** прямой UPDATE cursor в обход helper; включение job «для удобства отладки»; смешение ledger-задачи (3-03).

**Можно слить:** E4 зелёный; бинарник без processing job.

### S5

**Устойчивость цикла + включение в бинарник. После:** S1…S4.

**Цель:** карантин/повторы/fence/реестр удалений/нечистый старт/сверка `mapping_v`; затем **впервые** зарегистрировать processing job в `worker` — цикл уже полный по ADR-0006 п. 3 и п. 9.

**Закрывает:** «Карантин и предохранитель ADR-0006 п. 9» (классы ошибок, предохранитель 1%/100/1000, generation fence до карантина); «Реестр удалений» (снимок ≤5 с, `registry_seq` в CAS в т.ч. пустого цикла, фильтр под `cp_collector`, стоп на регрессе, unknown `project_id` + alert, сироты 7 сут — логика worker; runner 4-06 не здесь); startup «`ver`, `mapping_v`…» (SELECT max `mapping_v` из raw∪staging∪quarantine, отказ если данные новее; откат курсора после нечистого CH как restore шаг 4); durable path «Передача 0-37 / ADR-0001 §8» (реальные CH writes→checkpoint→CAS под leader lock, включая crash между границами; `processed_until`/registry_seq и пустые циклы); тест «Готово, когда»: остановка worker между записями не меняет сумм; generation fence из «Готово, когда».

**Файлы:** `crates/processing` (quarantine/retry/registry/fence/startup); `crates/worker` (регистрация job, секция CH + `worker_reader` + `collector_db` для реестра, readiness); тесты process/integration.

**E5:** временная ошибка → повтор пакета без карантина; детерминированная → 3 попытки → карантин, курсор идёт; неповторяемый код → bisect до строки (список — см. открытый вопрос Q1); предохранитель останавливает без сдвига; 3 restart → поштучно; filter registry до карантина; hold не фильтрует запись property_key (S6 уточняет jobs); process-тест stop между INSERT raw / checkpoint / CAS; mapping_v выше своей → отказ старта; unclean CH → rollback cursor path.

**Зависит от:** S1…S4. **Риски:** включение до готовности S4; чтение реестра не под `cp_collector`; запись exception text в карантин/логи.

**Можно слить:** E5 зелёный; processing job в бинарнике включён и покрыт crash-тестом; builder/реестры ещё могут отсутствовать (нет «полуцикла»: основной путь записи корректен без них).

### S6

**Задания реестров, фильтр удалённых ключей, hold, test-hooks. После:** S5.

**Цель:** hourly/daily registry jobs под `cp_collector`; фильтр deleted keys в properties/redacted/removed; hold-семантика; часы worker за `test-hooks`.

**Закрывает:** остаток «Миграция `event_name_registry` и задание обоих реестров» (лимит 100 **кроме** `deleted`, флаги >500 имён и id-подобные, письма по ADR-0005/0006 — если письмо вне «Пишет», только событие/хук для существующей почтовой задачи); «Фильтр удалённых ключей» (К-32; имя не в raw/staging/`system.mutations`/файлах мутаций — worker-сторона фильтра; мутации удаления ключа остаются 4-06); «Hold после restore» (worker: только `deletion_registry`; held property_key пишется; сборщик/задания реестров не трактуют hold как удаление; query-скрытие — 3-04); «тестовый крючок test-hooks» (управляемые часы → `processed_until`/checkpoint для harness 3-07).

**Файлы:** `crates/processing` (registry jobs, deleted-key filter, hold reads); `crates/worker` (регистрация jobs); feature `test-hooks`; тесты лимита 101-й живой / 100 живых + N deleted.

**E6:** 101-й живой при N deleted → `auto_denied`; при 100 живых + N deleted новый ключ принимается; upsert не перетирает `deleted`; имя удалённого ключа отсутствует в записанном raw/staging тестового прогона; held key проходит запись; часы test-hooks детерминируют watermark; без feature — хуков в сборке нет (как G-26).

**Зависит от:** S2, S5. **Риски:** трактовать hold как delete; пересоздание registry DDL; раздувание «Пишет» почтовым UI.

**Можно слить:** E6 зелёный.

### S7

**Сборщик дня, lock обслуживания, ночная сверка, restore-min на стороне worker. После:** S5, S6.

**Цель:** builder внутри того же leader lock (ADR-0006 п. 6); ночная сверка `agg_day`; `frozen_day_digest` при заморозке; worker-side restore overlap/min после независимой нормализации CH (без CLI 4-07).

**Закрывает:** «Сборщик дня, lock обслуживания, ночная сверка `agg_day` (п. 6); запись `frozen_day_digest`…»; worker-часть «Final review seam 0-37» / restore абзаца «Передача 0-37» (CH overlap 10 мин → независимая нормализация → `min` под leader lock; lost tail 150 не отсекает 120; known position без `accepted_at` — первый цикл без time pruning; unknown/sibling STOP); закрытие оставшихся пунктов «Готово, когда», ещё не покрытых S5 (чтение+пакеты+идемпотентность+checkpoint+backpressure+повторы/карантин+fence уже в S4–S5; здесь — полнота обслуживания дня). O-7/2-14: код и локальный smoke догона **без** утверждения замера ≥2000 EPS (замер — 5-02).

**Файлы:** `crates/processing` (builder, night verify, restore-position); `crates/worker` (jobs под тем же lock / maintenance pause); тесты REPLACE PARTITION day, pause, digest; negative min-before-normalization.

**E7:** день собирается при closed `processed_until` и dirty/marker условиях п. 6; `maintenance_pause` останавливает builder; freeze пишет digest; restore-min fixtures C90/S110/p150lost→110; p105→90; unbound origin CLOSED; builder без `ALTER DELETE` на raw (права 3-01 / Дополнение 3-01).

**Зависит от:** S5, S6. **Риски:** утащить trial-retention CH или mutation runner (4-06); объявить E2E 3-07 выполненным; заявить EPS PASS без 5-02.

**Можно слить:** E7 зелёный; карточка 3-02 по требованиям своей зоны закрыта тестами срезов; evidence 3-07/gate 3-08 ещё впереди.

## Матрица покрытия

Источник — [карточка 3-02](../backlog/stage-3.md#3-02-worker) на срезе `62ac19e00`. Перебраны поля шапки и все маркированные пункты «Требования» / «Готово, когда». Пункты других тикетов помечены явно.

| Пункт карточки | Срез / получатель | Критерий / тест |
| --- | --- | --- |
| **F1. Зависит от** — 2-01, 3-01 | S1…S7 | Перед S1 сверены влитые 2-01/3-01 на срезе |
| **F2. Пишет** — processing, worker, postgres regs, journal ACL | S1…S7 | Diff каждой S ограничен «Пишет»; journal — только activation grants/LOGIN |
| **F3. Готово, когда** — чтение, пакеты, идемпотентность, checkpoint, backpressure, повторы/карантин, fence; тест stop между записями | S3–S5 (ядро), S7 (день) | E3 запись; E4 цикл/пакет/backpressure; E5 карантин/fence/stop-тест; E7 builder |
| **T01. Передано из 2-01 S2** — `commit_processing` под `(10601,1)` / `processing_leader_try`, exposure v1, retry/conflict | S1 (ACL+session), S4 (вызов из цикла) | E1 lock/exposure/DateStyle; E4 producer CAS |
| **T02. Передано из 2-01 S3** — EXECUTE `standby_flush_lsn`, LOGIN, SELECT meta, policy; E LSN на `journal_e3.py` | S1 | E1 LSN / NULL / audit grant |
| **T03. Передано из 2-31** — только `processing_leader_try`; красный `leader_processing_worker` → allow; `row_security=off` | S1 | E1 policy + red control flip |
| **T04. Передано из 2-30** — не читать `journal_db`; своя секция/`worker_reader` | S1 | E1 config refuse wrong role |
| **T05. O-7/2-14** — worker ≥2000 EPS для backlog; замер 5-02 | S7 (код/smoke), **вне 3-02: 5-02** | Карточка: «измерение — 5-02»; 3-02 не ослабляет требование |
| **T06. R7 source-only PARENT ADJUDICATION** — producer 3-02 receipt/prefix; CP mint 3-03; recovery 4-07/4-08; FIRSTHEALTHYLIVE/E2E 3-07 | S4 (producer receipt), **вне: 3-03, 4-07, 4-08, 3-07** | E4 prefix/OLD floor/same txn; runtime/MODEL NOT_TESTED честно |
| **T07. R6 four fixes** — worker typed receipt; CP writer 3-03; archive/seed/verify15 иные владельцы | S4, **вне: 3-03, 4-07** | E4 receipt; CP/ledger части не в 3-02 |
| **T08. R4 checkpoint-only projection** — DDL 3-01, producer 3-02, restore/replay 3-07 | S3 (producer), **вне: 3-01 (DDL done), 3-07** | E3 tags/NULL/roundtrip/≤5s before CAS |
| **T09. R4 worker_restart cold start** — oldepoch inert; S/I/U/reset; no startup DELETE | S4–S5 | E4/E5 point lookup; DELETE ACL negative (S1/S4) |
| **T10. R3 full grant first consumer** — весь allowlist §12; LOGIN здесь; bottom-aware tests | S1 (grants), S4 (bottom query) | E1 actual LOGIN±; E4 bottom101/emptyCAS |
| **T11. R2 producer** — `commit_processing` вместо direct UPDATE; H/atomic; vectors; first migration activates LOGIN | S1 + S4 | E1 activation; E4 J150/…/atomic crash |
| **T12. Final review seam 0-37** — H=C; rebase piecewise; worker min; proof bodies вне PGDATA → 4-07 | S7 (worker min/rebase consumer), **вне: 4-07/4-08 (proof copy/CLI), 3-07 (E2E)** | E7 min fixtures; parent-inventory fallback запрещён в коде worker |
| **T13. Review fix 0-37** — bind dataset+activation; ancestor до clamp; negatives CLOSED | S3–S4 | E3/E4 origin bind + CLOSED |
| **T14. Передача 0-37 / ADR-0001 §8** — durable CH→checkpoint→CAS; restore overlap/min; ACL first consumer; evidence 3-07/exit 3-08 | S1 (ACL), S5 (durable path), S7 (min), **вне: 3-07, 3-08** | E5 crash boundaries; E7 min; «интеграционное evidence получает 3-07» |
| **T15. test-hooks** — часы worker для freshness 3-07 | S6 | E6 hooks on/off |
| **T16. Цикл и пакет** — 50k/32MiB/2s/≤5s; ≤2 in flight; empty checkpoint ≤5s | S4 | E4 |
| **T17. Протокол чтения §8** — T_k, txid\<h, LSN, watermark, leader, cursor/bytes | S4–S5 | E4/E5 |
| **T18. ver / mapping_v / t_raw / unclean / payload_format / max mapping_v startup** | S3 (encode), S5 (startup/unclean) | E3/E5 |
| **T19. Карантин и предохранитель п. 9; список неповторяемых кодов по итогу 3-00** | S5, **вне по списку кодов: 3-00→5-02** (см. Q1) | E5 классы ошибок; interim list — открытый вопрос |
| **T20. Гранты реестров + расширение теста 1-03** | S2 | E2 |
| **T21. Миграция event_name_registry + задания реестров; лимит 100 excl deleted; флаги** | S2 (DDL), S6 (jobs/тесты лимита) | E2/E6 |
| **T22. Фильтр удалённых ключей (К-32)** | S6 | E6 |
| **T23. Сборщик дня, lock, ночная сверка, frozen_day_digest** | S7 | E7 |
| **T24. Hold после restore** | S6 (worker/jobs), **вне query-скрытие: 3-04** | E6; карточка: «скрывает их query-слой 3-04» |
| **T25. Реестр удалений** — снимок ≤5 с, registry_seq, фильтр `cp_collector`, регресс, unknown project, сироты 7 сут | S5 | E5; runner/физическое удаление — **4-06** |
| **G1. Чтение журнала** | S4–S5 | E4/E5 |
| **G2. Пакеты по байтам/строкам/времени** | S4 | E4 |
| **G3. Идемпотентная запись ADR-0006** | S3–S5 | E3/E5 |
| **G4. Checkpoint** | S3–S5 | E3/E5 |
| **G5. Backpressure при медленном CH** | S4–S5 | E4/E5 |
| **G6. Ограниченные повторы и очищенный карантин** | S5 | E5; **переобработка — 3-13** |
| **G7. Проверка generation fence** | S5 | E5 |
| **G8. Тест: stop между записями не меняет сумм** | S5 | E5 process |

**Пунктов покрытия:** F1–F3 + T01–T25 + G1–G8 = **36**; непокрытых внутри 3-02 **0**; явно переданных наружу: 3-00/5-02 (коды/EPS measure), 3-03 (ledger/CP mint), 3-04 (hold в query), 3-07/3-08 (E2E evidence), 3-13 (reprocess), 4-06 (мутации/trial CH), 4-07/4-08 (recovery/proof CLI).

Обратная сверка: S1 ← T01–T04,T10,T14(ACL); S2 ← T20,T21(DDL); S3 ← T08,T13,T18(encode),G3–G4; S4 ← T01,T06–T07,T09,T11–T13,T16–T17,G1–G2,G5; S5 ← T14,T18–T19,T25,G3–G8; S6 ← T15,T21–T22,T24; S7 ← T05,T12,T14(min),T23.

## Открытые вопросы

Места, где карточка / ADR / модель расходятся или оставляют выбор исполнителю. Без молчаливых решений.

### Q1. Список неповторяемых кодов ClickHouse 26.8

- **Суть:** T19 требует «список неповторяемых кодов по итогу 3-00», а [3-00 отложен до этапа 5](../backlog/stage-3.md#3-00-проверки-до-реализации-clickhouse) вместе с 5-02.
- **Варианты:** (A) interim allowlist из примеров ADR-0006 п. 9 (`CANNOT_PARSE_*`, `TYPE_MISMATCH`, `TOO_LARGE_STRING_SIZE`) + любой unknown → temporary; (B) блокировать S5 до 3-00; (C) вынести bisect/quarantine-by-code в 5-02.
- **Рекомендация:** **A** в S5 с явным `TODO(3-00)` и тестом «unknown → temporary»; пересмотр списка — follow-up после 3-00/5-02. B останавливает этап 3; C ломает «Готово, когда» карантина.

### Q2. Когда впервые включать processing job в бинарник

- **Суть:** S3–S4 дают полный путь в библиотеке; S5 добавляет карантин/реестр. Включать ли job уже в конце S4?
- **Варианты:** (A) только с S5 (есть fence/registry/карантин); (B) с S4 под config-flag default off; (C) с S4 сразу on.
- **Рекомендация:** **A**. Флаг (B) — полуготовое включаемое поведение, запрещённое принципом 2. C без фильтра реестра нарушает ADR-0006 п. 9 / ADR-0007 п. 4 («фильтр до карантина»).

### Q3. Объём «писем» при флагах реестра имён/ключей

- **Суть:** T21 ссылается на письма (ADR-0005 пп. 10–11). «Пишет» 3-02 не включает `crates/api` / mail templates.
- **Варианты:** (A) только tracing/metrics + строка outbox через уже существующий CP API job, если контракт есть; (B) расширить «Пишет»; (C) отложить письмо до тикета UI/API.
- **Рекомендация:** **A/C гибрид:** S6 пишет флаг и событие, достаточное для существующей инфраструктуры уведомлений; новое письмо/шаблон — отдельный тикет или 3-04/API, если консилиум не укажет иначе. Не расширять «Пишет» молча.

### Q4. Builder до или вместе с основным циклом

- **Суть:** сборщик — отдельная задача того же процесса/lock (ADR-0006 п. 6), но «Готово, когда» перечисляет чтение/запись/checkpoint раньше builder-абзаца требований.
- **Варианты:** (A) S7 после S5 (как в плане); (B) тот же merge, что S5; (C) отдельный тикет.
- **Рекомендация:** **A**. Карточка один тикет — C отвергнут; B раздувает review и смешивает crash-path записи с REPLACE PARTITION.

### Q5. Dual-use `cp_collector`: retention 3-01 + registry filter/jobs 3-02

- **Суть:** один login уже в worker для night retention; S5/S6 добавляют чтение `deletion_registry` / registry jobs на том же пуле.
- **Варианты:** (A) один pool `collector_db`; (B) два пула с тем же user; (C) отдельная роль.
- **Рекомендация:** **A** — модель уже назначает `cp_collector` и retention, и фильтру/реестрам (SEC2-3 / S3-10). Новых ролей карточка запрещает. Следить за `maintenance_pause` и таймаутами, чтобы registry snapshot ≤5 с не блокировал retention window.

### Q6. Граница worker-side restore-min vs CLI 4-07

- **Суть:** T12/T14 требуют overlap→normalize→min под leader lock; proof bodies/manifest/ELIGIBLE — вне PGDATA у 4-07.
- **Варианты:** (A) S7 реализует чистую функцию min/rebase + тесты на фикстурах позиций; CLI/host proof — 4-07; (B) тащить CLI в 3-02; (C) отложить весь min в 3-07.
- **Рекомендация:** **A**. C лишил бы 3-02 закрытия T12/T14; B выходит за «Пишет».

### Q7. Нужен ли отдельный срез на «только config/probes» после S1

- **Суть:** readiness сейчас на `journal_maint_db` + CH + collector; после включения processing понадобится probe `worker_reader` / journal consumer DB.
- **Варианты:** (A) добавить probe в S1 вместе с секцией; (B) в S5 вместе с job; (C) отдельный S.
- **Рекомендация:** **A для секции+валидации роли**, **B для readiness-зависимости «цикл жив»**. Отдельный S не нужен (ожидание 5–9 срезов уже закрыто семью).

## Решения координатора (2026-12-07)

План принят. Порядок слияний сохраняется, но срезы без общих файлов идут параллельно в отдельных ветках от `main`: **S1, S2 и S3 — одновременно** (S1: `migrations/journal`, `scripts/ci/journal_*`, конфиг worker; S2: `migrations/postgres`, `scripts/ci/cp_*`; S3: новые модули `crates/processing`). S4 стартует после слияния S1 и S3, дальше — по плану.

- **Q1 → A.** Временный список неповторяемых кодов из примеров ADR-0006 п. 9; любой неизвестный код — временная ошибка; тест «unknown → temporary»; пометка `TODO(3-00)` в коде. Пересмотр списка — вместе с 3-00 в этапе 5 (получатель 5-02).
- **Q2 → A.** Задание обработки впервые регистрируется в бинарнике только в S5. Флагов «выключено по умолчанию» нет.
- **Q3 → A/C.** S6 пишет флаг реестра и событие (метрика и строка лога в каталоге телеметрии), письма не шлёт. Шаблон и отправка письма о флагах реестра — передача в тикет почтовых уведомлений этапа 4; координатор вносит строку в карточку получателя при закрытии 3-02.
- **Q4 → A.** Сборщик дня — S7, после S5 и S6.
- **Q5 → A.** Один пул `collector_db` для retention и реестров; снимок реестра ≤ 5 с не должен ждать ночного окна retention (отдельные таймауты запросов).
- **Q6 → A.** S7 — чистая функция min/rebase и тесты на фикстурах позиций; proof bodies, manifest и CLI — 4-07.
- **Q7 → A + B.** Секция `worker_reader` и проверка роли при старте — S1; зависимость readiness «цикл жив» — S5.

Каждый срез проходит свежее ревью на другой модели (до двух проходов, остаток — консилиум) и CI координатора. `journal-live` координатор запускает после S5 и перед закрытием 3-02.

## Оценка: journal-live vs быстрые шаги

По [workflow](../process/workflow.md#правила-для-всех-исполнителей): до первой выкатки обычный прогон; `journal-live` (~60 мин) — только координатор / `--full`.

| Срез | Достаточно быстрых шагов | Нужен journal-live (координатор) |
| --- | --- | --- |
| **S1** | Да: `journal-schema` (+ embedded `journal_e3` LSN), unit ACL | Желателен контрольный прогон координатора на ACL-активации first-consumer перед объявлением 3-02 done; не блок merge S1, если E1 в `journal-schema` зелёный |
| **S2** | Да: `postgres-schema` / grant tests | Нет |
| **S3** | Да: `cargo test -p metrilark-processing`, CH integration/`--only` при необходимости | Нет |
| **S4** | Да: journal fixture + CH harness в `journal-schema` или `integration` | Рекомендуется координатору прогнать `journal-live` после S4/S5 (пустой journal + worker binary ещё без job на S4 — польза ниже) |
| **S5** | Да для merge: process crash-тест + `journal-schema` | **Да, для приёмки тикета:** `journal-live` («ingest and worker on an empty journal») после включения job — координатор |
| **S6** | Да: unit/integration registry + hooks | Нет обязательного; privacy-canary имени ключа — `--only privacy-canary` если затронут canary path |
| **S7** | Да: builder/unit + CH day fixture | Опционально повтор `journal-live` / узкий integration на freeze; полный E2E day — у 3-07 |

**Итого:** merge каждого среза опирается на быстрые обязательные шаги. **Обязательный journal-live у координатора** — после S5 (включённый consumer) и повторно перед закрытием 3-02 / передачей в 3-07; S1 может получить контрольный live по усмотрению координатора.

## Проверка границ этого шага

Изменён только этот план. Карточки, ADR, код, migrations, scripts и compose не меняются; CI не запускался. Следующая задача автоматически не начата. Коммит — только `docs/reviews/3-02-slicing-draft.md` по поручению шага 0.
