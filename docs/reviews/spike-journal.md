# 2-00 — PostgreSQL journal spike

Статус: эксперимент завершён. Все 55 наблюдений валидны: 49 PASS, 6 CONTRADICTED,
0 missing/SKIP. Gate **ADR_REVIEW_REQUIRED**; [машинная проверка](../../spikes/journal/evidence/validation.json)
отделяет полноту эксперимента от подтверждения ADR.
До принятия результатов координатором этот документ не открывает 2-01. Эти 55 bounded
наблюдений не покрывают всё обещание ADR: настоящий downstream restore/dedup по accepted
identity — **NOT_TESTED**, владелец 3-07. Этот integration coverage gap также основание
ADR_REVIEW_REQUIRED, отдельно от шести contradictions и математического seq риска.

Область: только `spikes/journal/**` и этот отчёт, worktree `.worktrees/2-00`, ветка
`t/2-00-journal-spike`, база `017de78`. Продуктовые миграции, ingestion, root Cargo,
CI, ADR и backlog не менялись. Следующий тикет не запускался.

## Что проверено

Единственный полный перечень — [requirements.json](../../spikes/journal/requirements.json);
[таблица ID → evidence и все percentiles](../../spikes/journal/RESULTS.md).
Каждый ID имеет тип `postgres_fact`, `driver_fact` или `prototype_policy`, артефакт,
run ID и проверяемый предикат. `validate.py` не доверяет строке `outcome=PASS`:
неверная версия, отсутствующие данные, ID, precondition, SKIP и неизвестный результат
закрывают gate. Успешное выполнение harness и подтверждение ADR — разные результаты.

Ранние факты PostgreSQL 18.6:

| Наблюдение | Результат и свидетельство |
| --- | --- |
| Видимость/xmin во время SyncRep | PASS: PID 133, xid 792, свежий observer видит 0 строк и xmin=792, другая роль коммитит xid=793; после возврата реплики 1 строка и xmin=794. [Первый опыт](../../spikes/journal/evidence/first-sync.json) |
| `statement_timeout` | CONTRADICTED: эффективные 500 ms отменяют `pg_sleep` в той же сессии, но COMMIT в подтверждённом SyncRep остаётся без wire-ответа после срока. После возврата реплики успешный COMMIT без WARNING. [Опыт](../../spikes/journal/evidence/sync-statement_timeout.json) |
| `pg_cancel_backend` | PASS: успешный COMMIT + WARNING SQLSTATE 01000 при flush реплики позади. [Wire](../../spikes/journal/evidence/sync-cancel.json) |
| terminate / transaction timeout | terminate даёт EOF без ACK; transaction_timeout 500 ms оставляет SyncRep ждать до возврата реплики. [Terminate](../../spikes/journal/evidence/sync-terminate.json), [timeout](../../spikes/journal/evidence/sync-transaction_timeout.json) |
| SQLx 0.9.0 | Query и COMMIT реально выполнялись до drop/timeout; uncertain connection явно выбрасывается, новый checkout имеет другой PID; CancelRequest=0. Positive control обнаруживает настоящий CancelRequest. Backend key bytes не записываются. [Driver](../../spikes/journal/evidence/driver.json) |
| Generic/custom | Generic держит OID-блокировки исторических и будущих отсечённых leaf/index; force_custom — только parent, нужный leaf и индексы. Требуется force_custom_plan. [Locks](../../spikes/journal/evidence/partition-plans.json) |
| DDL и INSERT | CREATE PARTITION OF / обычный DETACH конфликтуют с открытым INSERT и ограничены lock_timeout 1 s, после освобождения retry успешен. Standalone CREATE+ATTACH совместимы; отдельный actor измеряет INSERT, пришедший во время queued/held DDL. [DDL](../../spikes/journal/evidence/partition-ddl.json), [arriving INSERT](../../spikes/journal/evidence/partition-arriving-inserts.json) |
| DETACH CONCURRENTLY | Reader действительно читает parent в REPEATABLE READ READ ONLY. После committed pending DDL ждёт virtualxid без backend_xid; horizon растёт с независимыми xid. Cancel сохраняет pending; FINALIZE завершает, данные целы. [Две фазы](../../spikes/journal/evidence/partition-detach.json) |
| Статистика | Ни CREATE PARTITION OF, ни LIKE+ATTACH не наследуют target=0; leaf показывает NULL (default). После существовавших pg_statistic canary SET STATISTICS 0 + ANALYZE сохраняет строки. Fresh leaf с 0 до данных не собирает их, включая recursive ANALYZE parent. [Каталог](../../spikes/journal/evidence/statistics.json) |

