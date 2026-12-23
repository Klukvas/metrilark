# 2-09: аудит модели journal — после 2-11

**Результат: INCOMPLETE.**
Каталог INCOMPLETE сохраняется; условие входа MODEL PASS выполнено по [критерию 2-18](#disposition-остатка-для-входа-2-18-2026-11-16).
После 2-11 конечная исполнимая MODEL проходит 140 тестов, включая здоровый сценарий CP 40 ч / journal 30 ч до шага 16. Это не проверка работающего продукта.
В текущем каталоге 133 обязательства (131 из замороженной 2-08 + 2 уточнения после 2-11):
96 PASS, 37 INCOMPLETE, 0 ADR_REVIEW_REQUIRED, 0 FAIL. Исходный итог 2-09 был 93/36/2/0.
Полный контракт не выполнен: проверки SQL, ОС, физических отказов, ресурсов и производительности не заменены допущениями модели.
2-01 остаётся CLOSED; решения O-1…O-14, SLO, ресурсы и протокол allocator/H/CP/restore не менялись.

Дата: 2026-11-13. Нормативный источник — **полная карточка 2-08 из `af7c555`**, прочитанная командой
`git show af7c555:docs/backlog/stage-2.md`. Текущая [карточка 2-09](../backlog/stage-2.md) задаёт только соответствие задач.
Проверены связанные контракты: [ADR-0001](../adr/0001-durable-ingestion-log.md),
[ADR-0006](../adr/0006-clickhouse-dedup-aggregates.md), [ADR-0008](../adr/0008-retention-backup-restore.md)
и [metering](../contracts/metering.md).

## После 2-11

По двум пунктам ADR принят один результат: coherent rollback — исключённый известный риск
физической непрерывности (решение B); BOTH-4h — отклонённый candidate, обе keytables только
UTC hourly (решение A). Протокол allocator, бюджеты, W/SLO/retention и owner-решения не менялись.
Новые роли, witness или сервисы не вводились. История после 2-11: physical lifecycle/capacity оставался NOT_TESTED в 2-10; текущие получатели и сроки — в disposition 2-18 ниже.

- `AUTH-DETECTABLE-ROLLBACK-CLOSED` PASS: прежние stale/clone/missing/unknown-lineage тесты,
  T124 и регрессия T127. Откат host record в eligible при handoff consuming **и published**
  даёт `wrong recovery volume/local consuming authority lost`. Обратный случай — handoff/meta
  до consume при host consuming — даёт `stale original primary is permanently ineligible`.
  T127 заменяет **только** target meta на сохранённую `pending` meta из `mirror_readback`,
  оставляя host `active` и handoff `published`. До исправления resume → publish retry →
  final seed → admit давали `admission=True`; лишь connect закрывался как
  `no current proven active volume/meta/local record`.
  Регрессия перед guard дала четыре `Closed not raised` на прямых resume/publish/final_seed/admit.
  Теперь общий `_handoff` требует active target meta для `published`/`admitted`;
  каждый вход отвергает rollback до admission точно как
  `published handoff requires active target meta`. Здоровые входы и exact retries проходят; publish/final_seed/admit также отвергают
  pending meta при уже `admitted` handoff.
  После независимого ревью и adjudication первоначальное толкование отсутствия literal
  phase-compare требования отклонено. Baseline ADR-0001 (`5876c82e`) §4а, строка 185:
  «Pending не разрешает admission»; строки 443–445 требуют перевод pending→active и readback
  до admission; строки 125–127 относят фазовый PGDATA/meta/CLI rollback к CLOSED, а 460–461
  требуют продолжать сохранённую фазу operation. В совокупности это существующий invariant:
  отсутствие описания механизма compare не разрешает admission с pending meta.
  Исправлена модель этого invariant; новый протокол/witness/роль не введены.
  T127 входит в `AUTH-DETECTABLE-ROLLBACK-CLOSED`. PASS ограничен перечисленными конечными
  detectable cases и не доказывает физическую непрерывность либо coherent rollback.
- `AUTH-COHERENT-WHOLE-NODE-ROLLBACK` INCOMPLETE: T018 и новый T125 показывают
  недетектируемый повтор seq, в том числе `(txid,seq)` той же activation при неизменной host
  CLI-записи. Это исключённое physical-continuity assumption ADR-0001 §4а/§11, а не CLOSED
  и больше не ADR_REVIEW_REQUIRED. Enforcement: 4-09 IaC snapshots/autobackups OFF + запрет
  LVM snapshots journal LV; 4-08 rollback/image restore теряет authority→CLOSED/wipe/fresh
  basebackup и privacy incident, paging на standby ahead/replication break и CH/CP ledger
  cursor того же dataset/activation впереди журнала (частичная детекция); 5-03 только detectable
  drills, включая image→unknown lineage→CLOSED/wipe; O-1/O-9 owner подтверждает snapshots OFF.
- `PERF-BOTH4H-RETENTION` PASS означает, что T041 подтверждает **отклонение** BOTH-4h;
  event4h/business1h также запрещён. Старые 2-08/2-09 counterexample и
  `97h33m>97h30m` остаются negative controls candidate/расписания до 0-38.
- `PERF-HOURLY-RETENTION-BOUND` PASS: T126 — целые µs, W=96h/168h, первая/последняя
  строки `[t,t+1h)`, due позже last+W; healthy completion W+89min<W+90min.
  T128 проверяет общий bound checker на двух рассчитанных из компонентов расписаниях:
  `60+1+1+26+1+1=90min` проходит, то же расписание с round на 1µs дольше — нет,
  для обоих W. Это контроли checker, не разрешение round=26min: healthy round остаётся ≤25min.
  4h нарушает deadline на 150min−1µs.
  Запас 1min: каждый новый шаг round требует пересчитать весь bound. Уничтожение kid через
  7d+4h не удаляет plaintext event_id/original_event_id, missed DROP остаётся incident.

В финальном раунде 2-11 заново выполнены обязательные команды; результаты ниже обновлены
по текущему запуску. Исправлены три замечания: rollback PASS привязан к точным векторам
и восстановлен обязательный phase invariant до admission, остаточная формулировка local-record rollback в ADR ограничена
обнаруженным несогласованным случаем, tautological boundary заменён компонентными
расписаниями с общим checker. В ADR и data-model все вхождения rollback/откат сверены.
В read-only operations README §«Журнал и приём» явно сказано «не защита от whole-node rollback»;
`stale disk/snapshot не разрешают resume` — правило доверенного lifecycle, не автоматическая
детекция coherent rollback. Противоречащего обещания CLOSED для coherent rollback там нет.

| Команда финального раунда | Фактический итог |
| --- | --- |
| `cd spikes/journal-model && python3 -m unittest discover -s tests` | Ran 140 tests in 0.255s; OK; exit 0 |
| `python3 run.py --suite scenarios` (из той же папки) | INCOMPLETE; MODEL tests PASS; tests140, errors0, failures0, skipped0; PASS96/INCOMPLETE37/ADR_REVIEW_REQUIRED0/FAIL0; elapsed_seconds0.312792; exit 0 |
| `git diff --check` | пустой вывод; exit 0 |

Исторические проверки первого раунда 2-11, exit 0; кроме двух обязательных команд и diff-check
они в финальном раунде повторно не запускались:

| Команда | Фактический итог |
| --- | --- |
| `cd spikes/journal-model && python3 -m unittest discover -s tests` | Ran 138 tests in 0.237s; OK |
| `python3 run.py --suite scenarios` (из той же папки) | INCOMPLETE; MODEL tests PASS; tests138, errors0, failures0, skipped0; PASS96/INCOMPLETE37/ADR_REVIEW_REQUIRED0/FAIL0; elapsed_seconds0.306091 |
| `python3 run.py --suite explore` | PASS finite; 194 states / 387 transitions / depth5; elapsed_seconds0.012504 |
| `python3 run.py --suite resource-envelope` | INCOMPLETE; CLOSED_FILE_CAP; elapsed_seconds0.31152; full724275461>cap268435456 bytes; small4096rows/186202bytes/largest46bytes/RSS29310976bytes |
| `python3 -I docs/contracts/fixtures/verify.py` (корень) | OK: 25 vectors, 37 ids, 23 golden, 435 privacy, 44 dto, 22 csv, 36 auth, 9 tenancy; WITHOUT schema checks; self-test91 broken rejected,75 skipped without schemas; jsonschema/pyyaml not installed |
| `git diff --check` | пустой вывод |

Схемы fixtures **не проверены** из-за отсутствующих jsonschema/pyyaml; зависимости не устанавливались.
В первом раунде были проверены 386 относительных ссылок в четырёх Markdown и scope stage-2.
В финальном раунде проверены 338 относительных ссылок на файлы в трёх изменённых Markdown: missing=0; оба изменённых heading fragments сверены.
Stage-2 в этом раунде не изменялся. Из прежних 36 INCOMPLETE ни одно не объявлено
выполненным; 37-е — граница coherent rollback. Нарушение phase invariant исправлено,
не перенесено в новое INCOMPLETE.
2-01 остаётся CLOSED.
Карточки 2-11, этапов 4/5 и owner-gated не изменялись: их старые безусловные rollback/CLOSED
формулировки требуют применения уточнения ADR-0001; это передача, не выполнение соседних задач.

## Disposition остатка для входа (2-18, 2026-11-16)

Решение консилиума 2-18: два независимых рецензента, исполнитель и голос ведущего исполнителя, **3:0**. Приняты критерий [консилиума по 2-09](stage-2-entry-gate.md#решение-консилиума-по-2-09), граница full seed, обоснованный перенос bottom/stale, сроки всех 35 передач и замена метаусловия. Это запись решений по прежним свидетельствам: в 2-18 модель, SQL, нагрузка и физические тесты не запускались.

**MODEL PASS для входа**: все модельные тесты зелёные, 0 FAIL, 0 ADR_REVIEW_REQUIRED,
и у каждого остатка принятая disposition — получатель и срок проверки либо принятый риск.
По опубликованному итоговому запуску после 2-11 — 140 зелёных тестов, каталог 96/37/0/0;
после принятия решений ниже условие входа MODEL PASS выполнено. Каталог остаётся INCOMPLETE,
MODEL PASS не runtime PASS. 2-01 и 2-07 этим решением не открываются.

Срок в таблице — принятый консилиумом момент приёмки результата, а не обещание,
выведенное из номера тикета. Сверены карточки этапов 2–5: «Требования», «Готово, когда»,
передачи и зависимости выходных gate 2-06/3-08/4-10. «Подтверждено карточкой» означает,
что работа записана у получателя по смыслу; это не свидетельство выполнения runtime.
Недостающая строка оставлена координатору: решение и срок приняты здесь, двусторонняя запись ещё нужна.

Взяты **ровно все 37 строк INCOMPLETE** из неизменённой полной матрицы ниже.
Для 12 PERF-строк бывший 2-10 заменён текущим получателем по его «Итогу»: нагрузка/equivalence —
2-17, фаза 2 в этапе 5 вместе с 5-02; физические часы/lifecycle — 5-03, алерты — 4-08,
продуктовый lifecycle/readback — 2-01, пересмотр контракта — принятый 2-16.
Последние четыре области не возвращаются внутрь нагрузочного 2-17.
Исторические 1000 EPS/queue>1000 в матрице не переписаны; текущие 500 EPS/queue>500 — по 2-14 и 2-17.

| ID | Тип disposition | Получатель(и) | Срок проверки / приёмки | Где обязательство записано у получателя |
| --- | --- | --- | --- | --- |
| `EXP-LOGGED-ATOMIC-ACL` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [3-02](../backlog/stage-3.md#3-02-worker) | выход 2-01, проверка этапа 2 — выход 2-06; первый consumer — 3-08 | [2-01](../backlog/stage-2.md#2-01-журнал-приёма) — R2 highwater: LOGGED H, ready helper/deny ACL, crash/readback; [3-02](../backlog/stage-3.md#3-02-worker) — R2 producer, atomic cursor/H/counters и actual LOGIN |
| `EXP-CP-COMMIT-MIRROR-CRASH` | передача | [3-02](../backlog/stage-3.md#3-02-worker), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) | 3-08; интеграция восстановления — до выхода 4-10 | [3-02](../backlog/stage-3.md#3-02-worker), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — R7 source: H COMMIT до CP, CPcommitmirrorcrash, retry и accounting без certificate |
| `EXP-RESOURCE-RUNTIME` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [3-02](../backlog/stage-3.md#3-02-worker), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) | выход 2-01/2-06; 3-08; до выхода 4-10 | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [3-02](../backlog/stage-3.md#3-02-worker), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — R7 source: полный ALL-hours prefix/suffix, O(1), прежние 8 GiB/RAM/WAL/bounded stream |
| `SIGNED-ALL-WIRE-SQL-MAPPINGS` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) | выход 2-01/2-06; 3-08; до выхода 4-10 | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — R7 fixes: signed INT64 во всех mappings, checked-wide и negative correction. В карточке получателя 2-01 нет — нужна строка (вне области 2-18): явная трассировка знаковых INT64 SQL/body/reader mappings в части 2-01; counts исходного hourly source остаются неотрицательными |
| `GAP-LOGIN-NO-BYPASS` | передача | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) | выход 2-06; actual restore — до выхода 4-10 | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — R7 fixes: callable 7 args, нет старого overload/DEFAULT/PUBLIC/cp_restore bypass, actual LOGIN positive/negative |
| `ORD-CP-OWNER-READER-ACL` | передача | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) | выход 2-06; 3-08; до выхода 4-10 | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — R6: protected LOGGED certificate, SD normal writer/reader, credentials на worker host, закрытые grants |
| `ORD-LATE-INVALIDATION` | передача | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [3-03](../backlog/stage-3.md#3-03-usage-ledger) | выход 2-06; producer ledger — 3-08 | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [3-03](../backlog/stage-3.md#3-03-usage-ledger) — R6 ordinary source, protected violation/late invalidation, unknown/archive/bootstrap negatives |
| `HOURLY-SQL-PROVIDER-ALERT` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) | выход 2-01/2-06; 3-08; до выхода 4-10 | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) — R5 hourly: ready SQL projection, provider и независимый CP reader, Unavailable alert/cooldown, actual restore adapter/reuse |
| `SEED-LOWER-HOUR-NOT-GUESSED` | передача | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) | выход 2-06; до выхода 4-10 | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — R5 seed boundary: lower UTC hour из того же RR source, не из CPcursor/seq/watermark |
| `SEED-ACTUAL-POOLS-IPC-ACL` | передача | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) | выход 2-06; до выхода 4-10; 5-03 до завершения этапа 5 | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) — R5 seed boundary: existing pools, отдельный UID, kernel peer PID/UID, typed operation, file namespace/fsync и SQL SELECT |
| `SEED-BOTTOM-AND-STALE-CUT` | передача | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore); DDL — [2-01](../backlog/stage-2.md#2-01-журнал-приёма); приёмка — [2-06](../backlog/stage-2.md#2-06-gate-этапа-2) | DDL — выход 2-01; SQL/producer — выход 2-06; sink/restore — до выхода 4-10 | [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты) — R4 final seed: atomic marker/crash/retry; [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — R4 seed receiving: bottom и no stale/MAX regression уже есть. Полного набора пяти сценариев и DDL fixtures в карточках получателей нет — нужна строка (вне области 2-18): 2-01 (2-19), 2-03 (2-20), 2-06, 4-07; подробности ниже |
| `SEED-LEADERLOCK-OWNER-SQL` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) | выход 2-01/2-06; до выхода 4-10; 5-03 до завершения этапа 5 | [2-01](../backlog/stage-2.md#2-01-журнал-приёма) — R5 seed DDL/typed fixtures; [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) — R4 seed: budget_sampler seed-only/leaderlock, quota_seed и failover без quota DML |
| `CP-ROWBINARY-DDL-5SECONDS` | передача | [3-01](../backlog/stage-3.md#3-01-схема-clickhouse-и-миграции), [3-02](../backlog/stage-3.md#3-02-worker), [3-07](../backlog/stage-3.md#3-07-эталонный-end-to-end-и-replay) | 3-08 | [3-01](../backlog/stage-3.md#3-01-схема-clickhouse-и-миграции), [3-02](../backlog/stage-3.md#3-02-worker), [3-07](../backlog/stage-3.md#3-07-эталонный-end-to-end-и-replay) — R4 checkpoint-only: lossless RowBinary, nonnullable MergeTree ORDER BY, raw schema неизменна, INSERT ≤5 с до CAS |
| `BOTTOM-ALL-CONSUMERS` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [3-02](../backlog/stage-3.md#3-02-worker), [3-03](../backlog/stage-3.md#3-03-usage-ledger), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore); сквозное evidence — [3-07](../backlog/stage-3.md#3-07-эталонный-end-to-end-и-replay) | выход 2-01/2-06; 3-08; restore — до выхода 4-10 | [3-02](../backlog/stage-3.md#3-02-worker), [3-03](../backlog/stage-3.md#3-03-usage-ledger) — R3 first101/empty cycle; [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — R3/R4 bottom; [3-07](../backlog/stage-3.md#3-07-эталонный-end-to-end-и-replay) — R3 E2E all consumers. В карточке получателя 2-01 нет — нужна строка (вне области 2-18): isolated DDL fixtures для initial bottom→first101; работу sampler/final seed проверяет producer 2-03, см. перенос bottom/stale ниже |
| `BASE-ROLES-FIRST-CONSUMERS` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [3-02](../backlog/stage-3.md#3-02-worker), [3-03](../backlog/stage-3.md#3-03-usage-ledger) | выход 2-01/2-06; 3-08 | [2-01](../backlog/stage-2.md#2-01-журнал-приёма) — FULL base: initial NOLOGIN/zero, isolated fixture; [3-02](../backlog/stage-3.md#3-02-worker), [3-03](../backlog/stage-3.md#3-03-usage-ledger) — R3 FULL actual LOGIN/base allowlist и каждый forbidden path |
| `ARITH-PRODUCTION-SEQUENCE-DDL` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) | выход 2-01/2-06; до выхода 4-10 | [2-01](../backlog/stage-2.md#2-01-журнал-приёма) — Review fix/allocator: MIN/MAX/START/RESTART, CACHE1/NO CYCLE, crash/readback; [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — receiving 0-37: phase/retry/exhaustion и реальные ACL |
| `AUTH-COHERENT-WHOLE-NODE-ROLLBACK` | передача | [4-09](../backlog/stage-4.md#4-09-infrastructure-as-code-для-staging-и-production), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление); подтверждение владельца O-1/O-9 | 4-09 и 4-08 — до выхода 4-10; 5-03 до завершения этапа 5; O-1/O-9 до production | [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) — Fresh rejoin: запрет доверия образу, частичная детекция standby/CH/ledger ahead; [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) — Receiving 0-37: только detectable drills. [4-09](../backlog/stage-4.md#4-09-infrastructure-as-code-для-staging-и-production) запрещает provider snapshots, но полного enforcement в карточке получателя нет — нужна строка (вне области 2-18): snapshots/autobackups OFF и запрет LVM snapshots journal LV с O-1/O-9. Передаётся enforcement уже принятого риска 2-11, автоматический CLOSED не доказан |
| `AUTH-NO-PG-LINEAGE-RESTORE` | передача | [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) | до выхода 4-10 | [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — матрица restore: ALL lineage lost не разрешает e1/highwater через ledger_gap; [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) — Fresh rejoin/unknown authority CLOSED, без max CP/CH |
| `REGISTER-SD-FORUPDATE-LOGIN` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) | выход 2-01/2-06; actual core/reuse — до выхода 4-10 | [2-01](../backlog/stage-2.md#2-01-журнал-приёма) — готовые allocator bodies/owners/signatures; [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) — register expected assignment CAS, rowlock, post-COMMIT marker, actual LOGIN/EXECUTE |
| `PHYSICAL-FENCE-DURABILITY` | передача | [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) | до выхода 4-10 — owned fixture/fake; 5-03 до завершения этапа 5 — физические учения | [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — physical promotion/shared core, identities/PGDATA/systemID/timeline, consuming/fence/drain/fsync; [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) — provider adapter; [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) — ≥3 promote/rejoin и независимые узлы, без production proof от Docker; O-1…O-14 сохраняются |
| `CURSOR-REAL-RESTORE-INTEGRATION` | передача | [3-07](../backlog/stage-3.md#3-07-эталонный-end-to-end-и-replay), [3-08](../backlog/stage-3.md#3-08-gate-этапа-3), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) | 3-08; actual restore/reuse — до выхода 4-10 | [3-07](../backlog/stage-3.md#3-07-эталонный-end-to-end-и-replay) — receiving 0-37, accepted identity/CH10мин overlap/independent normalization/usage; [3-08](../backlog/stage-3.md#3-08-gate-этапа-3) принимает replay; [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) — checkpoint restore/shared core |
| `CAS-WAL-REPLAY-IMPLICATION` | передача | [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [3-02](../backlog/stage-3.md#3-02-worker), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) | выход 2-01/2-06; 3-08; до выхода 4-10; 5-03 до завершения этапа 5 | [2-01](../backlog/stage-2.md#2-01-журнал-приёма) — atomic H/cursor и cleanup только после H; [3-02](../backlog/stage-3.md#3-02-worker), [4-07](../backlog/stage-4.md#4-07-retention-backup-restore) — Final review seam: WAL CAS после parent COMMIT, purge после H; [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) — R3/R2 physical drills |
| `PROOF-FULL-SEED-SUPPORT` | принятый риск | [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), [5-02](../backlog/stage-5.md#5-02-нагрузка-и-память), [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) | 4-07/reuse 4-08 — до выхода 4-10; 5-02 + 2-17 — этап 5; 5-03 — до завершения этапа 5 | Принят риск доступности без правки ADR (3:0); условия и недостающие строки получателей перечислены ниже. Поддержка полного proof не доказана |
| `PROOF-REAL-STREAM-FSYNC` | передача | [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) | до выхода 4-10; 5-03 до завершения этапа 5 | [4-07](../backlog/stage-4.md#4-07-retention-backup-restore), [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks), [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) — R5 boundary/Final review seam/shared core: bounded stream/ancestry copy, отдельный store, file+dir fsync/rename, caps/no-space CLOSED; физический RSS не доказан моделью |
| `PERF-ONE-EQUIVALENT-TOPOLOGY` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — один C/один experiment, bind/stats0/retention/W/locks/two kids; выбор C уже принят 2-13, пересмотр часов — 2-16 |
| `PERF-THIRTY-MINUTE-DIAGNOSTICS` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — ≤30 мин original/C plans+equivalence, W±1µs, boundaries/env isolation/new/existing/two kids, без второго кандидата |
| `PERF-FROZEN-ARTIFACTS-CLASSIFIER` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — frozen SQL/source/release/config/resources/full-seed hashes/run IDs/classifier до замеров, без ex-post tuning/negative-baseline rerun |
| `PERF-FULL-SEED-DISTRIBUTION` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — 13 824 000 event +4 838 400 business, 50 org/400 env, 10% duplicates/distribution/two kids, seed не сокращается |
| `PERF-STATS-PLANS-WRITERS` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — stats0 parent/leaves до данных, force_custom_plan, named statement/JIT/pruning/locks, 48 overlapping writers |
| `PERF-DEADLINES-NOCANCEL` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02); продукт — [2-01](../backlog/stage-2.md#2-01-журнал-приёма), [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты) | этап 5, 2-17 вместе с 5-02; продукт — выход 2-06 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — BEGIN≤2 с/ACK≤25 с/transaction8/lock2/noCancel/statement0 LOCAL5→0/physical discard; primary received_at по 2-16; [2-01](../backlog/stage-2.md#2-01-журнал-приёма) — транзакция/noCancel/discard, [2-03](../backlog/stage-2.md#2-03-admission-control-и-квоты) — ADR-0004 admission |
| `PERF-3300S-ALL-PROFILES` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — 3300 с, warmup 3×60 с, measured60/60/300 с, max9×300 с repeats; B1/B10/B100; цель теперь 500 EPS по 2-14, потолок600 |
| `PERF-THRESHOLDS-ERRORS` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — lookup≤20 мс, successful ACK и все scheduled→result≤200 мс, ноль errors/partial/unresolved/drop, queue/instability gates |
| `PERF-BORDERLINE-REPEATS` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — stable borderline16–20/160–200 требует всех3×300 с, явный FAIL не повторять ради PASS |
| `PERF-INSTABILITY-NEGATIVE-BASELINE` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — last-third>first×1.25 и >5 мс; queue>500 по 2-14; FAIL не стирается чистыми repeats, negative baseline не перезапускается |
| `PERF-FULL-VECTORS-TELEMETRY` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02) | этап 5, 2-17 вместе с 5-02 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — полные per-request vectors/errors/stages/counters, UTC+monotonic/EPS+drain, CPU/IO/WAL/checkpoint/background, exact recomputation без subsampling |
| `PERF-PHYSICAL-ISOLATION` | передача | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) (фаза 2 вместе с 5-02); [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) | этап 5, 2-17 вместе с 5-02; 5-03 до завершения этапа 5 | [2-17](../backlog/stage-2.md#2-17-нагрузочный-прогон-c-на-500-eps) — INVALID/retry требует causality; Docker не production isolation; независимость физических узлов проверяет 5-03; [5-03](../backlog/stage-5.md#5-03-отказы-и-восстановление) — Receiving 0-37, независимые узлы/сетевые отказы |
| `GATE-2-01-REMAINS-CLOSED` | заменено условием допуска | [2-07](../backlog/stage-2.md#2-07-входной-gate-этапа-2), [2-09](../backlog/stage-2.md#2-09-allocator-eligibility-restore-model); остальные получатели — строки выше | входной gate 2-07; сроки runtime — по строкам выше | [2-07](../backlog/stage-2.md#2-07-входной-gate-этапа-2), [2-09](../backlog/stage-2.md#2-09-allocator-eligibility-restore-model) — MODEL PASS по 2-18; полное условие открытия — [2-01](../backlog/stage-2.md#2-01-журнал-приёма); точная замена метаусловия ниже |

**Счётчики по 37 ID:** 35 передач, из них **31 подтверждена карточками полностью**, **4 требуют строки у получателя вне области 2-18**:
`SIGNED-ALL-WIRE-SQL-MAPPINGS` → 2-01;
`SEED-BOTTOM-AND-STALE-CUT` → 2-01 (2-19), 2-03 (2-20), 2-06, 4-07;
`BOTTOM-ALL-CONSUMERS` → 2-01 (2-19);
`AUTH-COHERENT-WHOLE-NODE-ROLLBACK` → 4-09.
**1 принятый риск** — `PROOF-FULL-SEED-SUPPORT`; **1 заменено условием допуска** — `GATE-2-01-REMAINS-CLOSED`.
Итого 31+4+1+1=37. В строке coherent rollback считается передача enforcement уже принятого риска 2-11,
а не новое принятие риска; двойного счёта нет. Отдельные записи проверок принятого full-seed риска
у получателей 4-07/4-08/5-02/5-03 приведены ниже и в эти четыре передачи не входят.

### Принятый риск full seed и граница безопасного отказа

`PROOF-FULL-SEED-SUPPORT` остаётся INCOMPLETE. Риск доступности принят без правки
[ADR-0001](../adr/0001-durable-ingestion-log.md): полный proof body/operation ≤256 MiB,
retained store ≤1 GiB, buffer ≤8 MiB; cap → CLOSED, sampled/truncated proofs запрещены.
`PROOF-SYMBOLIC-FULL-SEED-REJECTION` уже PASS: полный event proof 724 275 461 Б превышает 268 435 456 Б.

Ограничены handoff/restore с полным post-promotion suffix S>H и копирование ancestor bodies
на fresh standby до ELIGIBLE: если proof больше cap, операция закрывается (CLOSED).
Данные и доказательства не удаляются ради продолжения; восстановление по неполному proof запрещено.
Это не обещание отсутствия потерь от исходного сбоя. Число retained dedup keys само по себе не равно suffix S>H.

Средняя строка полного proof ≈ **52,39 Б** (724 275 461 / 13 824 000),
cap 268 435 456 Б даёт ориентир **≈5,12 млн строк suffix**. Решение принимается по байтам,
это не лимит строк: header и длина decimal-полей меняются. Оценка по 46 Б малого образца непригодна.
Store cap, накопленные ancestor bodies и свободное место могут закрыть операцию раньше;
автоматического GC bodies нет, прежние disk/RAM limits и аварийные 2 GiB free сохраняются.
Обычный приём 2-01…2-05 не требует proof на событие: риск не запрещает продукт этапа 2.
DDL этапа 2 обязан сохранить caps и CLOSED.

Принятые проверки и сроки:

- **4-07, переиспользование 4-08, до выхода 4-10:** физический capture/copy/readback ниже и выше cap;
  выше → CLOSED до reserve/publish/admission, без частичного proof. Проверить bounded RSS,
  fsync, свободное место, full ancestry copy и сохранность исходных данных/bodies.
- **5-02 вместе с отложенной фазой 2-17, этап 5:** физический полный seed и ресурсы;
  отдельно подтвердить ожидаемый отказ полного proof, не объявлять поддержку full seed.
- **5-03, до завершения этапа 5:** restore/failover при большом suffix и накопленных ancestor bodies,
  сохранность bodies и закрытый admission при отказе.

В 4-07/4-08 и 5-03 уже есть общие bounded stream/fsync/ancestry/cap/no-space и drills,
но **нужна строка у получателя (вне области 2-18): 4-07, 4-08, 5-02, 5-03** — именно эти
граничные full-proof проверки и принятые сроки. В 5-02 нет проверки ожидаемого отказа полного proof.
В разрешённую карточку 2-17 строка full seed/5-02 добавлена.

**Триггер пересмотра ADR:** обязательный сценарий восстановления/RTO требует suffix сверх cap,
либо физическая проверка показывает, что обязательный сценарий не укладывается в прежние пределы.
Координатор выносит это на консилиум по [правилу 5](../process/workflow.md#стадийный-gate);
без sampling/truncation или молчаливого повышения caps. Нынешнее решение границу ADR не меняет.

### Обоснованный перенос bottom/stale

`SEED-BOTTOM-AND-STALE-CUT` остаётся INCOMPLETE: ожидаемое поведение уже задано
[контрактом metering](../contracts/metering.md), разделами seed после описания one-shot sink.
Не хватает проверки, а не нормативного выбора. Код модели не меняется.

**2-03, настоящие SQL/producer, приёмка на выходе 2-06:**

1. CP bottom + пустой suffix → paired NULL с проверенным origin; quota/cursor/verified marker атомарно.
2. CP bottom + непустой suffix (первое событие 101) → нет нижнего tuple predicate и time pruning;
   событие учтено ровно один раз, cut = последняя включённая строка.
3. Известный CP cursor 100, retained MAX 80, suffix пуст → cut остаётся 100;
   staged cut 80 или bottom отвергается без изменений.
4. CP cursor 100, suffix содержит 110 → cut 110; иной cut / stale final receipt / partial NULL /
   чужой origin/operation → CLOSED без частичной записи.
5. Crash до COMMIT сохраняет старое состояние; после COMMIT exact retry → `already_verified`,
   даже после продвижения sampler, без повторного seed fetch/DML.

**4-07, приёмка до выхода 4-10:** те же случаи через настоящий sink/receipts и restore-порядок:
hold old source → шаги 9/10 → final seed → readback → admission 11.
Несогласованность оставляет admission CLOSED, failover без quota DML.

**2-01, до его выхода:** неправильный NOT NULL/CHECK или потеря provenance сделают эти ветви невыполнимыми.
Нужны isolated DDL fixtures: paired NULL разрешены для доказанного bottom, partial NULL запрещён;
отличимы «seed ещё нет» и verified bottom; сохранены operation/phase/target/cut/hash/receipt.
В 2-01 уже есть seed DDL/constraints/isolated typed-state fixtures, в 2-03 — atomic marker/crash/retry,
в 4-07 — явные bottom и no stale/MAX regression. Полного набора выше и его приёмки в 2-06 нет.
**Нужна строка у получателя: 2-01 (2-19), 2-03 (2-20), 2-06, 4-07** — вне области 2-18;
координатор раздаёт запись и проверяет её перед соответствующими выходами.

### Замена исторического метаусловия

Историческое `GATE-2-01-REMAINS-CLOSED` заменено актуальным условием допуска:
MODEL PASS по критерию 2-18 (зелёные модельные тесты, 0 FAIL, 0 ADR_REVIEW_REQUIRED,
принятая disposition каждого остатка); полный frozen runtime-контракт сохраняется как
обязательства получателей с установленными сроками, без переименования INCOMPLETE в runtime PASS.
Условие PASS 2-17 до входа заменено [решением владельца 2026-11-16](stage-0-fix-handoff.md#решение-владельца-проверки-3-00-и-2-17-фаза-2-отложены-до-этапа-5-2026-11-16)
о переносе фазы 2 в этап 5 вместе с 5-02; capacity остаётся NOT_TESTED,
история STOP/FAIL/freeze сохраняется. Исключённый physical-continuity риск 2-11 остаётся
принятым с enforcement 4-09/4-08/5-03/O-1/O-9 и не считается доказанным автоматическим CLOSED.
Остальные условия открытия 2-01 (1-10, 2-07 и прочие из его «Зависит от») сохраняются.

### Передача координатору без расширения области

Синхронизировать четыре перечисленные передачи и full-proof проверки у получателей;
в частности, 2-19 принимает строки 2-01 (трассировка signed mappings, DDL bottom и first101),
2-20 — пять SQL/producer bottom/stale сценариев в 2-03. Отдельно назначить строки 2-06,
4-07/4-08, 4-09, 5-02 и 5-03. Решение и сроки приняты, соседние карточки не изменены.
Поле допуска 2-01, карточки 2-07/2-09/2-17, README и нарезка согласованы с переносом нагрузки.
M-10 принят отдельно в карточке 2-07: текущий CI ingestion до 2-06 не свидетельство;
владелец исправления 2-02, приёмка 2-06. Отчёт gate не переписан: узкую повторную проверку
по 2-18/2-19/2-20 выполняет координатор, поэтому 2-07 остаётся blocked; статус 2-18 меняет координатор.
Поиск также нашёл старые формулировки допуска через PASS 2-17 в «Итоге» 2-10,
решении 2-14 и «Готово, когда» 2-16: эти карточки вне области 2-18, их должен согласовать
координатор с решением владельца либо явно пометить как историю. Frozen карточка 2-08
и историческая матрица сохраняются как источники прошлого, а не текущие условия входа.

## История 2-09: ревью найдено / закрыто

Второй и финальный раунд исправлений 2-09 закрывает три major-замечания. Протокол allocator/H/CP/restore,
ресурсные пределы и физические допущения не изменялись; обязательства остаются конечными MODEL claims.

1. **Scope VerifiedSeed.** Воспроизведён `One(A)` seed с quota только A и независимая сверка `All`
   с ненулевыми A+B: прежний код возвращал PASS. Теперь scope сохранённого source и финального CP snapshot
   обязан совпасть со scope `WindowConsistency`; отказ — точно `seed window scope mismatch`.
   Та же корректная seed image проходит локальную сверку One(A), а её расширение до All закрывается.
   Регрессия включена в `WINDOW-VERIFIED-SEED` и `SCOPE-ALL-ONE-BINDING`.
2. **Позиционное покрытие CP.** При source/request cut `(102, 2)`, CP cursor `(101, 1)` и равных counts
   штатный `cp_actuals` строил корректный hash, но verify15 возвращал PASS. Теперь verify15 требует точного
   cursor/cut; причина — `verification CP cursor/cut mismatch`. Будущий cursor и неизвестный cursor `None`
   также закрываются. Final seed отдельно требует точного cursor своего финального snapshot с причиной
   `final seed CP cursor/cut mismatch`; равные значения остаются положительным контролем.
   Это не общая проверка `validate_actuals`: pre9 gap по-прежнему допускает старый CP cursor относительно
   recovery cut, что подтверждает прежний тест `test_gap_snapshot_cursor_and_h0_are_distinct_bounds`.
3. **Отрицательная activation/pending проверка.** Старый тест хешировал четыре поля без cursor и завершался
   `CP header/body/hash mismatch`, не достигая NotApplicable. Точное утверждение причины воспроизвело дефект
   теста. CP теперь создаётся штатным конструктором; изменённая activation отвергается точно как
   `NotApplicable requires independently observed unchanged activation`. Отдельный pending-тест проверяет
   эту же причину при NotApplicable и `seed window/image/marker mismatch` при pending VerifiedSeed;
   валидные неизменная activation и verified image проходят.

До исправлений команда ниже дала `Ran 4 tests in 0.003s`, `FAILED (failures=8)`:
один неверный refusal reason и семь `Closed not raised` (включая cursor subtests).
Первое имя — имя прежнего теста на момент RED; затем он разделён на activation и pending cases.

```sh
PYTHONPATH=.:tests python3 -m unittest \
  test_accounting.HourlyAndSeedTests.test_window_changed_activation_and_pending_seed_reject \
  test_accounting.HourlyAndSeedTests.test_verified_seed_scope_cannot_expand_one_a_to_all \
  test_accounting.HourlyAndSeedTests.test_hourly_cp_cursor_requires_exact_coverage_despite_matching_counts \
  test_accounting.HourlyAndSeedTests.test_final_seed_cp_cursor_requires_exact_snapshot_cut
```

Точечный повтор `PYTHONPATH=.:tests python3 -m unittest test_accounting.HourlyAndSeedTests test_obligation_vectors`
дал `Ran 19 tests in 0.039s`, `OK`. Фактические итоги всех четырёх обязательных команд приведены ниже.
Новые отрицательные проверки утверждают точный текст отказа, поэтому ошибка hash не засчитывается
как проверка scope, покрытия или activation. Runner не менялся; его selectors требуют новые свидетельства.

## Исправление положительного сценария

До изменения команда `PYTHONPATH=.:tests python3 -m unittest test_integration.IntegrationTests.test_first_healthy_live_cp40_j30_normal_producer_to16`
стабильно завершалась ошибкой `Closed('gap proof certificate/op/origin/scope/cut mismatch')` в `accounting.restore_gap`.
Причина оказалась в тестовых данных: курсор CP был `(101, 1)`, но вместо него в снимок CP записывалась
граница журнала `(140, 40)`. Кроме того, тест пытался корректировать все 40 часов, хотя разрыв ограничен
первым сохранённым часом h₀ включительно.

Первое исправление положительного сценария: передать настоящий курсор CP через существующий `snapshot_cursor`
и ограничить корректировки десятью пропущенными часами плюс h₀ с overlap=1. Последующие сохранённые часы
обрабатываются обычным чтением журнала. [Тест](../../spikes/journal-model/tests/test_integration.py) теперь
получает корректировку 10, 30 сохранённых строк и 40 почасовых значений. Неизменная activation без нового
засева допускает `NotApplicable`, и проверка доходит до шага 16. Проверки `accounting.restore_gap` не ослаблялись;
протокол модели и ADR не изменялись.

Сверка шага 15 теперь строит сторону CP из настоящих `ledger.actual_rows`, возвращённых корректировками
шага 9, с сохранением каждого измерения, включая project. Она не создаёт ожидаемые корректировки по списку
пропущенных часов. Два отрицательных теста удаляют эти строки либо подменяют project в результате шага 9;
оба не допускают шаг 16 и завершаются отказом verify15. Старый почасовой источник остаётся независимым.
Сохранённые строки для обычного повторного чтения по-прежнему являются входными свидетельствами модели;
настоящий runtime ledger worker здесь не исполняется.

Отдельно после успешной корректировки и её точного повтора строится новый согласованный proof со scope
`One(A)` вместо `All`. Его source, CP body и hashes заново получены штатными конструкторами; такой proof
успешен как первый вызов. При попытке изменить scope уже завершённой операции/key он отвергается
как `conflicting gap retry`. Изменения guards `restore_gap` не потребовалось.

В другом интеграционном тесте сохранение старого источника перенесено перед consuming/promotion.
Новый тест наблюдает порядок `hold → promote → publish`; сохранённая исходная позиция совпадает
с позицией настоящего результата rebase. [Дополнительные проверки](../../spikes/journal-model/tests/test_obligation_vectors.py)
покрывают разные границы CP и журнала, ограничение h₀, открытое значение CP=1, перестановку A/B,
наследование сертификата и повтор операции, `VerifiedSeed` с независимой почасовой сверкой,
переход `restored_missing → empty → known` и точный контрпример срока хранения. Исходные 109 тестов сохранены.

[Runner](../../spikes/journal-model/run.py) выдаёт JSON с полной таблицей
`id → source → requirement → tests → status → reason`. Все 22 прежних ID сохранены
в [каталоге](../../spikes/journal-model/obligations.py); отдельные новые ID обозначают разные границы доказательства.
Для PASS должны пройти **все** тесты каждого обязательного селектора. Ошибка или падение дают FAIL,
пропуск или отсутствие теста — INCOMPLETE. Ошибка импорта и падение внутри subtest также учитываются.
Запланированные имена тестов сохраняются до запуска: ошибки и пропуски setup/teardown класса или модуля
попадают в затронутые обязательства, даже если тело теста не запускалось. Ошибка одного класса не меняет
статус соседнего класса; ошибка модуля не меняет статус другого модуля. Незавершённое evidence не получает
пояснение о якобы прошедших проверках. Повторный вызов здорового сценария при регрессии записывает ошибку
в JSON, а не прерывает отчёт traceback.
Эти правила проверяет отдельный [набор тестов отчётности](../../spikes/journal-model/tests/test_obligation_reporting.py).

## Исторические команды и измерения 2-09

Команды запускаются из `spikes/journal-model`. Выходные файлы и сервисы не создавались;
Docker и `scripts/ci.sh` не запускались. Замеры последовательные: Wall включает запуск Python и вывод JSON,
Internal измеряется `perf_counter` внутри runner. Exit 0 означает завершение проверки, а не заменяет её статус:
INCOMPLETE и ADR_REVIEW_REQUIRED сохраняют значение.

| Команда | Фактический итог | Internal, с | Wall, с |
| --- | --- | ---: | ---: |
| `python3 -m unittest discover -s tests` | Ran 135 tests in 0.235s; OK; exit 0 | — | 0.345299 |
| `python3 run.py --suite scenarios` | INCOMPLETE; MODEL tests PASS; 93/36/2/0; exit 0 | 0.281734 | 0.349032 |
| `python3 run.py --suite explore` | PASS finite; 194 states / 387 transitions / depth5; exit 0 | 0.012458 | 0.067147 |
| `python3 run.py --suite resource-envelope` | INCOMPLETE; CLOSED_FILE_CAP; exit 0 | 0.292243 | 0.346996 |

`explore` исчерпал только собственную конечную область: поступление двух строк, полное/усечённое чтение,
нехватка ресурсов, варианты сведений о часах и один пустой цикл. Ограничения по умолчанию одновременно
являются жёсткими пределами: глубина 12, 20 000 состояний и 100 000 переходов.
Фактически получены 194 состояния, 387 переходов и глубина 5 без усечения. Это не полный перебор
allocator/restore и не универсальное доказательство.

`resource-envelope` символьно вычисляет размер полного доказательства по 13 824 000 событиям:
724 275 461 байт при cap файла 268 435 456, хранилища 1 073 741 824 и одного блока 8 388 608 байт.
Неприкосновенный запас свободного места — 2 147 483 648 байт. 4 838 400 business rows не входят в доказательство
событий, но остаются обязательными для нагрузочного seed в 2-10. Полный файл превышает cap, поэтому
проверка отказа проходит, а поддержка полного seed остаётся INCOMPLETE. Физически полный seed не создавался.
Образец из 4096 строк занимает 186 202 байт; самая большая строка — 46 байт.
Измеренный пик RSS процесса на образце: 28 409 856 байт на macOS.
Этот результат не доказывает бюджет памяти полного seed: capture/readback накапливают списки и tuples.
Ограничение одного блока не ограничивает общий RSS и не доказывает потоковую запись, RAM/WAL или прежние 8 GiB.

## Отдельные допущения

- A1. Переданные перечни строк RR действительно полны и относятся к одному физическому снимку; в них входят все partitions и часы accepted_at. Получение настоящего снимка PostgreSQL здесь не исполняется.
- A2. Переданные horizon, родительский COMMIT, LOGGED H и порядок очистки WAL соответствуют действительности. Настоящее воспроизведение WAL не проверялось.
- A3. Физическая непрерывность registered slots исключает coherent whole-node и same-activation writer PGDATA rollback; диагностика не доказывает их CLOSED (после 2-11, ADR-0001 §4а). Сведения об actor, fence, PGDATA/system ID/timeline/incarnation и UID/PID подлинны. Данные Python не подтверждают аппаратное отключение старого writer, учётные данные процесса от ядра ОС или владельца файлов.
- A4. Для каждого поддержанного fork имеется полное доказательство отсутствия потерь/exposure. Неизвестный переход, потеря строки вместе с marker, разрыв хранения или отсутствующее/испорченное тело закрывают путь. Исправный дочерний узел не снимает сохранённое отрицательное состояние.
- A5. Наблюдения BEGIN/transaction/clock и исходные почасовые данные независимы и корректны. Настоящие deadlines, часы продукта, ACL, grants и размещение credentials не измеряются.
- A6. Долговечность fsync/rename/directories и независимость хранилища от PGDATA/backup/CP PITR остаются физическими допущениями. MODEL PASS не подтверждает производительность, независимость узлов или RTO.

## Отрицательные исходы и противоречия

Проверены устаревшие и клонированные кандидаты, повтор assignment, отсутствие lineage/H, проверка происхождения
до numeric min, незавершённый xid 100 при survivor 110, неполные перечни строк, устаревший каталог до promote,
недостаточный следующий xid, запрет очистки позиции 110 при H=90 даже после снятия паузы/старения истории/breakglass,
отсутствующее или испорченное тело предка, ограничения размера и места, неполное копирование,
потеря строки с marker через три fork, сравнение с OLD floor, неверные scope/operation/cut/retry,
знаковое переполнение и ошибочные часы при одинаковой общей сумме.
Каждый PASS относится к перечисленным ниже тестам и допущениям A1–A6.
`NEGATIVE-ALGORITHM-CONTROLS` содержит восемь вручную рассчитанных примеров;
мутация исходного кода модели для проверки чувствительности тестов не выполнялась.

После 2-11 прежние два ADR_REVIEW_REQUIRED имеют явную disposition выше: coherent rollback
INCOMPLETE как исключённый риск; отрицательный BOTH-4h counterexample PASS как правило отклонения.
Перечисленные detectable rollback cases, включая phase divergence до admission, и hourly arithmetic выделены в отдельные PASS. Runtime/physical claims не добавлены.

## Полная матрица обязательств: замороженная 2-08 + уточнения после 2-11

`P0`: все перечисленные проверки конечной модели выполнены и PASS при A1–A6;
проверки работающего продукта и физических свойств имеют отдельные ID.
`Tnnn` ниже раскрываются в точное имя unittest и существующий файл. Знак `—` для INCOMPLETE означает,
что проверка не выполнена. Пометка «После 2-11» у затронутых строк обозначает новое
нормативное толкование; диагностический тест сам по себе не доказывает физическое свойство. JSON дополнительно содержит точный текст requirement и исход каждого теста.

| Код источника | Точный раздел карточки `af7c555`, §2-08 |
| --- | --- |
| `R7-SOURCE` | R7 source-only PARENT ADJUDICATION |
| `R7-FIXES` | R7 independent fixes1/3/4 |
| `R6` | R6 four fixes |
| `R5-HOURLY` | R5 hourly verification |
| `R5-BOUNDARY` | R5 seed boundary/overlap |
| `R4-SEED` | R4 seed receiving |
| `R4-CP` | R4 checkpoint-only projection |
| `R3` | Модель до performance / R3 MODEL vectors |
| `R2` | Модель до performance / R2 required vectors |
| `REVIEW` | Модель до performance / Review vectors |
| `ARITH` | Модель до performance / Checked wide arithmetic |
| `CASES` | Модель до performance / Раздельные cases |
| `AUTHORITY` | Модель до performance / Два slots/один writer |
| `REGISTER` | Модель до performance / Registration seam |
| `CRASH` | Модель до performance / Crash/retry на каждой фазе |
| `CURSOR` | Модель до performance / Cursor cases до нового ingestion |
| `CAS` | Модель до performance / CAS/cleanup/model seam |
| `PROOF` | Модель до performance / Proof body full exact S |
| `PREFLIGHT` | Bounded design/council preflight до freeze/timing |
| `ADMIT` | Bounded design / Disposition координатора 0-37 |
| `DIAG` | Bounded design / Для единственного допущенного candidate |
| `FREEZE` | Bounded design / До замеров freeze |
| `LOAD` | Bounded design / Workload cap 3300с |
| `INSTABILITY` | Bounded design / Baseline instability |
| `BOUNDARY` | Bounded design / Локальный Docker не доказывает |
| `GATE` | Тип; Зависит от; Пишет; Готово, когда |

| ID | Обязательство | Источник | Исполненные тесты | Статус | Причина/граница |
| --- | --- | --- | --- | --- | --- |
| `ALLOC-ARITH-CACHE` | Диапазоны allocator, кэш, отменённые выделения и исчерпание | `ARITH` | T012, T014, T017, T022 | PASS | P0 |
| `ALLOC-ELIGIBILITY-3FORK` | Допустимый свежий кандидат и три последовательных promote | `CASES` | T013, T023, T024, T025 | PASS | P0 |
| `ALLOC-CRASH-CAS-READBACK` | Падения, повторы CAS и чтение результата по всем фазам | `CRASH` | T015, T016, T019, T021 | PASS | P0 |
| `R2-H-ORIGIN-FRONTIER` | Монотонный H, его происхождение и граница новых xid | `R2` | T080, T081, T093, T099, T100, T101 | PASS | P0 |
| `R2-POST-CATALOG-SUFFIX` | Полный suffix по стабильному каталогу после promote | `R2` | T079, T102, T103, T106 | PASS | P0 |
| `R2-PIECEWISE-INDEPENDENT` | Независимая кусочная нормализация перед минимумом worker | `CAS` | T078, T089, T094, T095, T097 | PASS | P0 |
| `R2-MEMBERSHIP-ANCESTRY` | Принадлежность строк и доказательство каждого перехода ancestry | `REVIEW` | T098, T104, T107, T108, T109, T110, T115 | PASS | P0 |
| `R3-CLEANUP-H-NOT-RESTOREFLOOR` | Очистка ограничена H, а не restore_floor | `R3` | T082, T083, T084, T085, T086, T087 | PASS | P0 |
| `R3-BOTTOM-FIRST101` | Доказанный bottom отличается от неизвестности; первое событие 101 | `R3` | T112, T113 | PASS | P0 |
| `R4-CHECKPOINT-TAGS-NULLS-ORDER` | Теги checkpoint, парные NULL и порядок перед CAS в модели | `R4-CP` | T026, T027, T028, T029 | PASS | P0 |
| `R4-OLD-HOURLY-FINAL-SEED` | Сохранённый почасовой источник, overlap и атомарный final seed | `R4-SEED` | T005, T006, T008, T120 | PASS | P0 |
| `R5-COVERED-UNAVAILABLE-HOURLY` | Почасовое покрытие либо явная недоступность | `R5-HOURLY` | T006, T007, T009, T121, T123 | PASS | P0 |
| `R5-DIMENSIONED-OVERLAP-INCREMENTS` | Точные почасовые приращения и overlap с измерениями | `R5-BOUNDARY` | T039, T049 | PASS | P0 |
| `R6-ORDINARY-CERTIFICATE` | Обычный сертификат нормального producer; архив не даёт полномочий | `R6` | T010, T011 | PASS | P0 |
| `R6-PRE9-ACTUALS-SCOPE-RETRY` | Фактические CP значения до шага 9, scope и точный повтор | `R6` | T001, T002, T004, T043 | PASS | P0 |
| `R7-SIGNED-WIDE-SEVEN-ARGS` | Знаковая широкая арифметика и обязательный седьмой аргумент proof | `R7-FIXES` | T002, T003 | PASS | P0 |
| `R7-STICKY-EXPOSURE-OLD-FLOOR` | Необратимый отрицательный exposure и сравнение с прежним floor | `R7-SOURCE` | T030, T031, T032, T033, T034, T035, T036 | PASS | P0 |
| `R7-EVERY-EDGE-ROW-MARKER-LOSS` | Потеря строки с marker и доказательство каждого перехода | `R7-SOURCE` | T091, T096 | PASS | P0 |
| `FULL-PROOF-BODIES-CAPS-COPY` | Полные тела доказательств, ограничения и копирование в модели | `PROOF` | T051, T052, T053, T054, T055, T056, T057, T058, T059, T060, T061, T062, T063, T064, T065, T066, T067, T068, T069, T070, T071, T072, T073, T074 | PASS | P0 |
| `INTEGRATED-CP40-J30-STEP16` | Первое здоровое восстановление CP 40 ч / journal 30 ч до шага 16 | `R7-SOURCE` | T040, T045, T046 | PASS | P0 |
| `INTEGRATED-OWNER-RECEIPTS` | Передача настоящих результатов соседних частей модели | `R3` | T037 | PASS | P0 |
| `NEGATIVE-ALGORITHM-CONTROLS` | Восемь вручную рассчитанных отрицательных примеров | `CAS` | T038 | PASS | Только вручную рассчитанные примеры; мутации исходного кода не проверялись. |
| `EXP-INIT-STICKY` | known_clear только при доверенной инициализации; отрицательное состояние сохраняется | `R7-SOURCE` | T030, T031, T032 | PASS | P0 |
| `EXP-FULL-PREFIX-MIN` | Полный позиционный префикс, минимум времени и отсутствие непроверенного разрыва | `R7-SOURCE` | T030, T106 | PASS | P0 |
| `EXP-OLD-FLOOR-ATOMIC-RETRY` | Сравнение с OLD floor до атомарной записи H, cursor, counters и нового floor | `R7-SOURCE` | T030, T035 | PASS | P0 |
| `EXP-HORIZON-CAUSAL` | Горизонт незавершённых xid и предпосылки часов для P | `R7-SOURCE` | T033, T034, T099, T100 | PASS | P0 |
| `EXP-RECOVERY-ALL-HOURS` | Все часы сохранённого suffix и отсутствие потерь на каждом переходе до шага 9 | `R7-SOURCE` | T036, T091, T092, T096 | PASS | P0 |
| `EXP-LOGGED-ATOMIC-ACL` | Настоящие поля LOGGED H, обязательный helper, атомарность и права | `R7-SOURCE` | — | INCOMPLETE | Не выполнены DDL PostgreSQL, вход под настоящими ролями и проверки падений внешней транзакции. Нужны 2-01 и первый потребитель 3-02. |
| `EXP-CP-COMMIT-MIRROR-CRASH` | H записан до CP; падение между CP COMMIT и mirror не стирает marker | `R7-SOURCE` | — | INCOMPLETE | Совместный сценарий H COMMIT → CP COMMIT → падение до mirror не исполнен. Отдельные состояния не доказывают порядок двух БД; нужны 3-02, 3-03 и 4-07. |
| `EXP-RESOURCE-RUNTIME` | Полный поток, O(1) метаданные, RAM и WAL в прежних 8 GiB | `R7-SOURCE` | — | INCOMPLETE | Модель накапливает tuples и не измеряет полный поток, RAM или WAL в прежних 8 GiB. Настоящие ограничения ролей и полномочий требуют 2-01, 3-02, 3-03 и 4-07. |
| `ORD-INCLUSIVE-EXCLUSIVE` | Последний sealed час включителен, ordinary bound исключителен | `R7-FIXES` | T011 | PASS | P0 |
| `ORD-UNAVAILABLE-COMMITS` | Недоступное доказательство не мешает учёту, но не создаёт сертификат | `R7-FIXES` | T010, T011 | PASS | P0 |
| `SIGNED-CP-ACTUALS` | Отрицательные ручные корректировки CP сохраняют знак; кредиты исключены | `R7-FIXES` | T001, T002 | PASS | P0 |
| `SIGNED-WIDE-FIT` | source 3 / CP −1 / overlap 0 даёт 4; переполнение закрывает путь | `R7-FIXES` | T002, T003 | PASS | P0 |
| `SIGNED-ALL-WIRE-SQL-MAPPINGS` | Знаковый INT64 во всех SQL, body, reader и window mappings | `R7-FIXES` | — | INCOMPLETE | Арифметика Python проверена, но все знаковые преобразования в настоящих SQL, body, reader и window не исполнены. Нужны 2-01, 2-03, 3-03 и 4-07. |
| `GAP-SEVEN-ARG-PROOF` | Proof обязателен; старого вызова из шести аргументов в модели нет | `R7-FIXES` | T003 | PASS | P0 |
| `GAP-LOGIN-NO-BYPASS` | Настоящие LOGIN/EXECUTE и отсутствие старого overload, PUBLIC и обхода cp_restore | `R7-FIXES` | — | INCOMPLETE | Сигнатура Python не доказывает вход/EXECUTE настоящей роли и отсутствие старого overload, DEFAULT, PUBLIC или обхода cp_restore. Нужны 2-03 и 4-07. |
| `ORD-PREFAILURE-NORMAL-SOURCE` | Обычный сертификат получен нормальным producer до первого восстановления | `R6` | T011, T040 | PASS | P0 |
| `ORD-ARCHIVE-NO-AUTHORITY` | Архив, отсутствие receipt и stored violation не создают ordinary authority | `R6` | T010 | PASS | P0 |
| `ORD-CERTIFIED-ANCESTRY` | Rebase сохраняет исходную границу и связывает source, body, operation и повтор | `R6` | T042 | PASS | P0 |
| `GAP-CP-CURSOR-H0` | CP cursor отличается от journal cut; корректировки ограничены h₀ | `R6` | T040, T044 | PASS | P0 |
| `GAP-NO-DOUBLE-CORRECTION` | Точный повтор проверяется до live count и не удваивает корректировку | `R6` | T002, T004, T043 | PASS | P0 |
| `GAP-PRE9-DIMENSIONED-ACTUALS` | Открытые, sealed, late и correction значения CP с привязкой tombstone | `R6` | T001, T049 | PASS | P0 |
| `SCOPE-ALL-ONE-BINDING` | Scope связывает request, body, hash, повтор и seed window; One не становится All | `R6` | T004, T006, T043, T119, T122 | PASS | P0 |
| `ORD-CP-OWNER-READER-ACL` | Защищённый сертификат CP, SD writer и права отдельного читателя | `R6` | — | INCOMPLETE | Не проверены настоящий владелец CP, LOGGED DDL, SD helper, LOGIN/EXECUTE, запреты SELECT и размещение credentials. Нужны 2-03, 3-03 и 4-07. |
| `ORD-LATE-INVALIDATION` | Настоящий late producer инвалидирует ordinary proof; unknown/bootstrap закрыты | `R6` | — | INCOMPLETE | Поле violated проверено; запись этого флага настоящим late producer и полный набор unknown/bootstrap случаев не исполнены. Нужны 2-03 и 3-03. |
| `LIVE-E1-NO-NEW-SEED` | PITR CP при живом epoch 1 проходит до шага 16 без нового seed | `R6` | T040 | PASS | P0 |
| `CHANGED-EPOCH-REQUIRES-SEED-MARKER` | Изменённая activation требует seed marker и не допускает NotApplicable | `R6` | T009, T016 | PASS | P0 |
| `HOURLY-COVERED-UNAVAILABLE` | Точное почасовое тело и CP cursor либо Unavailable; неверный cut закрыт | `R5-HOURLY` | T006, T039, T121 | PASS | P0 |
| `HOURLY-INDEPENDENT-WRONG-HOUR` | Равная сумма 2k+2k против 4k+0 не скрывает ошибочный час | `R5-HOURLY` | T007 | PASS | P0 |
| `HOURLY-EXACT-RETAINED-INCREMENTS` | Исходное тело плюс точные смежные приращения; частичность и разрыв закрыты | `R5-HOURLY` | T039 | PASS | P0 |
| `WINDOW-NOTAPPLICABLE` | Неизменная activation без нового seed подтверждена отдельно; hourly обязателен | `R5-HOURLY` | T009, T040, T123 | PASS | P0 |
| `WINDOW-VERIFIED-SEED` | Образ, suffix, marker, scope и cursor final seed сверяются с независимым hourly | `R5-HOURLY` | T050, T120, T121, T122, T123 | PASS | P0 |
| `HOURLY-SQL-PROVIDER-ALERT` | Настоящий SQL provider, отдельный CP reader и alert/cooldown при Unavailable | `R5-HOURLY` | — | INCOMPLETE | Нет настоящего SQL projection, преобразований provider, предупреждения/паузы уведомлений Unavailable и проверки прав отдельного CP reader. Нужны 2-01, 3-03, 4-07 и 4-08. |
| `SEED-ARTIFACT-TYPED-PEERS` | Типизированные артефакты и точная привязка UID/PID, operation и scope | `R5-BOUNDARY` | T117, T118, T119 | PASS | P0 |
| `SEED-ARTIFACT-CREATE-ONCE` | Создание один раз, точный повтор, допустимый путь и запрет подмены authority | `R5-BOUNDARY` | T116, T119 | PASS | P0 |
| `SEED-RR-OVERLAP-PROVENANCE` | Сохранённый источник и overlap с измерениями из одного точного RR cut | `R5-BOUNDARY` | T008, T039 | PASS | P0 |
| `SEED-PENDING-TAIL-CLOSES` | Неучтённый sampler tail и отсутствующие измерения не считаются покрытыми | `R5-BOUNDARY` | T008 | PASS | P0 |
| `SEED-LOWER-HOUR-NOT-GUESSED` | Нижний UTC час получен из источника, а не угадан по cursor/seq/watermark | `R5-BOUNDARY` | — | INCOMPLETE | Нижний UTC час передан как доверенное значение. Его получение из настоящего источника без догадки по cursor/seq/watermark требует 2-03 и 4-07. |
| `SEED-ACTUAL-POOLS-IPC-ACL` | Настоящие pools, kernel peer credentials, отдельный UID, файлы и SQL права | `R5-BOUNDARY` | — | INCOMPLETE | UID/PID здесь числа, а не сведения ядра ОС. Настоящие pools, отдельный UID, пространство файлов, SELECT и fsync требуют 2-03, 4-07, 4-08 и 5-03. |
| `SEED-HELD-UNTIL-STEP9` | Старый источник неизменен до шага 9; 10 пропущенных часов и overlap h₀ | `R4-SEED` | T008, T040 | PASS | P0 |
| `SEED-FOLDED-MULTISEED-CLOSES` | Folded данные после нескольких seed не превращаются в выдуманную почасовую разбивку | `R4-SEED` | T006 | PASS | P0 |
| `SEED-AFTER9-ATOMIC-RETRY` | Final seed после шага 9/10 атомарно пишет quota, cursor и marker; повтор безопасен | `R4-SEED` | T005, T016, T120 | PASS | P0 |
| `SEED-EMPTY-AND-SUFFIX-CUT` | Без suffix берётся CP cut, иначе последняя включённая строка | `R4-SEED` | T005, T050, T120 | PASS | P0 |
| `SEED-BOTTOM-AND-STALE-CUT` | Явный bottom final seed и запрет регрессии от устаревшего/MAX-retained cut | `R4-SEED` | — | INCOMPLETE | Пустой и непустой suffix проверены, но полный bottom final seed и отказы для устаревшего исходного/MAX-retained cut не покрыты. Нужны отдельные проверки в 2-03 и 4-07. |
| `SEED-LEADERLOCK-OWNER-SQL` | Seed-only роли, leader lock и отсутствие quota DML у failover | `R4-SEED` | — | INCOMPLETE | Чистая функция не проверяет настоящий leader lock, SQL роли seed-only и отсутствие quota DML у failover. Нужны 2-01, 2-03, 4-07, 4-08 и 5-03. |
| `CP-TAGS-PAIRED-NULLS` | Точные checkpoint tags, парные NULL и запрет чужого origin | `R4-CP` | T026, T047 | PASS | P0 |
| `CP-EMPTY-BEFORE-CAS` | Checkpoint до CAS даже без строк, при отказе CAS и при падении | `R4-CP` | T027, T028 | PASS | P0 |
| `CP-RESTORED-MISSING-TO-KNOWN` | После пустого restored_missing цикла реальная строка возвращает known timestamp | `R4-CP` | T029, T047 | PASS | P0 |
| `CP-ROWBINARY-DDL-5SECONDS` | Настоящий RowBinary, MergeTree ORDER BY, прежний raw schema и INSERT ≤ 5 с | `R4-CP` | — | INCOMPLETE | JCP1 является собственным форматом модели. Настоящий RowBinary, MergeTree ORDER BY, совместимость raw schema и интервал INSERT ≤ 5 с требуют 3-01, 3-02 и 3-07. |
| `CLEANUP-TWO-FORK-FLOOR` | После двух fork restore_floor 110 / H 90 запрещает очистку 110 до H 110 | `R3` | T082, T086 | PASS | P0 |
| `CLEANUP-NEXT-CAPTURE` | Запрещённая очистка сохраняет строку 110 для следующего capture | `R3` | T086 | PASS | P0 |
| `BOTTOM-ALL-EMPTY-CATALOG` | Полный пустой каталог даёт доказанный bottom; отсутствие фактов не даёт | `R3` | T075, T112 | PASS | P0 |
| `BOTTOM-ALL-CONSUMERS` | Начальный bottom и первое событие 101 у worker, ledger, sampler и final seed | `R3` | — | INCOMPLETE | Bottom capture и checkpoint проверены. Полный переход от начального bottom к событию 101 у ledger, sampler и final seed не исполнен; нужны 2-01, 3-02, 3-03 и 4-07. |
| `RESTORE-STEP7-8-11-ORDER` | Source hold до promote, capture/reserve/CP/mirror/publish до admission 11 | `R3` | T015, T016, T020, T037, T048 | PASS | P0 |
| `BASE-ROLES-FIRST-CONSUMERS` | Полные базовые права первых consumers и исходные NOLOGIN/zero grants | `R3` | — | INCOMPLETE | Не проверены настоящий каталог прав, LOGIN, полный allowlist и исходные NOLOGIN/zero grants. Нужны 2-01, затем 3-02 и 3-03. |
| `H-REWIND-150-50-80` | После H 150 и J 50 обработка 80 сохраняет H 150; mutable C 80 недопустим | `R2` | T093 | PASS | P0 |
| `H-INHERIT-THREE-FORKS` | Происхождение H наследуется через три fork и rewind независимо от cursor | `R2` | T077, T107, T108, T109 | PASS | P0 |
| `H-AND-S-CHILD-FRONTIER` | Новый xid превышает H и все S, даже при пустом S | `R2` | T080, T081 | PASS | P0 |
| `POST-115-NOT-PRE-S` | Полученная после предварительного контекста строка 115 входит в итоговый S | `R2` | T090, T102, T103 | PASS | P0 |
| `NO-PARENT-INVENTORY-FALLBACK` | Parent inventory не открывает запасной положительный путь | `R2` | T110 | PASS | P0 |
| `OPEN100-SURVIVOR110-NO-MAX` | Незавершённый xid 100 и survivor 110 не доказывают scalar MAX prefix | `REVIEW` | T098, T099, T100 | PASS | P0 |
| `MEMBERSHIP-RETENTION-NO-FALSE-LOSS` | Только полные inventories позволяют классифицировать потерю; raw и usage сохраняются | `REVIEW` | T076, T098, T104, T111 | PASS | P0 |
| `PROVENANCE-BEFORE-NUMERIC-MIN` | Чужой/sibling origin отвергается до clamp и numeric min | `REVIEW` | T097, T115 | PASS | P0 |
| `LOST150-NEW120` | После нормализации потерянного xid 150 новый xid 120 не пропускается | `CURSOR` | T088, T094 | PASS | P0 |
| `ARITH-EXACT-BOUNDARIES` | Точные границы e=1/2/3/8388607, отказ 0/8388608 и непересекающиеся диапазоны | `ARITH` | T014 | PASS | P0 |
| `ARITH-CACHE-ABORT-PUBLISHED` | Кэш, abort и disconnect не меняют опубликованные durable offsets | `ARITH` | T012 | PASS | P0 |
| `ARITH-EXHAUSTION-NO-ROLLOVER` | Исчерпание закрывает диапазон; новый диапазон только через staged handoff | `ARITH` | T017, T024 | PASS | P0 |
| `ARITH-PRODUCTION-SEQUENCE-DDL` | Настоящие sequence MIN/MAX/START/RESTART, INCREMENT 1, NO CYCLE, CACHE 1 | `ARITH` | — | INCOMPLETE | Счётчики модели не доказывают настоящий identity DDL PostgreSQL и поведение при падении: MIN/MAX/START/RESTART, INCREMENT 1, NO CYCLE, CACHE 1. Нужны 2-01 и 4-07. |
| `ELIGIBLE-ONE-SURVIVOR` | Единственный допустимый survivor со старым cap и одноразовым assignment | `CASES` | T016, T021, T024 | PASS | P0 |
| `ELIGIBLE-FRESH-LATEST` | Свежий basebackup от последнего active после activation и новый marker | `CASES` | T024, T025 | PASS | P0 |
| `ELIGIBLE-SINGLETON-LOSS` | Потеря singleton до появления свежего кандидата оставляет CLOSED | `CASES` | T023, T025 | PASS | P0 |
| `AUTH-TWO-SLOTS-RETIRE` | Два слота, один writer, один кандидат; замена только после fence и retire | `AUTHORITY` | T013, T024 | PASS | P0 |
| `AUTH-STALE-CLONE-REUSED-LOST` | Старый primary, clone, повтор assignment и потеря записей полномочий закрыты | `AUTHORITY` | T023, T024, T025 | PASS | P0 |
| `AUTH-CP-PITR-NO-NEW-EPOCH` | PITR CP и произвольная большая epoch не заменяют живую lineage | `AUTHORITY` | T019, T025 | PASS | P0 |
| `AUTH-DETECTABLE-ROLLBACK-CLOSED` | После 2-11: stale/clone/missing/unknown и проверенные несогласованные host/meta rollback закрываются | `AUTHORITY` | T023, T025, T124, T127 | PASS | Host-record rollback и pending target meta при active host/published handoff CLOSED до admission; physical inputs остаются assumptions. |
| `AUTH-COHERENT-WHOLE-NODE-ROLLBACK` | После 2-11: coherent whole-node/same-activation PGDATA rollback исключён physical continuity | `AUTHORITY` | T018, T125 | INCOMPLETE | После 2-11: known excluded risk ADR-0001 §4а/§11, не detected/CLOSED; enforcement 4-09/4-08/5-03/O-1/O-9. |
| `AUTH-NO-PG-LINEAGE-RESTORE` | Нет текущей PG lineage — ledger_gap не разрешает bootstrap или highwater | `AUTHORITY` | — | INCOMPLETE | Allocator отвергает отсутствующие meta, но accounting не связан с настоящим surviving PG proof. Совместная проверка запрета ledger_gap/bootstrap/highwater без PG lineage требует 4-07 и 4-08. |
| `REGISTER-EXPECTED-ASSIGNMENT-CAS` | CAS ожидаемого assignment, исключение active target и точный повтор | `REGISTER` | T013, T021 | PASS | P0 |
| `REGISTER-AFTER-COMMIT-MARKER` | COMMIT до flush L/replay/readback; только затем eligible | `REGISTER` | T021 | PASS | P0 |
| `REGISTER-SD-FORUPDATE-LOGIN` | Настоящий SD owner, signature, FOR UPDATE и failover-only EXECUTE | `REGISTER` | — | INCOMPLETE | Нет настоящего SQL body, проверки fixed signature, SD owner, FOR UPDATE и LOGIN/EXECUTE. Нужны 2-01, общий код 4-07 и provider 4-08. |
| `CRASH-EXACT-VOLUME-PHASE` | Тот же volume/operation продолжает фазу; нет повторного DDL или RESTART | `CRASH` | T015, T023 | PASS | P0 |
| `CRASH-CONSUMED-PENDING-CLOSED` | Другой operation не использует consumed parent; committed pending reservation до publish сохраняет закрытый admission | `CRASH` | T020, T024 | PASS | После 2-11: штатная pre-publish фаза; rollback meta после publish отдельно покрыт T127 в AUTH-DETECTABLE-ROLLBACK-CLOSED. |
| `PHYSICAL-FENCE-DURABILITY` | Подлинные physical identities, fence, fsync и единственный writer | `CRASH` | — | INCOMPLETE | Receipts actor являются доверенными входными данными. Аппаратный fence, system ID, timeline, PGDATA, fsync и единственный writer не подтверждены; нужны 4-07, 4-08 и учения 5-03. O-1…O-14 не менялись. |
| `CURSOR-INDEPENDENT-EACH-FORK` | CH и ledger нормализуются независимо на каждом fork; usage сохраняется | `CURSOR` | T077, T095, T105, T107, T108, T109 | PASS | P0 |
| `CURSOR-MISSING-TIME-NO-PRUNING` | У допустимой позиции без времени первый цикл не использует time pruning | `CURSOR` | T029, T076, T078, T111 | PASS | P0 |
| `CURSOR-REAL-RESTORE-INTEGRATION` | Настоящее восстановление CH/ledger с прежним overlap 10 мин | `CURSOR` | — | INCOMPLETE | Нет работающих PostgreSQL/ClickHouse и настоящего восстановления с прежним overlap 10 мин. Нужны 3-07 → 3-08, 4-07 и 4-08. |
| `CAS-H-NOT-MAX` | H получен из обработанного txid<h с сохранённым origin/horizon, а не MAX | `CAS` | T093, T099, T100 | PASS | P0 |
| `CAS-CATALOG-ALL-PARTITIONS` | Итоговый RR capture всех partitions после promote; дрейф и pruning запрещены | `CAS` | T079, T103, T106, T114 | PASS | P0 |
| `CAS-PIECEWISE-EXACT` | p≤C сохраняется; p>C получает max(C, greatest S≤p), без расширения prefix | `CAS` | T078, T089, T094 | PASS | P0 |
| `CAS-WAL-REPLAY-IMPLICATION` | WAL CAS следует parent COMMIT, а purge следует достаточному H | `CAS` | — | INCOMPLETE | Правила horizon/cut и очистки модели не доказывают настоящий порядок WAL: parent COMMIT до CAS и H до purge. Нужны 2-01, 3-02, 4-07 и 5-03. |
| `PROOF-EXACT-MANIFEST-BODY` | Полный точный S и manifest C/cut/operation/origin/count/bytes/SHA256 | `PROOF` | T054, T055, T060, T068, T069 | PASS | P0 |
| `PROOF-CAPS-NO-SPACE-CLOSE` | Ограничения файла/store/chunk и закрытие при нехватке места/неполном копировании | `PROOF` | T057, T058, T061, T067 | PASS | P0: проверки ограничений файла, store и отдельного блока; настоящий поток/RSS отдельно INCOMPLETE. |
| `PROOF-ANCESTOR-COPY-RECHECK` | Все ancestor bodies до eligible и повторная проверка до promote | `PROOF` | T023, T056, T065, T107, T108, T109 | PASS | P0 |
| `PROOF-NAMESPACE-NO-RETENTION-GC` | Отдельный namespace; journal retention не удаляет proof bodies | `PROOF` | T052, T107, T108, T109 | PASS | P0 |
| `PROOF-SYMBOLIC-FULL-SEED-REJECTION` | Точный символьный размер полного event proof превышает file cap и закрывается | `PROOF` | T064, T071, T072 | PASS | P0 |
| `PROOF-FULL-SEED-SUPPORT` | Поддержка полного seed в прежних ресурсах без изменения формата или протокола | `PROOF` | T064 | INCOMPLETE | Полное доказательство по событиям занимает 724 275 461 байт при cap файла 268 435 456 байт и закрывается. Поддержанное полное тело и физическая проверка ресурсов отсутствуют; изменение представления или протокола вне 2-09. |
| `PROOF-REAL-STREAM-FSYNC` | Настоящий bounded stream, независимое хранилище и durable fsync/rename | `PROOF` | — | INCOMPLETE | Capture/readback накапливают списки; предел одного блока не ограничивает общий RSS. Нет настоящего потока, файловой записи, отдельного хранилища и fsync/rename; нужны 4-07, 4-08 и 5-03. |
| `PERF-BOTH4H-RETENTION` | После 2-11: отклонённый BOTH-4h не соблюдает business 7d+≤1.5h | `PREFLIGHT` | T041 | PASS | После 2-11: negative counterexample подтверждает отклонение, включая event4h/business1h. |
| `PERF-HOURLY-RETENTION-BOUND` | После 2-11: healthy arithmetic обеих hourly keytables W+89min<W+90min | `PREFLIGHT` | T126, T128 | PASS | После 2-11: exact integer µs, общий checker двух компонентных boundary schedules/4h/old-schedule negatives; physical lifecycle NOT_TESTED 2-10. |
| `PERF-ONE-EQUIVALENT-TOPOLOGY` | Консилиум допускает ровно один эквивалентный candidate и точную topology | `ADMIT` | — | INCOMPLETE | В 2-09 нет нового решения консилиума и допущенного кандидата. Отдельный 2-10 обязан сохранить сроки обеих таблиц, HMAC, W, locks, два kid и deadlines либо STOP. |
| `PERF-THIRTY-MINUTE-DIAGNOSTICS` | До 30 мин диагностики plans и equivalence единственного кандидата | `DIAG` | — | INCOMPLETE | Диагностика планов и эквивалентности SQL не выполнялась. В 2-10 допустимы ≤ 30 мин только для одного допущенного кандидата: W±boundary, изоляция сред, новые/существующие ключи и два kid; без второй топологии/TTL. |
| `PERF-FROZEN-ARTIFACTS-CLASSIFIER` | Фиксация SQL/source/binary/config/resources/seed hashes и classifier до замеров | `FREEZE` | — | INCOMPLETE | Фиксация SQL, source, release binary, config, resources, seed hashes, run IDs и независимого classifier до нагрузки не выполнялась. Передача в 2-10 без настройки после результата и перезапуска отрицательного исходного прогона. |
| `PERF-FULL-SEED-DISTRIBUTION` | Полный workload seed, 50 org/400 env, 10% duplicates и два kid | `FREEZE` | — | INCOMPLETE | Нет физического набора 13 824 000 event keys и 4 838 400 business rows, 50 org/400 env, 10% дубликатов и двух kid. Символьный размер proof не заменяет нагрузку 2-10; UUIDv7 не подставлялся. |
| `PERF-STATS-PLANS-WRITERS` | Stats=0 до данных, force_custom_plan, 48 overlapping writers и lock capacity | `FREEZE` | — | INCOMPLETE | Нагрузка PostgreSQL не запускалась: stats=0 до данных на parent/leaf, force_custom_plan, 48 одновременных writers и ёмкость locks не проверены. Передача в 2-10. |
| `PERF-DEADLINES-NOCANCEL` | Настоящие deadlines, запрет cancel и физическое отбрасывание сомнительного соединения | `FREEZE` | — | INCOMPLETE | TimeObservation — допущение. Настоящие BEGIN ≤ 2 с, ACK ≤ 25 с, noCancel, statement 0/LOCAL 5→0, transaction 8 с, lock 2 с и физическое отбрасывание соединения требуют 2-10 и 2-01/2-03. |
| `PERF-3300S-ALL-PROFILES` | Cap 3300 с, все B=1/10/100, заданные интервалы и 1000 EPS | `LOAD` | — | INCOMPLETE | Нагрузочный SQL прогон не выполнялся. В 2-10 сохраняются cap 3300 с, разогрев 3×60 с, измерения 60/60/300 с, максимум 9×300 с повторов, B=1/10/100 и заданные 1000 EPS. |
| `PERF-THRESHOLDS-ERRORS` | Lookup p95 ≤ 20 мс; ACK/все scheduled→result p95 ≤ 200 мс; ошибки означают FAIL | `LOAD` | — | INCOMPLETE | Нет измерений lookup p95 ≤ 20 мс, успешного ACK и всех scheduled→result p95 ≤ 200 мс. Ошибки, частичный успех, неразрешённые и потерянные запросы остаются FAIL в 2-10. |
| `PERF-BORDERLINE-REPEATS` | Для пограничного результата нужны все три повтора; явный FAIL не повторяется | `LOAD` | — | INCOMPLETE | Классификатор на настоящем исходном прогоне не исполнен. В 2-10 пограничные 16–20 мс/160–200 мс требуют всех 3×300 с PASS; явный FAIL не повторяется ради удачи. |
| `PERF-INSTABILITY-NEGATIVE-BASELINE` | Нестабильный исходный прогон означает FAIL и не стирается повторами | `INSTABILITY` | — | INCOMPLETE | Нет настоящего исходного прогона и проверки очереди. В 2-10 последняя треть > первой×1.25 вместе с приростом > 5 мс либо рост очереди > 1000 означают FAIL; отрицательный прогон сохраняется. |
| `PERF-FULL-VECTORS-TELEMETRY` | Полные запросы/исходы/времена/счётчики и CPU/IO/WAL/checkpoint telemetry | `INSTABILITY` | — | INCOMPLETE | JSON модели не заменяет полные stages/outcomes/errors/counters каждого запроса, UTC/monotonic bounds, EPS/drain и CPU/IO/WAL/checkpoint/background snapshots. Это передача в 2-10, без выборки вместо полного набора. |
| `PERF-PHYSICAL-ISOLATION` | Production isolation и причинная связь чужой нагрузки, а не оправдание через Docker | `BOUNDARY` | — | INCOMPLETE | Нет проверки независимости узлов продукта и причинной связи фоновой нагрузки. Локальный Docker этого не доказывает; чужая нагрузка без причинной связи не разрешает повтор. Нужны 2-10 и 5-03. |
| `GATE-2-01-REMAINS-CLOSED` | Полный frozen контракт и capacity gate не сняты; 2-01 остаётся CLOSED | `GATE` | — | INCOMPLETE | Полный frozen 2-08 не пройден: остаются пробелы SQL/ОС, ресурсов и производительности, а также исключённый physical-continuity риск после 2-11. 2-01 остаётся CLOSED; новая задача, кандидат, O-решения, SLO или ресурсы не менялись. |

## Реестр exact tests

| Alias | Exact unittest ID | Файл | Итог |
| --- | --- | --- | --- |
| T001 | `test_accounting.ArithmeticAndGapTests.test_all_actual_components_credits_excluded_tombstone_mapping` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T002 | `test_accounting.ArithmeticAndGapTests.test_signed_negative_manual_correction_and_retry_before_live_count` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T003 | `test_accounting.ArithmeticAndGapTests.test_wide_math_overflow_nonnegative_sources_and_seven_args` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T004 | `test_accounting.ArithmeticAndGapTests.test_wrong_operation_equal_position_and_scope_retry_reject` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T005 | `test_accounting.HourlyAndSeedTests.test_final_seed_atomic_crashes_retry_after_sampler_advance` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T006 | `test_accounting.HourlyAndSeedTests.test_folded_multiple_seeds_missing_body_and_one_empty_not_all` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T007 | `test_accounting.HourlyAndSeedTests.test_hourly_equal_window_wrong_hours_and_dimension_swap` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T008 | `test_accounting.HourlyAndSeedTests.test_overlap_actual_dimensions_pending_sampler_and_held_unchanged` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T009 | `test_accounting.HourlyAndSeedTests.test_window_changed_activation_reject` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T010 | `test_accounting.OrdinaryCertificateTests.test_archive_bootstrap_missing_receipt_unknown_and_violation_no_authority` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T011 | `test_accounting.OrdinaryCertificateTests.test_real_normal_producer_inclusive_seal_exclusive_bound` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T012 | `test_allocator.AllocatorTests.test_cache_abort_disconnect_published_offsets` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T013 | `test_allocator.AllocatorTests.test_candidate_replacement_fence_retire_exact_cas` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T014 | `test_allocator.AllocatorTests.test_checked_wide_ranges_independent_bit_blocks` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T015 | `test_allocator.AllocatorTests.test_crash_retry_each_phase_and_no_second_promotion_ddl_restart` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T016 | `test_allocator.AllocatorTests.test_exact_cp_commit_readback_mirrors_seed_separate_gates` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T017 | `test_allocator.AllocatorTests.test_exhaustion_and_last_band_have_no_rollover` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T018 | `test_allocator.AllocatorTests.test_identical_observations_cannot_detect_coherent_rollback` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T019 | `test_allocator.AllocatorTests.test_live_cp_pitr_does_not_rewind_or_select_large_epoch` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T020 | `test_allocator.AllocatorTests.test_post_promotion_capture_pending115_and_frontier` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T021 | `test_allocator.AllocatorTests.test_registration_commit_marker_readback_and_partial_phases` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T022 | `test_allocator.AllocatorTests.test_shared_types_reject_unknown_and_bad_values` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T023 | `test_allocator.AllocatorTests.test_stale_clone_sibling_missing_all_witnesses_closed` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T024 | `test_allocator.AllocatorTests.test_three_promotes_fresh_latest_after_every_activation` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T025 | `test_allocator.AllocatorTests.test_unknown_lineage_and_stale_backup_not_new_authority` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T026 | `test_checkpoint.CheckpointTests.test_bad_tags_partial_nulls_foreign_and_corrupt` | [test_checkpoint.py](../../spikes/journal-model/tests/test_checkpoint.py) | PASS |
| T027 | `test_checkpoint.CheckpointTests.test_crash_or_failed_cas_still_has_checkpoint` | [test_checkpoint.py](../../spikes/journal-model/tests/test_checkpoint.py) | PASS |
| T028 | `test_checkpoint.CheckpointTests.test_empty_and_first101_binary_roundtrip_and_before_cas` | [test_checkpoint.py](../../spikes/journal-model/tests/test_checkpoint.py) | PASS |
| T029 | `test_checkpoint.CheckpointTests.test_missing_timestamp_does_not_invent_time` | [test_checkpoint.py](../../spikes/journal-model/tests/test_checkpoint.py) | PASS |
| T030 | `test_exposure.ExposureTests.test_actual_inventory_gap_and_resource_failure_stop_h_and_counters` | [test_exposure.py](../../spikes/journal-model/tests/test_exposure.py) | PASS |
| T031 | `test_exposure.ExposureTests.test_clock_regression_survives_old_cp_snapshot_row_expiry` | [test_exposure.py](../../spikes/journal-model/tests/test_exposure.py) | PASS |
| T032 | `test_exposure.ExposureTests.test_foreign_same_numeric_receipt_and_untrusted_init_reject` | [test_exposure.py](../../spikes/journal-model/tests/test_exposure.py) | PASS |
| T033 | `test_exposure.ExposureTests.test_horizon_and_already_covered_replay` | [test_exposure.py](../../spikes/journal-model/tests/test_exposure.py) | PASS |
| T034 | `test_exposure.ExposureTests.test_missing_clock_deadline_observation_does_not_qualify_floor` | [test_exposure.py](../../spikes/journal-model/tests/test_exposure.py) | PASS |
| T035 | `test_exposure.ExposureTests.test_previous_floor_before_new_floor_and_exact_retry` | [test_exposure.py](../../spikes/journal-model/tests/test_exposure.py) | PASS |
| T036 | `test_exposure.ExposureTests.test_three_forks_require_every_edge_no_loss_exposure` | [test_exposure.py](../../spikes/journal-model/tests/test_exposure.py) | PASS |
| T037 | `test_integration.IntegrationTests.test_actual_restore_output_allocator_cp_and_accounting_seed` | [test_integration.py](../../spikes/journal-model/tests/test_integration.py) | PASS |
| T038 | `test_integration.IntegrationTests.test_eight_deliberately_wrong_algorithm_controls_are_detected` | [test_integration.py](../../spikes/journal-model/tests/test_integration.py) | PASS |
| T039 | `test_integration.IntegrationTests.test_exact_hourly_increments_gap_partial_and_same_position_dimension_swap` | [test_integration.py](../../spikes/journal-model/tests/test_integration.py) | PASS |
| T040 | `test_integration.IntegrationTests.test_first_healthy_live_cp40_j30_normal_producer_to16` | [test_integration.py](../../spikes/journal-model/tests/test_integration.py) | PASS |
| T041 | `test_obligation_vectors.FrozenCardVectors.test_both4h_retention_counterexample_exact_rational` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T042 | `test_obligation_vectors.FrozenCardVectors.test_certificate_rebase_preserves_original_bound_and_exact_retry` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T043 | `test_obligation_vectors.FrozenCardVectors.test_changed_scope_retry_with_rebuilt_valid_hashed_proof_rejects` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T044 | `test_obligation_vectors.FrozenCardVectors.test_gap_snapshot_cursor_and_h0_are_distinct_bounds` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T045 | `test_obligation_vectors.FrozenCardVectors.test_live_verify_rejects_misdimensioned_actual_corrections` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T046 | `test_obligation_vectors.FrozenCardVectors.test_live_verify_rejects_missing_actual_corrections` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T047 | `test_obligation_vectors.FrozenCardVectors.test_restored_missing_empty_then_real_known_checkpoint` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T048 | `test_obligation_vectors.FrozenCardVectors.test_source_hold_precedes_promotion_and_publish` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T049 | `test_obligation_vectors.FrozenCardVectors.test_unsealed_actual_one_and_dimensioned_h0_swap` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T050 | `test_obligation_vectors.FrozenCardVectors.test_verified_seed_requires_independent_hourly_and_exact_marker` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T051 | `test_proof_store.ProofStoreTests.test_all_crash_prefixes_close_until_readback` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T052 | `test_proof_store.ProofStoreTests.test_arbitrary_paths_and_namespaces_closed` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T053 | `test_proof_store.ProofStoreTests.test_canonical_row_machine_checked_bytes` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T054 | `test_proof_store.ProofStoreTests.test_capture_reopen_and_exact_retry` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T055 | `test_proof_store.ProofStoreTests.test_capture_strict_order_uniqueness_and_above_h` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T056 | `test_proof_store.ProofStoreTests.test_copy_all_ancestors_and_recheck_before_promote` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T057 | `test_proof_store.ProofStoreTests.test_copy_missing_parent_partial_copy_and_hash_only_negative` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T058 | `test_proof_store.ProofStoreTests.test_copy_reserves_space_for_the_entire_inventory` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T059 | `test_proof_store.ProofStoreTests.test_corrupt_byte_and_truncation` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T060 | `test_proof_store.ProofStoreTests.test_count_length_digest_path_mismatch` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T061 | `test_proof_store.ProofStoreTests.test_exact_cap_boundaries_without_allocating_caps` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T062 | `test_proof_store.ProofStoreTests.test_exact_retry_needs_no_new_disk_reservation` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T063 | `test_proof_store.ProofStoreTests.test_fixed_actor_uid_pid_scope_operation` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T064 | `test_proof_store.ProofStoreTests.test_full_event_projection_exact_symbolic_envelope` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T065 | `test_proof_store.ProofStoreTests.test_hash_only_missing_body_is_closed` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T066 | `test_proof_store.ProofStoreTests.test_immutable_conflicting_operation` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T067 | `test_proof_store.ProofStoreTests.test_no_space_does_not_publish_partial_proof` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T068 | `test_proof_store.ProofStoreTests.test_rehashed_header_count_and_cut_swap_closed` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T069 | `test_proof_store.ProofStoreTests.test_rehashed_truncated_json_and_noncanonical_decimal_closed` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T070 | `test_proof_store.ProofStoreTests.test_resource_shape_rejects_negative_bool_fraction` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T071 | `test_proof_store.ProofStoreTests.test_small_projection_above_asymmetric_h_matches_exact_bytes` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T072 | `test_proof_store.ProofStoreTests.test_symbolic_digit_count_matches_independent_serialization` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T073 | `test_proof_store.ProofStoreTests.test_timestamp_shape_and_physical_cut_validation` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T074 | `test_proof_store.ProofStoreTests.test_wrong_dataset_origin_and_cut_expected_header` | [test_proof_store.py](../../spikes/journal-model/tests/test_proof_store.py) | PASS |
| T075 | `test_restore.RestoreTests.test_actual_empty_attached_catalog_has_explicit_verified_bottom` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T076 | `test_restore.RestoreTests.test_actual_retention_loss_above_h_closes_instead_of_claiming_lost_tail` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T077 | `test_restore.RestoreTests.test_asymmetric_consumer_origins_take_independent_remaining_paths` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T078 | `test_restore.RestoreTests.test_below_h_does_not_force_advance_or_invent_timestamp` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T079 | `test_restore.RestoreTests.test_catalog_cut_pending_detach_identity_drift_close` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T080 | `test_restore.RestoreTests.test_child_frontier_must_exceed_every_survivor` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T081 | `test_restore.RestoreTests.test_child_frontier_must_exceed_h_even_if_suffix_empty` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T082 | `test_restore.RestoreTests.test_cleanup_actual_processed_h110_now_allows_only_bounded_rows` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T083 | `test_restore.RestoreTests.test_cleanup_bootstrap_bottom_never_deletes` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T084 | `test_restore.RestoreTests.test_cleanup_every_cursor_and_h_bound` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T085 | `test_restore.RestoreTests.test_cleanup_pause_five_minutes_and_fifteen_minute_ledger_history` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T086 | `test_restore.RestoreTests.test_cleanup_restorefloor110_h90_denied_even_breakglass_unpause_aged` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T087 | `test_restore.RestoreTests.test_cleanup_unknown_highwater_chain_or_foreign_cursor_close` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T088 | `test_restore.RestoreTests.test_directed_api_has_independent_expected_values` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T089 | `test_restore.RestoreTests.test_empty_suffix_rebases_above_h_to_h` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T090 | `test_restore.RestoreTests.test_exact_operation_cannot_swap_physical_assignment_receipt` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T091 | `test_restore.RestoreTests.test_exposure_every_edge_wrong_scope_count_min_and_previous_floor` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T092 | `test_restore.RestoreTests.test_exposure_wrong_actual_post_cut_or_retained_rows_closes` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T093 | `test_restore.RestoreTests.test_h150_rewind50_processed80_keeps_h150_and_origin` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T094 | `test_restore.RestoreTests.test_handwritten_piecewise_p80_p105_p150` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T095 | `test_restore.RestoreTests.test_independent_ch_ledger_then_min_usage_preserved` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T096 | `test_restore.RestoreTests.test_lost_row_and_marker_at_middle_fork_unknown_despite_new_health` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T097 | `test_restore.RestoreTests.test_min_before_proof_cannot_hide_foreign_sibling_numerics` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T098 | `test_restore.RestoreTests.test_mixed100_hole_is_membership_loss_not_new_prefix110` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T099 | `test_restore.RestoreTests.test_original_cycle_skipped100_cannot_certify_prefix110` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T100 | `test_restore.RestoreTests.test_original_open100_forbids_processed_max110` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T101 | `test_restore.RestoreTests.test_original_processing_cycle_origin_horizon_position_binding` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T102 | `test_restore.RestoreTests.test_post115_absent_pre_snapshot_is_in_authoritative_cut` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T103 | `test_restore.RestoreTests.test_pre_promotion_receipt_and_active_pools_denied` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T104 | `test_restore.RestoreTests.test_raw_le_h_never_deleted_even_missing_journal_row` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T105 | `test_restore.RestoreTests.test_rebase_receipts_are_operation_consumer_and_body_bound` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T106 | `test_restore.RestoreTests.test_scan_all_partitions_no_accepted_at_pruning` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T107 | `test_restore.RestoreTests.test_three_forks_corrupt_ancestor_and_skipped_or_sibling_edge` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T108 | `test_restore.RestoreTests.test_three_forks_inherit_original_h_and_rewind_compose` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T109 | `test_restore.RestoreTests.test_three_forks_missing_ancestor_body_closes` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T110 | `test_restore.RestoreTests.test_unknown_exposure_no_retention_or_parent_inventory_fallback` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T111 | `test_restore.RestoreTests.test_unobserved_raw_or_cursor_outside_exposure_is_unknown_not_loss` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T112 | `test_restore.RestoreTests.test_unproved_bottom_empty_retained_table_does_not_bootstrap` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T113 | `test_restore.RestoreTests.test_verified_bottom_not_unknown_and_first101` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T114 | `test_restore.RestoreTests.test_wrong_partition_timestamp_and_duplicate_row_close` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T115 | `test_restore.RestoreTests.test_wrong_raw_origin_or_timestamp_no_positive_classification` | [test_restore.py](../../spikes/journal-model/tests/test_restore.py) | PASS |
| T116 | `test_seed_artifacts.SeedArtifactTests.test_conflict_hash_only_partial_cap_crashes_and_derived_path` | [test_seed_artifacts.py](../../spikes/journal-model/tests/test_seed_artifacts.py) | PASS |
| T117 | `test_seed_artifacts.SeedArtifactTests.test_fixed_peer_sections_and_create_once_no_refetch_retry` | [test_seed_artifacts.py](../../spikes/journal-model/tests/test_seed_artifacts.py) | PASS |
| T118 | `test_seed_artifacts.SeedArtifactTests.test_verification_one_body_both_fixed_role_streams_same_cut` | [test_seed_artifacts.py](../../spikes/journal-model/tests/test_seed_artifacts.py) | PASS |
| T119 | `test_seed_artifacts.SeedArtifactTests.test_wrong_peer_pid_same_uid_other_kind_op_scope_and_authority_reject` | [test_seed_artifacts.py](../../spikes/journal-model/tests/test_seed_artifacts.py) | PASS |
| T120 | `test_accounting.HourlyAndSeedTests.test_final_seed_cp_cursor_requires_exact_snapshot_cut` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T121 | `test_accounting.HourlyAndSeedTests.test_hourly_cp_cursor_requires_exact_coverage_despite_matching_counts` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T122 | `test_accounting.HourlyAndSeedTests.test_verified_seed_scope_cannot_expand_one_a_to_all` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T123 | `test_accounting.HourlyAndSeedTests.test_window_pending_seed_reject` | [test_accounting.py](../../spikes/journal-model/tests/test_accounting.py) | PASS |
| T124 | `test_allocator.AllocatorTests.test_incoherent_partial_rollback_closed` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T125 | `test_allocator.AllocatorTests.test_single_pgdata_rollback_within_activation_undetected` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS diagnostic |
| T126 | `test_obligation_vectors.FrozenCardVectors.test_hourly_retention_bound_exact` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |
| T127 | `test_allocator.AllocatorTests.test_meta_phase_rollback_closed_before_admission` | [test_allocator.py](../../spikes/journal-model/tests/test_allocator.py) | PASS |
| T128 | `test_obligation_vectors.FrozenCardVectors.test_hourly_retention_component_schedule_boundary` | [test_obligation_vectors.py](../../spikes/journal-model/tests/test_obligation_vectors.py) | PASS |

Двенадцать тестов отчётности входят в итоговые 140 тестов, но не выдаются за предметные обязательства карточки.
Они проверяют обязательность положительных и отрицательных свидетельств, перенос ошибок в итоговый статус,
пропуски и отсутствующие селекторы, все совпадения префикса, ошибки импорта/subtest и setup/teardown класса или модуля,
JSON при ошибке здорового сценария и сохранение прежних ID/разделов источника.

## Передачи без автоматического продолжения

- **2-10 (история передачи):** весь замороженный протокол проверки производительности. Текущий получатель нагрузки/equivalence — 2-17, фаза 2 в этапе 5 вместе с 5-02; см. disposition 2-18 выше. Консилиум сначала допускает ровно одного эквивалентного кандидата с точной топологией; до этого STOP. Сохраняются полный seed, W/HMAC/retention/locks, два kid, диагностика до 30 мин, фиксация исходных данных, cap 3300 с, все профили B, deadlines, пороги, повторы, отрицательный исходный прогон и полные запросы/метрики. Время работы модели не является измерением производительности продукта.
- **2-01:** DDL, настоящие границы sequence, H/exposure/lineage/cursors, проверка ancestry при очистке, готовые helpers, владельцы объектов и исходные NOLOGIN/zero runtime grants. История: прежнее условие включало 2-10. Сейчас нагрузка через 2-17 перенесена в этап 5 вместе с 5-02; 1-10, 2-07 и прочие условия карточки 2-01 сохраняются, этот отчёт gate не открывает.
- **2-03:** защищённый сертификат CP и его инвалидирование late producer, знаковые mappings, SQL proof из семи аргументов, ACL, типизированный seed producer и проверки под настоящими ролями. Путь миграции journal в 2-03 не добавляется.
- **3-01 / 3-02 / 3-03:** настоящий DDL/RowBinary checkpoint с записью не реже 5 с; полный непрореженный префикс worker, атомарные H/cursor/counters и права worker; выдача обычного сертификата ledger, независимые CP/hourly readers, предупреждение и прежняя пауза повторных уведомлений при Unavailable, полные права ledger. Новые роли, службы или mirror helpers не вводятся.
- **3-07 → 3-08:** настоящая интеграция восстановления и повторного чтения: начальный checkpoint, отсутствие timestamp, точное происхождение, независимая нормализация CH/ledger на каждом fork до worker min, прежний overlap и сохранение usage. Новый xid 120 после потерянного xid 150 должен обрабатываться. Затем проверяется повторное чтение продукта и RTO; MODEL не заменяет полный RTO.
- **4-07 → 4-08 / 5-03:** общий код, положительные и отрицательные LOGIN/EXECUTE, доверенные локальные fence/IPC/fsync, независимое потоковое хранение доказательств и seed artifacts, сохранение исходного источника, чтение результата CP, seed markers и verify15. Далее переиспользование operator/provider adapter и физические учения. Решения владельца и ресурсные пределы не расширялись.
- **После 2-11:** disposition обоих пунктов принята в ADR-0001; физический enforcement known excluded rollback risk остаётся за 4-09/4-08/5-03/O-1/O-9. BOTH-4h отклонён; допустимы только обе исходные UTC hourly keytables. Соседние задачи этим отчётом не исполняются.

## Проверка инструкций и scope

Выбор исполнителя и границы записи разработчика сохранены. Использован unittest из стандартной библиотеки; зависимости не устанавливались. Коммитов, push и внешних изменений не было. В 2-09 менялись только `spikes/journal-model/**` и этот отчёт. В первом раунде 2-11 дополнительно менялись ADR-0001, data-model и только зависимости/обязательства карточек 2-01/2-10 stage-2. Финальный раунд меняет лишь ADR-0001, data-model, модельные allocator/tests/obligations и этот отчёт; operations README и stage-2 read-only. Перед передачей независимому QA выполнены самопроверка настоящего diff и проверка относительных ссылок.
