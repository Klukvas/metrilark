# ADR-0001: Долговечный журнал приёма и модель отказов

- **Статус:** Пересмотрено консилиумом 0-37 после принятого 2-00 (`cbbd938`, source `6a15dad`); контракт условный, реализация 2-01 закрыта до условий из [карточки 2-01](../backlog/stage-2.md#2-01-журнал-приёма): 2-09, принятый 2-16, PASS 2-17, 1-10 и 2-07. 2-08 закрыт с отрицательным итогом и больше не блокирует 2-01. 2-00 завершён с `ADR_REVIEW_REQUIRED`, а не подтверждением ADR. Новые allocator/eligibility и 4h-кандидат в 0-37 **NOT_TESTED**; [решения, границы и передачи](../reviews/journal-adr-revision.md). Исходное решение 0-06 от 2026-11-11 и его особые мнения сохранены ниже как история. Пересмотрено 2-11: перечисленные detectable cases, включая расхождение фаз meta/host до admission, — CLOSED; coherent rollback — исключённый известный риск физической непрерывности; для обеих keytables допустимы только UTC hourly leaves. Два пункта 2-09 больше не требуют `ADR_REVIEW_REQUIRED`; физические проверки остаются открыты ([отчёт после 2-11](../reviews/spike-journal-model.md)). 2-12: освобождение данных с нулевым tombstone; candidate B STOP. 2-13: candidate C принят вместо B. Пересмотр 2-16 по ответу владельца 2026-11-15 (3): primary received_at, guard 5 мин, privacy deadline W+2h, эксплуатационный clock SLO; физическая проверка часов — 5-03 на реальном железе. 2-16 ждёт слияния, нагрузка 2-17 не выполнена; capacity NOT_TESTED, 2-01/2-07 CLOSED.
- **Дата:** 2026-11-11
- **Владелец:** Архитектор; Rust data
- **Блокирует:** этап 2, реализация ingestion
- **Консилиум:** архитектор; security и privacy; эксплуатация и стоимость. Два раунда. В первом совпали выбор журнала, размещение, синхронная репликация, ручной promote, механизм ключей и протокол чтения; по 12 пунктам позиции разошлись. Во втором раунде 6 пунктов решены единогласно, 6 — большинством. Несогласие — в «Особых мнениях».
- **Связано:** план, разделы «Выбор долговечного журнала», «Память и достоверность данных»; [capacity.md](../architecture/capacity.md) §1, §3, §4, §6; [ADR-0002](0002-event-time-and-dedup.md) §1, §4, §7–§9 — требования к хранилищу ключей; [ADR-0005](0005-visitor-identification.md) — соль visitor и минимизация; [ADR-0009](0009-tech-stack-hosting.md) — узлы, WireGuard, Tang; [ADR-0004](0004-quota-admission-control.md), [ADR-0006](0006-clickhouse-dedup-aggregates.md), [ADR-0007](0007-deletion-lifecycle.md), [ADR-0008](0008-retention-backup-restore.md) — решения, которым этот ADR передаёт требования

## Контекст

Ingestion выдаёт ACK только после долговечной записи. Журнал определяет задержку приёма, место дедупликации, поведение при перегрузке и число компонентов в эксплуатации. Первый релиз реализует ровно один путь, без слоя переключения между реализациями.

Входные цифры — [конверт нагрузки](../architecture/capacity.md): 40 EPS штатно, пик 500 EPS × 30 мин, глобальный потолок 600 EPS, p95 приёма ≤ 200 мс; бюджет необработанных записей 4 ГиБ, обработанные хранятся 72 ч, но не больше 8 ГиБ; ключи дедупликации — 6 ГиБ. Сопровождает один человек, узлы — два, оба в Хельсинки ([ADR-0009](0009-tech-stack-hosting.md)).

## Решение

### 1. Журнал — отдельный кластер PostgreSQL

Журнал и ключи дедупликации живут в **отдельном кластере PostgreSQL 18.6** `journal-pg`. NATS JetStream отклонён.

| Критерий | PostgreSQL inbox | NATS JetStream |
| --- | --- | --- |
| Атомарность записи с ключами `event_id` и `business_key` (обязательна по ADR-0002 §7) | Одна транзакция | Нет: поток и KV — разные потоки, CAS только по одному ключу, `Nats-Msg-Id` не сравнивает отпечаток и держит окно в памяти (13,8 млн id за 96 ч) |
| Узлы для репликации | Два: primary и физическая реплика | R3 требует третьего узла и утраивает объём журнала (триггер пересчёта capacity §7); R2 при потере любого узла останавливает запись |
| WAL и сеть | ≈ 1,3–1,5 КБ WAL на событие: ≈ 60 КБ/с штатно (≈ 5 ГБ/сут), ≈ 0,8 МБ/с на пике — мелочь для NVMe и WireGuard | — |
| Эксплуатация | Тот же образ, sqlx, `postgres_exporter`, `pg_basebackup`, навыки promote | Новая система для ночной отладки, свой формат хранения и восстановление, своя аутентификация |
| Стоимость | €0/мес, ≈ 3 ГиБ RAM на основном узле и отдельный том на каждом | Третий узел и часы оператора |

**Почему отдельный кластер, а не база в кластере control plane.** WAL, `archive_mode`, `synchronous_standby_names` и горизонт xid задаются на весь кластер. Отдельная база всё равно попала бы в PITR-архив control plane (запрещено capacity §4), навязала бы синхронную репликацию control plane, а длинные транзакции control plane держали бы горизонт чтения журнала (п. 6). Дополнительно: компрометация API не даёт доступа к журналу, а ingestion — к control plane; соль visitor остаётся только в control plane ([ADR-0005](0005-visitor-identification.md), п. 3).

### 2. Размещение и ресурсы

| Параметр | Значение |
| --- | --- |
| Primary | Основной узел (AX42), рядом с ingestion №1, активным worker и ClickHouse |
| Реплика | Физическая streaming-реплика на втором узле (CX43), подключение через WireGuard, роль `replicator` в `pg_hba` только с WireGuard-IP второго узла, `scram-sha-256` |
| Порт | Отдельный, только внутри WireGuard |
| Том | **Отдельная файловая система 40 ГиБ на каждом узле** (LV на LUKS, XFS): данные журнала и ключей 24 ГиБ + слот WAL 4 ГБ + `max_wal_size` 2 ГБ ≈ 30 ГиБ, остальное — запас сверх аварийного порога 2 ГиБ (п. 9) и служебное место ФС. ClickHouse и control plane не могут занять место под WAL журнала |
| Память primary | `mem_limit` **3 ГиБ**, `shared_buffers` 1 ГиБ, `work_mem` 4 МБ, `maintenance_work_mem` 256 МБ |
| Память реплики | `mem_limit` 1 ГиБ, `shared_buffers` 256 МиБ (раскладка ADR-0009). При promote runbook поднимает до **3 ГиБ** |
| `max_connections` | 60; у каждого пула приложения свой жёсткий предел |
| WAL | `wal_level=replica`, `wal_compression=lz4`, `max_wal_size=2GB`, `checkpoint_timeout=15min` |
| Архив и бэкапы | `archive_mode=off`, бэкапов и PITR у журнала нет. Снимки томов запрещены ([ADR-0009](0009-tech-stack-hosting.md)) |
| Слот репликации | Физический, `max_slot_wal_keep_size = 4GB` (≈ 19 ч простоя реплики при 40 EPS). Сверх лимита слот инвалидируется, реплика пересоздаётся через `pg_basebackup` (≈ 25 ГБ: около 5 мин по 1 Гбит/с в идеале, через WireGuard на shared vCPU — заложить до 30 мин) |
| Блокировки | `max_locks_per_transaction = 1024` (п. 5), ≈ 18 МБ общей памяти |
| Прочее | `max_prepared_transactions = 0`, `hot_standby_feedback = off` (с реплики никто не читает) |

### 3. Подтверждение и деградированный режим

**Нормальный режим.** `synchronous_standby_names = 'journal_standby'`; для роли `ingest_writer` — `synchronous_commit = on` (реплика сделала flush). Для всех остальных ролей — `local`. ACK означает: событие на дисках двух узлов. `remote_write` отклонён: он теряет событие при одновременной потере primary и падении ОС реплики. `remote_apply` не нужен: с реплики никто не читает.

**Деградация.** Если реплика недоступна, приём не останавливается, а автоматически переходит на подтверждение одним узлом (RAID1, локальный fsync).

| Параметр | Значение |
| --- | --- |
| Кто переключает | Подкоманда `metrilark journal-guard`, контейнер на обоих узлах; активен только там, где `pg_is_in_recovery() = false` |
| Права guard | Без superuser: `GRANT ALTER SYSTEM ON PARAMETER synchronous_standby_names`, `EXECUTE` на `pg_reload_conf()`, `pg_signal_backend` (для reaper, п. 7), `pg_monitor` — чтобы видеть `wait_event`, `xact_start` и `sync_state` чужих ролей (без этих прав поля приходят NULL, и отказ тихий). Guard не принимает трафик из интернета |
| Вход в деградацию | 10 с подряд нет standby со `state = 'streaming'` и `sync_state = 'sync'`, **или** любой backend `ingest_writer` ждёт `wait_event = 'SyncRep'` дольше 10 с. Действие: `ALTER SYSTEM SET synchronous_standby_names = ''` и `pg_reload_conf()`. Сброс параметра отпускает уже ждущие commit |
| Возврат | Реплика 60 с подряд в `streaming` с отставанием flush < 16 МиБ. Возврат — не чаще раза в 5 мин после предыдущего входа; вход в деградацию этим ограничением не задерживается |
| Учёт | Таблица `durability_log(mode, at, from_lsn, to_lsn, caught_up_lsn)`, пишет guard с `synchronous_commit = local`. Начало окна `from_lsn` — последний `flush_lsn` реплики до переключения: commit, отпущенные сбросом параметра, имеют LSN ниже LSN переключения, но на реплике их нет. Окно закрыто, когда `flush_lsn` реплики ≥ LSN возврата. Метрики: «подтверждено в деградированном режиме» по организациям, «время в деградации за месяц» |
| Guard не работает | Режим не понижается, reaper не работает. Пока реплика здорова, приём идёт как обычно. Если реплика пропала, commit висят до её возврата, соединения пула исчерпываются, клиенты получают 503 (fail closed). Алерт на heartbeat guard старше 30 с. Бюджеты guard не считает (п. 9), поэтому его отказ при здоровой реплике приём не останавливает |
| Рестарт guard | `ALTER SYSTEM` переживает рестарт. При старте guard сверяет фактический `synchronous_standby_names` с последней строкой `durability_log`. Независимый алерт `postgres_exporter`: параметр пуст дольше 5 мин |
| Алертинг | Деградация обычно означает, что второй узел, где живут Grafana и Prometheus, недоступен. Поэтому алерт о деградации идёт через внешний heartbeat (O-12) или blackbox-проверку с основного узла. Это условие безопасной автоматической деградации; требование к тикетам 4-08 и 4-09 |
| Флаг | `journal.allow_degraded`, по умолчанию `true`. Если владелец потребует «ACK = две копии без исключений», флаг выключается: guard только поднимает алерт, приём при недоступной реплике отвечает 503 |

**Почему деградация, а не 503.** В строгом режиме доступность приёма ниже, чем у одного узла: любой простой CX43 (обслуживание Hetzner Cloud, ручная разблокировка LUKS через dropbear) — отказ приёма для всех. Один ночной час съедает месячный бюджет 99,9 % (43 мин), а браузерные события после 15 мин теряются неподтверждёнными. В деградированном режиме подтверждённые события теряются только при двойном отказе: реплика недоступна, и в это же окно погибает основной узел. Обещание «ACK = две копии, кроме объявленных окон деградации» измеримо.

### 4. Отказ основного узла и promote

Promote **только вручную** по runbook. Автоматический failover на двух узлах без свидетеля не отличает разрыв сети от смерти узла и даёт split-brain: основной узел жив, перешёл в деградацию и принимает события, а второй тоже стал primary. Patroni, etcd и pg_auto_failover не ставим.

Runbook promote (тикет 4-08):
1. Подтвердить отказ извне: внешний heartbeat, статус в Hetzner Robot, недоступность по публичному IP, а не только по WireGuard.
2. **Правило окна деградации.** Если основной узел пропал при открытом окне деградации, promote означает сознательную потерю подтверждённых в этом окне событий. Сначала — попытка поднять основной узел (перезагрузка через Robot, ожидание замены железа); promote — только если это невозможно в разумный срок.
3. **Fencing:** закрыть порт Tang на втором узле для IP основного (после перезагрузки основной узел не разблокирует LUKS и останется в initramfs); закрыть 443 основного узла в Hetzner Firewall; удалить WireGuard-peer основного узла; убрать его A-запись `ingest.`. Выключить основной узел через Robot API, если он отвечает. **Promote без fencing запрещён.**
4. **До journal promotion:** durable `eligible→consuming(operation_id,e,e+1)`, подтверждённый fencing шага 3, закрыть все SQL writers/приложения/pools, drain/terminate cached sessions; снять только context pre-promotion parent/candidate identities, snapshots и consuming/fence/drain evidence §4а (child timeline ещё не существует). Затем поднять `mem_limit` реплики журнала до 3 ГиБ и `shared_buffers` до 1 ГиБ и перезапустить её (параметр не меняется без рестарта), затем promote журнала и control plane **одной процедурой через trusted LOCAL physical actor**, не SQL-вызовом роли failover; actor затем читает child timeline/fork LSN и завершает operation receipt **после promotion: authoritative H/S/catalog POST capture, до reserve/publish/admission**: ingestion зависит от control plane (ключи проектов, соль visitor). Соль в UNLOGGED-таблице failover не переживает, в сутки failover visitors раздваиваются ([ADR-0005](0005-visitor-identification.md), п. 3). Сразу после verified local promotion control plane — `salt_restore_check()` (ADR-0008 п. 14, шаг 3a), затем `metrilark registry reconcile` ([ADR-0007](0007-deletion-lifecycle.md) п. 11), шаги auth из runbook промоута ([ADR-0003](0003-dashboard-auth-sessions.md) п. 5) и `export_keys_shred()` (шаг 5a). Если копия реестра недоступна, promote её не ждёт: runner удалений остаётся остановленным до reconcile.
5. Выполнить staged reserve → согласование control plane → publish по §4а, только для доказанно eligible кандидата; actual admission дополнительно требует sticky exposure/full-suffix gate, unproved fork/degraded loss CLOSED. Зафиксировать неизменную границу surviving prefix **до нового ingestion**; независимо нормализовать `ledger_cursor` по [metering.md](../contracts/metering.md#эпохи-журнала), зеркалить `ledger_position`, очистить историю и обнулить `journal_cursor.registry_seq`. Пока фазы и readback обеих баз не завершены, admission закрыт: атомарности двух БД нет.
6. Переключить ingestion №2 на локальный primary, запустить ротатор соли; затем открыть API кабинета без отчётов и экспортов (ADR-0008 п. 14, шаг 11a). Standby-worker **не стартует**, пока не выполнен шаг 7. Ingestion и worker при старте сверяют `journal_meta.epoch` с ожидаемым значением из конфигурации и без совпадения не работают. Это защита от ошибки конфигурации, а не fencing: от живого старого primary защищает только шаг 3.
7. После восстановления ClickHouse взять checkpoint с существующим перекрытием 10 мин, затем **оба** checkpoint независимо нормализовать по доказанной цепочке fork boundaries (§8); лишь потом выставить worker на их `min` под лидерским lock. Ledger сохраняет собственную transactional позицию и usage. При известной допустимой позиции без строки `accepted_at` первый цикл без временного pruning; неизвестная lineage — CLOSED, retention gap — явная процедура restore/gap.
8. После promote журнал работает **в деградированном режиме** до пересоздания реплики: `postgresql.auto.conf` физически не реплицируется, guard на новом primary сразу фиксирует деградацию.
9. Старый primary навсегда retired для прежнего назначения. Возврат — только wipe зарегистрированного слота и **новый `pg_basebackup` от последнего activated writer после его activation**, с новым incarnation/assignment и WAL marker (§4а). Старый диск, snapshot и original primary сами по себе eligible не становятся. `pg_rewind` не используем.

**Согласование с общим restore.** Promote — частный случай согласованного restore [ADR-0008](0008-retention-backup-restore.md) п. 14, и `metrilark failover` выполняет его шаги 1–11a, включая 3a и 5a (eligible path делит обязанности: шаг7 ADR0008 делает только source read/hold/pause; CP typed CAS и journal mirror write идут внутри шага8 после verified promotion/postH-S/reserve и до publish. Live unchanged path может завершить sameactivation rebase на7): всё закрыто, ротатор соли остановлен (шаг 1), promote control plane и журнала (шаги 3, 8 — здесь шаги 4–5), `salt_restore_check()` сразу после verified local promotion (3a: `pg_statistic` реплицируется физически, реплика свежее только по данным), reconcile реестра (4), auth (5), `export_keys_shred()` после reconcile и auth (5a: в окне лага реплики до 15 мин fence мог потеряться, вернул его reconcile), отмена писем из восстановленной базы, карантин вызовов провайдера и пауза заданий `maintenance_pause` (6), source hold/пауза journal_maint (7), затем typed CP CAS/readback и ledger mirrors после promotion/reserve в8, ledger (9), сверка с провайдером и снятие карантина `provider_outbox` (10), открыть ingestion и запустить ротатор соли (11, здесь шаг 6), открыть API кабинета без отчётов и экспортов (11a). Если копия реестра недоступна и reconcile отложен, отложенный `registry reconcile` в конце сам вызывает `export_keys_shred()` — иначе экспорты удалённых проектов остались бы скачиваемыми (находка gate N3-06, консилиум 0-31). Worker стартует по шагу 7 этого runbook после восстановления ClickHouse; `journal_maint` остаётся на паузе до `restore verify` (ADR-0008 шаг 16), иначе вытеснение при 8 ГиБ удалило бы партиции, нужные для replay от checkpoint восстановленного ClickHouse.

Физический шаг 4 выполняет local actor (§4а); SQL-части шагов 5–7 — роль `failover` (п. 12): шаг7 пишет только restore-поля cursor, поэтому команда берёт лидерский advisory lock worker — писатель курсора остаётся один. На шаге 5 команда очищает `ledger_position_history` и ставит паузу очистки `journal_meta.maint_paused_at` (п. 9). Шаги 3–6 оформляются одной командой `metrilark failover` с проверками предусловий; без неё ночью за 60 мин пять ручных действий в Robot, Cloud Firewall, DNS, WireGuard и Tang нереальны. Команда и учение — тикеты 4-08 и 5-03.

**Спасение записей окна деградации** — не часть runbook первого релиза. Если основной узел погиб в окне деградации, а диски уцелели, теоретически записи с LSN выше полученного репликой можно перенести в новый primary. Но без отдельного проверенного инструмента это опасно: клиент мог уже повторить событие и получить новый `accepted_at`, а проект — быть удалён. Такой инструмент обязан работать под `journal.lock_keys`, пропускать события, чей ключ уже есть, применять реестр удалений и `generation`, выдавать `txid` и `seq` заново, сохранять `analytic_date`, `visitor_id`, `batch_index` и payload исходной записи ([ADR-0006](0006-clickhouse-dedup-aggregates.md) п. 2). До его появления потеря окна деградации принимается как есть.

Цель по времени: ≤ 30 мин днём, ≤ 60 мин ночью. Это **цель, а не обещание**: один ночной promote больше месячного бюджета 99,9 % (43 мин). Что видят клиенты до promote — в модели отказов (п. 11).

### 4а. Диапазоны seq и полномочие на следующую генерацию

**Скалярный offset сохраняется.** `W = 2^40 = 1099511627776`,
`R(e) = [(e−1)W+1, eW]`, `1 ≤ e ≤ 8388607`. Вычисления границ — checked wide
arithmetic **до** приведения в bigint. PostgreSQL принудительно задаёт `MINVALUE` и
`MAXVALUE` диапазона, `INCREMENT 1`, `NO CYCLE`, production `CACHE 1`.
Для `a < b`: любой старый `x ≤ aW < (b−1)W+1 ≤ y` нового диапазона. Поэтому
неограниченный disconnect, aborted allocations и ранее выданный cache не дают
пересечения диапазонов. Это доказательство относится к неизменным offset **durably
published строк**: transient `nextval` до crash/COMMIT не получает гарантии сохранности.
Abort расходует номер; `setval` не транзакционен. [Семантика sequence PG18](https://www.postgresql.org/docs/18/functions-sequence.html).
Максимум последнего диапазона `9223370937343148032 < INT64_MAX`; следующий e
запрещён. Исчерпание диапазона или overflow — CLOSED и алерт. Продление только тем же
staged fenced handoff на никогда не использованный диапазон; самостоятельного rollover
или расширения cap при отключённом кандидате нет. `ver = INT64_MAX − journal_seq` и
accepted identity `(environment_id, source_class, event_id, accepted_at)` неизменны;
origin строки не подменяется текущей эпохой. Обычный порядок чтения — `(txid, seq)`.

**Authority — конечная eligible chain, не выбор большого числа.** Ровно два известных
physical slots, один active writer и не больше одного fresh standby с одноразовым eligible
assignment. `e=1` допустим только для доказанно нового пустого dataset. Потеря PGDATA
существующего namespace не разрешает bootstrap. LOGGED `journal_meta` хранит
`dataset_id`, `generation` (то же значение, что cursor `epoch`), `activation_id`, `phase`
(`pending`/`active`), `active_slot`, его `incarnation`, `designated_target`, `target_incarnation`, `assignment_id`, `operation_id`; `epoch=generation` — enforced compatibility invariant. Точные типы/null/phase invariants — в [модели](../architecture/data-model.md#курсоры-и-служебные-таблицы).
Append-only `journal.generation_lineage` хранит parent/child generation и activation IDs,
physical system identifier, timeline/fork LSN и surviving prefix `(txid, seq)` либо явный bottom.
Старые границы не редактируются, даже когда строки очищены retention.

Отдельная запись failover CLI на хосте **вне PGDATA, PG backup, CP PITR и basebackup copy**:
`host_id`, `volume_incarnation`, `assignment_id`, состояние
`retired`/`eligible`/`consuming`/`active`, operation ID и parent/child generation.
Изменение — exclusive lock, atomic replace, file fsync и directory fsync до следующего шага.
Это не абсолютно неоткатываемое хранилище: предположение — физическая непрерывность
слота и доверенный lifecycle. **CLOSED относится только к проверенным detectable cases:** утрата
записи, cloned slot IDs, неизвестная lineage, обнаруженная standby впереди primary;
проверенные частичные откаты — host `eligible` при handoff `consuming`/`published`,
host `consuming` при PG handoff/meta до consume и target meta `pending` при host `active`/
handoff `published`. Последнее расхождение закрывается до admission, включая exact retry.
UUID, hash и timeline сами authority не создают.

**Граница после 2-11 (решение B).** Согласованный откат всего узла либо PGDATA активного
writer в пределах той же activation при неизменной CLI-записи неотличим от прежнего
корректного состояния: CLI не хранит каждый выданный seq. VM/provider/LVM snapshot,
snapshot merge или восстановление файлов могут откатить sequence, xid и строки, сохранив
валидные meta/lineage/CLI. Такой coherent rollback **исключён предположением физической
непрерывности**, не детектируется и не объявляется CLOSED. Независимого nonrollback
witness/нового протокола нет; диагностические тесты модели сохраняют повторную выдачу seq.

**Проверенная граница до admission.** Существующие требования «Pending не разрешает admission»
и pending→active с readback ниже действуют также при crash/retry. Модель проверяет active
target meta для `published`/`admitted` handoff до продолжения operation. Регрессия заменяет
только target meta на сохранённую `pending` meta: host `active` и handoff `published`
сохранены; resume, publish retry, final seed и admit отвергают расхождение **до**
`admission=True`. Это исправление модели существующего invariant, без нового протокола,
witness или роли. PASS относится к перечисленным конечным векторам, не доказывает physical
continuity/coherent rollback ([отчёт после 2-11](../reviews/spike-journal-model.md#после-2-11)).

Enforcement: снимки томов и автобэкапы провайдера **OFF** на обоих и временных узлах
([ADR-0009, «Снимки дисков»](0009-tech-stack-hosting.md#инфраструктура-и-эксплуатация));
никаких journal backups ([ADR-0008 §1](0008-retention-backup-restore.md#1-сроки-хранения)).
Восстановление node volume/image запрещено. Узел из image имеет неизвестную lineage:
authority утрачена, **CLOSED → wipe slot → fresh basebackup** от текущего доказанного writer;
без него restore INCOMPLETE. Это правило оператора, не обещание автоматически распознать
скрытый согласованный rollback. Нарушение рассматривается также как privacy incident (§11).

Закрытие физического enforcement передаётся соседним задачам без их запуска:
**4-09** — IaC snapshots/autobackups OFF и запрет LVM snapshots journal LV;
**4-08** — runbook потери authority при rollback/image restore, CLOSED/wipe/fresh basebackup
и privacy incident; paging на standby ahead/replication break и CH/CP ledger cursors того же
dataset/activation впереди журнала. Эти алерты выявляют лишь часть расхождений, не закрывают
coherent risk. **5-03** — только detectable drills, включая image→unknown lineage→CLOSED/wipe;
**O-1/O-9** — владелец подтверждает snapshots OFF. Риск допустим только как исключённый:
независимая причина запрета снимков — соль ADR-0005 п. 3; dedicated hosting без snapshots,
и отсутствие overage (O-5) ограничивают ущерб, но не доказывают непрерывность.

Кандидат получает ровно одно unconsumed assignment только после чистого `pg_basebackup`
с **текущего последнего activated writer после activation**. CLI проверяет dataset/system ID,
оба physical incarnations, точный parent activation, ancestry timeline и replay **за WAL marker
именно этого assignment**. Замена кандидата возможна только после positive fencing и durable
retirement прежнего. До promote/выдачи номеров локальная запись durable переходит
`eligible → consuming(operation_id,e,e+1)`; затем инфраструктурное fencing старого writer,
закрытие приложений/пулов, drain/terminate cached sessions. Fencing допустимо раньше
consumption, но оба обязаны предшествовать promote. Старый writer permanently ineligible
до wipe и fresh basebackup. SQL не доказывает hardware fencing: это доверенная обязанность CLI.

**Staged SQL-контракт, не реализация 0-37:**

- `journal.register_candidate(expected_epoch integer, expected_activation uuid, expected_assignment uuid, target_slot text, target_incarnation uuid, assignment_id uuid) RETURNS void`.
  Узкая конкретизация registration phase оркестратором после обнаруженного API seam:
  только active meta и exact epoch/activation, сериализация `FOR UPDATE`, fixed two-slot
  allowlist, target≠active. `expected_assignment IS NULL` требует отсутствия прежнего,
  иначе CAS exact old assignment; blind replacement запрещён. Под row lock сначала точный retry нового
  assignment+target/incarnation возвращается без write; иначе проверяется old-assignment CAS; конфликт отвергается. CLI до замены проверяет
  durable retire+physical fence старого кандидата, wipe/fresh basebackup нового от текущего
  active; SQL этого не аутентифицирует. **После COMMIT регистрации** CLI снимает на primary
  `L=pg_current_wal_flush_lsn()`, ждёт replay standby≥L и читает на target те же generation,
  activation, assignment_id и target_incarnation. Только затем fsync host record `eligible`, с L и
  identity fields в evidence. Значение внутри SQL function не является commit LSN;
  helper поэтому RETURNS void. Незавершённая registration допускает только exact retry
  на proven volume, без eligibility/admission на target.
- `journal.reserve_generation(expected_epoch integer, expected_activation uuid, assignment_id uuid, operation_id uuid, evidence jsonb) RETURNS integer`.
  Проверяет CAS родителя, `session_user = failover`, фиксированные объекты, актуальный eligible
  assignment и закрытых SQL writers. В одной DB transaction создаёт pending нового e/activation/operation (child activation_id генерируется БД один раз и сохраняется для retry), делает active_slot/incarnation равными consumed target, очищает designated_target/target_incarnation/assignment_id и создаёт неизменную fork
  boundary из проверенного `evidence`; один fixed ALTER identity sequence устанавливает **MINVALUE lo, MAXVALUE hi, START WITH lo, RESTART WITH lo** в той же transaction. Старый seqstart=1 иначе нарушил бы MINVALUE e2; [PG18.6 проверяет START в новых bounds](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/sequence.c#L1419-L1451). Только никогда не использованный новый диапазон; readback seqmin/seqmax/seqstart/next first value — 2-01. Точный повтор operation возвращает сохранённый e **без повторного DDL**; другой operation
  против consumed parent отвергается. Pending не разрешает admission.
**Источник fork evidence и physical promotion (seam fix первого ревью, не новый vote):**

Local actor — OS account владельца конкретного PGDATA, запущенный trusted CLI через
локальный allowlisted adapter. Для dataset фиксированы два PGDATA/service identities;
разрешены только fixed `pg_ctl promote -D <registered PGDATA>`, локальные pause/resume recovery replay для frozen cut и identity/status readback,
не произвольные пути/команды. До вызова actor проверяет durable consuming/fence/drain receipt;
после — system ID, dataset/parent activation/slot/incarnation, `pg_is_in_recovery()=false`,
новый timeline и его history/fork LSN. Receipt binds operation_id/assignment/expected parent,
old/new timelines, fork LSN и PGDATA identity. Physical metadata читается actor с локальных
fixed control/history files, не SQL journal_owner/failover. Trusted local IPC (проверка OS peer
и fixed actor/service identity), root/PGDATA-owner controlled receipt directory, file+dir fsync;
UUID/hash сами authenticity не дают. Rerun exact operation только readback, не повторный
promote; mismatch/нет receipt — CLOSED. [SQL pg_promote ограничен привилегиями](https://www.postgresql.org/docs/18/functions-admin.html#FUNCTIONS-RECOVERY-CONTROL):
failover не получает EXECUTE pg_promote/pg_switch_wal, pg_read_server_files или network superuser.
4-07 проверяет shared core с owned local actor/fence fixture; 4-08 adapter/provider/fake до
O-1/O-9; physical drills 5-03. Не считать SQL-параметр доказательством hardware fence.

`evidence` — закрытый JSON object version=1, ≤4096 bytes, все ключи обязательны, extra keys
запрещены: `dataset_id`, `parent_activation_id`, `assignment_id`, `operation_id`, `target_slot`,
`target_incarnation`, `receipt_id`, `receipt_sha256` (64 lowercase hex), `system_identifier`
(decimal string 1…2^64−1), `parent_timeline`, `child_timeline` (integer1…2^32−1), `fork_lsn`
(pg_lsn text), `surviving_bottom` (boolean), `surviving_txid` (decimal xid8 string либо null),
`surviving_seq` (bigint либо null), `coverage_id`, `coverage_sha256` (64 lowercase hex), `coverage_kind` (только monotone_highwater_suffix), `closed_h` (decimal xid8 string authoritative H, null только bootstrap), `certificate_kind` (только monotone_processed/bootstrap), `coverage_bytes` (integer0…268435456), `coverage_rows` (nonnegative integer).
UUID-поля — UUID strings; target fixed slot. Prefix tuple обе NOT NULL iff bottom=false;
bottom=true допускается лишь с полным доказательством пустого surviving prefix, **не** COUNT=0
после retention. БД проверяет типы/closed shape/bounds, exact meta dataset/parent/assignment/
incarnation, operation CAS, monotonic generation, receipt digest/id repeat equality; хранит эти
поля и digests неизменно в lineage, readback CLI сравнивает всё до publish. SQL не читает
файлы или event и не удостоверяет внешнюю подлинность evidence: доверен только вызов
проверившего её CLI под session_user failover. `journal_owner` новых event SELECT не получает.

**Closed-prefix source C = monotone LOGGED processing highwater H**, не текущий
rewindable journal_cursor (R2 fix, conditional proof NOT_TESTED до2-08). Таблица
`journal.processing_highwater` принадлежит journal_owner, singleton: dataset_id uuid,
origin_activation_id uuid, epoch integer, txid xid8/seq bigint (оба NULL только bootstrap
bottom), closed_h xid8 (NULL только bootstrap), cycle_id uuid, ancestry_receipt_id uuid NULL.
Новый dataset инициализируется trusted init actor proven-empty bootstrap; не из COUNT=0.
H — наибольшая когда-либо processed позиция **этой уцелевшей branch**, её processed
origin/snapshot bound. Restore journal_cursor/CP PITR H не понижают и не заменяют.

**R7 source-only parent adjudication: sticky exposure внутри существующего H.** Нормальный
accepted_at<ordinary B невозможен при C=J/h_later≥X_anchor/BEGIN2/txn8/chrony SLO §5 (прежний запас 1с); это server
accepted_at, не event_time. SyncRep delay сам по себе не counterexample: незавершённый xid
держит horizon. Нарушенная clock/protocol/history continuity требует UNKNOWN; financial late
ветвь сохраняется. CP absence of late/violation после PITR не является surviving evidence.
Новых sparse exposure logs/mirror helpers/ролей/services/authority не вводится.

2-01 добавляет **O(1)** поля в existing LOGGED journal.processing_highwater, owner journal_owner:
exposure_state text NOT NULL CHECK IN('known_clear','poisoned','unknown');
exposure_dataset_id/exposure_activation_id uuid NULL, exposure_epoch integer NULL;
exposure_txid xid8 NULL/exposure_seq bigint NULL (paired covered_cut);
qualified_floor_p timestamptz NULL (max previously qualified P, не timestamp row);
exposure_continuity_id uuid NULL, exposure_continuity_sha256 bytea NULL(length32 iff present).
Known_clear initial только trusted proven-new-dataset init2-01, exact dataset/activation/epoch,
bootstrap bottom cut и NULL floor, existing trusted bootstrap receipt. Absent/stale/partial/
mismatched scope — effective UNKNOWN, **не** fresh clear. No raw runtime DML, existing H
SELECT/commit_processing ACL сохраняются. Poisoned/unknown не очищаются CP PITR/archive/
quota seed/rejoin/new child health; writer сохраняет sticky negative. Effective UNKNOWN при
неверной origin/coverage не может стать known_clear от нового успешного цикла.

3-02 читает **весь actual advancing positional interval** (covered_cut,next] всех accepted
hours без accepted_at pruning, в том же RR snapshot/horizon, fixed byte/row/time caps и
stream buffers. Bounded MIN(accepted_at)+COUNT(*)/exact endpoints cover фактически все rows,
не только отобранный time-filter batch. Payload/downstream processing обязано покрыть тот
же positional prefix. Если time-pruned read пропустил row, before CAS bounded unpruned retry
выбирает полный smaller prefix; incomplete/cap/timeout→exposure UNKNOWN/no H advance через
unchecked gap. Предыдущие committed financial usage/cursors не откатываются и gaps не
объявляются проверенными. Empty interval и same-branch **already covered** replay отличны
от нового exposure; старые rows≤covered_cut не сравниваются вновь с более новым floor.

Existing journal.commit_processing получает дополнительный required `exposure jsonb` (closed
v1 ≤4096bytes; это typed source receipt, не is_safe bool). Branch advancing: mode, source_dataset/
activation UUID, epoch integer, from_txid/from_seq paired cut, to_txid/to_seq, row_count bigint≥0,
min_accepted_at timestamptz NULL iff count0, observed_h xid8, previous_floor_p timestamptz NULL,
cycle_id UUID; source endpoints exact-match protected H/call, to=next_position, to_txid<closed_h,
observed_h=closed_h. mode unavailable: reason IN(gap,time_pruning,resource_limit,unknown_continuity), expected source
origin/cut/cycle exact; atomically sticky unknown with next=current cursor, unchanged processed_until,
no H/floor advance/counter delta/restart reset. Proof-only successful CAS не считает rows
неполного pruned batch обработанными; предыдущие committed accounting results сохраняются.
mode already_covered допустим только verified same branch next≤covered_cut,
count0/minNULL/no proof-cut or floor advance; mode empty имеет те же typed fields, from=to=
covered_cut, count0/minNULL (paired bottom только trusted init), и может qualify новый P по
обычному horizon proof. Unknown/missing/corrupt coverage никогда не authority. SQL checks
shape/CAS/endpoint/null/count consistency, actual full enumeration/MIN доверяет existing fixed
worker producer как closed_h/h proof, не произвольному CLI. No new SELECT payload/file grant.

Под тем же leader lock helper locks H/meta/cursor, сравнивает actual min advancing rows с
**PREVIOUS** qualified_floor_p; только min<old_floor ставит poisoned, old_floorNULL bootstrap
не invents prior bound. Row ниже NEW P, но не ниже OLD floor, не retroactive poison. THEN
в той же existing commit_processing transaction записывает exposure result+covered_cut,
H/cursor/counters и qualified_floor_p=max(old_floor,new qualified normal P); no unchecked gap.
Already-covered prefix сохраняет cut/floor/state; при unsupported continuity effective UNKNOWN,
новая health не clears. Exact cycle retry/input digest includes exposure JSON, no second proof/
H/counter write. Poison row evidence LOGGED **до CP accounting**: cleanup WAL требует H и
не может удалить processed row раньше surviving H sticky marker. CP commit→mirror crash
не отменяет exposure; mirror ACL/body/helper не меняются. Existing8GiB/RAM/WAL envelope,
O(1) metadata/streamed bounded interval, resource failure UNKNOWN/CLOSED, не новый budget.

**Recovery до9 (4-07, reuse4-08).** Проверить current H sticky state/origin/covered_cut/floor и
continuity receipt, отдельно просканировать retained suffix после cut **ALL accepted hours**
до authoritative recovery cut. Не ограничивать scan диапазоном [ordinary B,h₀]. Unknown/
poisoned/uncovered tail CLOSED до correction/admission. Unsupported rewind/jump/fork/degraded
lost tail ⇒ UNKNOWN, если **каждое** ancestry edge не имеет exhaustive exact no-loss/exposure
proof. Потерянная row и её H marker могут исчезнуть вместе при fork; «late row retained» не
обещается. ≥3fork chain по умолчанию negative при одном unproved edge. Same-branch already-
covered replay не poisons прошлые rows новым floor, иначе conservative UNKNOWN/no certificate.
Current restore financial correctness либо time continuity не доказаны — CLOSED, не guess.
Отдельный supported positive FIRST HEALTHY LIVE CP40h/journal30h: настоящий normal producer,
known_clear full coverage, unchanged journal/no fork/unknown history, covered hourly/h₀ proof
может дойти16. Числовые goals прежние; новые negative availability boundaries явные.

Единственный runtime writer H — fixed SD journal_owner
`journal.commit_processing(expected_dataset uuid, expected_activation uuid, expected_epoch integer,
expected_txid xid8, expected_seq bigint, next_txid xid8, next_seq bigint,
next_accepted_at timestamptz, next_processed_until timestamptz, next_registry_seq bigint,
closed_h xid8, cycle_id uuid, exposure jsonb) RETURNS boolean`, mandatory no default/no old signature overload, EXECUTE только worker_reader,
`session_user=worker_reader`, fixed search_path/PUBLIC/TEMP rules §12. 2-01 создаёт DDL/ready body и закрытый initial ACL без runtime EXECUTE нового helper;3-02 first-consumer migration вводит EXECUTE worker_reader/LOGIN если ещё gated, producer calls/ACL tests. Внешняя worker transaction держит leader lock:
helper locks fixed meta/cursor/H rows, проверяет active exact dataset/activation/epoch,
expected source cursor CAS, current session leader advisory lock, nonregressing next cursor/
registry_seq/processed_until и next_txid<closed_h. NULL txid/seq только парный bottom. Cursor timestamp_state=known/restored_missing/bottom:
next_accepted_at NULL допускается для bottom либо **неизменной known nonbottom позиции**
с existing trusted restored_missing marker (source origin/position verified restore receipt).
Empty cycle сохраняет marker и пишет registry_seq/processed_until без time pruning; advancing
nonbottom требует accepted_at реальной прочитанной row и переводит state→known. Нельзя NULL
timestamp использовать для произвольного прыжка/unknown position или выдумать время. Helper атомарно обновляет cursor и **H:=max(H,next_position)**
в том же proven activation order; если next≤H, сохраняет H/его closed_h/origin без подмены.
Counters caller пишет **в той же outer transaction** только если helper вернул true;
exact cycle_id+inputs **и текущий cursor=result прежнего cycle** retry возвращает false/no writes; после restore изменённый result или конфликт cycle/expected tuple — error.
Cycle/input digest сохраняется в cursor для exact retry. Commit этой transaction публикует
processed CAS+H+counters вместе; WAL H следует всем обработанным parent COMMITs.
Raw SELECT UPDATE cursor у worker_reader отозван: SELECT остаётся, UPDATE только через
helper; прямого DML H нет у worker/failover/maint/guard. Existing trusted owner bypass риск
не скрывается. Helper не делает hardware proof, trusted producer обязан выполнить txid<h
read/downstream protocol. Negative grants и same-transaction fault boundaries —2-01/3-02.

При fork reserve не уменьшает tuple H и не выдаёт restore_floor за processed origin:
сохраняет origin H, привязывает его к новой branch immutable ancestry receipt; worker
может поднять H в child только после verified ancestor relation и next-order checks.
Новая branch physical image наследует H вместе с WAL; ancestry/copy receipts нужны на
каждом из ≥3 forks. Потерянный/неизвестный H/origin/receipt — CLOSED. Текущий cursor может
быть J50 после прежнего J150, H остаётся150: processedCAS80 **не** новый C80.

§9 **явно** ограничивает каждое journal DROP/DELETE/purge/break-glass:
row≤min(current journal_cursor, aged ledger history, sampler cursor, monotone H),
с verified provenance всех позиций/H. Нельзя выводить row≤H из current cursor≤H:
restore_floor может быть110 при H90. Даже после снятия pause и старения history cleanup110
запрещена до processed H≥110. Worker stalled —110 остаётся в следующем fork S>H.
Любой replayed cleanup теперь имеет предшествующий WAL H≥removed row; suffix>H не очищен.
Неизвестный H/ancestry или bottom в любой границе закрывает event cleanup. Без исключений
для удаления проектов/организаций и break-glass; key TTL/retention не меняется.

**Maintenance ancestry checker (grant/body tests2-01).** journal_maint получает SELECT
только на journal.processing_highwater и journal.generation_lineage дополнительно к прежнему
SELECT journal_meta/cursors; activation роли не меняется. Перед любым event cleanup в одном
snapshot читать H и active meta. Требовать H.dataset_id=meta.dataset_id; для current origin
H.origin_activation_id=meta.activation_id и H.epoch=meta.generation. Для inherited origin идти
обратно от meta.activation_id по unique lineage.child_activation_id, на каждом звене проверяя
тот же dataset, child_generation=ожидаемая generation, parent_generation=child−1,
следующий activation=parent_activation_id. Первый receipt_id обязан равняться
H.ancestry_receipt_id; receipt_id/coverage_id NOT NULL, оба digest ровно32 bytes, physical
system/timeline/fork fields соответствуют сохранённым typed invariants. Закончить ровно на
(H.origin_activation_id,H.epoch), без пропуска поколения/цикла/перехода в sibling; предел
8388607 звеньев, streaming traversal с O(1) state, не неограниченный recursive in-memory graph.
Нет строки/неоднозначная row/чужой dataset/разрыв/неверный digest shape/unknown origin —
cleanup DENIED до любых DETACH/DROP/DELETE. Данные H/lineage не меняются maint; snapshot
checks повторяются перед destructive шагом, existing pause/DDL serialization сохраняется.
Это **SQL structural chain validation**, не чтение/хеширование filesystem proof bodies:
подлинность receipt/body проверяет trusted CLI при reserve и copying до ELIGIBLE/перед
promotion, а fixed reserve сохраняет operation-bound digests. Непустой receipt_id сам по себе
не proof. Новых pg_read_all_*/file-read/allocator EXECUTE/sequence/meta DML grants maint нет; прежняя actual identity-sequence ownership trust boundary §4а сохраняется.
Tests2-01 actual maint LOGIN: valid ≥2fork chain разрешает только bounded cleanup;
missing/sibling/corrupt/неполный chain и mismatched H receipt запрещают; CLI body-corruption
negative tests принадлежат4-07/08, не выдаются за возможности SQL SELECT. NOT_TESTED.

**Authoritative capture POST VERIFIED PROMOTION.** Pre-pause/snapshot — только parent/
candidate identity/context: received-but-unreplayed WAL115 может примениться при restart/
promotion. После actor verified promotion/recovery completion, при всё ещё closed SQL writers,
maint/DDL/guard и drained pools, failover в **одном** REPEATABLE READ READ ONLY snapshot читает
H+origin, весь suffix S>H всех attached partitions **без time pruning** и catalog/partition bounds.
Actor binds final systemID/child timeline/history/forkLSN и actual postimage flush LSN к этому
snapshot/cut; проверка LSN/identity/catalog до/после capture должна совпасть без конкурентных
writers/replay/DDL. На primary replay уже завершён; pre S не может стать authoritative body.
Только после полного stream/count/hash/partition/no-pending-detach verification body freezes,
затем reserve/CP rebase/publish/admission. Exact operation retry использует этот frozen postimage
и readback; смена image/receipt или неполный capture — CLOSED. Positive received115 появляется
в S; negative использование pre S ошибочно удалило бы raw115 и обязано ловиться tests.
[Recovery/promotion](https://www.postgresql.org/docs/18/warm-standby.html#STANDBY-SERVER-OPERATION).

Coverage document immutable и OS-trusted, не новая authority-служба: operation/dataset/parent/
assignment/physical cut, source certificate C=H=(processed origin,epoch,txid,seq,closed_h,kind), full partition inventory/bounds, sorted complete suffix S, row count/hash,
ancestry receipts и их hashes. Immutable cut body **не требует ещё неизвестного CH checkpoint**:
после его freeze отдельный operation-bound rebase receipt binds consumer/source origin+exact p,
body id/hash, ancestry path и result origin+floor. Ledger receipt/readback до admission, CH receipt
после restore/выбора10мин overlap; поздний receipt не переписывает cut body. Receipt directory/IPC trust описан выше; hash сам authenticity
не даёт. SQL structural/CAS checks и immutable lineage readback не заменяют CLI verification.
Bootstrap bottom — только proven empty dataset certificate; empty retained table не bottom.
Mutable journal_cursor restore_floor не certificate: authoritative H хранится отдельно и не понижается. ≥3 forks проверяют H origin/immutable ancestry/body composition, включая rewinds и retention.

**Proof body survives retention/failover:** coverage manifest binds operation/dataset/parent,
processed C/closed_h/origin, exclusive cut replay LSN, full partition inventory, row_count,
body byte length and SHA256. Body is the **entire** sorted exact suffix S in bounded streamed
UTF-8 NDJSON: header binds C/cut/operation, each row `[txid decimal string,seq decimal string,
accepted_at UTC with 6 fractional digits]`, strictly sorted/unique; no payload/event_id.
Hash is not body. Immutable files under fixed registered host receipt directory **outside
PGDATA/basebackup/CP PITR**, path derived only from operation ID; same physical continuity
trust as host record. Write temp→file fsync→atomic rename→directory fsync, validate length/count/
full hash/header/origin, then freeze receipt and store size/count/digest in lineage. Safety caps:
≤256MiB body/operation, ≤1GiB retained proof store, streaming buffer≤8MiB; это safety limits,
не новый production budget/резерв и не снижение SLO. Работает в прежних disk/RAM limits,
сохраняет аварийные 2GiB free; cap/no space/truncated stream/incomplete write→CLOSED.
Никаких sampled/truncated proofs или unbounded RAM inventories. 2-08 проверяет caps/full-seed
и resource envelope; пока NOT_TESTED. В первом релизе автоматического GC bodies нет:
достижение cap закрывает операцию, не удаляет доказательства ради resume.

Fresh standby **до ELIGIBLE** получает отдельной CLI copy все referenced ancestor proof
bodies+manifests (basebackup их не переносит), не только hashes: fsync target files/dirs и полный
size/count/hash/header/ancestry validation на target. Assignment post-COMMIT replay/readback
не заменяет body copy. Candidate eligibility receipt binds exact ancestor body inventory;
перед consuming/promote CLI повторно readback/checks все references. Retention журнала не
удаляет proof files; next failover uses those frozen bodies, не live recomputation. Missing
ancestor body/hash-only copy/corruption/unknown provenance→CLOSED, даже при intact PGDATA.
≥3-fork tests включают restore_floor origins и reuse исходного processed certificate; нельзя
выдать manually normalized floor за новый CAS без полного ancestry receipt.

**Lost-tail membership:** raw origin verified через trusted CH manifest/dataset и seq-band
activation. Raw≤C не удалять, даже если journal row отсутствует. Raw>C absent из complete S
означает positive lost membership только при всех предпосылках выше: §9 исключил purge
этого suffix; raw tuple/accepted_at должен принадлежать exact parent origin. Missing retention,
unbound origin, неполный S или иной cut — сохранить raw/usage, restore INCOMPLETE/CLOSED.
Old100 unresolved на cut + survivor110 не делает prefix110; при настоящем C90 и полном S
membership hole100 классифицируется отдельно, никогда не заменяет prefixC90. Без такого
certificate/coverage положительного полного restore/RTO для ambiguous case нет.

**Rebase, не расширение certified prefix:** для verified source position p≤C сохранить p;
для p>C `floor(p)=max(C, greatest tuple из complete S≤p)`, при пустом множестве C.
Это membership floor позиции, **не** утверждение «всё≤MAX survives». На каждом proven fork
независимо rebase CH/ledger, source origin/position и result сохраняются в receipt. Ledger
остаётся на собственном floor и сохраняет usage; потерянный degraded-tail usage — прежний
accepted risk §11, не восстановленная утрата. C90/S={110}/p150 lost→floor110, new child120
обрабатывается; p105→floor90 (110 ещё не учтён). Для CH/ledger p<C оба сохраняют p, даже если accepted_at row очищена: первый цикл без time pruning/явный retention gap, timestamp не выдумывается; forced advance до C — negative control. Old clampC для ledger150 повторно учёл бы
surviving110 — negative control. После обоих rebase лишь worker min под leader lock.
Новые child rows должны быть строго позже всех survivor tuples текущей branch: actor/CLI
проверяет после recovery next-xid frontier **строго>max(H.txid, every S.txid)** (bootstrap bottom исключён), новый enforced seq range
даёт tie-break при xid; несоответствие/неизвестность CLOSED до admission. Accepted identity/ver
не меняются. До admission frozen C/S/ancestry, independent sticky exposure/recovery gate и ledger rebase; CH restore/pure rebase позже
использует тот же immutable cut, не live suffix с уже новыми child rows.

**Parent-inventory fallback выключен.** S-only proof body не представляет paired parent
history; ни parent inventory, ни operator boolean не разрешают positive resume. Поддержан
только valid monotone H/bootstrap certificate + complete post-promotion S/ancestry для identity membership;
resume дополнительно требует independent sticky exposure/everyedge gate выше. Нет этого
proof — INCOMPLETE/CLOSED с сохранением raw/usage, даже если parent history доступна.
Нового сервиса/формата paired proof не вводим; числовые SLO не снижаются.

- CP ledger rebase — только typed SD `ledger_set_epoch` из [модели](../architecture/data-model.md#учёт-и-квоты), exact expected source provenance+position, authorized target provenance+position, operation_id и receipt digest; body/operation table3-03, EXECUTE/readbacks4-07. Exact retry no writes, conflict rejects, sealed_until/usage сохранены; cp_failover прямой UPDATE не получает. SQL не проверяет cross-DB authority, CLI validates frozen postimage/H/S/ancestry до вызова.
- CLI идемпотентно согласует CP ledger и journal mirrors, делает readback обеих БД;
  фиксирует прогресс operation. Это последовательность, **не** атомарная транзакция двух БД.
- `journal.publish_generation(epoch integer, operation_id uuid) RETURNS void` переводит только
  точный pending в active **без RESTART**. Лишь после readback, expected config epoch,
  CP coordination/seed и обязательного sticky exposure/full-suffix recovery gate §4а открывается admission; unknown fork/degraded history CLOSED, даже при valid allocator assignment.
- Все три внешних helpers (register/reserve/publish) принадлежат `journal_owner` NOLOGIN. Внутренний фиксированный
  `journal.install_generation_bounds(epoch integer) RETURNS void` принадлежит **фактическому
  identity owner `journal_maint`**, явный grant EXECUTE только `journal_owner` (implicit owner права сохраняются); повторяет pending/cap checks,
  не принимает произвольные OID или bounds. Это явное исключение из общего правила владельца
  SD-функций. [ALTER SEQUENCE требует owner; RESTART транзакционен, чужой cache может
  пережить смену параметров](https://www.postgresql.org/docs/18/sql-altersequence.html).
  `journal_maint` уже является доверенной DDL-границей и способен обходить ограничения;
  новый NOLOGIN sequence owner или membership этим решением не вводятся.

  **Реализация 4-07 S4 (K-12; решение владельца 2026-12-16 «Да, новая роль», заменяет
  предыдущую фразу).** До выдачи `failover` EXECUTE `reserve_generation` установщик закрыт
  от LOGIN `journal_maint`: иначе он мог бы подменить функцию (`ALTER … SET search_path`,
  `SECURITY INVOKER`, `CREATE OR REPLACE`), которую выполняет allocator. Другого пути в PG 18
  нет: `ALTER SEQUENCE` журнала требует owner `journal.event_seq`, никакая привилегия его не
  даёт, owner identity-sequence нельзя сменить отдельно от `journal.event`, а `SET ROLE` в
  `SECURITY DEFINER` запрещён — право можно только унаследовать. Миграция
  `202612160003_journal_installer_owner` вводит NOLOGIN `journal_installer`: единственная
  membership между ролями журнала — `journal_maint TO journal_installer` с `INHERIT TRUE,
  SET FALSE, ADMIN FALSE`; роль владеет только `install_generation_bounds`, EXECUTE — только
  `journal_owner`. `journal_maint` не член `journal_installer` и функцию изменить не может;
  `journal_owner` membership не получает, проверка 2-40 (нет DML `journal_owner` на таблицах
  `journal_maint`) не меняется. Цена — одна роль и одна membership, которую policy фиксирует
  точно (вторая membership, `SET`/`ADMIN`, LOGIN или возврат функции к `journal_maint` — red).
  После этого та же миграция выдаёт `failover` EXECUTE `reserve_generation`; down возвращает
  ACL 2-01 и удаляет роль.
- Четыре allocator SD-функции: fixed `search_path = pg_catalog, journal, pg_temp`, закрытые PUBLIC
  EXECUTE, schema CREATE и database TEMP, `session_user = failover` у трёх внешних helpers.
  `failover` получает EXECUTE трёх внешних helpers **только в 4-07**, первом actual restore consumer (до этого external EXECUTE закрыт); ни ownership/membership,
  ни raw `setval`, ни прямой UPDATE epoch/generation/phase/lineage. Доказательство внешних
  фактов нельзя получить из переданных SQL-параметров: их проверяет доверенный CLI.

Crash на том же доказанном volume продолжает сохранённую фазу того же operation без reset;
утраченная authority — CLOSED. После activation `e+1` eligible кандидата **сначала нет**:
разрешена только опубликованная деградация после полного CP coordination. Fresh basebackup
от `e+1` восстанавливает второй eligible slot. Индукция повторяется для третьего и следующих
promote; если singleton потерян до регистрации свежего кандидата, старый диск resume не даёт.
Оба журнала потеряны/lineage неизвестна/обнаруженный несогласованный rollback local record —
CLOSED в том же namespace, с [границей после 2-11 в §4а](#4а-диапазоны-seq-и-полномочие-на-следующую-генерацию):
ни max CP/CH, ни выбранное оператором большое e не доказывают неиспользованный диапазон.
PITR CP при живом журнале allocator не откатывает. Local certificate без текущего доказанного PG lineage не позволяет resume; только stale copies означают CLOSED/restore INCOMPLETE. Если будущий продукт потребует resume
после утраты **всех** witnesses, понадобится независимая nonrollback authority; здесь она
не выбрана и не реализована. «Новая эпоха + старт» в restore ограничена этой моделью.

Доказательство allocator/eligibility — исполняемая **модель 2-08**, пока NOT_TESTED;
DDL/signatures/готовые bodies — 2-01 (failover NOLOGIN без runtime grants); LOGIN/base permissions, allocator EXECUTE/shared core/local record recovery — 4-07; operator/provider-fencing CLI/runbooks переиспользуют core — 4-08;
физические учения — 5-03. Это не runtime PASS новой модели.

### 5. Ключи дедупликации

Таблицы в `journal-pg`, партиционированные по часу `accepted_at` (обе таблицы, UTC-aligned `[t,t+1h)`, без offset/stagger), **без DEFAULT-партиции**:
- `dedup_event_key(environment_id, source_class, event_id text COLLATE "C", accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version)`;
- `dedup_business_key(environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id)`.

На каждой партиции — неуникальный btree по ключу поиска. Глобальную уникальность между партициями даёт advisory lock, а не индекс: уникальный индекс на партиционированной таблице обязан включать ключ партиции. Уникальных индексов с данными событий нет, поэтому значения `event_id` не попадают в DETAIL ошибок.

**Транзакция приёма** (READ COMMITTED; очистка и отпечатки клиентских полей — до BEGIN; обогащение, зависящее от `received_at`, — после получения primary timestamp):
1. Дубли внутри пакета разрешаются в памяти по порядку массива (ADR-0002 §7).
2. **Первым оператором** — функция `journal.lock_keys(bigint[])`: она один раз снимает и возвращает `received_at = clock_timestamp()` на primary journal-pg **до ожидания locks**; `pg_advisory_xact_lock` по отсортированному массиву хешей. Хеш — первые 8 байт SHA-256 от `("e" ‖ environment_id ‖ source_class ‖ event_id)` и от `("b" ‖ environment_id ‖ name ‖ bk_tag)` для каждого неуничтоженного `kid`. Хеш без секрета, версия функции закреплена; её смена — только с полной остановкой ingestion. Сессионные блокировки лидеров (worker, sampler) берутся в форме `(int4, int4)` и с ключами не пересекаются.
3. **После завершения `lock_keys`**, со свежим READ COMMITTED snapshot, — candidate C (решение 2-13): один параметризованный `ANY`-оператор на каждую уникальную группу `(environment_id,source_class)` для event и `(environment_id,name)` для business. Все ключи пакета заблокированы **до первого** lookup; несколько операторов не меняют atomic keys+journal и корректность sorted locks. Входные tuples дедуплицируются до запроса по ADR-0002 §7. `environment_id` и `source_class` берутся из авторизации (ADR-0002 §6), поэтому продуктовый event lookup — один оператор на пакет.

   Event predicate: `environment_id = $1 AND source_class = $2 AND event_id = ANY($3::text[]) AND accepted_at >= $4::timestamptz AND accepted_at < $5::timestamptz`.

   Business predicate: `environment_id = $1 AND name = $2 AND bk_tag = ANY($3::bytea[]) AND accepted_at >= $4::timestamptz AND accepted_at < $5::timestamptz`. Массив включает tags всех живых `kid`; исходная тройка `(environment_id,name,bk_tag)` и отсутствие предиката по сохранённому `kid` неизменны. `kid` служит только генерации tags/provenance/inventory. Запрещены Cartesian-поиск `name = ANY(…) AND bk_tag = ANY(…)` и гибрид ANY/UNNEST для разных B.

   `received_at` один на весь пакет, получен внутри транзакции на primary после полного получения тела. Это те же часы primary, которые ведут due/DETACH lifecycle; часы хоста ingestion в lookup/due не участвуют. Приложение вычисляет границы от этого значения целыми микросекундами: `$4 = received_at − W` **inclusive**, `$5 = received_at + 1h` **strict**, W ровно **96h** для event / **168h** для business, независимо от TimeZone/DST. Bind `timestamptz` — бинарно либо с явным `+00`; SQL не вычисляет границы через STABLE interval. Только bind-параметры, включая `name`/`source_class`, без литералов значений. Требуется plan-time pruning; диагностический смещённый вектор отсёк 71 leaf при planning (обязательства — в «Проверке»). Нижняя граница — «ровно W» из ADR-0002: просроченная, ещё не удалённая строка не находится, и новая вставляется рядом. Верхняя граница отсекает пустые будущие партиции и находит ключ конкурентного запроса с чуть более поздним `received_at`.
4. Проверки времени и admission ([ADR-0002](0002-event-time-and-dedup.md) §9). Они выполняются под advisory locks внутри транзакции, поэтому admission не делает сетевых вызовов в control plane (только кеш в памяти) — требование к [ADR-0004](0004-quota-admission-control.md).
5. INSERT ключей и записей журнала, COMMIT.

Проигравший в гонке ждёт блокировку не дольше `lock_timeout` 2 с, затем получает 503 с `Retry-After: 1`. Блокировка держится до конца ожидания реплики, поэтому победивший оригинал к моменту поиска уже реплицирован; остальные случаи закрывает барьер LSN (п. 7).

**Жизненный цикл партиций** (роль `journal_maint`; поправка 0-38, source-only):
- после 2-11 **BOTH-4h отклонён** по 2-08/0-38; это относится к **обеим** keytables, включая вариант event4h/business1h. Норма для 2-01 — только UTC hourly `[t,t+1h)` без DEFAULT/offset/stagger; leaf шире 60 мин требует нового ADR. Исторические отрицательные hourly/4h измерения не становятся допустимой альтернативой;
- создание на **72 ч вперёд**, алерт при запасе меньше **48 ч**, standalone `CREATE TABLE`/`ATTACH`, отсутствие нужной партиции → 503 сохраняются;
- для обеих keytables W неизменно: event **96 ч**, business **7 суток**. Leaf `[t,t+1h)` становится due только после `t+1h+W+5min` (guard 5 мин по 2-16 вместо 1 мин). Нельзя удалять до окончания логического W;
- healthy dispatch начинает обслуживание **обеих** due key leaves не позже чем через **1 мин** после due. Это полное ожидание в очереди, включая остаток предыдущего round, а не только период timer. Под существующим advisory lock прогоны не накладываются. В прежних ролях/сессиях/ресурсах резервируются cleanup slots для обеих keytables; journal cleanup §9 и forward precreation не могут их монополизировать. Forward work ограничен и уступает ближайшему deadline; запас 72/48 ч не снижается. С 2-31 forward не зависит от состояния раундов, а раунд, которому осталось только подтверждение standby, идёт в конце прохода: [«Решения 2-31»](#решения-2-31);
- **один глобальный round ≤25 мин для обеих due leaves вместе**: до `2×11min` на ожидания `DETACH … CONCURRENTLY` и **3 мин суммарно** на все catalog checks, `FINALIZE`, retries, `DROP`, COMMIT и verification. Каждая короткая DDL — отдельная транзакция с прежними role timeouts §7; DETACH вне transaction block, только его существующая сессия имеет 11min statement/transaction timeout. Прежние до 5 повторов с паузами 1/2/4/8/16с ±20% допустимы только внутри общего остатка бюджета. Interrupted DETACH возобновляется через FINALIZE; прежний alert pending-detach>30min сохраняется, но не заменяет более ранние deadline alerts. Ни restart, ни retry/FINALIZE не начинают новый 11min lease: сохраняется исходный абсолютный deadline round и каждой leaf. Если fallback без CONCURRENTLY требуется по проверке отсутствия xid — он обязан уложиться в тот же бюджет; бесконечные skips/retries не являются healthy success;
- **до первого DETACH** нужно положительно ограничить и drain все старые допустимые dedup lookups, включая запросы других writers/in-flight. Guard 5min ограничивает **последний dedup READ**, а не ACK/EOF: `received_at = clock_timestamp()` на primary внутри транзакции, BEGIN≤2с от полного тела и active SQL transaction≤8с сохраняются. В healthy режиме используется SLO часов ниже; физическое доказательство непрерывности часов не является условием этапа 2. Последний допустимый READ и drain проверяются явно, один запас времени не доказывает завершение reader. ACK≤25с, physical discard/EOF и клиентский timeout не доказывают завершение backend: SyncRep может продолжаться (§7). Неизвестный/не drained reader → CLOSED, никакого early DROP. Старые sampler/другие snapshots входят в глобальные DETACH waits;
- завершение означает **физическое освобождение данных** (решение 2-12, вариант (а)): committed DROP heap, всех indexes, TOAST и TOAST index каждой leaf с тремя обязательными readbacks:

  1. В каталоге нет объектов: `pg_class` по сохранённым OID пуст, в `pg_inherits` нет связей этих объектов, `pg_filenode_relation(tablespace, filenode) IS NULL` для каждого сохранённого filenode. Одного отсутствия в `pg_inherits` недостаточно: DETACH без DROP оставляет данные.
  2. На primary каждый путь из полного непустого inventory, снятого **до DROP** для всех relations, forks и segments, отсутствует (ENOENT). Единственное исключение — сегмент 0 main fork: допустим tombstone с **`st_size=0` и `st_blocks=0`**. В PostgreSQL 18 `md.c` усекает его при COMMIT и откладывает unlink до ближайшего checkpoint, чтобы relfilenumber не переиспользовался. Каталог и primary readback входят в общий round.
  3. На достижимой physical standby после replay commit/fence LSN (replay LSN ≥ commit LSN) **все** сохранённые пути отсутствуют (ENOENT), без исключения для tombstone, **≤1 мин** после round.

  Unlink нулевого tombstone не входит в privacy-границу и бюджет round; он наблюдается отдельно: tombstone дольше **2×`checkpoint_timeout` → алерт (4-08)**. Файл >0 Б без relation-владельца, ошибка/warning truncate или remove в логе, неполный либо пустой inventory → privacy incident и CLOSED с сохранением доказательств;
- healthy верхняя оценка первой строки leaf: **W+93min = W+60min width+5min guard+≤1min dispatch+≤25min global round+≤1min standby confirmation+1min clock reserve < W+120min = W+2h**. Арифметика: **60+5+1+25+1+1=93**, запас **120−93=27 мин**. Для event healthy bound **97h33min <98h**, для business **169h33min <170h**. Clock reserve остаётся 1 мин и не разрешает нарушение SLO часов. Нижняя inclusive lookup boundary и upper `<received_at+1h`, sorted advisory locks, fresh READ COMMITTED snapshot, оба `kid`, atomic keys+journal и HMAC policy неизменны;
- privacy deadline — **W+2h**, запас healthy bound — **27 мин**: при каждом новом шаге round заново суммировать width/guard/dispatch/round/standby/clock и проверять bound. Добавлять действие вне общего бюджета нельзя; новая арифметика не выдаётся за пройденную MODEL/runtime проверку. Продуктовый lifecycle/readback — 2-01, физическая проверка на реальном железе — 5-03;
- **SLO точности времени:** chrony с несколькими источниками на узлах журнала; offset **>100 мс** или потеря синхронизации → алерт и privacy-инцидент [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), CLOSED/сохранение доказательств. Это эксплуатационный SLO вместо физического доказательства часов этапа 2, не доказательство отсутствия скачков. Проверка непрерывности часов перенесена в [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) на реальное железо, не Docker/macOS VM. Часы ingestion не входят в границы lookup/due;
- это **условный healthy-service contract; положительный runtime/physical proof не получен**, а не гарантия при произвольном outage/restore, lag, unreachable media. Существующая pause §9 соблюдается без изменений: она не продлевает privacy deadline и не даёт права early DROP. Любой пропуск clock/reader/dispatch/global-round/replay/physical bound → alert/privacy incident, CLOSED и сохранение доказательств; нельзя объявлять success/erasure, сокращать W или ослаблять SLO/retention/HMAC ради продолжения. Восстановление/пауза могут сделать физический deadline недостижимым.

**Граница решения 2-12.** По особому мнению security прежнее «физическое отсутствие» обещало больше, чем даёт PostgreSQL; принят термин «физическое освобождение данных». Truncate освобождает блоки для всех держателей открытого fd; один unlink без truncate оставил бы данные за открытым fd. Ни принудительный CHECKPOINT/`pg_checkpoint`, ни ожидание `checkpoint_timeout` privacy-выигрыша здесь не дают и для завершения не используются; `checkpoint_timeout` не меняется, healthy bound **W+93min < W+2h** по 2-16. Принудительный checkpoint потребовал бы новой привилегии и открыл путь к DoS: immediate checkpoint до ≈1 ГиБ dirty, всплеск FPI WAL, рост lag SyncRep, длительность не ограничена `statement_timeout`. Ожидание checkpoint не добавляется к global round≤25 мин и не расходует свободные 27 мин: отдельный бюджет или ожидание checkpoint решением 2-16 не разрешены. Не обещается secure wipe освобождённых блоков, WAL, backup и недостижимых носителей; хвост WAL уже вне этой границы: `max_wal_size` (мягкий предел) и `max_slot_wal_keep_size` (удержание слотом) управляют удержанием WAL, но не гарантируют жёсткого предела его объёма или возраста. При смене major-версии PostgreSQL поведение `md.c` перепроверяется.

**Readback в продукте (2-01).** SQL-свидетель — `SECURITY DEFINER`-обёртка существующего NOLOGIN-владельца `journal_owner`, которому выдаётся `GRANT EXECUTE` на `pg_stat_file`. Пути строятся только из сохранённого inventory, не из переданного вызывающим пути; runtime EXECUTE обёртки — только у `journal_maint`, PUBLIC EXECUTE закрыт, fixed search_path и запреты CREATE/TEMP из §12 сохраняются. `pg_read_server_files` не выдаётся; новых ролей нет. Второй независимый свидетель — native stat, включая `st_blocks`; SQL-обёртка не заменяет его. Полные negative controls и canary-проверки переданы в карточки 2-01/5-03. Решение принято после negative witness этапа 1 2-10: **этап 1 по прежней формулировке остаётся FAIL**, задним числом PASS не ставится.

**Доверие inventory и native readback (2-19).** В 2-01 LOGGED immutable manifest, append-only inventory и отдельные append-only записи фаз/результатов принадлежат `journal_owner`; прямой DML/TRUNCATE и ownership runtime-ролям запрещены.
Inventory создаёт только fixed SECURITY DEFINER capture этого владельца: fixed search_path, PUBLIC EXECUTE закрыт, runtime EXECUTE только `journal_maint`; вход — operation_id и при необходимости проверенные identities leaves двух фиксированных key parents, без путей, filenodes и списка файлов.
Capture сам вычисляет по каталогам heap/indexes/TOAST/TOAST index identities, tablespace/relfilenode и forks/segments; native actor до DROP независимо сверяет полноту, пустой/неполный inventory и main fork ≤0 Б отвергаются.
Manifest связывает operation_id, dataset/activation, обе leaf OID, полный inventory, count/digest и исходные deadlines; COMMIT до DROP, exact retry возвращает исходный manifest, конфликт отвергается, identities перед DROP повторно проверяются под блокировками.
Native actor — одноразовая fixed local readback-команда на каждом узле, primary и standby, под OS UID владельца зарегистрированного PGDATA, вызываемая maintenance-путём через аутентифицированный локальный adapter; принимает только operation_id и фиксированную фазу, без path/shell/command аргументов.
Actor сам читает inventory локальным read-only SQL через fixed SD export `journal_owner` с EXECUTE только `journal_maint` (на standby — из реплицированного журнала), проверяет operation/node/PGDATA identity и manifest count/digest.
Разрешены только вычисленные relation paths внутри зарегистрированного default tablespace; пользовательские tablespaces, `..` и symlink-компоненты ниже PGDATA отвергаются.
Native stat включает st_size/st_blocks; immutable create-once receipt связывает operation, node/incarnation, manifest digest, fence/replay LSN, наблюдения и время, сохраняется с file+dir fsync в защищённом host directory; maint получает результат, но не может подменить receipt, подлинность дают actor/IPC/ownership, не один hash.
После DROP COMMIT снимается post-COMMIT flush fence LSN; standby свидетельствует только после replay ≥ fence и проверки identity. Restart/retry сохраняет manifest/operation/deadline, исход DROP устанавливается по каталогам и при неизвестном COMMIT — post-recovery fence, без capture исчезнувшей leaf.
Нет свидетельств, расхождение или переполнение хранилища доказательств → CLOSED/privacy incident; принятое доверие к maint как владельцу удаляемых таблиц сохраняется.
Recovery actor §4а автоматически не подходит: его allowlist — promote/replay/identity; UID, IPC и receipt-механизм можно переиспользовать, добавив отдельную readback-команду. Новых SQL-ролей, daemon и ресурсного бюджета нет.
Реализация и локальные controls — 2-01, runbooks — 4-08, физические drills — 5-03; правила освобождения, canary, W+93 мин и остальные границы §5, отсутствие принудительного CHECKPOINT неизменны; подробности — [модель](../architecture/data-model.md#inventory-и-native-readback-2-19).

**Retired `kid` cut.** До отсчёта удаления старых rows необходим подтверждённый cut: ни один writer/in-flight запрос больше не вставит старый `kid`; in-flight bound доказывается отдельно от client ACK. Cut связывает время ротации с максимальным `accepted_at` всех old-kid rows и доказывает `max_accepted_at+7d+93min < rotation_at+7d+4h` при прежних in-flight bounds; неизвестная задержка распространения ротации этому proof не равна. При healthy contract последние такие rows обычным lifecycle исчезают до существующего destruction threshold. Литерал ADR-0002 §6 **«не раньше чем через 7 дней + 4 ч после ротации»** сохраняется; cleanup не даёт нового назначения ключей. Неизвестные inventory/cut/`kid` → CLOSED/privacy incident и сохранение proofs, а не продление key policy как обход проблемы. Арифметика для cut: при `max_accepted_at < rotation_at+147min` выполняется `max_accepted_at+7d+93min < rotation_at+7d+240min`; это условие нужно проверить по inventory и in-flight cut, а не предположить. Проверки и failure boundaries — [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление).

Уничтожение `kid` через 7d+4h **не страхует privacy deadline**: plaintext `event_id` и
`original_event_id` остаются в dedup rows независимо от HMAC. Пропущенный DROP — incident,
не основание ослаблять W, SLO или retention.

**Блокировки.** Транзакция с `business_key` берёт ≈ 840 блокировок: ≈ 200 на партиции и индексы ключей `event_id`, ≈ 340 на `business_key`, до 300 advisory (100 `event_id` + 100 `business_key` × 2 живых `kid` в окне ротации ключа HMAC). Поэтому `max_locks_per_transaction = 1024`. 2-00 подтвердил блокировки отсечённых партиций generic plan: `plan_cache_mode = force_custom_plan` обязателен.

### 6. Запись журнала и её формат

Журнал — таблица `journal.event`, партиционированная по часу `accepted_at`, без DEFAULT-партиции.

Типизированные колонки — только то, по чему маршрутизируют, считают бюджеты, упорядочивают или удаляют:

| Группа | Колонки |
| --- | --- |
| Порядок и offset | `txid xid8 NOT NULL DEFAULT pg_current_xact_id()`, `seq bigint GENERATED ALWAYS AS IDENTITY` |
| Идентичность и партиция | `accepted_at timestamptz` (= `received_at` запроса, точность — микросекунда), `environment_id`, `source_class smallint`, `event_id` |
| Маршрутизация и бюджеты | `organization_id`, `project_id`, `env_kind smallint`, `record_bytes int4` |
| Порядок внутри запроса | `batch_index smallint` (позиция в массиве пакета, 0 для одиночного события; нужна правилу упорядочивания словаря метрик) |
| Удаление | `generation bigint` ([ADR-0007](0007-deletion-lifecycle.md); колонка закладывается сейчас, чтобы не мигрировать журнал позже) |
| День и биллинг | `analytic_date date`, `tariff_rules_version`, `bill_class smallint` (`billable`, `bot`, `diagnostic`; ставит ingestion при обогащении, [ADR-0004](0004-quota-admission-control.md) п. 1) |
| Версии и флаги | `schema_version`, `cleaner_version`, `payload_format smallint`, `late`, `clock_skew`, `has_business_key` |

`payload bytea` — компактный JSON (serde) очищенного и обогащённого события версии `payload_format = 1`:
- `name`, `occurred_at` в мс, структура URL после очистки, `referrer_host` и источник, свойства, `visitor_id`, производные от User-Agent;
- `project_tz` — IANA timezone, по которой ingestion вычислила `analytic_date`, и `day_start` — UTC-момент начала этого дня ([ADR-0006](0006-clickhouse-dedup-aggregates.md) п. 2): worker не берёт их из изменяемых настроек или своей tzdata при replay;
- `config_version` — версия настроек этапа 2, которую применила ingestion ([ADR-0005](0005-visitor-identification.md) п. 7);
- `redacted_rules` (правило → число срабатываний), `redacted_keys` (ключ → число замен значений, без значений) и `removed_keys` (только имена, ≤ 30 на событие) — идемпотентный источник `diag_daily` ([privacy.md](../contracts/privacy.md)).

Колонки журнала ради этих полей не мигрируют: они живут в `payload_format = 1`. Тип jsonb не используется: PostgreSQL payload не разбирает, payload не должен становиться запрашиваемым. Средняя запись ≈ 800 Б меньше порога TOAST; редкие события больше ≈ 2 КБ уходят в TOAST, это допустимо.

**В журнале нет никогда:** IP, сырого User-Agent, полного referrer, тела и заголовков запроса, соли, `fp_tag` и `bk_tag` (они только в ключах), открытого `business_key` (если [ADR-0006](0006-clickhouse-dedup-aggregates.md) явно не потребует его в ClickHouse, хранится только флаг `has_business_key`). Tenant-поля берутся только из авторизации; worker маршрутизирует только по типизированным колонкам.

`record_bytes` — длина payload + 120 Б на типизированные колонки: логические байты, как в capacity; коэффициент 1,5 на индексы заложен в том.

### 7. Таймауты и опасность отмены ожидания реплики

В [2-00](../reviews/spike-journal.md) на pinned PostgreSQL 18.6 наблюдения разделены:
эффективный `statement_timeout = 500ms` отменяет калибровочный `pg_sleep` той же сессии,
но **не прерывает подтверждённый SyncRep**; после release реплики приходит COMMIT без
WARNING. `pg_cancel_backend` даёт COMMIT + WARNING SQLSTATE `01000` ещё до flush реплики;
это могло бы стать ложным ACK, если драйвер считает только успех COMMIT. Terminate даёт
EOF без ACK; `transaction_timeout = 500ms` оставляет SyncRep ждать. Это отдельные
`postgres_fact`, а не общий эффект всех timeout. SQLx drop/timeout + physical discard без
CancelRequest — `driver_fact`; guard/reaper — `prototype_policy`. Сохраняются правила:

| Роль | `statement_timeout` | `transaction_timeout` | `lock_timeout` | `idle_in_transaction_session_timeout` | `synchronous_commit` |
| --- | --- | --- | --- | --- | --- |
| `ingest_writer` | **0** на уровне роли; `SET LOCAL 5s` после BEGIN для операторов до commit и `SET LOCAL 0` непосредственно перед COMMIT | 8 с | 2 с | 5 с | `on` |
| `worker_reader` | 30 с | 60 с | 5 с | 30 с | `local` |
| `journal_maint` (DDL партиций, пакетные DELETE удаления; каждая операция — своя транзакция) | 5 с; сессия `DETACH … CONCURRENTLY` — 11 мин (п. 5) | 5 с; сессия `DETACH … CONCURRENTLY` — 11 мин | 1 с | 5 с | `local` |
| `journal_guard`, `monitor` | 10 с | 30 с | 1 с | 5 с | `local` |
| `ledger_journal` (задача ledger: чтение журнала, запись `ledger_position`) | 5 с | 5 с | 1 с | 5 с | `local` |
| `failover` (команды `metrilark failover`, `metrilark restore`, `metrilark registry reconcile`; каждая транзакция — в пределах 15 с) | 5 с | 15 с | 1 с | 5 с | `local` |
| `budget_sampler` | 10 с; полный пересчёт при старте — отдельная read-only сессия: 10 мин | 30 с; у сессии пересчёта — 10 мин | 1 с | 5 с | `local` |
| Ручной `psql` оператора | 60 с | 5 мин | 1 с | 30 с | read-only |

На уровне инстанса `idle_in_transaction_session_timeout = 10 s` по умолчанию.

**Настройки writer-сессий candidate C (2-13).** Значения роли: `ALTER ROLE ingest_writer SET plan_cache_mode = force_custom_plan`, `ALTER ROLE ingest_writer SET TimeZone = 'UTC'`, `ALTER ROLE ingest_writer SET jit = off`. `force_custom_plan` сохраняет требование §5: generic plan берёт locks и на отсечённых partitions. Новый freeze проверяет `SHOW jit`, `SHOW plan_cache_mode`, `SHOW TimeZone` **каждой** writer session; любое расхождение — **INVALID**, ровно один повтор по правилу [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps). Закрытые логи и запрет статистики по значениям — [§12](#12-роли-и-доступы).

JIT для OLTP lookup — риск: в диагностике B100 UNNEST планы содержали **167–360 мс** JIT, а завышенные оценки при stats 0 могут превысить `jit_above_cost`. `jit = off` выбран диагностикой **до нового freeze**, не как ex-post tuning timed experiment; custom plan остаётся обязательным. Не вводятся `pg_stat_statements`, `pg_hint_plan` или другие расширения; stats 0 на text/bytea, запреты MCV и extended statistics по ним не меняются.

**Горизонт и обслуживание.** Таймауты роли — только значения по умолчанию: сессия может их поднять (так делает сессия `DETACH`). Транзакция с выданным xid держит горизонт чтения worker и `budget_sampler`, а горизонт, стоящий дольше 60 с, уже даёт 503 организациям у точки остановки ([ADR-0004](0004-quota-admission-control.md) п. 3). Поэтому:
- алерт: у сессии `journal_maint`, `ledger_journal`, `budget_sampler` или `failover` есть `backend_xid` и транзакция старше 5 с;
- reaper в guard (п. 3) раз в 1 с вызывает `pg_terminate_backend` для backend ролей `journal_maint`, `ledger_journal`, `budget_sampler`, `failover` с `backend_xid IS NOT NULL` и `now() − xact_start > 20 s`, а также для любой транзакции `budget_sampler` старше 11 мин, даже без xid: процесс смотрит в интернет, и захваченная ingestion могла бы держать read-only снимок бесконечно, раздувая журнал (решение 0-22, К-5). Это безопасно: у этих ролей `synchronous_commit = local`, ложного ACK нет; прерванная операция повторяется следующим прогоном. У `ingest_writer` свой reaper (выше), у `worker_reader` транзакция с xid — только CAS курсора.

Пакет DELETE, который не укладывается в 5 с, уменьшается, а таймаут не поднимается.

Правила ingestion:
- **никогда** не отправлять CancelRequest и не вызывать `pg_cancel_backend` на своих соединениях; EOF, timeout, drop future или неизвестный исход означают 503 и **physical discard** соединения (не возврат в pool); поздний COMMIT никогда не превращается в поздний ACK;
- BEGIN — только если с полного получения тела прошло не больше 2 с по monotonic clock ingestion, иначе 503;
- ACK — только если COMMIT вернулся до истечения 25 с от полного получения тела по тому же monotonic clock; иначе 503 и соединение закрывается. Смена источника `received_at` этот дедлайн не продлевает;
- reaper в guard раз в 1 с вызывает `pg_terminate_backend` для backend `ingest_writer` с `wait_event = 'SyncRep'` и `now() − xact_start > 20 s`.

`received_at` — `clock_timestamp()` primary внутри транзакции после полного получения тела, один раз до ожидания `lock_keys` (§5). Это не timestamp хоста ingestion. Полное получение тела остаётся началом monotonic отсчёта BEGIN≤2с/ACK≤25с и серверной задержки; UTC primary используется для accepted_at/lookup/due. Поздний primary timestamp не запускает дедлайны заново.

Итог при работающем guard: локальный commit завершается не позже ≈ `received_at + 10 с`, запись без ACK становится видимой не позже ≈ `received_at + 23 с`. Эта граница **не обещается**: если guard не работает, backend в ожидании `SyncRep` обрыва клиента не замечает и висит до возврата реплики; после crash primary такие записи видимы после recovery. Обещается другое: после 25 с от полного получения тела ACK не выдаётся; watermark не обгоняет необработанную запись (п. 8); повтор получает `duplicate` через барьер LSN.

**Барьер LSN для ответа без вставок.** Если запрос не вставил ни одной записи (все события `duplicate` или `conflict`), ingestion завершает транзакцию (advisory locks отпускаются), снимает `L := pg_current_wal_flush_lsn()` и ждёт, пока `flush_lsn` реплики ≥ L: опрос раз в 5 мс, не дольше 2 с, иначе 503 с `Retry-After: 1`. В опубликованной деградации ([operations](../operations/README.md#окна-деградации)) барьер пропускается; режим ingestion берёт из того же снимка, что и бюджеты (п. 9). Значение `flush_lsn` роли ingest и worker читают через SECURITY DEFINER функцию `journal.standby_flush_lsn()`, а не через `pg_read_all_stats`. Барьер закрывает случаи, когда оригинал видим без реплики: после reaper, после crash recovery primary. С 2-01 S4 барьер выполняется после **любого** COMMIT, со вставками и без ([решения 2-01 S4](#решения-2-01-s4)).

### 8. Чтение журнала worker'ом

**Bottom и SQL branches (R3):** позиция `⊥` = txid NULL **и** seq NULL с verified dataset/
activation origin; `⊥` меньше любой real pair. Partial NULL/unknown origin — CLOSED, не bottom.
В PostgreSQL row comparison с NULL даёт UNKNOWN; [row-wise comparison](https://www.postgresql.org/docs/18/functions-comparisons.html#ROW-WISE-COMPARISON).
Поэтому это обязательные разные SQL shapes, не `(txid,seq)>($NULL,$NULL)`:

- Worker/sampler lower cursor=⊥: **нет lower tuple predicate и time pruning**, остаются
  horizon txid<h, ordering/limit/LSN/provenance. Known nonbottom/restored_missing timestamp:
  real tuple lower predicate сохраняется, **только time filter опущен**. Known timestamp:
  обычные tuple+accepted_at predicates. Advancing timestamp берётся из реальной row.
- Ledger lower C=⊥: lower predicate отсутствует; upper J real→tuple≤J, J=⊥→нет строк.
  C/J nonbottom: обычные lower/upper tuple predicates. Empty C=J/CAS expected comparison:
  dataset/activation/epoch и обе tuple columns через **IS NOT DISTINCT FROM**, не `=` с NULL.
- Capture H=⊥: **scan всего журнала**/catalog, никакого `tuple>NULL`/time pruning;
  H real: exact suffix tuple>H. Bottom H не разрешает journal cleanup ни одной event row.
- min/rebase используют математический ⊥ через explicit branch: min(⊥,p)=⊥; p=⊥
  остаётся⊥; при H=⊥ и p real floor=greatest surviving S≤p либо⊥ при пустом наборе.
  Для p≤H preserve p; только p>H получает max(H,greatest S≤p), используя тот же bottom branch.
  CAS/empty-cycle SQL сравнения NULL-safe; H=max(H,next) имеет explicit bottom/real cases.
  Никакого invented timestamp или продвижения unknown position.

Bootstrap⊥ только proven new dataset, count0/retention не authority. Known inherited empty
position получает⊥ через verified rebase receipt, не новый bootstrap. Vectors: all-empty,
first real event101 у worker/ledger/sampler и H-bottom capture; empty C=J; nonbottom missing
accepted_at first cycle без time pruning; обычный known timestamp. MODEL2-08 NOT_TESTED,
runtime sampler2-03/worker3-02/ledger3-03 receiving tests, DDL/nullable fields2-01/2-03.


- Лидер — сессионный advisory lock на primary; standby-worker на втором узле ждёт.
- Цикл чтения k:
  1. `T_k := clock_timestamp()` — снимается **до** snapshot.
  2. `BEGIN REPEATABLE READ READ ONLY`, snapshot S, `h := pg_snapshot_xmin(S)`, `X_k := pg_snapshot_xmax(S)`, `L := pg_current_wal_flush_lsn()`.
  3. Для real known cursor: `SELECT … WHERE (txid, seq) > $cursor AND txid < h ORDER BY txid, seq LIMIT n`; bottom/missing-timestamp ветви строго как выше. Для known timestamp отсечения партиций — `accepted_at >= cursor_accepted_at − 5 мин` (безопасно: транзакция ingest получает xid не позже чем через 10 с после `received_at`).
  4. **Барьер LSN:** дождаться `flush_lsn` реплики ≥ L. Только после этого писать в ClickHouse. В деградации ожидание пропускается.
  5. Записать в ClickHouse (включая записи, ушедшие в карантин, [ADR-0006](0006-clickhouse-dedup-aggregates.md) п. 9), затем в одной транзакции (`synchronous_commit = local`) через journal.commit_processing атомарно с monotone H сдвинуть курсор `journal_cursor(epoch, txid, seq, accepted_at, processed_until, registry_seq)` и обработанные байты по организациям (п. 9). Сдвиг — compare-and-set в сессии, держащей лидерский lock. `processed_until` пишется вместе с курсором: по нему задача ledger запечатывает часы. `registry_seq` — номер реестра удалений, который видел этот цикл ([ADR-0007](0007-deletion-lifecycle.md) п. 5); CAS пишет его и в пустом цикле, без сдвига позиции.
- **Задача ledger** — внутри worker-лидера, отдельно от основного цикла ([metering.md](../contracts/metering.md)): читает типизированные колонки строк `(ledger_cursor, journal_cursor]`, учитывает их в control plane и после COMMIT зеркалит позицию в `journal-pg`: строка `ledger_position(epoch, txid, seq, at)` и запись в `ledger_position_history` (хранится 1 ч). По `ledger_position` очистка журнала проверяет, что партиция учтена (п. 9); `journal_purge` берёт позицию из истории не моложе 15 мин ([metering.md](../contracts/metering.md)).
- **Счётчик аварийных перезапусков** — таблица `worker_restart(epoch, txid, seq, restarts, updated_at)`: worker перед обработкой пакета увеличивает счётчик для позиции курсора, после успешного CAS сбрасывает его. Три перезапуска подряд на одной позиции — проход по одной записи и карантин ([ADR-0006](0006-clickhouse-dedup-aggregates.md) п. 9). Запись — роль `worker_reader`.
- **Почему без пропусков:** все xid ниже `xmin` уже завершены, новые xid всегда больше, поэтому строки с `txid < h` больше не появятся. Транзакция, ждущая реплику, остаётся в ProcArray и держит горизонт.
- **Почему барьер:** без него в ClickHouse могла бы попасть запись, которой нет на реплике. После promote повтор клиента получил бы новый `accepted_at` — другую идентичность и двойной счёт.
- **Watermark** ([ADR-0002](0002-event-time-and-dedup.md) §4) считается от горизонта, а не от активности какой-либо роли. Worker помнит пары `(T_k, X_k)` последних циклов. Когда в более позднем цикле `h ≥ X_k` и всё ниже h обработано, `processed_until := T_k − 31 с`. Обоснование: любой xid ≥ X_k выдан после снятия S, то есть после T_k. Событие с `accepted_at ≤ T_k − 31 с` получило xid не позже `accepted_at + 2 с (BEGIN) + 8 с (transaction_timeout)` при SLO chrony offset≤100 мс/синхронизации (§5), с прежним консервативным запасом 1 с, то есть раньше T_k, значит его xid < X_k и оно уже обработано. Длинная транзакция любой роли просто задерживает рост h и watermark, но не даёт ему обогнать необработанные записи.
- **Offset журнала** для правила «побеждает меньший offset» — `seq`: уникален, неизменен, хранится в записи. Непересечение durably published offset между activated generations задают enforced ranges и eligible chain (§4а); один IDENTITY или фиксированный сдвиг этого не доказывают. Порядок чтения — `(txid, seq)`.
- **Raw origin без новой raw schema:** trusted restore manifest связывает весь CH snapshot с dataset_id и accepted activation chain; origin journal_seq определяется его R(e) и immutable e→activation map, raw `(journal_txid,journal_seq,accepted_at)` сравнивается только в этом dataset. Смешанный/unbound snapshot или неизвестная seq-band activation — CLOSED; один совпавший offset чужого dataset ничего не доказывает.
- **Provenance каждой позиции до clamp:** CH checkpoint, CP ledger cursor, journal cursor и ledger mirrors несут `(dataset_id uuid, activation_id uuid, epoch,txid,seq)`. Origin activation неизменен и проверяется против trusted bootstrap/activation chain; consumer записывает его вместе с точной позицией/transaction. Numeric epoch не идентифицирует dataset. Все промежуточные normalized позиции имеют verified descendant activation, source origin остаётся в restore receipt с exact tuple. Unbound/foreign/sibling origin, даже при identical numeric epoch/txid/seq — CLOSED до clamp. Accepted identity/ver/raw schema не меняются.
- **Нормализация restore/promote до сравнения.** Взять ClickHouse checkpoint с прежним 10-минутным overlap (ADR-0006 §10), затем **независимо** провести его и собственный CP ledger checkpoint по доказанной ancestry к текущей generation. На каждом fork после coverage/membership checks §4а independently rebase по processed certificate C и complete frozen S: p≤C сохраняется, p>C получает membership floor, не простой clampC; неизвестная или sibling lineage — STOP/CLOSED. Только **после** обеих нормализаций worker под лидерским lock начинает с `min`. Lost tail с xid=150 не должен отсечь новый xid=120 после fork. Ledger сохраняет свою нормализованную transactional позицию и уже учтённый usage, не откатывается до CH; риск двойного счёта потерянного degraded tail сохраняется (§11). До admission фиксируются authenticated fork/provenance и собственная ledger normalization; CH restore/его pure normalization и worker min происходят позже, не блокируют ранний ingestion. Числовой `min` до нормализации и `max` — запрещённые negative controls 3-07. Если valid known позиция не имеет строки `accepted_at`, первый цикл без временного pruning: отсутствие строки само не отличает retention от lost tail. Непокрытый retention требует явного gap/restore, неизвестная lineage — CLOSED; timestamps и membership не выдумываются. Глубина replay остаётся ≥30 ч (25 ч копия +4 ч restore +запас), обычно 72 ч. Исторический offline replay 2-00 — только `prototype_policy`, реальная accepted-identity интеграция **NOT_TESTED**, обязательна в 3-07→3-08; 2-01 не ждёт 3-07.
- **Горизонт.** Любая длинная транзакция с выданным xid останавливает worker (read-only сессии горизонт не держат). Отдельный кластер и `transaction_timeout` у всех пишущих ролей обязательны; DELETE из журнала и ключей — только короткими пакетами в пределах таймаутов `journal_maint` (п. 7). Алерт: горизонт стоит дольше 60 с; дальше — пределы admission из п. 9.

### 9. Очистка журнала и бюджеты

**Очистка.** Партиция журнала часа H удаляется (`DETACH … CONCURRENTLY` и `DROP`, роль `journal_maint`, п. 5), только если час H закрыт не меньше 5 мин назад (проверка не видит незакоммиченную вставку), в партиции нет строк с `(txid, seq) > journal_cursor`, **её целиком прошла граница очистки** (ниже), **и** выполнено одно из условий: H + 1 ч старше 72 ч; или обработанные и учтённые партиции вместе больше 8 ГиБ (тогда удаляются самые старые из них, срабатывает алерт о сокращении глубины replay). Правило `ledger_position` главнее вытеснения при 8 ГиБ: если ledger держит партиции сверх предела — алерт, а затем действует бюджет журнала. Необработанная партиция не удаляется никогда. Флага «обработано» в строке нет: никаких UPDATE журнала. Партиции журнала создаются вперёд, как партиции ключей. Пакетное удаление строк проекта при удалении (`journal_purge`) подчиняется тому же правилу ([ADR-0007](0007-deletion-lifecycle.md) п. 7).

**Граница очистки** (решение 0-22, К-4) — одна для сброса партиций и `journal_purge`: строка удаляется, только если `(txid, seq) ≤ min(journal_cursor, позиция ledger, курсор budget_sampler, monotone H)`, где позиция ledger — самая поздняя запись `ledger_position_history` с `at ≤ now − 15 мин` ([metering.md](../contracts/metering.md)). Cursor/ledger/sampler — в текущей эпохе; H имеет verified ancestor/current provenance и immutable receipt, без которого cleanup закрыта. Все сравнения после normalization; остальные позиции — в текущей эпохе `journal_meta.epoch`: `(txid, seq)` сравнимы только внутри эпохи, позиция другой эпохи или её отсутствие очистку не разрешают — очистка ждёт и поднимает алерт. Отставание курсора sampler от `journal_cursor` больше 5 мин — алерт; мёртвый sampler и так даёт 503 всем через 30 с по возрасту снимка, поэтому ожидание задерживает только место под обработанные партиции, а не бюджет 4 ГиБ.

**Пауза очистки.** `journal_meta.maint_paused_at` ставит роль `failover` (promote, restore шаг 7); снимает шаг 16 `metrilark restore` после успешного `restore verify` ([ADR-0008](0008-retention-backup-restore.md) п. 14) или команда `metrilark journal resume-maint` с аудитом `journal.maint_resume` — если verify не прошёл или после promote без restore. Пока пауза стоит, `journal_maint` не сбрасывает партиции и не удаляет строки, но создаёт партиции вперёд — иначе через 72 ч вставка упала бы. Пауза дольше 6 ч — алерт, дольше 24 ч — пейджинг: запас тома ≈ 2–3 суток при 40 EPS. Флаг живёт в базе, а не в конфигурации: рестарт контейнера его не снимает.

**Учёт без горячих счётчиков.** Строка-счётчик, обновляемая каждым запросом, сериализовала бы коммиты организации вместе с ожиданием реплики. Поэтому у каждого счётчика один писатель:

| Что | Кто считает | Как |
| --- | --- | --- |
| Принятые байты по `(organization_id, lane)`: `lane` 1 — основной поток (production, `bill_class` ≠ `diagnostic`), 2 — побочный (staging или `diagnostic`; решение 0-22, К-9) | `budget_sampler` — задача внутри обоих экземпляров ingestion, активна у лидера по advisory lock (отказ одного экземпляра не останавливает учёт), раз в 5 с | Инкрементально читает новые строки журнала тем же протоколом горизонта (п. 8) и прибавляет `record_bytes` |
| Обработанные байты по `(organization_id, lane)` | worker | В той же транзакции, что и курсор: ≤ 100 строк на пакет |
| Необработанное | — | Принятые − обработанные, по организации и `lane` |
| Ключи организации | `budget_sampler` | Число ключей за последние 97 ч и 7 суток × 225 Б; таблица `key_usage(organization_id, hour, kind)` (`kind` — ключи событий и `business_key`; находка gate m3-08, колонки — [модель данных](../architecture/data-model.md)), вычитается при удалении партиции и пересчитывается после пакетного DELETE шага `journal_purge` ([ADR-0007](0007-deletion-lifecycle.md) п. 7). `journal_maint` в `key_usage` не пишет |
| Ключи всего | `budget_sampler` | Сумма `pg_total_relation_size` партиций ключей |
| Счётчик квоты | `budget_sampler` | Таблица `quota_usage(organization_id, project_id, env_kind, source_class, bill_class, hour_utc, count)` и курсор sampler `(epoch, txid, seq)` — одной транзакцией ([ADR-0004](0004-quota-admission-control.md) п. 3, [metering.md](../contracts/metering.md)). Sampler удаляет часы старше `min(начало предыдущего окна организации, now − 62 сут)`: хранится текущее и предыдущее окно квоты и всегда ≥ 62 сут (решение 0-22, К-13) |
| Живые экземпляры ingestion | Пул sampler каждого экземпляра | `ingest_heartbeat(instance_id, seen_at)` раз в 5 с; N_live — экземпляры со свежестью ≤ 10 с |
| Позиция ledger | Задача ledger (п. 8) | `ledger_position(epoch, txid, seq, at)` и `ledger_position_history` после COMMIT в control plane |
| Свободное место тома журнала | guard | `statvfs` на узле; если guard молчит дольше 30 с, sampler берёт оценку `pg_database_size` + размер `pg_wal` (SECURITY DEFINER функция) относительно размера тома |
| Режим (нормальный или деградация) | guard | Последняя строка `durability_log` |

Снимок бюджетов и режима пишется в маленькую таблицу. Кроме бюджетов, в нём: счёт текущего окна квоты по организации в разрезе `env_kind`, `source_class`, `bill_class`; N_live; отставание горизонта; `seeded_epoch`; заполнение доли ключей организации ([ADR-0004](0004-quota-admission-control.md) п. 3, п. 6). Ingestion перечитывает его **раз в 2 с** и проверяет до ACK (ADR-0002 §9, шаги 0b и 6):

| Предел | Значение | Отказ |
| --- | --- | --- |
| Необработанные записи | 4 ГиБ минус резерв 64 МиБ | 503 всем |
| Доля организации в журнале | 20 % (0,8 ГиБ) | 503 этой организации (отставание worker — вина платформы) |
| Побочный пул (staging и диагностика, `lane` 2) | 5 % (≈ 205 МиБ), доля организации в нём — 20 % | Доля организации — 503 staging-средам и диагностике этой организации; весь пул — 503 всем staging-средам и диагностике (решение 0-22, К-9: флуд staging одного клиента не останавливает staging остальных) |
| Ключи всего | 6 ГиБ минус резерв 64 МиБ | 503 всем |
| Доля организации в ключах | 20 % (1,2 ГиБ): 50 % — алерт; 80 % — лимит организации 15 EPS; 100 % | 429 `rate_limited` этой организации, `Retry-After` 60 (объём самого tenant'а, [ADR-0004](0004-quota-admission-control.md) п. 6) |
| Свободно на томе журнала | < 2 ГиБ | 503 всем (аварийный предел: нехватка места под WAL — PANIC PostgreSQL; логические бюджеты не видят слот и bloat) |
| Возраст снимка | > 30 с | 503 всем и пейджинг (fail closed) |
| Отставание горизонта | > 60 с | Алерт; 503 организациям, которым до точки остановки квоты осталось меньше 20 000 событий |
| Отставание горизонта | > 180 с | 503 всем |

Все 503 — с `Retry-After` 15 с ± 20 % (ADR-0002 §10). Резерв 64 МиБ покрывает приток за 30 с устаревания снимка (30 × 600 EPS × 800 Б ≈ 14 МБ) с запасом. При старте sampler пересчитывает необработанный интервал целиком (до 4 ГиБ, секунды–десятки секунд, отдельная read-only сессия); пока снимка нет, ingestion отвечает 503 (знаковая сумма между `journal_cursor` и курсором sampler, пределы, лаг горизонта и граница с 2-03 — [«Решения 2-01 S6»](#решения-2-01-s6)). Счётчик квоты при новой эпохе журнала (только законная activation §4а, не recreate после all-witness loss) не пересчитывается из журнала, а засевается из ledger функцией `quota_seed` existing budget_sampler/cp_ingest после ledger restore9(/10), final atomic seed/verified marker непосредственно перед admission11 (metering «Эпохи журнала»); OLD hourly source до9 untouched, retry same op/no reseed ([ADR-0004](0004-quota-admission-control.md) п. 3). Раз в час — сверка логических счётчиков с `pg_total_relation_size`, алерт при расхождении больше 20 %.

### 10. Пределы запроса и пакета

| Предел | Значение | Где проверяется | Отказ |
| --- | --- | --- | --- |
| Сырая query | ≤ 4096 Б включительно после `?`, до percent-decoding (`%xx` = 3 Б); [консилиум 2-25 в ADR-0010](0010-http-headers-cors.md#консилиум-2-25-сырая-query) | Ingestion, шаг 0, без декодирования | 400 `invalid_payload` без `details` и эха входа |
| Тело запроса | ≤ 524 288 Б **сырых байт** как получено | Caddy `request_body max_size` и слой tower до разбора JSON и до обращения к PostgreSQL | 413 `payload_too_large` на весь запрос |
| `Content-Encoding` | Не принимается в v1 (защита от decompression bomb) | Слой tower | 415 `unsupported_media_type` |
| Событий в пакете | ≤ 100 (`maxItems`) | Схема | 413 `payload_too_large` на весь запрос |
| Одно событие | ≤ 16 384 Б — длина его JSON-значения в теле как прислано (`serde_json::value::RawValue`) | Ingestion после выделения элементов массива | Пакет: per-event `rejected` с кодом `payload_too_large`. Одиночное событие: 413 |
| `url`, `referrer` | ≤ 2048 Б UTF-8 после JSON-unescape (символьный `maxLength` 2048 остаётся в схеме) | Ingestion, этап 1 | `invalid_payload` |
| `business_key` | ≤ 128 Б UTF-8 | Ingestion, шаг 1; формат — [privacy.md](../contracts/privacy.md) (решение 0-17) | `invalid_payload` |
| Свойства | ≤ 4096 Б в форме JCS, значение ≤ 256 Б (уже в [privacy.md](../contracts/privacy.md)) | Ingestion | `invalid_payload` |
| Повторяющиеся ключи JSON | Запрещены на верхнем уровне события и в `properties` — иначе Rust, TS и JCS выберут разные значения и отпечатки разойдутся | Ingestion | `invalid_payload` |
| Чтение тела | Таймаут 8 с на всё тело — строго меньше `read_body` Caddy (10 с), поэтому на зависшее тело первым отвечает Rust: 408 JSON `request_timeout`, бюджет тел в полёте освобождается сразу (консилиум 0-33 единогласно, итог 1-12; было 10 с — ничья с Caddy давала гонку 499 и 504). Тело 512 КиБ должно прийти не медленнее 64 КБ/с. Если бюджет тел в полёте 64 МиБ исчерпан — 503 без чтения тела. Одна организация занимает не больше 20% этого бюджета: при резерве 512 КиБ — 25 тел одновременно, сверх этого 503 без чтения тела, `Retry-After` 5 с ±20% (решение владельца 2026-12-01 (2-03)). 499 с пустым телом от Caddy остаётся страховкой на случай, когда Rust не ответил; SDK повторяет 408 и 499 с тем же `event_id` ([ADR-0010](0010-http-headers-cors.md) п. 7) | Слой tower; Caddy | 408 / 499 / 503 |

**Согласование с 16 КиБ.** При байтовых пределах полей максимальное компактное событие без экранирования ≈ 8,8 КБ: `url` 2048 + `referrer` 2048 + свойства 4096 + остальное ≈ 0,6 КБ. С экранированием `"` и `\` в `url` и `referrer` — до ≈ 12,9 КБ, всё ещё меньше 16 384 Б. Превысить предел может только событие с массовым `\uXXXX`-экранированием: управляющие символы (их `JSON.stringify` экранирует ×6) или не-ASCII у интеграции, которая экранирует его сама, а также форматированный JSON. Контракт говорит об этом прямо. Байтовые пределы главнее символьных `maxLength`. Формулировка capacity.md «16 КБ» означает 16 384 Б.

Per-event результат пакета содержит `index` — позицию в массиве: у события, отклонённого как `invalid_payload` или `payload_too_large`, `event_id` может быть нечитаем.

**Почему сырые байты.** Измеряются дёшево и детерминированно, повтор по контракту ADR-0002 побайтный, SDK считает то же самое: длину UTF-8 компактного `JSON.stringify(event)`. JCS на клиенте не нужна, она используется только для отпечатка. 100 событий × p99 4 КБ = 400 КБ укладываются в 512 КиБ; бюджет тел в полёте 128 × 512 КиБ = 64 МиБ совпадает с capacity §2.

**`sendBeacon`.** Квота keepalive ≈ 64 КиБ, по имеющимся данным, общая на все запросы документа в полёте. Браузерный SDK на `pagehide` отправляет суммарно ≤ 60 000 Б и ≤ 100 событий, остальное честно теряется. Проверяется в тикете 2-04.

### 11. Модель отказов

| Отказ | Теряются ли подтверждённые события | Что видит клиент |
| --- | --- | --- |
| Остановка процесса ingestion | Нет: ACK только после COMMIT | Обрыв запросов в полёте; Caddy по health-check уводит трафик на второй экземпляр. Запись, закоммиченная без ACK, при повторе получает `duplicate` |
| Crash PostgreSQL журнала (узел жив) | Нет: fsync на двух узлах | 503 с `Retry-After` 5 с на время crash recovery (секунды–минута) |
| Потеря одного диска основного узла | Нет: RAID1 | Ничего; алерт mdadm, замена диска провайдером |
| Потеря основного узла целиком | В нормальном режиме — нет. Теряются события, подтверждённые в открытом окне деградации (спасение с уцелевших дисков в первый релиз не входит, п. 4) | Ошибка соединения на первом IP, переход на второй; там 503 с `Retry-After` 5 с до ручного promote (≤ 30 мин днём, ≤ 60 мин ночью). Браузер теряет неподтверждённые события, если promote позже ≈ 15 мин; серверный SDK повторяет до 24 ч. Отчёты недоступны до восстановления ClickHouse (≤ 5 ч). После promote — деградированный режим до пересоздания реплики |
| Потеря второго узла | Нет | До 10 с, пока guard не перевёл приём в деградацию: commit ждут реплику, пул соединений заполняется, большинство запросов этого окна получают 503 (правило BEGIN ≤ 2 с). Затем приём в деградированном режиме: ACK означает одну копию. Клиенты второго IP переходят на первый. Мониторинг и Tang недоступны; алерт идёт через внешний heartbeat. Перезагрузка основного узла в это время требует ручной разблокировки через dropbear |
| Реплика медленная, но в `streaming` | Нет | Commit от сотен миллисекунд до 10 с; когда ожидание `SyncRep` превышает 10 с, guard переводит в деградацию. До этого p95 приёма нарушен, часть запросов получает 503 из-за исчерпания пула |
| Guard не работает | Нет | Пока реплика здорова — ничего. Если реплика пропала, деградации нет: commit висят, пул исчерпывается, 503 всем до возврата реплики или guard. Алерт на heartbeat guard |
| Control plane недоступен | Нет | По п. 13: backend keys — до истечения записи кеша (≤ 60 с), затем 503 для `trusted_server`; публичные идентификаторы и план — устаревшими до 5 мин, затем 503 для `public_browser`; соль — из кеша до конца её аналитического дня (окно использования по [ADR-0005](0005-visitor-identification.md) п. 3). Ledger останавливается и догоняет после возврата, worker и отчёты работают ([metering.md](../contracts/metering.md)). Promote control plane — тем же runbook |
| Горизонт журнала стоит (длинная транзакция) | Нет | > 60 с — алерт и 503 организациям у точки остановки квоты; > 180 с — 503 всем (п. 9). Reaper обрывает транзакции `journal_maint` с xid старше 20 с (п. 7) |
| Двойной счёт после promote | Нет потери, возможен лишний счёт | В окне деградации барьер LSN пропускается, поэтому ledger может учесть событие, потерянное при promote, а повтор клиента получит новый `accepted_at` и будет учтён ещё раз. Денег это не касается (overage нет), сдвигает только позицию в квоте; оператор выдаёт кредит ([ADR-0004](0004-quota-admission-control.md), «Остаточные риски») |
| Логическая порча или ошибка оператора в журнале (DROP, DELETE не того) | Да: реплика повторяет ошибку, бэкапов у журнала нет. Теряются необработанные записи и ключи; обработанное уже в ClickHouse | Зависит от ошибки. Защита — роли без лишних прав, read-only доступ оператора, DDL только у `journal_maint` |
| Согласованный откат узла журнала (нарушение допущения о физической непрерывности), включая PGDATA writer в той же activation (§4а) | **Да:** нарушает исключённую physical continuity; исчезают подтверждённые события и dedup keys. Повтор снова принимается: ADR-0002 не помогает после потери ключей, возможен двойной счёт в CH. Откат xid допускает повтор `(txid,seq)` с другим содержимым; не откатившиеся CH/CP ledger cursors впереди журнала дают silent skips и недосчёт аналитики/квоты | Может выглядеть исправным, автоматический CLOSED не гарантирован. Возвращаются истёкшие rows/keys; откатывается реестр удалений ADR-0007; снимок содержит файлы соли (ADR-0005 п. 3): privacy incident. После обнаружения — CLOSED, потеря authority, wipe/fresh basebackup; enforcement/owner gates 4-09/4-08/5-03/O-1/O-9 |
| Потеря обоих узлов | Если диски целы (питание, перезагрузка) — нет: старт по runbook, сначала второй узел, затем основной через Tang. Если диски уничтожены — **да**: весь журнал и ключи (бэкапов у журнала нет) и аналитика после последнего бэкапа ClickHouse (копия не старше 25 ч, [ADR-0008](0008-retention-backup-restore.md) п. 6). Control plane — из PITR в другой локации (RPO 15 мин). Потерянные ключи допускают повторный приём событий, повторённых клиентами | При всех утраченных current PG witnesses — restore INCOMPLETE/admission CLOSED по §4а; новую эпоху из stale copy/local certificate не вывести. Это ограничение RTO/availability, не успешный restore |
| Потеря зоны (Хельсинки) | **Да**, как уничтожение обоих узлов. Конфигурация это не переживает | Полный отказ до ручного переезда |
| Переполнение журнала (4 ГиБ, доля организации 20 %, побочный пул staging и диагностики 5 % с долей организации 20 %) | Нет: подтверждённое не вытесняется | 503 с `Retry-After` 15 с ± 20 % — только затронутой области (весь сервис, организация, побочный поток организации или весь побочный поток). Переполнение обработанных 8 ГиБ сокращает глубину replay, алерт |
| Переполнение ключей всего сервиса (6 ГиБ) | Нет: ключи не вытесняются | 503 всем с `Retry-After` 15 с ± 20 % (fail closed) |
| Доля организации в ключах (20 %) | Нет | 80 % — лимит организации 15 EPS; 100 % — 429 `rate_limited` этой организации с `Retry-After` 60 до истечения старых ключей |
| Мало места на томе журнала (< 2 ГиБ) | Нет | 503 всем до освобождения места |
| ClickHouse недоступен | Нет | Приём работает, отчёты устаревают, ledger отстаёт вместе с worker. Запас ≈ 37 ч при 40 EPS, ≈ 3 ч на пике; дальше 503 по бюджету журнала |
| Битая запись журнала | Нет | Запись уходит в карантин после 3 попыток, остальные обрабатываются ([ADR-0006](0006-clickhouse-dedup-aggregates.md) п. 9) |
| Разрыв сети между узлами | Нет, пока основной узел жив. Если он погибнет в этом окне — теряется подтверждённое с начала деградации | Основной узел через 10 с переходит в деградацию и принимает. Ingestion №2 отвечает 503; SDK повторяют по ADR-0002 §11 и на другой IP переходят только при ошибке соединения, не на 503 (уточнено 2026-12-02, [решения перед gate 2-06](#решения-2-32-и-gate-2-06)). **Promote без fencing запрещён** |

**Метрика ответов приёма** (решение 0-20, [методика доступности](../operations/README.md#методика-доступности-ingestion)). Ingestion считает каждый ответ в `ingest_responses_total{status, reason}`. `status` — HTTP-код. `reason` — значение из закрытого перечня: код ошибки контракта, а у 503 — ещё и причина отказа из этого ADR и ADR-0004 (глобальный потолок, ожидание реплики, бюджеты журнала и ключей, доля организации в журнале, побочный пул, горизонт, недоступный control plane, гонка одного `event_id`, нет primary). Без свободного текста, проекта и организации в метках. По этой метрике SLO отделяет 503 глобального потолка от остальных 503. Имена значений `reason` закрепляет 2-02 вместе с метрикой, эталонную таблицу «код и `reason` → хороший, плохой, вне учёта» проверяет 4-08.

**Счётчик причин отказа до lookup** (2-25). `ingest_rejected_total{reason, channel}` — дополнительный счётчик причины без значений входа, длины, меток проекта, `pid` и ключа. `channel` — закрытый набор канала учётных данных: `query` (`pid` в query), `header` (`X-Metrilark-Project`), `bearer` (`Authorization: Bearer`) и `unknown` до определения канала; в fixtures этот же канал query называется `pid`. Единственное значение `reason` сейчас — `query_too_long` (шаг 0, [ADR-0010 п. 2](0010-http-headers-cors.md#2-cors-хоста-ingest)), всегда с `channel="unknown"`. Он не заменяет `ingest_responses_total`: тот же ответ 400 `invalid_payload` считается и там, как каждый ответ, и методика доступности относит его к «вне учёта».

### 12. Роли и доступы

| Роль | Права |
| --- | --- |
| `ingest_writer` | Только column-level INSERT в журнал без `seq` и `txid` (оба через DEFAULT); table-wide INSERT, direct leaf INSERT/COPY, `OVERRIDING SYSTEM VALUE`, sequence access, `setval`, meta UPDATE и owner membership запрещены; GENERATED ALWAYS сам по себе не enforcement. Тестируется реальный LOGIN. SELECT и INSERT по таблицам ключей; EXECUTE `journal.lock_keys`, `journal.standby_flush_lsn`; SELECT снимка бюджетов и `journal_meta`. SELECT по журналу — нет |
| `worker_reader` | Runtime LOGIN/full grants **только3-02**, до этого NOLOGIN/zero runtime grants2-01. CONNECT journalDB/USAGE journal; SELECT lineage и по журналу и `journal_meta`; SELECT cursor/H; EXECUTE journal.commit_processing вместо прямого UPDATE journal_cursor/H; SELECT, INSERT и UPDATE счётчиков обработанного и `worker_restart` (одна строка на эпоху, сбрасывается в CAS); EXECUTE `journal.standby_flush_lsn`; SELECT `budget_snapshot` — опубликованный режим деградации для барьера LSN (§8; 3-02 S5); доступа к ключам нет |
| `ledger_journal` | Runtime LOGIN/full grants **только3-03**, до этого NOLOGIN/zero runtime grants2-01. CONNECT journalDB/USAGE journal; SELECT H/lineage. Роль задачи ledger в `journal-pg`: column-level SELECT по журналу на `txid`, `seq`, `accepted_at`, `organization_id`, `project_id`, `environment_id`, `env_kind`, `source_class`, `bill_class`, `tariff_rules_version`; SELECT `journal_cursor` и `journal_meta`; SELECT и UPDATE `ledger_position`, SELECT, INSERT и DELETE `ledger_position_history`; EXECUTE `journal.quota_usage_hourly` (агрегаты `quota_usage` по часу для сверки, [metering.md](../contracts/metering.md)). Payload недоступен |
| `budget_sampler` | Используется задачей учёта внутри ingestion (отдельный пул, не `ingest_writer`). Процесс смотрит в интернет, поэтому payload роли недоступен: column-level SELECT по журналу только на `txid`, `seq`, `accepted_at`, `organization_id`, `project_id`, `env_kind`, `source_class`, `bill_class`, `record_bytes`; по ключам — только счёт и размеры через SECURITY DEFINER функцию; SELECT, INSERT, UPDATE снимка бюджетов, курсора sampler и принятых байт; SELECT, INSERT, UPDATE, DELETE `key_usage`, `quota_usage`, `ingest_heartbeat` — DELETE только там, где у таблицы есть срок ([модель данных](../architecture/data-model.md#курсоры-и-служебные-таблицы)); SELECT `durability_log`, свободного места, `journal_meta`, `ledger_position`, обработанных байт и пяти колонок позиции `journal_cursor` (поправка, [«Решения 2-01 S6»](#решения-2-01-s6)). TRUNCATE, TRIGGER и REFERENCES не выдаются никому, кроме владельцев объектов. В PostgreSQL `UPDATE`/`DELETE` с `WHERE`, `SET x = x + …` и `ON CONFLICT DO UPDATE` требуют и SELECT читаемых колонок — поэтому SELECT выписан везде, где роль пишет |
| `journal_maint` | **Владелец** таблиц журнала и ключей: `ATTACH` и `DROP` требуют владения партицией, `ATTACH` и `DETACH` — родителем, поэтому колоночные гранты не ограничивали бы эту роль. Payload от неё закрыт только кодом — принятый риск (п. 11, «Логическая порча»); роль работает в процессе worker, не смотрит в интернет. Пакетный DELETE по проекту и по организации ([ADR-0007](0007-deletion-lifecycle.md), шаг `journal_purge`) и `count(*)` — по одной партиции, в пределах таймаута 5 с; SELECT journal.processing_highwater H и journal.generation_lineage (grant/tests2-01; structural ancestry checker §4а, без произвольного file-read), `journal_cursor`, `journal_meta`, `ledger_position`, `ledger_position_history`, курсора sampler; EXECUTE inventory-only readback-обёртки §5 (2-01), без прямого EXECUTE `pg_stat_file` и без `pg_read_server_files` |
| `failover` | Команды `metrilark failover`, `metrilark restore`, `metrilark registry reconcile` (п. 4; [ADR-0008](0008-retention-backup-restore.md) п. 14): SELECT `journal_meta`, UPDATE только `maint_paused_at`, `maint_pause_reason`; EXECUTE `journal.register_candidate`, `journal.reserve_generation`, `journal.publish_generation` (§4а), без raw sequence прав и прямого UPDATE allocator; SELECT H/cursor/generation_lineage и UPDATE journal_cursor только dataset_id/activation_id/epoch/txid/seq/accepted_at/processed_until/registry_seq/certificate_kind/prefix_receipt_id/timestamp_state, а с 4-07 S23b и `closed_h` (откат курсора пишет сертификат processed целиком, решение R-18), под лидерским lock worker; H UPDATE запрещён (CLI читает `registry_seq` для reconcile); SELECT и UPDATE `ledger_position`; SELECT, INSERT и DELETE `ledger_position_history`; column-level SELECT журнала на `txid`, `seq`, `accepted_at`; EXECUTE `journal.quota_usage_hourly` (счёт для `restore_gap`, [metering.md](../contracts/metering.md); решение 0-27). Пароль — только на хосте оператора, `pg_hba` — только с его адреса WireGuard |
| `journal_owner` | NOLOGIN; владелец служебных таблиц (`journal.generation_lineage`, курсоры, ledger-позиции, бюджеты, `quota_usage`, `journal_meta`, `durability_log`) и внешних функций `SECURITY DEFINER` (исключение: внутренний bounds installer — actual owner `journal_maint`, §4а); член `pg_monitor` (включает `pg_read_all_stats`): нужен `journal.standby_flush_lsn()` и размер `pg_wal` в `journal.db_size()`; колоночный SELECT `(accepted_at, organization_id)` родителей ключей — для `journal.key_stats()`; владелец inventory-only readback-обёртки §5, EXECUTE `pg_stat_file` только для неё (2-01), без `pg_read_server_files`. У функций `REVOKE EXECUTE … FROM PUBLIC` и `SET search_path = pg_catalog, journal, pg_temp` — `pg_temp` явно последним; `REVOKE TEMPORARY ON DATABASE … FROM PUBLIC` (находка gate N-16) |
| `journal_guard` | См. п. 3, включая `pg_monitor`; SELECT, INSERT, DELETE `durability_log` (сверка при старте; срок 13 мес); запись свободного места тома |
| `monitor` | Экспортер Prometheus: член `pg_monitor`, без SELECT таблиц журнала, ключей и служебных таблиц |
| `replicator` | Только репликация, только с WireGuard-IP второго узла |
| Оператор | Read-only, таймауты из п. 7 |

**Активация прав по стадиям (R3, parent full-base scope approval):** таблица выше —
конечный allowlist, не grant-all2-01. 2-01 создаёт worker_reader и ledger_journal **NOLOGIN,
ZERO runtime grants** (таблицы/schema/function EXECUTE/membership не выдаются), также
failover NOLOGIN/no grants. DDL/ready bodies/H/все cursor objects сохраняют named owners2-01.
Isolated positive fixture2-01 может симулировать future grants только как test policy;
negative initial audit проверяет NOLOGIN и нулевой allowlist. Sampler/maint/ingest не меняются.
3-02 включает **полный** worker_reader LOGIN/base allowlist §12,3-03 — полный ledger_journal;
оба проверяют positive actual LOGIN и каждый запрет. Нет обратной зависимости2-01→stage3.
3-02 migration ownership: CONNECTjournalDB/USAGEjournal, SELECT event/meta/cursor/H/lineage,
EXECUTE commit_processing/standby_flush_lsn, SELECT/INSERT/UPDATE org_processed_bytes и
worker_restart; direct cursor/H/event DML/keys/sequence/meta mutation/owner membership denied.
3-03 journal allowlist: CONNECTjournalDB/USAGEjournal, column SELECT event только txid,seq,
accepted_at,organization_id,project_id,environment_id,env_kind,source_class,bill_class,
tariff_rules_version; SELECT cursor/meta/H/lineage; SELECT/UPDATE ledger_position,
SELECT/INSERT/DELETE ledger_position_history; EXECUTE quota_usage_hourly. Payload/keys/
sequence/cursor/H/meta mutations/owner membership denied. No CREATE/TEMP/TRUNCATE rights.
4-07 вводит failover LOGIN/base restore/allocator EXECUTE и shared recovery core;4-08 reuse.
CP PITR/live journal allocator unchanged; eligible path hold step7→promote/postH/S→reserve→
CPtypedCAS/readback→mirrors/history/readback→publish→ledger restore9(/10), OLD quota preserved→final seed/verified marker→step11 admission. H cannot lower.
All-lineage loss/unknown proof remains INCOMPLETE/CLOSED, числовые цели/SLO не снижены.

**Реализация 4-07 S4** (миграция `202612160002_journal_failover_login`): `failover` получает
LOGIN (`row_security = off`, он читает `journal.event` владельца `journal_maint`), CONNECT,
USAGE `journal` и allowlist строки `failover` таблицы выше: SELECT meta/lineage/H/cursor,
колонки `txid`, `seq`, `accepted_at` журнала, UPDATE только паузы meta и restore-полей cursor,
SELECT/UPDATE `ledger_position`, SELECT/INSERT/DELETE `ledger_position_history`; EXECUTE
`quota_usage_hourly`, `register_candidate`, `publish_generation`, а после закрытия
установщика (`202612160003_journal_installer_owner`, §4а) и `reserve_generation`. Лидерский ключ worker
`(10601, 1)` failover берёт своей функцией `journal.processing_leader_try_failover()`
(`session_user = failover`), а проверка `worker_reader` у `processing_leader_try` не
ослабляется (4-07 D-3, K-11); обе функции исключают друг друга. Установщиком
`install_generation_bounds` теперь владеет NOLOGIN `journal_installer`, а не LOGIN
`journal_maint` (K-12, §4а). Membership у `failover` нет.

Статистика планировщика: `journal_maint` ставит `SET STATISTICS 0` **на parent и каждом leaf до первых данных** для всех колонок типов `text` и `bytea` журнала и ключей; 2-00 доказал, что inheritance не работает, а `ANALYZE` не стирает прежние `pg_statistic`. Перечень: `payload`, `event_id`, `name`, `original_event_id`, `fp_tag`, `bk_tag`; guard проверяет все партиции по тому же списку — значения иначе попадают в `pg_statistic`, а оттуда в WAL и реплику ([модель данных](../architecture/data-model.md#общие-соглашения), находка gate N-17).

Сетевого superuser нет. Логи PostgreSQL без данных событий — один набор для обоих кластеров ([модель данных](../architecture/data-model.md#роли-control-plane)): `log_parameter_max_length = 0`, `log_parameter_max_length_on_error = 0`, `log_error_verbosity = terse` (DETAIL нарушения уникальности не попадает в лог), `log_statement = 'none'`, `log_min_duration_statement = -1`, auto_explain выключен.

Candidate C сохраняет этот закрытый набор логов, stats 0 и запрет MCV/extended statistics по text/bytea; bind-only lookup §5 и настройки writer-сессий [§7](#7-таймауты-и-опасность-отмены-ожидания-реплики) не разрешают логировать параметры или устанавливать расширения для диагностики.

### 13. Что ingestion читает из control plane

Решение тикета 0-15 (консилиум, gate 0-13, находка G-23).

- **Источник — только primary control plane.** Оба экземпляра ingestion читают ключи и публичные идентификаторы, настройки проектов (домены, этап 2), план организации и соль visitor с primary; ingestion №2 ходит к нему через WireGuard. Реплику control plane ingestion не читает ни как основной, ни как запасной источник: соль всё равно есть только на primary ([ADR-0005](0005-visitor-identification.md) п. 3), без основного узла недоступен и primary журнала (п. 11), а лаг асинхронной реплики сверху не ограничен, и окно отзыва перестало бы быть числом.
- **Кеш.** Позитивный кеш записей — TTL 60 с, отсчитывается от момента отправки запроса в control plane, а не от получения ответа. Горячие записи обновляются в фоне с возраста 45 с. Промах кеша — запрос с таймаутом 500 мс.
- **Опубликованное окно отзыва backend key — не больше 60 с от COMMIT отзыва на primary**: ключ не принимается для запросов с `received_at` позже. Без слов «плюс лаг чтения». Ключ проверяется на шаге 0a до чтения тела (до 8 с по таймауту Rust; `read_body` Caddy — 10 с), поэтому после чтения тела ingestion повторно проверяет запись кеша: если её возраст к `received_at` больше 60 с, запись обновляется из control plane, а отозванный ключ получает 401. Так окно меряется по `received_at`, а не по моменту первой проверки. Внеплановый promote control plane может откатить отзыв в пределах RPO — это остаточный риск [ADR-0003](0003-dashboard-auth-sessions.md) п. 5. Ключ удаляемого проекта дополнительно закрывает generation fence ([ADR-0007](0007-deletion-lifecycle.md)).
- **Control plane недоступен:**
  - backend keys — **никогда** не отдаются устаревшими: после TTL 60 с запрос `trusted_server` получает 503 с `Retry-After` 5;
  - публичные идентификаторы и кеш плана — устаревшими не дольше **5 мин** после истечения TTL (stale-if-error), затем 503. Старый публичный идентификатор и так действует 24 ч после ротации ([ADR-0004](0004-quota-admission-control.md) п. 9), так что это не граница безопасности; зато короткий рестарт control plane ночью не роняет весь браузерный приём;
  - **обещание прекращения приёма** удаляемого проекта ([ADR-0007](0007-deletion-lifecycle.md) п. 2, [lifecycle.md](../contracts/lifecycle.md#сроки)) считается от того же COMMIT, что и окно отзыва: ≤ 60 с. Stale-if-error его удлиняет только для браузерного приёма по публичному идентификатору и только при недоступном control plane — до 6 мин от COMMIT (TTL 60 с плюс 5 мин), затем 503; это опубликованная деградация (консилиум 0-26). Backend keys из устаревшего кеша не обслуживаются, поэтому серверный приём закрывается за ≤ 60 с всегда. События этого окна учитываются по обычным правилам ([metering.md](../contracts/metering.md#что-billable), консилиум 0-28);
  - соль: соль для пары (действующая timezone проекта, текущий аналитический день) из кеша действует до конца своего аналитического дня (окно использования по [ADR-0005](0005-visitor-identification.md) п. 3), 503 — только если соли нужной пары в кеше нет. Правило кеширования согласовано с ADR-0005 п. 3; хранение и ротация соли — там же;
  - промах кеша, закончившийся таймаутом или ошибкой control plane, — 503, а не 401: 401 заставил бы SDK выбросить события. 401 получает только ключ, который control plane действительно не знает (негативный кеш 60 с, ADR-0004 п. 5);
  - смена timezone проекта при stale-if-error доходит до браузерного приёма с той же задержкой до 6 мин от COMMIT, что пауза окружения и удаление: устаревшая запись публичного идентификатора несёт прежний снимок timezone (2-29);
  - очередь загрузок (2-29): адаптер читает запись со своим дедлайном 400 мс внутри 500 мс промаха. Запрос, не дождавшийся слота загрузки за 300 мс из 400 (на само чтение должно остаться не меньше 100 мс), приравнен к тайм-ауту чтения: публичный идентификатор в окне stale-if-error отдаётся устаревшим, backend key получает 503. После неудачной загрузки ключ 3 с отвечает без чтения и перечитывается в фоне не чаще раза в секунду; когда пауза кончилась, ключ перечитывает один запрос, остальные до конца его загрузки отвечают как в паузе;
  - алерт: ошибки чтения control plane дольше 15 с.

**Дополнение 2026-12-21 (этап 5): готовность ingest следует горизонту кеша.** Обещание «короткий рестарт control plane не роняет браузерный приём» требует, чтобы ingest оставался в балансировке, пока ему есть что отдавать. Проверка `control_db` в `/readyz` ingest с первого скелета была жёсткой, а Caddy проверяет оба ingest по `/readyz` каждые 5 с: любой сбой базы control plane выводил из ротации все ingest на обоих узлах, и `/v1/events` отвечал 503 всё время сбоя — вопреки этому пункту. Теперь проверка `control_db` у ingest:
  - `ok` — прямая проверка (`SELECT 1`) прошла;
  - `degraded` при `ready: true` — прямая проверка упала или не уложилась в таймаут, но последняя успешная загрузка записи control plane этим процессом (загрузка на запросе, refresh и фоновое чтение считаются одинаково; ответ «unknown» и проверка готовности — нет) отправлена меньше чем `STALE_IF_ERROR_TTL` = 360 с назад, то есть кеш ещё может отдавать публичные идентификаторы и план устаревшими. Возраст меряется монотонными часами от отправки чтения, как и окно stale-if-error; оператор видит `degraded` в отчёте и возраст в предупреждении лога;
  - `failed` / `timed_out` — прямая проверка не прошла, а успешной загрузки не было вовсе (холодный старт: пустой кеш привлёк бы трафик и отвечал бы 503 на каждый ключ) или она старше 360 с.

  Backend keys этим не обслуживаются дольше: их 503 после 60 с остаётся (выше). API и worker держат жёсткую проверку `control_db` — без control plane они не работают. Метрика и алерт ошибок чтения не меняются. Живое подтверждение на стенде (учение `control_pg_pause`) — отдельный пункт [backlog этапа 5](../backlog/stage-5.md).

  Уточнение 2026-12-21 (ревью): горизонт двигает только загрузка записи, которую `as_stale` потом мог бы отдать, — публичной и ещё не за жёстким дедлайном (`not_after` или конец окна использования соли); загрузка backend key или уже истёкшей записи отметку не обновляет, так что ingest, видевший только backend keys, после сбоя control plane не готов.

  Уточнение 2026-12-21 (ревью, окна квот): чтобы строки квоты не обрывали это окно раньше 360 с, `budget_sampler` держит окна квот организаций 420 с (`STALE_IF_ERROR_TTL` + период чтения окон 60 с) от последнего успешного чтения вместо прежних 300 с ([ADR-0004](0004-quota-admission-control.md) п. 8, дополнение 2026-12-21). Удаление этим не удлиняется: приём по-прежнему требует пригодной устаревшей записи публичного идентификатора, поэтому верхняя граница остаётся 6 мин от COMMIT, как выше. Принятое следствие: организация, пересекающая во время сбоя границу окна квоты или меняющая тариф, оценивается по окнам возрастом до 7 мин вместо 5.

## Последствия

Требования этого ADR к другим документам внесены в целевые документы на gate 0-13 (тикет 0-15): [ADR-0002](0002-event-time-and-dedup.md) (дедлайн, `received_at`, 503 после локального commit, 408 и 415, `sendBeacon`), [capacity.md](../architecture/capacity.md) (том 40 ГиБ, память `journal-pg`, 16 384 Б), [ADR-0009](0009-tech-stack-hosting.md) (журнал, `journal-guard`, LV, раскладка второго узла, «Проверка» 5-03), [ADR-0004](0004-quota-admission-control.md), [ADR-0006](0006-clickhouse-dedup-aggregates.md), [ADR-0007](0007-deletion-lifecycle.md), [ADR-0008](0008-retention-backup-restore.md), [metering.md](../contracts/metering.md). Оставшиеся адресаты:

- **[operations/README.md](../operations/README.md)** (тикет 0-20): «RPO 0 для подтверждённых событий» и «потеря подтверждённых событий 0» — с оговоркой «кроме опубликованных окон деградации» (окно публикуется на странице статуса автоматически, не позже 15 мин от начала; [operations](../operations/README.md#окна-деградации), решение 0-20); цель ручного promote как вклад в бюджет доступности; методика SLO.
- **[privacy.md](../contracts/privacy.md)** (тикет 0-17): код `payload_too_large` означает 413 для всего запроса и per-event `rejected` для одного события; байтовые пределы `url` и `referrer`.
- **Словарь метрик:** упорядочивание внутри visitor-дня по `(accepted_at, batch_index, event_id)` обеспечено колонками журнала (`accepted_at` с точностью до микросекунды).
- **Backlog (тикет 0-20):** тесты из «Проверки» — отдельный тикет 2-00, который проходит до начала 2-01 как условие этого ADR; 2-04 — квота `sendBeacon`; 4-08 — команда `metrilark failover`, runbook promote, алерты из п. 3, п. 7 и п. 8; 4-09 — отдельный LV, внешний heartbeat (O-12) как условие деградации; 5-03 — учение promote с fencing и разрывом сети.

## Поправки из других ADR

Внесены в текст выше тикетом 0-15 (gate 0-13, находка G-02).

| Откуда | Что изменено |
| --- | --- |
| [ADR-0004](0004-quota-admission-control.md) п. 1, 3, 6, 10 | §6: колонка `bill_class`; §9: таблицы `quota_usage`, `ingest_heartbeat`, `ledger_position`, состав снимка, доля ключей организации 100 % → 429 `rate_limited`, пределы горизонта 60 с и 180 с, засев квоты при новой эпохе, очистка ждёт `ledger_position`; §8: задача ledger; §4: `ledger_cursor` и `ledger_position` в `metrilark failover`; §11: строки модели отказов; §12: права `budget_sampler`, роль задачи ledger |
| [ADR-0006](0006-clickhouse-dedup-aggregates.md) п. 2 | §6: поля payload `project_tz`, `day_start`, `config_version`, `redacted_rules`, `redacted_keys`, `removed_keys`; требование к инструменту спасения окна деградации (§4) |
| [ADR-0007](0007-deletion-lifecycle.md) п. 5, 7, 11 | §8: `journal_cursor.registry_seq`; §4: reconcile в `metrilark failover`, обнуление `registry_seq`; §9: `journal_purge` подчиняется правилу `ledger_position`, `key_usage` пересчитывает sampler; §12: `journal_maint` удаляет по проекту и по организации |
| [ADR-0008](0008-retention-backup-restore.md) п. 6, 10 | §8: копия ClickHouse ≤ 25 ч (полная), критическая глубина replay 30 ч |
| Решения тикета 0-15 | §7: единые таймауты `journal_maint`, reaper и алерт горизонта; §5: `DETACH … CONCURRENTLY` и `FINALIZE`; §13: чтение control plane и окно отзыва |
| Консилиум 0-26, перенесено тикетом 0-28 | §10: 499 от Caddy на зависшее тело рядом с 408 ([ADR-0010](0010-http-headers-cors.md) п. 7); §13: stale-if-error связан с обещанием прекращения приёма — до 6 мин от COMMIT только для браузерного приёма |

## Решения тикета 0-15

Консилиум (архитектор; security и privacy; эксплуатация и стоимость), два раунда.

| Вопрос | Решение | Голоса |
| --- | --- | --- |
| Таймауты `journal_maint` | `statement_timeout` и `transaction_timeout` 5 с, `lock_timeout` 1 с; каждая операция — своя транзакция; повтор блокировки до 5 раз с паузами 1–16 с | 5 с — единогласно во втором раунде; паузы — большинство (архитектор, security) |
| `DETACH … CONCURRENTLY` | Отдельная сессия 11 мин, `FINALIZE` на следующем прогоне, алерт «ожидает отсоединения» > 30 мин; условие — тест «ожидание без xid» | Большинство (security, эксплуатация) |
| Защита горизонта | Алерт «xid у `journal_maint` старше 5 с» + reaper в guard при 20 с | Алерт — единогласно; reaper — большинство (архитектор, security) |
| Источник чтения ключей | Только primary, окно отзыва ≤ 60 с от COMMIT | Единогласно |
| Устаревшие записи при недоступном control plane | Публичные идентификаторы и план — до 5 мин; backend keys — никогда | Большинство (архитектор, эксплуатация) |

**Особые мнения**

| Член консилиума | Пункт | Позиция | Почему не принято |
| --- | --- | --- | --- |
| Архитектор | Таймаут сессии `DETACH … CONCURRENTLY` | 120 с: полный пересчёт sampler редок, прерванный DETACH добьёт `FINALIZE` | 120 с регулярно обрывали бы DETACH во время пересчёта sampler при старте; ожидание без xid горизонт не держит |
| Эксплуатация и стоимость | Reaper в guard | Не нужен: дублирует `transaction_timeout`, лишняя движущаяся часть | Таймаут роли — значение по умолчанию, сессия может его поднять; ночью на алерт отвечать некому, а горизонт > 60 с уже даёт 503 |
| Эксплуатация и стоимость | Алерт «ожидает отсоединения» | 1 ч | 30 мин — три прогона задания |
| Эксплуатация и стоимость | Паузы повтора блокировки | 1–3 с с джиттером | Разницы для безопасности нет; экспонента реже конкурирует с INSERT |
| Security и privacy | Устаревшие публичные идентификаторы | После TTL 60 с — 503 для всех | Короткий рестарт control plane ночью ронял бы весь браузерный приём, а старый идентификатор и так живёт 24 ч после ротации |

## Решения тикета 0-22

Консилиум (архитектор; security и privacy; эксплуатация и стоимость) по противоречиям К-1…К-40, найденным моделью данных в 0-18. Полная сводка и особые мнения — [data-model.md](../architecture/data-model.md#решения-тикета-0-22). Здесь изменены:

| Пункт | Что | К-n |
| --- | --- | --- |
| §4 | Роль `failover` выполняет шаги 3–7, шаг 7 — под лидерским lock worker; очистка истории ledger и пауза очистки | К-6 |
| §7 | `failover` — три команды; сессия пересчёта sampler — 10 мин по обоим таймаутам; reaper обрывает любую транзакцию `budget_sampler` старше 11 мин | К-5, К-6 |
| §9 | Одна граница очистки в текущей эпохе, включая курсор sampler; пауза очистки в `journal_meta`; счётчики байт по `lane`, доля организации в побочном пуле; срок `quota_usage` всегда ≥ 62 сут | К-4, К-9, К-13 |
| §10 | Строка `business_key`: «шаг 1, формат — privacy.md» (передано из 0-17) | — |
| §12 | Права всех ролей приведены к описанной работе; `journal_maint` — владелец объектов журнала | К-1, К-2, К-3, К-6, К-7, К-11 |

## Особые мнения

| Член консилиума | Пункт | Его позиция | Принято | Довод |
| --- | --- | --- | --- | --- |
| Эксплуатация и стоимость | Память primary журнала | 4 ГиБ | 3 ГиБ | Page cache bind-mount считается в cgroup, индексы ключей за 96 ч ≈ 1,5 ГиБ |
| Эксплуатация и стоимость | Память реплики | Постоянно 3 ГиБ, без шага в runbook | 1 ГиБ, 3 ГиБ при promote | Менять лимит ночью — лишний шаг runbook |
| Эксплуатация и стоимость | `max_slot_wal_keep_size` | 8 ГБ (выходные без пересборки реплики) | 4 ГБ | Пересборка реплики стоит ≈ 5 мин, а 8 ГБ не помещаются в том вместе с полными бюджетами |
| Эксплуатация и стоимость | Offset журнала (история 0-06; заменено §4а в 0-37) | `(log_epoch, seq)`, курсор сбрасывается к `start_txid` | `seq` со сдвигом на 10⁹ при promote; курсор после promote выставляется по checkpoint восстановленного ClickHouse и ledger (по итогам независимого ревью) | Голый `seq` не защищает курсор от повторной выдачи xid |
| Эксплуатация и стоимость | Байтовый предел `url` и `referrer` | Не вводить: хватает предела 16 КиБ на событие | ≤ 2048 Б | Путь после очистки всё равно ≤ 512 Б |
| Эксплуатация и стоимость | Горизонт создания партиций | 48 ч, алерт при < 36 ч | 72 ч, алерт при < 48 ч | Меньше пустых партиций |
| Эксплуатация и стоимость | Верхняя граница поиска ключей | `accepted_at ≤ received_at` | `< received_at + 1 ч` | — |
| Архитектор | Код слишком большого события | Отдельный per-event код `event_too_large`, чтобы SDK не путал отказ пакета и события | `payload_too_large` | Различие по контексту (413 или per-event) |
| Архитектор | `transaction_timeout` роли ingest | 10 с | 8 с | — |
| Архитектор | Снимок бюджетов | Без резерва 64 МиБ: 16 МиБ хватает | Резерв 64 МиБ | — |
| Security и privacy | Снимок бюджетов | Обновление 1 с, устаревание 15 с | 2 с и 30 с | 15 с слишком агрессивно для смены лидера sampler |
| Security и privacy | `business_key` | Байтовый предел не нужен: поле всё равно превращается в HMAC | ≤ 128 Б | — |
| Security и privacy | Память реплики после promote | 2,5 ГиБ | 3 ГиБ | — |

Все трое единогласно: PostgreSQL вместо JetStream, отдельный кластер без бэкапов, синхронная реплика, автоматическая деградация через guard с порогом 10 с, ручной promote с fencing, запрет cancel и `statement_timeout = 0` на COMMIT, барьеры LSN для ответа без вставок и для worker, возврат старого primary только через `pg_basebackup`, хеш блокировок без секрета, `visitor_id` в payload, запрет повторяющихся ключей JSON, `max_locks_per_transaction = 1024`.

## Решения 0-37

Два завершённых раунда architect Astra High / security Astra High / QA-measurement
Sol High переданы оркестратором; [полная матрица](../reviews/journal-adr-revision.md#два-раунда-консилиума).
A (SyncRep/ACK), C (один bounded follow-up при equivalence) и D (downstream obligation) — 3/3.
B: все за scalar bounded ranges/eligible chain; QA условно требует CLOSED при unknown
и NOT_TESTED до executable model. Security R1 требовал nonrollback registry **или** полной
induction, R2 принял induction без сервиса; architect/QA изначально за ranges.
Owner-деталь не объявлена единогласием: architect/security R2 за external journal_owner
+ internal actual journal_maint; QA предпочёл actual NOLOGIN sequence owner в одной фразе.
Существующий owner/DDL trust сохранён, нового ownership/membership и выдуманного 2:1 нет.
Registration seam/API и staged grant owners конкретизирует оркестратор; новый известный
BOTH-4h retention counterexample был передан design preflight 2-08 до freeze/timing.
После 2-08/0-38/2-11 BOTH-4h отклонён; обе keytables остаются UTC hourly (§5).
Это не третий раунд и не переписывание голосов R2.

## Решения 2-16

[Ответ владельца 2026-11-15 (3)](../reviews/owner-decision-2-10-o7.md) — «Да» на план консилиума после окончательного [STOP 3-bis](../reviews/spike-journal-capacity.md#итоги-3-bis-2026-11-15). Таймаут SNTP не доказал дефект C; capacity осталась NOT_TESTED. Исторические FAIL/INCOMPLETE и freeze не переписываются.

Изменено: `received_at = clock_timestamp()` в транзакции primary journal-pg, общие часы с due/DETACH; guard 1 → 5 мин; privacy deadline W+90min → W+2h. Healthy bound 60+5+1+25+1+1=93 мин, запас 27 мин. Clock reserve 1 мин сохранён; вместо физического clock proof этапа 2 — chrony SLO offset≤100 мс/синхронизация, нарушение по privacy-пути 4-08. Физическая проверка непрерывности часов — 5-03 на реальном железе. Обязательства 2-10 перенесены двусторонне; новый нагрузочный тикет — 2-17, 2-16 ждёт слияния.

Неизменно: C lookup, синхронный standby, atomic dedup keys+journal, sorted advisory locks/fresh READ COMMITTED; W=96h/168h, inclusive `received_at−W` и strict `<received_at+1h`; lookup p95≤20 мс, successful ACK и all scheduled→result p95≤200 мс; ресурсы/резерв 64 МиБ, admission 600 EPS, seed/48 writers, BEGIN2/ACK25/transaction8/lock2, round25/standby1, destruction≥7d+4h, HMAC и readbacks. Запас 27 мин не увеличивает подбюджеты. Запасной путь при FAIL capacity — асинхронная реплика с явным RPO, только отдельным решением владельца/консилиума.

## Решения 2-19

Принято (консилиум агентов): оператор `journal_operator` с активацией только 4-08, граница доверия readback и обязательный journal ACL-контроль CI владельца 2-01 — 3:0; §12 не меняется.
Дополнение §5 принято 2:0 (член 1 и форк; член 2 описал тот же контракт без мнения о месте записи).
Состав операторского allowlist — 2:1. Особое мнение члена 1: без трёх cursor-таблиц; большинство сохранило позиции без payload для диагностики отставания, риска чтения данных событий нет.
Контракты и приёмка закреплены в [модели journal](../architecture/data-model.md#роли-journal-pg) и [2-01](../backlog/stage-2.md#2-01-журнал-приёма); runtime/physical PASS этим решением не заявлен.


## Решения 2-01 S2

Принято (консилиум двух агентов по major ревью S2; решение владельца не требуется). Члены сошлись в отказе от bootstrap внутри миграции и в проверке пустоты по каталогу; расхождение решено ведущим по правилу двух агентов. Особое мнение члена-архитектора: идентификаторы передаёт вызывающий (SECURITY DEFINER), чтобы повтор после неизвестного COMMIT был различим; большинство выбрало генерацию внутри функции, повтор после неизвестного COMMIT — `already_initialized`, а результат читается из journal-pg. Особое мнение члена по безопасности: CLI-подкоманда `init-journal` в 2-01; не принято, так как она вне «Пишет» 2-01, вызов — явное локальное действие trusted actor. Решение: initial bootstrap e1 — готовая `journal.bootstrap_dataset()` без входных идентификаторов. Dataset/activation/incarnation/receipt генерирует сама функция, поэтому существующий namespace нельзя повторно выпустить с e=1 под прежним dataset_id, а свежий dataset у потребителей даёт foreign origin → CLOSED. SECURITY INVOKER, owner journal_owner, EXECUTE никому: вызывает только локальная миграционная идентичность journal-pg (§12: сетевого superuser нет); продуктовые роли journal и recovery отвергаются. Пустота доказывается по каталогу (все relations схемы journal без строк, нет партиций, sequence R(1) не использована), не по COUNT. Receipt v1 и sha256 считает SQL и в той же транзакции сохраняет в LOGGED `journal.dataset_bootstrap_receipt`, так что сбой после COMMIT не теряет тело. Повтор — `already_initialized`/`not_empty` без изменений. Bootstrap внутри миграции отвергнут.

SQL пустой БД не отличает новый namespace от потерянного PGDATA существующего, поэтому «потеря PGDATA не разрешает bootstrap» обеспечивает host-сторона вне PGDATA: dev compose 2-01 (S8) отказывает в init, если на томе slot_a уже есть bootstrap receipt или host-запись; production host-запись slot_a и та же предпроверка — 4-07. Leader lock `commit_processing` — сессионный `(10601, 1)` вызывающего, берётся через `journal.processing_leader_try()`. Функция отказывает любому `session_user`, кроме `worker_reader`; EXECUTE ему выдаёт 3-02. Шаг failover 4-07 через неё ключ взять не может: свою функцию или замену проверки вводит 4-07. Bootstrap сериализуется `pg_advisory_xact_lock(10601, 2)`. С 2-31 прямые advisory-функции `pg_catalog` у PUBLIC отозваны: ключи класса 10601 берутся только через функции `journal.*_leader_try`. Digest receipt — sha256 канонического текста `receipt_body::text` PostgreSQL; host-сторона хранит и сверяет ровно этот текст. Контракты закреплены в [модели journal](../architecture/data-model.md#функции-journal-pg) и [нарезке 2-01](../reviews/2-01-slicing-draft.md#s2).

## Решения 2-01 S3

Принято ведущим S3 по строгому прочтению §7 и §12; решение владельца не требуется. Хеш `journal.lock_keys` — версия 1: первые 8 байт SHA-256 как signed big-endian `bigint` от `"e" ‖ environment_id (16 байт UUID) ‖ source_class (2 байта big-endian) ‖ event_id (UTF-8, последним)` и от `"b" ‖ environment_id (16 байт) ‖ name (UTF-8) ‖ bk_tag (16 байт, фиксированный суффикс)` для каждого неуничтоженного `kid`; хеш считает Rust, значения закреплены unit-тестом и независимым расчётом в CI. Смена раскладки — новая версия только с полной остановкой ingestion. `lock_keys` — SECURITY INVOKER (права владельца ей не нужны) с `search_path = pg_catalog, pg_temp`: строже общего правила §12, так как функция не обращается к объектам `journal`; первой строкой снимает `received_at := clock_timestamp()`, затем берёт `pg_advisory_xact_lock` по `DISTINCT … ORDER BY`; отказывает (25000), если транзакция не READ COMMITTED или xid уже выдан, и (22023) на NULL/пустой/многомерный массив или больше 300 ключей. До неё в транзакции выполняется только `SET LOCAL statement_timeout = 5s`, данных не касающийся. `standby_flush_lsn` — SECURITY DEFINER, `max(flush_lsn)` по `pg_stat_replication` с `sync_state = 'sync'` и `state = 'streaming'`; NULL закрывает ответ без вставок (503, класс ReplicaWait). EXECUTE обеих — только `ingest_writer`; К-2 для `worker_reader` активирует 3-02. Ответ без вставок после COMMIT снимает `L := pg_current_wal_flush_lsn()` и ждёт `standby_flush_lsn() ≥ L` не дольше 2 с от снятия L и не позже тело + 25 с, иначе LsnBarrier (Retry-After 1). Ни одна ветка движка не отправляет CancelRequest. Уточнение §7: «timeout → physical discard» относится к таймауту, сработавшему, пока оператор или COMMIT в полёте; тогда, как и при EOF, drop future и неизвестном исходе COMMIT, соединение закрывается без возврата в pool. Дедлайн движка, истёкший между операторами, и известный отказ сервера (гонка ключей, AdmissionClosed, отсутствующая партиция, отказ resolver) откатывают транзакцию `ROLLBACK` не дольше 1 с и возвращают соединение в pool; при неудаче ROLLBACK — discard. Истечение LSN-барьера между опросами и поздний успешный COMMIT дают 503 и release idle-соединения: транзакции уже нет, поздний COMMIT не становится ACK. Нарушение сессионного инварианта (role settings, `session_user`) — свойство соединения, поэтому оно закрывается. Работу на сервере ограничивают role settings. `lock_timeout` не говорит, на каком ключе ждали, поэтому движок отдаёт BusinessKeyRace, если в пакете есть бизнес-ключи, иначе EventIdRace; Retry-After в обоих случаях 1 с. Остаточные границы. До S4: если `synchronous_standby_names` очищен без опубликованной деградации, вставки получат ACK одного узла, а мёртвый guard не даёт bound SyncRep через timeout. Отмена чужим участником: `pg_cancel_backend` для backend, ждущего SyncRep, от другой сессии `ingest_writer`, члена `pg_signal_backend` или superuser даёт COMMIT + WARNING `01000` до flush реплики, и движок, видящий успех COMMIT, отдаст ACK одного узла; принятый контроль §7 — noCancel на своих соединениях, reaper S4 обязан завершать backend через `pg_terminate_backend` (EOF), а не отменять запрос. Распространение LSN-барьера на ответы со вставками закрыло бы обе границы, но меняет §7 и не принято в S3. Верхняя граница `commit_processing` «не позже `clock_timestamp()`» после promote при расхождении часов узлов (SLO 100 мс) может кратковременно давать 22023 — это вопрос живучести цикла worker, не корректности H. Контракты закреплены в [модели journal](../architecture/data-model.md#функции-journal-pg) и [нарезке 2-01](../reviews/2-01-slicing-draft.md#s3).

## Решения 2-01 S4

Принято ведущим S4 по строгому прочтению §3, §7, §9 и §12; решение владельца не требуется.

**Барьер после любого COMMIT.** §7 расширен: движок ждёт `journal.standby_flush_lsn() ≥ L`, где `L := pg_current_wal_flush_lsn()` снят после COMMIT, и для ответа со вставками (тот же опрос 5 мс, не дольше 2 с и не позже тело + 25 с). Отказ после COMMIT со вставками — 503 без ACK, строка остаётся, повтор получает `duplicate`. Так очистка `synchronous_standby_names` без опубликованной деградации и отмена ожидания SyncRep чужим участником больше не дают ACK одного узла: обе остаточные границы S3 сняты. Цена — дополнительный запрос после каждого COMMIT и, под конкурентной нагрузкой, ещё 5 мс опроса: L — локальный flush, включающий чужие коммиты, которые ещё ждут реплику. Замер p95 задержки и занятости пула с барьером передан нагрузочному прогону 2-17/5-02. Остаточная граница: `to_lsn` снимается на первом такте с `sync_state = 'sync'`; если checkpointer обновит признак синхронных standby для ждущих backend позже, коммит с LSN выше `to_lsn` теоретически может получить ACK без ожидания реплики — на стенде не наблюдалось, барьер после COMMIT его закрывает, кроме окна опубликованной деградации.

**Опубликованный режим.** Пропуск барьера разрешён, только если вызывающий его допускает (`DurabilityBarrier::SkipIfPublishedDegraded`) **и** движок в той же транзакции после `lock_keys` видит глобальную строку `journal.budget_snapshot` с `mode = 'degraded'` и `written_at` не старше 30 с и не из будущего по часам primary (§9: снимок старше 30 с — 503 всем). Нет строки, она устарела или `synchronous` → барьер обязателен. Продюсер `mode` в снимке — `budget_sampler` (S6) из последней строки `durability_log`; до S6 строки нет, барьер обязателен всегда. Результат ACK несёт `AckDurability::{StandbyFlushed, PublishedDegraded}` для метрики «подтверждено в деградированном режиме».

**Порядок переключения guard** — опубликованная деградация всегда покрывает фактическую. Вход: сначала строка `durability_log(mode = 'degraded', from_lsn = наибольший наблюдённый flush sync-standby)`, затем `ALTER SYSTEM SET synchronous_standby_names = ''` и `pg_reload_conf()`. Возврат: сначала `ALTER SYSTEM SET synchronous_standby_names = 'journal_standby'` и reload; на первом такте, где standby снова `sync`, `to_lsn := pg_current_wal_lsn()`; когда flush sync-standby ≥ `to_lsn`, строка `durability_log(mode = 'synchronous', to_lsn, caught_up_lsn)`. Пока последняя строка `degraded`, guard каждый такт возвращает параметр в `''`, если видит в нём `'journal_standby'` (ручной возврат оператором откатывается за 1 с; возврат делает только guard). Если реплика снова пропала до этой строки, параметр очищается без новой строки: окно остаётся открытым с прежним `from_lsn`, отсчёт 5 мин — заново. Журнал append-only (UPDATE у guard нет), `at` строго растёт; окно одной копии — от `from_lsn` строки `degraded` до `to_lsn` следующей строки `synchronous`. Вход: 10 с подряд нет standby `streaming`+`sync` или COMMIT `ingest_writer` ждёт SyncRep дольше 10 с (по `query_start`); reaper, как в §7, считает от `xact_start`.

**Сверка при старте** (и после promote, когда узел становится primary): `'journal_standby'` + последняя `synchronous` или строк нет — норма; `''` + `degraded` — деградация продолжается, 5 мин от `at` этой строки; `''` + `synchronous`/нет строк — при разрешённой деградации дописывается `degraded` с `from_lsn = NULL` (неизвестно), при запрещённой параметр восстанавливается; `'journal_standby'` + `degraded` — дописывается возврат по правилу выше; любое иное значение — выход с ненулевым кодом без изменений. При каждом решении, кроме неизвестного значения, guard повторяет `ALTER SYSTEM` с решённым значением и reload, чтобы `postgresql.auto.conf` совпадал с эффективным значением. На standby guard ничего не меняет и не пишет. Остаточная граница: на узле работает ровно один guard — защиты от второго экземпляра в коде нет; два экземпляра (перекрытие при деплое, ручной запуск рядом с контейнером) переключают параметр друг против друга. Ложного ACK одного узла это не даёт (барьер после COMMIT), но даёт 503 и лишние строки `durability_log`; единственность обеспечивают compose (S8) и runbook 4-08.

**Флаг** `journal.allow_degraded` — параметр уровня базы journal (`ALTER DATABASE … SET journal.allow_degraded = 'on'` в миграции `202611170003`, одинаков на обоих узлах после promote). Guard читает его при подключении как булево значение PostgreSQL (`on`/`off`, `true`/`false`, `yes`/`no`, `1`/`0`, без учёта регистра); отсутствие или иное значение запрещает деградацию и пишется как ошибка. Смена флага применяется рестартом guard.

**Права и процесс.** `journal_guard` — LOGIN без пароля в БД (способ аутентификации — S8/4-08); `ALTER SYSTEM ON PARAMETER synchronous_standby_names`, EXECUTE `pg_reload_conf()`, membership `pg_signal_backend` и `pg_monitor` с `INHERIT TRUE, SET FALSE`; SELECT, INSERT, DELETE `durability_log`; INSERT, UPDATE `guard_disk` (heartbeat — UPDATE без WHERE, при 0 строк INSERT, поэтому SELECT не нужен). Reaper вызывает только `pg_terminate_backend`; запрет пути cancel в исходниках `crates/ingestion` и `crates/cli` проверяет CI. Heartbeat `guard_disk` (statvfs тома PGDATA) — каждый такт 1 с. События guard — JSON-строки `tracing` в stdout с сообщением из каталога, закрытым кодом в `code`, числами и LSN, без данных событий, SQL и текста драйвера (4-08 S5); heartbeat, пустой `synchronous_standby_names` и открытая деградация — gauge на loopback `/metrics` guard (`journal_guard_heartbeat_timestamp_seconds`, `journal_guard_sync_standby_empty_seconds`, `journal_guard_degraded`, `journal_guard_degraded_since_timestamp_seconds`). Контракты закреплены в [модели journal](../architecture/data-model.md#journal-pg) и [нарезке 2-01](../reviews/2-01-slicing-draft.md#s4).

## Решения 2-01 S5

Принято владельцем 2026-11-18 (Q1–Q3) и влито `bd07f19f6`, лейбл `release:journal-schema`.

**Липкое закрытие приёма (Q1).** Пара `journal_meta.privacy_closed_at` и `privacy_close_reason` либо обе пусты, либо обе заданы. Пишет её только `journal.privacy_close(reason)` — `SECURITY DEFINER`, owner `journal_owner`, `search_path = pg_catalog, journal, pg_temp`. EXECUTE есть только у `journal_maint`. Повторный close не сдвигает первую метку и первую причину и всегда дописывает строку в append-only `journal.privacy_incident` (гранты, не триггер: пользовательский триггер запрещён `check_partition_schema`). Снимает пару только `journal.privacy_reopen(reason)` при `session_user = journal_owner` (миграционная идентичность, до 4-08); `journal_maint` этого EXECUTE не имеет. Повторный reopen при уже открытом приёме — 22023. Identity `privacy_incident_incident_seq_seq` имеет те же границы, что `event_seq` (`MAXVALUE 1099511627776`), иначе `bootstrap_dataset` отвечает `not_empty`. Движок читает флаг в сессии писателя и до проверки фазы отвечает 503 `AdmissionClosed` (`Persistence::NotWritten`, `RetryClass::Capacity`).

**Инцидент без закрытия приёма (Q2) — отклонение §5.** Общее правило «privacy incident → CLOSED» сужено только для причин `standby_budget` и `standby_unconfirmed`: lifecycle пишет инцидент и оставляет приём открытым (`journal_lifecycle_admission_left_open`, warn). Любая другая причина закрывает приём (`journal_lifecycle_admission_closed`, error) и вызывает `privacy_close`; ошибка этого SQL валит шаг. Wipe standby, свежий basebackup и возврат в sync этим срезом не делаются: передача 4-08.

**Горизонт readback (Q3).** `journal.readback_writer_horizon(writers_confirmed_at) → boolean` остаётся в поставке S5. Контракты закреплены в модели journal и нарезке 2-01, раздел S5.

## Решения 2-01 S6

Принято ведущим S6 по строгому прочтению §7–§9 и §12 с советом двух агентов; решение владельца не требуется.

**Граница с 2-03 и права.** S6 пишет `quota_usage` (сырой почасовой счёт) и держит полный allowlist `budget_sampler` из §12, потому что у 2-03 нет пути `migrations/journal`: без сырых строк `journal.quota_usage_hourly` отдал бы Covered с пустыми строками, то есть запрещённое «[] = 0». За 2-03 остаются DELETE `quota_usage` (окно, 62 сут; S6 его не выполняет, хотя право выдано по §12), строки `scope = 'quota'` (`window_count`), seed (`quota_seed`), mirror и лимиты квот; точка расширения — `SamplerCycleHook` внутри транзакции цикла до COMMIT, ошибка откатывает весь цикл; S6 ставит `NoQuotaRows`, отсутствие quota-строк не означает 0. Поправка §12: `budget_sampler` получает колоночный SELECT `journal_cursor(dataset_id, activation_id, epoch, txid, seq)` для пересчёта при старте; `journal_meta` — табличный SELECT, как у других читателей. LOGIN без пароля в БД; аутентификация и окружение (`volume_bytes`, `instance_id`) — S8. Policy `2-01-S6-budget-sampler-v1`, миграция `202611172001`.

**Цикл** (раз в 5 с, лидер по сессионному `(10601, 5)` через `journal.sampler_leader_try()` на выделенном соединении). `T_k := clock_timestamp()` до снимка; REPEATABLE READ READ ONLY: `h := pg_snapshot_xmin`, строки `txid < h` после курсора, не больше 20 000 строк и пока байты до строки меньше 64 МиБ (одна строка помещается всегда); агрегация на сервере, память O(1). Затем одна короткая транзакция READ COMMITTED под lock (транзакция проверяет, что lock держит её сессия): `org_accepted_bytes += Σ record_bytes` по `(organization_id, lane)`, `quota_usage += count` по `(org, project, env_kind, source_class, bill_class, час accepted_at)`, NULL-safe CAS `sampler_cursor` (`IS NOT DISTINCT FROM` по всем колонкам), своя строка `ingest_heartbeat` и удаление строк старше 24 ч, глобальная строка и строки организаций `budget_snapshot` с одним `written_at`, хук, COMMIT. Строки организаций несут копии глобальных полей того же цикла; читатель берёт глобальные поля только из глобальной строки; организации без строки — 0 (DELETE снимка не выдан). Lane: 1 — `env_kind = 1 AND bill_class <> 3`, иначе 2 (одно SQL-выражение, общее с worker 3-02).

**Fail closed по состоянию.** Если `journal_meta` не active, `operation_id` не NULL, origin `sampler_cursor` не совпадает с meta или в снимке есть seed (`seed_op_id`) — цикл ничего не пишет (AwaitingSeed, дальше 2-03); снимок стареет, через 30 с 503 всем. ⊥-курсор sampler вставляет сам только при generation 1, active, без операции и без строки. Если `key_bytes` старше двух периодов обновления ключей, снимок не пишется. Счёт ключей (`count_keys`, `statement_timeout` 10 с) не блокирует публикацию `key_bytes` (Σ `pg_total_relation_size`): ошибка счёта пишется с SQLSTATE, `organization_key_bytes` остаётся от последнего успешного `key_usage`. `KeysStale` по счёту — только если счёт не удавался дольше 10 мин. Устойчивая ошибка пересчёта при старте ждёт от 5 с до 60 с (удвоение, сброс после успеха) и не сканирует заново каждый тик.

**Старт** (каждое получение лидерства): `org_accepted_bytes(org, lane) := processed(S) + Σ(J, Sc] − Σ(Sc, J]` — знаковая сумма между `journal_cursor` J и `sampler_cursor` Sc в одном снимке S REPEATABLE READ READ ONLY на отдельной сессии с `statement_timeout` и `transaction_timeout` 10 мин, выставленными до BEGIN (SET LOCAL не продлевает взведённый таймер); ⊥ — без нижнего предиката и без time pruning. Итог пишется отдельной короткой транзакцией с CAS при неизменных J и Sc, строки вне пересчёта становятся 0. Разные origin J и Sc → CLOSED. До пересчёта глобальная строка снимка не обновляется (нет или устарел → 503).

**Пределы.** Целые, `floor` от точной дроби, отказ при `used >= limit`; свободного места мало строго при `free < 2 ГиБ`. Журнал 4 ГиБ − 64 МиБ необработанных (обе lane); доля организации 20 % от 4 ГиБ (обе lane); побочный пул 5 % от 4 ГиБ и доля организации в нём 20 % пула (только lane 2, К-9); ключи 6 ГиБ − 64 МиБ; доля ключей организации 20 % от 6 ГиБ (100 % — 429 у 2-02/2-03, 80 % — флаг); снимок старше 30 с или из будущего больше 1 с — 503 всем; лаг горизонта > 60 с — флаг, > 180 с — 503 всем. Порядок проверок читателя: Missing/Stale → VolumeLow → JournalFull → KeyBudget → HorizonStalledAll → OrganizationJournalShare → для lane 2 SideStagingPool, затем OrganizationSideShare.

**Лаг горизонта.** `horizon_lag_ms = max(lag_ring, lag_rows)`: `lag_ring` — кольцо пар `(T_j, X_j = pg_snapshot_xmax)` на ≈ 200 с в памяти, `T_k − max{T_j : X_j ≤ h}` (ловит застой без трафика; после рестарта кольцо пусто — допустимо); `lag_rows` — `T_k − min(accepted_at)` первых 1000 закоммиченных непрочитанных строк после прочитанного диапазона. Остаточная граница: `lag_rows` смотрит только эти 1000 строк и может занизить лаг примерно до 10 с; длительный застой ловит кольцо.

**Ключи.** `journal.key_stats(from_hour timestamptz DEFAULT NULL, to_hour timestamptz DEFAULT NULL) RETURNS TABLE(kind smallint, hour_utc timestamptz, organization_id uuid, keys bigint, total_bytes bigint)` — строка на каждый leaf двух родителей (kind 1 `dedup_event_key`, 2 `dedup_business_key`; leaf из каталога, не по имени) с `pg_total_relation_size`, а при выровненном по часу интервале ≤ 2 ч ещё счёт `(kind, hour, organization)`, иначе 22023; без содержимого ключей. Отклонение А: счёт идёт через родителя, поэтому `journal_owner` получает колоночный SELECT `(accepted_at, organization_id)` двух родителей, а не права на leaf. `journal.db_size() RETURNS TABLE(database_bytes bigint, wal_bytes bigint)` — `pg_database_size` + размер `pg_wal`. Обе SD owner `journal_owner`, `search_path = pg_catalog, journal, pg_temp`, EXECUTE только `budget_sampler`. `key_stats` дополнительно фиксирует в `proconfig` `TimeZone=UTC` и `DateStyle=iso, mdy` (PostgreSQL так нормализует DateStyle); сессия sampler выставляет `UTC` и `ISO, MDY` и проверяет их при подключении, чтобы разбор границ leaf не зависел от TimeZone/DateStyle сессии. Открытый и предыдущий час считаются раз в 30–60 с, закрытые часы — один вызов `key_stats` на час (два leaf) раз в минуту по кругу; leaf исчез из `key_stats` → DELETE строк `key_usage` этого `(kind, hour)`, срок 7 суток — страховка. DEFAULT-партиция ключей входит в `key_bytes`, но не задаёт час: строки `key_usage` часов без диапазонного leaf удаляются при prune. `organization_key_bytes = 225 × Σ keys`, `key_bytes = Σ total_bytes`.

**Свободное место и режим.** `free_bytes` — `guard_disk.free_bytes`, если `at` не старше 30 с и не из будущего по часам primary; иначе `volume_bytes − db_size()`, где `volume_bytes` — обязательная настройка процесса `METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES` без значения по умолчанию (нет — процесс не стартует, fail fast); ошибка `db_size()` → 0 (503 VolumeLow). `mode` — из последней строки `durability_log` по `at`, пустой лог — `synchronous`; `written_at` обновляет каждый успешный цикл, поэтому остановленный sampler через 30 с возвращает обязательный барьер (S4).

**Часовая сверка.** Журнал: Σ `record_bytes` закрытых leaf (один leaf за цикл) против их `pg_total_relation_size`; ключи: 225 × Σ `key_usage` против Σ `total_bytes`. Расхождение > 20 % при объёме сравнения ≥ 1 ГиБ (оба — параметры конфигурации) → JSON-событие `budget_sampler_size_mismatch` (вид, permille) без данных; это сигнал, не 503; алерт — 4-08. События sampler — закрытые JSON-строки в stderr (перевод в каталог `tracing` — 4-08 S6).

**Проверка E6** — 21 тест `crates/ingestion/tests/journal_e6` через `scripts/ci/journal_e6.py` после E4 в `journal-schema` на двухузловой fixture: права из транзакции лидера, точный учёт и Covered `quota_usage_hourly`, ⊥ → первое событие 101, атомарность (хук, CAS на живом PG, два экземпляра, потеря lock), горизонт, каждый предел на границе `limit − 1`/`limit` с изоляцией пула, свежесть, перенос режима с настоящим guard, пересчёт в обе стороны и crash посередине, настоящий reaper, ключи, свободное место, ограничение цикла, сигнал сверки, AwaitingSeed/CLOSED.

**Остаточные границы.** Физическое заполнение 6 ГиБ ключей не проверено: предел — чистые unit-тесты на границе, а равенство `key_bytes` и Σ `pg_total_relation_size` и счёт `key_stats` проверены на малых leaf. Строки журнала большого объёма в E6 — нулевые payload под lz4 (точные `record_bytes`, килобайты на диске), реальное заполнение тома не моделируется. Проверка SELECT организации в E6 ограничена набором прав, которые трогает sampler; полная матрица — SQL-уровень `journal_s6.py`. Строки снимка организаций копятся без DELETE (O(организаций) на такт; граница — число реальных организаций; грант DELETE вне S6). `mode` публикуется из снимка REPEATABLE READ: устаревший `degraded` не дольше одного цикла (≈5 с) — только подпись метрики, ложного ACK нет. `idle_in_transaction_session_timeout = 5s` на роли, а пересчёт — один долгий оператор, не простой в транзакции, поэтому 5 с к нему не применяются. `cargo deny` падает на advisories chrono/chrono-tz (RUSTSEC-2026-0543, RUSTSEC-2026-0555) — долг main, падает и на `3eeb4b795`. Контракты закреплены в [модели journal](../architecture/data-model.md#курсоры-и-служебные-таблицы) и [нарезке 2-01](../reviews/2-01-slicing-draft.md#s6).

## Решения 2-01 S7

Принято ведущим S7 по §4а и §9; решение владельца не требуется.

**Граница.** DROP, DELETE, purge и break-glass строк `journal.event` только после `min` четырёх позиций: текущий `journal_cursor`, строка `ledger_position_history` текущей эпохи с `at ≤ clock_timestamp() − 15 мин`, `sampler_cursor` и монотонный H. У всех четырёх происхождение текущей `journal_meta` (dataset, activation, epoch). Позиция другой эпохи и отсутствие любой границы очистку не разрешают. Из «курсор ≤ H» не следует «строка ≤ H»: `restore_floor` может быть 110 при H 90. `break_glass` обязателен и ни одну проверку не пропускает. Флага «обработано» в строке нет, UPDATE журнала нет. `quota_usage` не удаляется (срок у 2-03). До 3-03 строка истории ledger — fixture; писателя ledger нет.

**Час.** `journal_maint` снимает час через `DETACH CONCURRENTLY` и `DROP`, только если час закрыт ≥ 5 мин, в партиции нет строк новее `journal_cursor`, час целиком прошёл границу, и выполнено одно из двух: следующий час старше 72 ч, либо сумма обработанных и учтённых партиций больше 8 ГиБ. При 8 ГиБ снимается самый старый час, и это сокращение глубины replay. Если ledger держит партиции сверх 8 ГиБ, удаление ledger не обходит. Необработанная партиция не удаляется. `DETACH CONCURRENTLY` не входит в транзакцию проверки: REPEATABLE READ дважды читает ancestry, паузу и границу, переименовывает лист в фиксированное имя `journal_part.event_detaching` и пишет час в COMMENT, COMMIT, затем autocommit DETACH (таймауты сессии 11 мин, после этого снова 5 с / 5 с / 1 с), затем новая RR и DROP только при повторном `ok_age` или `ok_replay`. Подделка COMMENT — тот же класс, что прямой DROP владельцем (К-1).

**Происхождение.** До любого разрушающего шага `journal.cleanup_ancestry()` в том же снимке. Тот же dataset. Для текущего origin точные activation и generation и пустой `ancestry_receipt_id`. Иначе потоковый обход unique child→parent от `meta.activation_id` к `H.origin_activation_id` и `H.epoch`: каждое поколение на 1, первый `receipt_id` равен `H.ancestry_receipt_id`, receipt и coverage не NULL, оба digest ровно 32 байта, typed physical fields сходятся. Нет строки, sibling, цикл, разрыв, неоднозначность или битый digest — cleanup DENIED, даже если числа позиции равны. Состояние O(1), не больше 8388607 звеньев. Это SQL, не чтение файлов. Повтор непосредственно перед DELETE и перед DROP. Сессионный замок `(10601, 4)` через `journal.cleanup_leader_try()` и `journal.cleanup_leader_release()`: lifecycle на `(10601, 3)`, sampler на `(10601, 5)`, долгий DETACH их не держит. Нужны REPEATABLE READ и `session_user = journal_maint`. Maint H не пишет и не понижает.

**Пауза и пределы.** `maint_paused_at` запрещает сброс партиций и удаление строк и не останавливает создание листа на следующий час. `resume-maint`, LOGIN failover и снятие паузы не делаются (4-07 и 4-08). «Пауза > 6 ч», «пауза > 24 ч» и сокращение глубины replay — события для 4-08, не правила алертов. 72 ч (`259200` с) и 8 ГиБ (`8589934592` байт) — потолок: SQL отвергает большее (22023), продуктовый Rust передаёт только константы. `with_test_overrides` есть лишь под `test-hooks` и потолок не поднимает. 15 мин и 5 мин остаются часами `clock_timestamp()`. Прямой вызов с коротким retention — тот же класс К-1, что DROP от `journal_maint`.

**Права.** Новых ролей нет. `journal_maint` не получает file-read, `pg_read_server_files`, allocator, sequence и DML по meta. Allowlist оператора не расширен. Десять функций — SECURITY INVOKER, owner `journal_owner`, `search_path = pg_catalog, pg_temp`, EXECUTE только `journal_maint`. Policy `2-01-S7-journal-cleanup-v1`, миграция `202611180001`, реестр `cleanup_queries`.

**Проверка E7** — 20 тестов `crates/ingestion/tests/journal_e7` через `scripts/ci/journal_e7.py` после E6 на той же двухузловой fixture. Bottom и unknown берутся из `bootstrap_dataset` и `commit_processing`, подстановка H мимо них не засчитывается. Отдельный отрицательный тест: missing, sibling, cycle, ambiguous, corrupt, receipt mismatch, bottom, unknown, отсутствующая граница, отставший ledger, история моложе 15 мин, break-glass при тех же запретах, пауза. H90 / S110 при уже состаренной истории: cleanup 110 запрещён, курсор остаётся 110, удаление разрешено только после processed H ≥ 110. Пауза не мешает листу вперёд. Контракты — [модель journal](../architecture/data-model.md) и [нарезка 2-01, S7](../reviews/2-01-slicing-draft.md#s7).

## Решения 2-01 S8

Принято ведущим S8 по §2, §3, §4а, §5 и §12. Прод, `deploy/` и WireGuard не делаются: это этап 4. Promote и подъём реплики до 3 ГиБ не делаются.

**Dev compose.** `journal-pg` — отдельный кластер. Primary: `mem_limit` 3 ГиБ, `shared_buffers` 1 ГиБ, `work_mem` 4 МБ, `maintenance_work_mem` 256 МБ, `max_connections` 60, `max_locks_per_transaction` 1024, `wal_level=replica`, `max_wal_size` 2 ГБ, `checkpoint_timeout` 15 мин, `archive_mode=off`, без backup и PITR, физический слот `journal_standby` с `max_slot_wal_keep_size` 4 ГБ, `max_prepared_transactions` 0, `hot_standby_feedback=off`. Реплика: `mem_limit` 1 ГиБ, `shared_buffers` 256 МиБ, `application_name=journal_standby`. Лимиты не занижаются. `synchronous_standby_names` пишется в `postgresql.auto.conf` (`ALTER SYSTEM`), не флагом командной строки: иначе guard не сможет снять имя. `synchronous_commit=on` только у `ingest_writer` (миграция), у кластера и остальных ролей `local`. Весь кластер, включая primary, — compose-профиль `journal`: обычный `up` короткого CI не резервирует `shared_buffers` 1 ГиБ рядом с ClickHouse на VM ~10 ГиБ. Лимиты 3+1 ГиБ от этого не меняются.

**Init.** После `metrilark migrate-journal` отдельный одноразовый сервис `journal-init`, не entrypoint `journal-pg` и не старт ingestion. Бинарь `metrilark-journal-init` в `crates/ingestion`; новой подкоманды `metrilark` нет. Вызов `journal.bootstrap_dataset()` — миграционная идентичность через локальный unix-socket. TCP этой идентичности в `pg_hba` отвергается. До вызова receipt на томе `slot_a` (`/slot_a`, вне PGDATA) — отказ без записи в journal-pg. Иначе атомарный маркер `bootstrap.intent`. После COMMIT файл `bootstrap.receipt` (MLJR1: dataset, activation, incarnation, receipt_id, sha256 и тело ровно как `receipt_body::text`) пишется tmp+fsync+rename+fsync каталога. Тело из `journal.dataset_bootstrap_receipt` копируется на том только при маркере без файла. Meta есть, а маркера и receipt нет — отказ без пересоздания. `already_initialized` успешен только если файл совпадает со строкой. Любая партиция по-прежнему `not_empty`. Сбой после COMMIT до файла (только `test-hooks`, `METRILARK_TEST_JOURNAL_INIT_FAIL=after_commit`) выходит 75 и не пишет файл.

**Guard и sampler.** По одному контейнеру `journal-guard` на узел: `metrilark journal-guard`, `METRILARK__ENV=development`, `METRILARK__JOURNAL_GUARD__PGDATA_PATH` на томе PGDATA. Пароля в БД нет. Фасад пула получает `PASSWORD_FILE` со строкой `trust-unused`, которую PostgreSQL при `trust` не проверяет. `pg_hba`: local trust; `host replication` миграционной идентичности trust (репликатор в миграциях NOLOGIN, scram и WireGuard — этап 4); TCP миграционной идентичности reject; trust для `journal_guard`, `budget_sampler`, `ingest_writer`, `journal_maint` на БД журнала; затем reject. Новых ролей нет. `budget_sampler`: `METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES=42949672960`, `METRILARK__JOURNAL_SAMPLER__INSTANCE_ID=dev-journal-1`. Цикл sampler в compose не запускается.

**Проверка E8** — 14 тестов `crates/ingestion/tests/journal_e8` через `scripts/ci/journal_e8.py` в обязательном `journal-schema` после E7. E1…E7 остаются на конечных миграциях и policy и не пропускаются. Policy `2-01-S8-dev-compose-v1`. `red_controls()` остаётся 92, `sampler_queries` 36, `cleanup_queries` 18. Кэш сборки E8 — том этого worktree `metrilark-journal-s8-cargo-<отличитель корня>` (`journal_e5.cache_volume("s8")`, [2-39](../backlog/stage-2.md#2-39-свой-cargo-кэш-сборок-e5-и-e8)). Том E5 того же корня не удаляется.

## Решения 2-31

Принято консилиумом (архитектор, security и QA, ведущий) 2026-11-24 и 2026-11-25; решение владельца не потребовалось. Где члены разошлись, решил ведущий по правилу двух агентов, особые мнения записаны.

**Ключи класса 10601.** EXECUTE на все 21 advisory-функцию `pg_catalog` у PUBLIC отозван. Сессионные ключи берут только функции SECURITY DEFINER с проверкой `session_user`: `journal.lifecycle_leader_try()`, `journal.cleanup_leader_try()` и `journal.cleanup_leader_release()` для `journal_maint`, `journal.sampler_leader_try()` для `budget_sampler`, `journal.processing_leader_try()` для `worker_reader`. Прямые права остаются у `journal_owner` (две функции, которыми пользуются обёртки) и у `ingest_writer` (`pg_advisory_xact_lock(bigint)` для `journal.lock_keys`). Особое мнение security: сделать `lock_keys` SECURITY DEFINER, чтобы прямых advisory-прав не было ни у одной роли с входом.

**Definer-функции и политики строк.** Ключевые таблицы и `journal.event` принадлежат `journal_maint`, роли с входом. Политика строк, которую она включит на своей таблице, исполнялась бы от `journal_owner` в сессии вызывающего definer-функцию: через `journal.key_stats` так берётся чужой ключ и читаются таблицы, закрытые для `journal_maint` (воспроизведено на PostgreSQL 18.6). Поэтому каждая SECURITY DEFINER-функция схемы `journal` выполняется с `row_security = off`: такой запрос падает с 42501 до исполнения политики. Правило закреплено точным аудитом для всех функций, нынешних и будущих. Особое мнение security: дополнительно отдать обёртки ключей отдельной роли без входа и без других прав. Пересмотр — если `journal_owner` начнёт писать в таблицы `journal_maint` или в его функциях появится dynamic SQL.

**Дополнение 2-40 (роли с прямым чтением и control plane).** `ALTER ROLE budget_sampler SET row_security = off` и то же для `ingest_writer`: при прямом чтении таблиц `journal_maint` политика строк чужого владельца не исполняется от их имени; CHECK/DEFAULT/триггеры на запись сохраняются. Сессии sampler и writer при подключении читают `current_setting('row_security')` и отказывают громко, если значение не `off`. Точный аудит и красные контроли закрепляют настройку. В базе control plane EXECUTE на все 21 advisory-функцию `pg_catalog` отозван у PUBLIC; ключ ротатора соли `2020511` берут только `public.salt_leader_try()` / `salt_leader_release()` (SECURITY DEFINER, `cp_owner`, проверка `session_user = salt_rotator`). Узкие прямые гранты остаются у `cp_owner` (обёртки и SD-тела) и у `cp_api` (mail lease, quota-notice, auth xact locks) — по тому же образцу, что `ingest_writer` и `pg_advisory_xact_lock(bigint)` в журнале.

**Консилиум 2-40 (2026-12-06; архитектор, security, QA).**

(a) **`LOCK TABLE journal.budget_snapshot IN ACCESS EXCLUSIVE MODE` у `budget_sampler` не выдаётся.** Голоса: архитектор и QA — не нужно; security — особое мнение (закрепить отказом 42501). Принято большинством: отдельный грант не вводить. Тест «LOCK AE → 42501» не делать: в PostgreSQL ACCESS EXCLUSIVE разрешён любым из UPDATE/DELETE/TRUNCATE/MAINTAIN, а у `budget_sampler` на `budget_snapshot` уже есть UPDATE — отказ был бы ложным; эта остаточная способность принята. Закрепление: офлайн-контроль, что в продуктовом SQL `budget_sampler` (`crates/ingestion/src/budget_sampler/**`, реестр запросов и `.sqlx`) нет `LOCK TABLE`; ACL-allowlist `budget_sampler` на `budget_snapshot` — точный перечень без TRUNCATE, DELETE и MAINTAIN (уже в exact table ACL / S6).

(b) **Отдельную NOLOGIN-роль-владельца обёрток ключей не вводить; `journal_owner` остаётся.** Голоса: единогласно (архитектор, security, QA). Особое мнение security из 2-31 отклонено до срабатывания триггеров пересмотра ADR 2-31 (`journal_owner` начнёт писать в таблицы `journal_maint` или появится dynamic SQL); триггеры без изменений. Закрепление: явный ACL-аудит — у `journal_owner` нет INSERT/UPDATE/DELETE/TRUNCATE на объектах `journal_maint` (красный контроль при выдаче).

**Листы вперёд.** Создание листов вперёд не зависит от состояния раундов и выполняется после ошибки раунда; остаётся только уступка ближайшей созревающей паре. Иначе долгий простой standby оставил бы вставки без партиции. Особое мнение security: блокировать forward раундами, которым ещё предстоит DROP.

**Раунды, которым осталось подтверждение standby.** Такой раунд ведётся в конце прохода, после созревших пар и листов вперёд, и не задерживает dispatch новой пары. Обход этих раундов прекращают только причины, общие для всех: replay не дошёл до fence или standby недоступен, подтверждение уступило созревающей паре, подтверждение не допущено. Ошибка одной операции обход не останавливает. Подтверждение допускается, если до ближайшей пары не меньше `forward_yield` и расчётной длительности подтверждения; перед SQL-свидетелем и перед actor оно уступает, если уже не успевает. Таймера с отменой нет: прерванный actor может оставить обрезанную квитанцию, а она закрывает приём.

**Охраны прохода.** Ближайший due считается от часов, по которым построена очередь прохода. Пара, созревшая позже этих часов, в очередь не попала, поэтому она останавливает forward и подтверждения до следующего прохода, который возьмёт её в работу.

**Проход с ошибкой.** Без лидерства и при неактивном журнале проход прекращается сразу. Иначе выполняются все части: очередь раундов, forward, подтверждения standby и расчёт запаса листов. Вызывающему возвращается одна ошибка — отказ в лидерстве или неактивный журнал, если он случился, иначе первая по порядку; остальные остаются видимыми событиями. Срок лидерства — непрерывное владение ключом одной сессией: сессия, которая берёт ключ заново (после отказа или после переподключения), на следующем проходе заново читает незавершённые раунды, потому что между сроками мог работать другой лидер.

**Аудит readback.** `journal.readback_capture` принимает отсоединённую `journal_part.event_detaching`, которую оставляет очистка §9, на тех же условиях, что два staged-имени keytables.

**Дополнение 4-07 S19 (Q2 для фазы standby).** Standby в строю, но его фаза не ответила: `actor_timeout`, `actor_spawn`, `actor_unavailable`, `sql_witness_unavailable` на standby, а также `standby_on_peer` (слот standby на другом узле, фазу ведёт worker этого узла). Такой раунд остаётся `Unfinished` и повторяется следующим проходом. Инцидента и записи `fail` нет, приём открыт, событие — `journal_lifecycle_admission_left_open`. Неверный ответ — `receipt_conflict`, `actor_identity`, `actor_config`, `no_space`, проваленный native или SQL-свидетель — остаётся инцидентом и закрывает приём, как раньше. Почему: молчание standby — это то же, что неподтверждённый standby (Q2: приём открыт, пересборка standby — 4-08); неверный ответ — признак подмены или повреждения, его нельзя переждать. Роль фазы переводится в слот по текущему `active_slot` журнала при каждом вызове (`journal_lifecycle::NodeAwareActor`), поэтому после promote actor переключается без рестарта. Пути PGDATA и сервисы — константы promote actor S14 (сверка в `crates/ops`).

## Решения 2-30

Принято консилиумом (архитектор, security/reliability/QA, ведущий) 2026-11-24 единогласно; решение владельца не потребовалось. Регистрация заданий журнала в бинарниках: sampler бюджетов в `ingest`, обслуживание (lifecycle и очистка) в `worker`.

**Отказ sampler.** До привязки портов процесс `ingest` отказывает с кодом 78, если у `journal_sampler_db` чужой логин, нет пароля, `volume_bytes` или `instance_id`. Отказ сессии sampler в работе процесс не завершает: приём отвечает дальше, а sampler перезапускается через возраст устаревания снимка (30 с). Каждый выход — событие `budget_sampler_exit` и счётчик `journal_task_events_total`, остановка — `budget_sampler_stopping`, в том числе в паузе. Иначе расхождение настройки роли после рестарта PostgreSQL роняло бы все экземпляры разом, и клиент получал бы 502 вместо 503 с `Retry-After`. Цикл перезапуска живёт в `journal_runtime::sampler` и возвращает управление только при остановке.

**Режим `worker`.** `forward_only` допускается только в development и test, а также временно в `staging-local` (локальный стенд 4-14: его сервисы — процессы хоста, а actor работает под UID владельца PGDATA внутри контейнера слота; `worker` пишет при старте WARN `journal_maint_forward_only_temporary`); в staging и production `worker` отказывает (`journal_maint_forward_only_refused`). `enabled` требует `journal_maint.local_slots` (`slot_a`, `slot_b`, `both` — слоты, чей PGDATA несёт хост; без него `journal_maint_local_slots_missing`), отсутствие режима — `journal_maint_rounds_missing`. Отказывает весь процесс с кодом 78 до привязки портов: с живыми соседними заданиями он выглядел бы здоровым, пока не кончатся листы.

**Роли раунда (4-07 S19b, вариант B).** Каждый проход `worker` читает `journal_meta.active_slot` и решает, какие роли у его хоста. Хост активного слота — роль primary: лидерство (advisory-ключ), dispatch, DROP, readback primary, `complete` и все инциденты дедлайнов. Хост слота standby — роль standby: для каждого раунда, которому осталось только подтверждение standby, он сам выполняет ту же фазу standby локальным actor и пишет её через `journal.readback_append` под тем же `journal_maint`, без ключа лидера (функция сама запирает манифест, отказывает активному слоту и replay ниже fence). Фазу слота с другого хоста лидер не запускает: `standby_on_peer` — это Q2, раунд ждёт, admission открыт. Новых секретов, ролей и грантов нет. В staging и production на каждом узле работает `worker-a` или `worker-b` (профиль слота) под UID владельца его PGDATA (2101/2102) с `local_slots` этого слота. Принятый риск: среду с меткой development или test можно держать на `forward_only` — ключи не удаляются, затем 503 по бюджету ключей; сигнал `journal_lifecycle_rounds_disabled` это показывает.

**Совместимость N-1.** В проверке `compat` `worker` версии N-1 получает для журнальных секций порт 1, если они есть в его `config/default.toml`, а из проверки строк `*_failed` исключаются ровно две строки `journal_runtime_step_failed` без SQLSTATE; фильтр — чистая функция с самопроверкой. Совместимость журнала N-1 × N — 2-06.

## Решения 2-32 и gate 2-06

Записано оркестратором 2026-12-02 по итогам [2-32](../backlog/stage-2.md#2-32-остаток-2-02-на-собранном-стеке) (консилиум 2-32, Р1–Р4) и по решениям владельца перед gate 2-06.

**Тайм-ауты приёма** (дополняют §10, строку «Чтение тела», и консилиум 0-33; тот же порядок — в [ADR-0010 п. 7](0010-http-headers-cors.md#7-обязательные-проверки)). Порядок снизу вверх:

- Rust: тело 8 с; `request_timeout` 35–38 с (по умолчанию 36);
- Caddy `ingest.`: `read_body` 10 с; `response_header_timeout` 40 с; `write` 55 с (2:1, особое мнение security — 45 с);
- Caddy `/api` и Next: 25 с.

Неравенства проверяются статически. Зависшее тело даёт 408 от Rust; механизм — `enable_full_duplex` в Caddy, а не запасной путь 504 → 408. Ранний ответ при недочитанном теле требует дочитывания в Rust, иначе Caddy получает RST и отвечает 502. Поэтому отказанное тело дочитывается в фоне: не больше 512 КиБ, 2 с и 256 задач на экземпляр, вне `max_in_flight`.

**A-запись и 503** (§11, «Разрыв сети между узлами»). SDK не умеют переходить на другой IP по 503. На 503 они повторяют запрос к тому же имени по ADR-0002 §11. На другую A-запись они попадают только при ошибке соединения: серверный SDK — TCP connect дольше 1 с, браузер — своими средствами. Поэтому в разрыве сети часть клиентов получает 503 от ingestion №2 в пределах бюджета повторов; это принятое поведение, а не переход на первый IP.

## Проверка

**Завершённый 2-00** принят `cbbd938`, source `6a15dad`: 55 valid / 49 PASS /
6 CONTRADICTED / 0 INVALID, 35 pure tests, gate `ADR_REVIEW_REQUIRED`.
[Полный отчёт](../reviews/spike-journal.md) и [RESULTS](../../spikes/journal/RESULTS.md)
остаются immutable. Это отдельные реальные phases, не монолитный `run.py full`;
published raw subsamples не позволяют восстановить полный p95. Локальный Docker
(~5 CPU/10 GiB) не доказывает независимость узлов; причинность фоновой нагрузки неизвестна.

| Источник / тип | Принятый вывод | Следующая проверка |
| --- | --- | --- |
| SyncRep `postgres_fact` | statement timeout не прерывает; cancel даёт COMMIT+01000; terminate EOF; transaction timeout ждёт (§7) | 2-01/2-02: дедлайны, noCancel, physical discard, позднего ACK нет |
| SQLx `driver_fact` | query/COMMIT реально начались; drop/timeout discard меняет PID; CancelRequest=0 с positive control | 2-01: реальные pool/LOGIN paths |
| Plans/DDL/stats `postgres_fact` | force_custom обязателен; DETACH phase2 без xid + FINALIZE; stats=0 не наследуется и не очищает старое | 2-01: parent/все leaf до данных, 48 writers, DDL/reaper/grants |
| Guard/LSN/watermark/cache `prototype_policy` | конкретные prototype PASS; NULL barrier fail closed; degraded bypass явный | 2-01/2-02: реальные процессы, guard 10 с, reaper >20 с каждые 1 с |
| PROMOTE_SEQUENCE `postgres_fact` | конкретный вектор PASS, универсальный B+10⁹ не доказан | 2-09: исполняемая модель §4а (обязательства 2-08); затем 2-01 и 4-07/4-08 |
| PROMOTE_REPLAY `prototype_policy` | offline suffix policy, не downstream restore/dedup | 3-02/3-03 реализация; 3-07→3-08 настоящая интеграция |

**Capacity gate остаётся закрыт.** По O-7 (владелец 2026-11-14) цель этапа 2 — **500 EPS** вместо прежней предварительной **1000 EPS**; lookup p95 ≤20 мс, successful ACK и all scheduled→result p95 ≤200 мс, ресурсы сохраняются; новый допуск — принятый 2-16 + PASS 2-17 и 2-07 ([решение 2-14](../backlog/stage-2.md#решение-консилиума-2-14)).
Следующие числа — исторические результаты при прежней цели, не доказательство 500 EPS. Strict hourly lookup p95 batch 1/10/100 =
135.806/98.024/54.467 мс, ACK =2123.459/107.478/64.120 мс; batch1
25,687 success /34,313 reject. Strict 4h lookup =6.030/212.211/32.564 мс,
ACK =16.617/339.972/43.186 мс; по 60,000/60,000/300,000 success, unresolved=0.
Только 4h batch1 PASS не принимает topology; оба полных B — FAIL. Ранние unlimited
отрицательные числа также сохранены в отчёте, не объясняются внешними контейнерами.

**До 2-07 — оба независимых receiving результата и 1-10** (условия открытия 2-01 целиком — в [карточке 2-01](../backlog/stage-2.md#2-01-журнал-приёма)):
[2-09 MODEL](../backlog/stage-2.md#2-09-allocator-eligibility-restore-model) PASS и
[2-16](../backlog/stage-2.md#2-16-пересмотр-adr-0001-после-stop-c) принят и [2-17 capacity](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) PASS, плюс прежний 1-10. Принятый 2-07 дополнительно предшествует 2-01.
[2-08](../reviews/spike-journal-followup.md) закрыт с отрицательным итогом (ADR требует пересмотра):
4h counterexample и hourly witness `97h24m+9m=97h33m>97h30m` immutable — negative controls
отклонённого candidate/расписания **до 0-38**, а не нормативный lifecycle §5.
0-38 R2 допускал candidate B: обе исходные UTC hourly keytables + typed deduplicated
UNNEST JOIN при доказанной equivalence и healthy physical границе §5 до freeze/timing;
решением 2-12 candidate B закрыт как STOP до timed load (ниже).
**Перенос после STOP 3-bis:** [2-10](../backlog/stage-2.md#2-10-bounded-hourly-capacity) закрыт с capacity NOT_TESTED и двусторонним переносом обязательств, а не FULL PASS. Продуктовый last-READ/drain, simultaneous leaves, queue/old-round, retries/FINALIZE/restart без нового lease, committed heap/index DROP и reachable standby readbacks, retired-kid cut — 2-01; полный physical lifecycle/непрерывность часов на реальном железе — 5-03; SLO и lifecycle-алерты/privacy-путь — 4-08. Healthy bound по 2-16 W+93min<W+2h ещё не проверен runtime. Physical clock proof не блокирует 2-17. Все подбюджеты §5 и frozen protocol сохраняются, кроме явно перечисленного в 2-16. Модель и diagnostics не заменяют нагрузку, продукт CLOSED.

**Решение 2-12, вариант (ii), единогласно (архитектор, security, ведущий).**
Candidate B (UNNEST JOIN по hourly) закрыт как **STOP до timed load** по раннему сигналу
этапа 1: одиночный EXPLAIN B100 — event **432 мс**, business **635 мс**, против исходного
ANY **6,1/4,2 мс**, при цели lookup p95 **≤20 мс**. Это не p95 и не timed baseline.
[Отчёт](../reviews/spike-journal-capacity.md), preparation freeze v1/v2 и все числа —
неизменный evidence. Freeze был **`PREPARED_BLOCKED`**, timed load не было; этап 1 по
прежнему требованию strict ENOENT остаётся **FAIL**, новое правило §5 не превращает его
задним числом в PASS. **2-01 и 2-07 остаются CLOSED.**

Правило «один candidate / без ex-post tuning» относится к замороженному timed experiment.
Пересмотр через ADR и консилиум, как по пути 0-37→0-38, не является автоматическим
следующим вариантом. Нарушением были бы правка SQL под старым freeze ID, выбор по timed
результатам, два кандидата на нагрузке, повтор negative baseline или сокрытие числа
кандидатов. Старые freeze v1/v2 для нового SQL не используются.

**Решение 2-13: candidate C, единогласно (архитектор, security/QA, ведущий).** Выбран групповой bind-only ANY с точными
границами timestamptz (§5), `jit = off`, `force_custom_plan` и TimeZone UTC (§7)
вместо закрытого B. [Диагностика и решение](../reviews/spike-journal-capacity.md#решение-2-13)
не являются нагрузочным baseline или подтверждением capacity. Даже UNNEST-nojit
отклонён: business B100 общий p95 **23,3 мс >20 мс** уже в диагностическом запуске при CI=0, без изоляции остальной нагрузки; B1 lookup CPU proxy
event+business — **≈102%** от 5 CPU. Generic plan не подходит из-за locks на
отсечённых partitions; гибрид для разных B не выбран.

**Риски этапа 2.** Исторический CPU-прокси для C при B1 и 1000 queries/s: сумма planning+execution lookup
даёт **≈27% event +53% business ≈79% от 5 CPU** (округлены исходные 26,67+52,55%).
Это арифметика одиночных EXPLAIN ANALYZE, **не замер нагрузки**: INSERT, WAL,
SyncRep и конкуренция 48 writers ещё не учтены. Business B100 p95 **18,6 мс** в диагностическом запуске
при CI=0, без изоляции остальной нагрузки, оставляет тонкий запас. **Особое мнение архитектора и security/QA:** вероятный
провал C — B1 CPU; число групп `name` линейно увеличивает число lookup-операторов,
freeze фиксирует число групп на пакет. Этот риск под нагрузкой не измерен;
генератор 2-10 использует одно имя. Поздняя [конечная диагностика C](../reviews/spike-journal-capacity.md#конечная-диагностика-c) по всем шести наблюдениям дала другой исторический B1 proxy при 1000 queries/s: 1,7725 + 3,0560 = 4,8285 ядра, **≈96,6% от 5 CPU**. Выборки различаются; обе оценки сохраняются как история. Любое «вдвое меньше при 500» — только арифметика, не доказательство CPU/capacity; риск не снят. **Текущая цель O-7 — 500 EPS** (владелец 2026-11-14; раньше предварительная 1000), диапазон выше 500 до admission-потолка 600 EPS не проверен.

**Обязательства equivalence/плана C перед 2-17** (перенесены из 2-10; прежние наблюдения не заменяют сверку нового freeze):

1. Equivalence на **настоящей partitioned таблице**, не только CTE: W−1µs/W/W+1µs,
   upper−1µs/upper; сравнение с эталоном `enable_partition_pruning = off`. Проверить
   `received_at` на точной hourly boundary (**97/169 leaves**) и со смещением
   **123457µs** (**98/170 leaves**).
2. Обязательный X/kidB против сохранённого X/kidA и другой живой Y≠X без stored-kid
   predicate; isolation по environment/source_class/name, включая
   `(env,refund,X)` против `(env,purchase,X)` → miss; повторы внутри пакета,
   hit/miss mix B100 и пустой business array.
3. Точное сравнение `text COLLATE "C"` / bytea; TimeZone≠UTC через DST даёт тот же
   результат и длительности W.
4. Named prepared statement **≥6 executions**: plan-time pruning, `Subplans Removed = 0`,
   `Settings.jit = off`, блока JIT нет. Для сохранённого диагностического вектора
   со смещением 123457µs — **71 leaf отсечена при planning**, locks **≈198/342**
   (98/170 leaf + столько же indexes +2 parent objects); это не числа для точной
   hourly boundary. Проверить суммарные locks в пределах
   `max_locks_per_transaction = 1024` и fast-path slots PostgreSQL 18.
5. Новый freeze фиксирует SQL, bind-типы/границы, число групп на пакет и `SHOW jit` /
   `SHOW plan_cache_mode` / `SHOW TimeZone` каждой writer session; mismatch —
   **INVALID**. Physical readback/lifecycle obligations §5 сохраняются в 2-01/5-03, clock proof не является условием нагрузки 2-17.

**История freeze 2-14/3-bis** сохранена в [отчёте](../reviews/spike-journal-capacity.md#согласование-o-7-по-решению-2-14). Защищённые хеши physical 3-bis не меняются, STOP не переводится в PASS. Новый харнесс и freeze нагрузки — [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps), область 2-15 включена в него.

**Проверка 2-17:** offered 500 EPS, B1/B10/B100=500/50/5 req/s, measured60/60/300с, 30 000/30 000/150 000 событий; admission 600 EPS без поднятия. Полный frozen protocol карточки обязателен: seed 13 824 000/4 838 400, 48 overlapping writers, прежние ресурсы, 3300с +≤15 drains≤30с, borderline все3×300с PASS, queue>500 и прежние latency/error/instability gates. Критерии PASS/FAIL/INVALID фиксируются до запуска. Сбой стенда/измерения — INVALID и ровно один повтор; FAIL — только непройденный порог, без повтора ради PASS. Full per-request evidence/независимый пересчёт без subsampling. Physical clock proof — 5-03, не условие 2-17. При FAIL ёмкости асинхронная реплика с явным RPO возможна только отдельным решением владельца/консилиума. Capacity NOT_TESTED, 2-01/2-07 CLOSED; экономия и достаточность O-1 не доказаны.

**Позже:** сценарии плана «Сбой после сохранения до ответа», «Журнал недоступен или заполнен», «Перегрузка», «ClickHouse недоступен», «Обновление и откат под нагрузкой» (тикеты 2-06, 5-02, 5-03); учение promote с fencing и разрывом сети (5-03).

## Когда пересматривать

- Устойчивый поток выше ≈ 1000 EPS или нужно несколько независимых потребителей потока — брокер с собственной репликацией. Это триггер пересмотра архитектуры, не нагрузочная цель и не доказанная ёмкость: выше 500 EPS не проверено (сама цель 500 EPS пока NOT_TESTED).
- Появляется третий узел-свидетель, желательно в другой локации — автоматический failover (pg_auto_failover или Patroni с etcd из трёх узлов).
- Время в деградированном режиме больше 6 ч в месяц или больше трёх окон в месяц — пересмотреть второй узел (dedicated вместо shared, автоматическая разблокировка LUKS) или включить строгий режим. Порог учитывает, что второй узел разблокируется только вручную: одна ночная перезагрузка — уже часы деградации.
- Владелец требует «ACK = две копии без исключений» — `journal.allow_degraded = false`.
- p95 COMMIT выше 50 мс из-за fsync на втором узле — `remote_write`, остаточный риск записать в модель отказов.
- Любой тест из «Проверки» опровергает ожидание.

## Поправка 6 (2026-12-23, один узел)

Решение владельца от 2026-12-23 ([контракт этапа 6](../plans/stage-6/single-host.md), п. 3): до второго узла журнал живёт на одном сервере. Текст выше не меняется.

- **Отступление от §2.** Синхронный standby журнала (слот B, `journal-pg-b`) работает на том же хосте, что и primary (слот A): отдельный слот, отдельный uid (2102), отдельный каталог `/srv/journal/slot_b`, но тот же диск и та же локальная ФС `/srv/journal`. Коммит-путь не меняется ни одной настройкой: `synchronous_commit = on`, `synchronous_standby_names` ведёт guard, барьер после COMMIT ждёт flush реплики; standby-readback перед `complete` остаётся обязательным.
- **Почему.** `forward_only` в production запрещён, а раунды жизненного цикла требуют readback со standby: один слот в постоянной деградации не годится. Второго узла сегодня нет.
- **Цена.** Две копии на одном диске защищают от сбоя процесса, а не от потери диска или сервера: потеря диска теряет хвост журнала, ещё не перенесённый в ClickHouse. Promote на другой узел невозможен; восстановление — вручную по runbook. Алерта о деградации нет: окна видны только в `journal.durability_log`.

**Что возвращает исходный дизайн:** второй узел с журнальным слотом B по `deploy/secondary.yml` и профиль `production` (standby по WireGuard на другом сервере).

## Поправка 7 (2026-12-28, `lane` по среде)

Уточняет §9. Текст выше не меняется.

- **Что меняется.** `lane` 1 — production, `lane` 2 — staging; `bill_class` на `lane` не влияет. Размеры пулов и доли прежние.
- **Почему.** Приём сверяет бюджеты до разбора тела и знает только среду. Production-событие класса `diagnostic` допускалось по основному пулу, а учитывалось в побочном. С отчётами о времени на странице ([ADR-0011](0011-time-on-page.md)) это перестало быть мелочью: production мог бы заполнить пул staging.
- **Выкат и откат.** Схема не меняется. Пока sampler и worker разных версий, байты production-событий класса `diagnostic` прибавляются и вычитаются в разных `lane`. Расхождение ограничено объёмом этих событий за время выката и исчезает при пересчёте на старте лидера sampler (§9, «Старт»).