## Ресурсы и измерения

Свой compose, только loopback-порты 26432/26433, proxy 26434, отдельные synthetic
primary/standby/control volumes. Образ PostgreSQL закреплён digest из dev compose;
`.env` не читался. Перед сигналами/мутациями проверяются owner/project labels,
версия и общий system identifier primary/standby. SIGSTOP применяется только к
реальному walreceiver PID своего standby; cleanup возобновляет остановленные свои
процессы и удаляет только свои контейнеры, сеть и тома.

Primary: 3 GiB, shared_buffers 1 GiB, work_mem 4 MB, maintenance_work_mem 256 MB;
standby: 1 GiB / 256 MiB; max_connections=60, max_locks_per_transaction=1024, fsync=on,
WAL compression lz4, max_wal_size=2 GB, checkpoint_timeout=15 min, archive_mode=off.
Слот физической репликации не является частью этого упрощённого fixture; параметр
max_slot_wal_keep_size=4 GB задан. Размещение Docker на одной локальной машине не
проверяет независимость дисков/узлов, WireGuard или production hardware.

Полный seed: 13,824,000 event keys (40 EPS × 96 h) и 4,838,400 business rows
(10% × 7 суток × 2 kid), 50 организаций/400 сред, hourly retention topology и 72 h
вперёд. Реальные таблицы/неуникальные индексы занимают 4,415,389,696 bytes <6 GiB.
Seed — md5-хеши ordinal; новые ID — псевдослучайные SHA-256-derived значения, не UUIDv7.
Нагрузка: 10% pre-existing candidates, равномерно по full historical seed с сохранением
среды; истёкшие по точному W считаются новыми по фактическому lookup. Результаты lookup
используются для insert-if-absent под advisory locks. Business traffic около 10% с двумя kid.

Первые unlimited hourly прогоны сохранены как диагностика: lookup p95 для batch
1/10/100 = 168.40 / 44.05 / 33.88 ms; full-path p95 = 30,076.26 / 50.09 / 43.06 ms.
Batch=1 дал 40,913 success и 19,087 ошибок из 60,000, 454.58 successful EPS с drain.
В original summary поле `achieved_eps_measurement_window` ошибочно называло все
результаты/длину offered window «achieved»; оригинал сохраняется, нормализованные
поля и raw hash приводятся отдельно. Его lookup p95 включает нули для неисполненных
lookup и является консервативной нижней оценкой для этого явно failed профиля.
Ни один unlimited результат не означает capacity acceptance.

Строгая matched-пара выполняется одним frozen release binary с исходным seed,
одинаковой семантикой и ресурсами. received_at берётся от scheduled arrival до queue
и pool; BEGIN позже 2 s запрещён, ACK позже 25 s запрещён, uncertain connection discard
не посылает cancel. Role SHOW: statement=0, transaction=8 s, lock=2 s, force_custom_plan,
synchronous_commit=on; внутри transaction statement=5 s и 0 перед COMMIT. Ступени
queue/pool/advisory/lookup/insert/sync COMMIT и end-to-end считаются отдельно.
Неисполненные lookup не попадают нулями в их quantiles; all-outcome latency и успешные
ACK имеют отдельные p50/p95/p99/max/count. Offered/results/success/reject/unresolved,
успешные EPS внутри window и с drain публикуются отдельно. Любая часть 503 исключает
full performance PASS.

[План](../../spikes/journal/evidence/benchmark-plan.json),
[freeze](../../spikes/journal/evidence/strict-freeze.json),
[seed](../../spikes/journal/evidence/seed.json),
[48 перекрывающихся писателей](../../spikes/journal/evidence/lock-capacity.json).

[Оговорка окружения](../../spikes/journal/evidence/environment-caveat.json): coordination
исключала тяжёлые операции наших 3-00/1-13, но **globally uncontended host не доказан**.
По read-only inspect координатора в 18:53:40 UTC два чужих контейнера стартовали в
18:24:08.52/.70 UTC, внутри strict pair; другие фоновые PG/E2E контейнеры работали
ещё до неё. Чужие имена анонимизированы, контейнеры не трогались. CPU/IO причинность
не установлена: это не объяснение FAIL и не повод пересчитывать или повторять perf.

Строгая пара завершена, одно и то же frozen binary/config; никакой borderline-профиль
не потребовал повторов: все отрицательные профили явно превышают цель, положительный
4h batch=1 имеет большой запас. Последний timed artifact закончился точно
**2026-11-12T18:29:40.845257+00:00**; тяжёлый слот освобождён сразу.

| Topology | Batch | lookup p95 ms | ACK p95 ms | Success / reject | Gate профиля |
| --- | --- | --- | --- | --- | --- |
| hourly | 1 | 135.806 | 2123.459 | 25,687 / 34,313 | FAIL |
| hourly | 10 | 98.024 | 107.478 | 60,000 / 0 | FAIL lookup |
| hourly | 100 | 54.467 | 64.120 | 300,000 / 0 | FAIL lookup |
| 4h | 1 | 6.030 | 16.617 | 60,000 / 0 | PASS |
| 4h | 10 | 212.211 | 339.972 | 60,000 / 0 | FAIL |
| 4h | 100 | 32.564 | 43.186 | 300,000 / 0 | FAIL lookup |

Unresolved=0 во всех измеренных профилях. Exact offered/success EPS внутри window и с
drain, p50/p95/p99/max/count, границы UTC/monotonic и raw samples — в RESULTS/JSON.
Это отрицательный результат для полного профиля B у обеих topology на этой машине,
а не production SLO или утверждение воспроизводимости между прогонами.

[Bounded audit](../../spikes/journal/evidence/benchmark-diagnosis.json) после таймингов:
все 104 индекса active 4h leaf valid/ready и имеют нужные определения, все 274
чувствительные колонки parent/leaf stats=0, ANALYZE cardinality catalog сохранён.
Exact-shape EXPLAIN без ANALYZE использует 25 event Bitmap Heap/Index scans и 43 business
IndexScans с force_custom, будущие leaf отсечены. Накопленные IO/WAL/checkpointer и
resource snapshots сохранены. Checkpoints наблюдались, но корреляция не устанавливает
причину конкретной задержки; track_io_timing=off исключает вывод «IO дешёвый» по нулям.
Дефект отсутствующих индексов/zero targets не обнаружен; tuning и массовый ANALYZE после
результатов не выполнялись.

[Нормализация diagnostic metrics](../../spikes/journal/evidence/diagnostic-normalized.json)
и [redaction manifest](../../spikes/journal/evidence/redactions.json): числовые latency,
counters и times сохранены; exact originals machine metadata лежат в ignored
`spikes/journal/.private-evidence/` до приёмки. SHA256 originals/published и точные JSON
pointers приведены в manifest. Публикуемые sanitized артефакты не называются побайтными
оригиналами. Свои контейнеры, сеть и тома [удалены](../../spikes/journal/evidence/cleanup.json).

## Границы прототипов

Guard/cache/worker/checkpoint/fake sink — исполняемые прототипы политики; продуктовый
процесс и миграции ими не протестированы. Guard role действительно non-superuser,
с pg_monitor, pg_signal_backend и scoped ALTER SYSTEM; pg_signal_backend может
сигналить чужую non-superuser роль — измеренный принятый риск, не DB allowlist.

Cache использует отдельный останавливаемый CP primary, реальный revoke COMMIT и одну
реальную 60 s границу. TTL идёт от SEND, slow body перепроверяется к received_at;
unknown=401, read error/timeout и backend expiry при outage=503. В раннем артефакте
response_at помечен estimated; его нельзя считать наблюдённым timestamp.

LSN tests используют actual flush<L: locally visible marker, duplicate 2 s→503,
worker sink=0 до release, затем success; NULL не разрешает barrier. Explicit degraded
ветка исполняется отдельно и намеренно допускает bypass. SECURITY DEFINER helper имеет
NOLOGIN owner pg_monitor, фиксированный search_path с pg_temp последним, PUBLIC EXECUTE
и TEMP закрыты; настоящие ingest/worker LOGIN не получают pg_read_all_stats.

Watermark prototype исполняет T_k/X_k/h/cursor/processed_until, включая пустые циклы:
ранний xid unrelated роли держит границу; после release все строки обработаны перед
ростом watermark.

Исторический `promote.json` сохранён как результат запуска, но его прежняя fake-sink
часть ошибочно заполняла sink до max(CH, ledger), а identity включала cursor. Эти поля
**не принимаются как доказательство downstream dedup или корректной policy**. Реальные
PG факт promotion/sequence и записанные `(txid, seq, accepted_at, marker)` не изменялись.
[Исправленная offline sidecar](../../spikes/journal/evidence/promote-replay-policy.json)
ссылается на SHA256 исходного файла и использует только опубликованный suffix seq 3…6;
для более ранних двух строк хранит лишь opaque prefix count=2, timestamps не изобретает.
Две независимые карты CH/ledger изначально содержат suffix только до своего checkpoint;
replay идёт от числового min, дважды, и проверяет ordered selection и точное membership
каждого consumer. CH checkpoint=2 добавляет 4, CH=4 добавляет 2; ledger — наоборот.
Identity явно синтетическая `(environment, source=2, event_id=recorded marker, recorded
accepted_at)`; txid/seq — отдельный cursor. Pure counterexample с поздним cursor
обнаруживает пропущенные rows у каждого consumer, changed cursor не меняет accepted
identity. Это **offline prototype policy PASS**, а настоящий ClickHouse/ledger
restore/dedup **NOT_TESTED**, владелец 3-07. Sidecar не является новой runtime репродукцией.

## Решения и передачи

Исходный консилиум (architect, security, QA/measurement), два раунда: профиль B с полным seed и измерениями 60/60/300 s после 60 s warmup — единогласно. Граничные случаи: 80–100% цели либо существенная изменчивость/рост queue → affected profile 3×300 s; явный failure сохраняется и ведёт к сравнению 4h без трёх одинаковых неуспешных повторов. Это уточнение внесено до timed baseline.

После обнаружения отсутствовавших intended deadlines второй выбор: strict matched
hourly/4h — architect+security, 2:1. QA предпочёл закончить negative investigation без
capacity acceptance. Принято большинство: одинаковые binary/config/seed и реальные
таймауты дают проверяемую основу. Оригинальные отрицательные измерения сохраняются.

Для координатора до 2-01: пересмотреть ADR-0001 из-за statement_timeout и failed
полного профиля B как hourly, так и 4h; принять решение по 4h с учётом strict результатов и локальных ограничений.
Не приписывать early failure внешней нагрузке без измерений. Для 2-01: явный stats=0
на parent и каждом leaf до первых данных, force_custom_plan, окончательные migrations/
role grants/guard lifecycle и intended-deadline performance на конечном продукте.
Для 3-02/3-03/3-07: реальные worker/ledger/CAS и настоящий downstream restore replay.
Для 4-08/5-03: полный promote CP+journal, fencing инфраструктуры, ресурсный restart,
registry/auth/salt процедуры, независимые узлы и сетевые отказы.

### DESIGN FINDING — нет доказанной универсальной уникальности seq

Это математический вывод, **не runtime reproduction**. Реальный PROMOTE_SEQUENCE
остаётся PASS для известного вектора: old issued max=7, standby B=33, первый новый
seq=1,000,000,034, epoch=2 и timeline=2. После подтверждённого fencing остановленный
walreceiver получает TERM→CONT; его PID выходит, lost local tail=0 ещё до promote.

ADR §4 задаёт setval(B+10⁹), затем первый nextval = B+10⁹+1. Если изолированный old
primary до fencing уже выдал **B+10⁹+1**, новая выдача совпадает. В ADR нет enforced
bound max(old issued)≤B+10⁹. EPS/retention не ограничивают число выдач sequence за
неограниченный disconnect, включая allocations откатившихся транзакций. Fencing
останавливает дальнейшие old writes, но не делает такой bound истинным для прошлых.
Следовательно, тест подтверждает конкретный вектор, а безусловное claim уникальности
между timeline требует отдельного решения архитектора до 2-01. Дополнительных setval
экспериментов или нового алгоритма в spike не вводилось.

## Воспроизведение и инструкции

Точные команды и порядок — [README](../../spikes/journal/README.md).
Фактически пройдены locked standalone build/test (Rust unit tests: 0; runtime suite —
55 наблюдений), rustfmt --check, clippy -D warnings, Ruff format/check, Python compile
43 модулей без bytecode writes, 35 pure validator/preservation/CLI/replay tests и все локальные
report links. Validator возвращает ожидаемый exit=2: harness_success=true,
0 invalid, 6 contradicted; это не замаскированный зелёный gate.

Опубликованы systematic raw samples по `raw_sample_stride` в каждом JSON: обычно
каждый N-й результат в порядке сбора завершений, до примерно 1000 samples на run;
для короткого warmup batch=100 stride=1 сохраняет все 600. Все quantiles/counts вычислены
по полным vectors в памяти, nearest-rank, на запрос; full vectors в файлы не сохранялись.
Published subsample **не позволяет точно восстановить полный p95**. Ошибки strict run
сохранены histogram counts и sampled outcomes; никаких дополнительных performance
прогонов только ради raw completeness не делалось. Точные команды и результаты —
[verification.json](../../spikes/journal/evidence/verification.json).
Phases выполнялись отдельно; монолитный `run.py full` на fresh fixture целиком не
запускался, и такого claim нет. При завершающем fresh audit выявлен bootstrap defect:
0644 bind-mounted `replication.sh` всё же проходил container `test -x`, entrypoint
выбирал exec и получал `/bin/bash: bad interpreter: Permission denied`. Гипотеза
set-u leakage не была наблюдаемой причиной. [Exact failure](../../spikes/journal/evidence/fresh-bootstrap-failure.json)
и [исправление/provenance](../../spikes/journal/evidence/bootstrap-correction.json) сохранены.
Скрипт теперь читается явным image `/bin/bash` вне init directory, options изолированы
subshell; SQL проверяет HBA rule. Исправленный fresh start и [audit](../../spikes/journal/evidence/privilege-audit.json)
PASS: pg_hba_file_rules подтверждает точную прежнюю запись, unauthorized имеет schema
USAGE, но function EXECUTE запрещён; реальные ingest/worker проверяют helper/non-privileged
stats/TEMP. Новый cluster system ID записан отдельно и не приписывается старым benchmark.
Effective rule и performance SQL/config прежние; perf повторно не запускался.

Полный git diff --check пройден без исключений. Два Docker log представлены lossless
JSON wrappers: original_text сохраняет исходные newlines/trailing spaces в escaped форме;
round-trip bytes и original SHA256 проверены, исходное содержимое не нормализовалось.

Root `scripts/ci.sh` не запускался: он разделяет чужой compose/ресурсный слот и не
проверяет изолированный spike.

Остальных waivers нет.

## Исправления независимого ревью

| Finding | Исправление | Pure проверка |
| --- | --- | --- |
| F1 — full CLI превращал expected exit2 в exit1 | full возвращает status validator, main передаёт его sys.exit | test_run: 0/1/2, cleanup до validate |
| F2 — неполный split recipe | единственный complete рецепт ведёт в shared run.py full, включая lock_keys/capacity/reset/audit/sanitize | test_run проверяет exact phase/query ordering; монолитный runtime не заявлен |
| F3 — неверные seed consumer и replay identity | исправленная offline policy и sidecar/sourceSHA, независимые карты, accepted identity отдельно cursor | test_replay_policy: оба checkpoint порядка, wrong later cursor, identity при changed cursor |
| F4 — benchmark gate игнорировал instability/repeats | независимый classifier, exact topology/phase/window/freeze, warmup и обязательные 3×300 s файлы | test_benchmark_acceptance: missing/failed repeats, instability, wrong phase/topology/freeze |
| F5 — idle backend + ACK проходили timeout | только подтверждённый SyncRep без readable wire после deadline либо EOF без ACK; строгие cancel/statement preconditions | test_review_guards: false ACK/idle, post-release warning, missing SyncRep, FATAL/EOF |
| F6 / QA — evidence overwrite/provenance | bytes архивируются до parse, partial JSON сохраняется; будущий exact freeze SHA/runID, legacy same-binary candidates помечены ambiguous | test_preservation: same-binary new setup, partial JSON, missing exact freeze fail closed |
| F7 — substring versions/unknown status/vacuous DDL | exact supported version forms, positive integer run ID, known aggregate status, exact nonempty DDL inventory | test_review_guards: corrupt versions/outcomes/IDs, empty/partial cases |
| Parent — trailing raw log whitespace | lossless escaped JSON wrappers вместо TXT, original SHA и byte roundtrip | сравнение decoded bytes с Git 9b4bbd8; полный diff --check без исключений |
| Parent — обещание ADR шире fake policy | отдельный NOT_TESTED integration coverage gap 3-07 в report/matrix | validator сохраняет ADR_REVIEW_REQUIRED; реальный downstream не заявлен |

Все эти post-review проверки — offline/pure; Docker, БД и performance не запускались.
Исторические numerical measurement artifacts и исходный frozen reference не переписывались.

Дополнение к CLI gate: exit code теперь определяется непосредственно по gate
(INCOMPLETE→1, ADR_REVIEW_REQUIRED→2, PASS→0), поэтому coverage-gap-only verdict
без contradicted IDs также не выдаёт ложный exit0. Pure CLI regression включает этот случай.

Offline replay inventory требует две разные, точно swapped пары checkpoint 2/4;
дублированный первый case больше не подменяет ledger-behind сценарий. Pure duplicate
case regression отклоняет такую подмену; исторический source и sidecar не менялись.

## Приёмка 2-00 координатором

Эксперимент принят и влит через `--no-ff`, merge `cbbd938`. Финальный HEAD исполнителя `6a15dad`; свежие независимые QA и ревьюер завершились PASS без находок. Координатор проверил область всех 157 файлов, точные trailers трёх коммитов, чистый worktree и полный diff; повторил 35 pure tests (35 PASS) и read-only validator (exit=2, 55 valid, 0 INVALID, 6 CONTRADICTED, ADR_REVIEW_REQUIRED). Проверены 29 локальных ссылок отчёта, SHA256 и побайтовая эквивалентность двух lossless log wrappers их оригиналам из `9b4bbd8`. Новых нагрузочных прогонов при приёмке не было.

Это приёмка исследовательского тикета с отрицательным результатом, а не подтверждение готовности ADR или production. 2-01 остаётся закрыт. Пересмотр предпосылок передаётся в отдельный 0-37; настоящая downstream-интеграция остаётся NOT_TESTED, владелец 3-07. Других исключений нет; push, deploy и owner-gated действия не выполнялись.
