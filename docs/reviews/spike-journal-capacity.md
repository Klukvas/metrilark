# 2-10 Bounded hourly capacity — ЭТАП 1

> Примечание: сырые результаты прогонов (каталоги `results/`) хранятся вне репозитория; пути к ним в этом документе остаются идентификаторами доказательств.

**Итог: STOP `ADR_REVIEW_REQUIRED`; capacity `NOT_TESTED`; 2-01/2-07 CLOSED.**
Цель 1000 EPS предварительная, O-7 не подтверждён. Ни один timed B1/B10/B100 профиль
не запускался. Положительного healthy physical proof нет; никакой второй candidate,
новый ресурсный бюджет, ослабление W/SLO или автоматическое продолжение не применялись.

Источник требований: текущая карточка 2-10, frozen `af7c555:docs/backlog/stage-2.md` 2-08
от «Bounded design/council preflight» до конца и ADR-0001 §5 после 2-11.
Старые отрицательные результаты 2-00/2-08 и MODEL не заменяют наблюдения этого прогона.

## Статус пунктов 1–6

| № | Статус | Реально получено / остаётся |
| --- | --- | --- |
| 1. Отдельный стенд | PREPARED / OBSERVED | `metrilark-spike-journal-210`, 27432/27433/27434, собственные тома; sync primary/standby. 3 GiB / 1 GiB / 256 MiB, 48 одновременно открытых writer-транзакций, locks=1024. Docker 5 CPU и effective MemTotal=10,697,711,616 B; номинальное Desktop setting 10 GiB не прочитано. Обе keytables UTC hourly, без DEFAULT; force_custom_plan. |
| 2. Полный корпус | PASS для corpus evidence | 13,824,000 event + 4,838,400 business; 400 env / 50 org, original-v1 distribution/two kids, не UUIDv7. 1358 stats=0 targets на parents/всех leaves до первой вставки. Реальная загрузка+topology 78.698 s; весь seed/ANALYZE/count/hash этап 168.309 s. Полные хеши повторно совпали после diagnostics. |
| 3. Один candidate | PASS для ограниченного diagnostic | Два сохранённых diagnostic revision, 7.148 s и 9.020 s активного исполнения, в одном окне <30 min. Первый revision сохраняется; v2 добавил mixed tuples, UUID normalization и positive atomic commit. Integer µs W−ε/W/W+ε, strict upper, env/dimension isolation, tuple dedup/type rejection, required stored-kid mismatch, fresh RC и atomic commit/rollback проверены. Это не capacity PASS. |
| 4. Healthy physical | **FAIL / NOT_PROVEN → STOP** | 48 overlap/drain, две реальные expired leaves, actual DETACH/DROP/COMMIT, native inventory с heap/ALL indexes/TOAST, primary/standby readback. На primary через 115.382 s сохранялись восемь **нулевых** файлов; strict ENOENT не выполнен. Dispatch от исходного due, полный reader invariant, retired-kid cut, native FINALIZE/restart и bounded forward-work coexistence не доказаны. |
| 5. Freeze/classifier | PREPARED_BLOCKED | SQL/source/config/resources/release binary/full-seed/run IDs/phase plan/classifier hashes сохранены в preparation freeze. Статус не `FROZEN_BEFORE_PERFORMANCE`: нет положительного physical proof и independent native acceptance. Release binary только version-tested; performance code не выполнялся. |
| 6. Guarded launcher/raw | **NOT RUNTIME-READY** | `run_frozen.py` сверяет local frozen hashes и fail-closed отказывает; полный raw diagnostic сохранён. Будущие full vectors/monitor/classifier paths подготовлены, но end-to-end load, effective live preflight/seed eligibility, guard/reaper и telemetry completeness не приняты runtime-проверкой. |

## Корпус и SQL

Seed manifest фиксирует UTC base `2026-11-13 21:00:00+00`, original-v1 prefixes `event_`, `fp_`, `business_`, `original_`, 40 event EPS ×96h и 4 business EPS ×168h ×2 kid. Traffic generator сохраняет 10% existing candidates и исходное business distribution/two tags; это описание предложения, не доказательство 10% фактических duplicate hits у состарившегося seed.

Полный canonical CSV stream прочитал 2,435,788,800 event bytes и 861,235,200 business bytes:

- event SHA-256 `b38562c8fb8e69fa333fa4088d6eaf183d1c1f821020aefd7dea517e26bb8a4a`;
- business SHA-256 `4722f8bab1c0f234f8ca5ead4fe368303a1a4ffdd1112beb4406b6aefba23614`;
- combined SHA-256 `7c979ab8373192f679fe1b91791ad580cf8164d6181538dd0ff20a617d4da398`.

Повторное полное чтение подтвердило те же хеши и финальные counts `13824000|4838400|0` (journal пуст). Состав данных не менялся: дополнительные equivalence leaves откатывались, committed synthetic fixtures удалялись по точным ключам, physical expired leaves были отдельными. Полный raw сохраняется локально под ignored `results/stage1-20261113/raw/`; manifests и summaries отслеживаемые. Исходные history directories/reports immutable.

Business candidate dedup/JOIN использует только `(environment_id,name,bk_tag)`, без stored-kid
predicate. В обязательном векторе input X с provenance kidB находит persisted X/kidA;
второй live tag Y≠X сохраняется и также находится. Native тесты дополнительно проверили
source_class/name mismatches, mixed tuples, env isolation, UUID normalization до DISTINCT,
NULL/ragged/type rejection. Advisory contention наблюдался как `Lock/advisory`; после COMMIT
победителя проигравший получил свежий RC snapshot. Native locks зафиксированы; отдельный
rollback дал `0|0`, committed keys+journal — `1|1`.

Планы v2, одиночный `EXPLAIN ANALYZE`, execution ms (не p95 и не нагрузочный профиль):

| Таблица | Batch | ANY original | Единственный UNNEST candidate |
| --- | ---: | ---: | ---: |
| event | 1 | 1.104 | 1.290 |
| event | 10 | 2.691 | 7.253 |
| event | 100 | 6.071 | 432.310 |
| business | 1 | 1.764 | 1.793 |
| business | 10 | 2.100 | 3.747 |
| business | 100 | 4.244 | 634.905 |

Diagnostic v2 содержит cases и planning time; полные JSON plans находятся в raw. В v1 B100 candidate 257.165/410.960 ms также сохранены. Числа не скрываются и не объясняются чужой нагрузкой; нового SQL candidate/tuning не было. Они не классифицируются как capacity baseline.

## Реальная физическая проверка и граница

Native summary, assessment и raw `physical-native.json` сохраняют реальные шаги. Первый attempt остановился до DDL на немедленном drain assertion: socket close ещё не означал исчезновение backend из `pg_stat_activity`. Этот факт записан в `native-attempt1.json`; исправленный diagnostic проверял actual backend disappearance под absolute 8s drain cutoff.

Наблюдались 48 одновременных writer-транзакций с PID/backend_start и role transaction8s,
lock2s, statement0→LOCAL5→0. Максимум received-after-body→BEGIN response =137.297 ms,
до последнего dedup READ =173.157 ms. После socket close выполнен отдельный native poll
backend exit; ACK/EOF не использовались как доказательство окончания SyncRep. Это finite
fixture observation, **не** universal bound всех writers/in-flight requests.

External NTP authority `time.cloudflare.com` дала offset interval `[-40958,28508] µs`;
primary/standby UTC samples привязаны к host brackets. Это точечное наблюдение, не
доказательство непрерывной clock error за весь lifecycle. Дополнительная clock reserve
не разрешает skew>1s.

Обе expired leaves имели одинаковый due `2026-11-13T20:01:00+00:00`; их обслуживание
началось примерно через **6016.245 s** после due. Поэтому 158.150 ms actual advisory queue
за предыдущим fixture round **не** доказывает dispatch≤1min. Early DROP не выполнялся:
обе leaves уже полностью прошли W+guard. DETACH заняли 4.427/1.561 ms, committed DROP
подтверждены, fence `2/4DDC8B0` replayed и catalog readback standby вернул NULL/NULL.

Inventory включал heap, lookup index, TOAST и TOAST index каждой leaf, с fork/segment
проверкой. После DROP и через 115.382 s на primary оставались 8 **zero-byte stubs**;
на standby все эти paths отсутствовали. Это native negative strict physical-absence
witness; он **не доказывает retained plaintext**, secure wipe WAL/диска или недоступных
носителей. CHECKPOINT, новый privilege/actor или смена checkpoint_timeout для получения
положительного результата не добавлялись.

Формальная политика остаётся `60 width +1 guard +≤1 dispatch +≤25 round +≤1 standby
+1 clock reserve =89min <90min`, запас ровно1min. При 2×11min waits остаётся **3min всего**
на catalog/FINALIZE/retries/DROP/COMMIT/verify. В diagnostic partial short-work counter
2.871s учитывает DROP и post-DROP probes, а не независимо все короткие действия; общий
native diagnostic занял6.367s. Нельзя подставить частичный counter или measured lock wait
вместо недоказанных policy terms. Actual healthy W+89min bound **NOT_PROVEN**.

Persisted absolute round deadline и non-renewal synthetic tests подготовлены; native
interrupted DETACH/FINALIZE, полноценная restart recovery, old-round due prioritization
и bounded forward72h/alert48h coexistence не продемонстрированы. Retired-kid fence всех
writers/in-flight, max-old-accepted inventory и неравенство
`max-old-accepted_at+7d+89min < rotation_at+7d+4h` **NOT_PROVEN**. Правило destruction
«не раньше 7d+4h после ротации» сохранено; наличие unknown не стало erasure success.

## Freeze, проверка и дальнейший запуск

Preparation freeze v2 фиксирует release binary, SQL, Rust/Python, Cargo.lock, compose, shell bootstrap, `.gitignore`, full-seed/evidence hashes, resources, IDs и independent classifier. Status `PREPARED_BLOCKED_ADR_REVIEW_REQUIRED`, ready=false. Binary сохранён в `spikes/journal-capacity/target/release/journal-spike`; source build inputs и exact command в manifest. Build успешен с nonfatal `rust-objcopy` missing `libLLVM.dylib` stripping warning; version command реально выполнялся. Load paths не проверены runtime.

`python3 spikes/journal-capacity/run_frozen.py` и `--execute-stage2` должны завершаться
exit2/BLOCKED при текущем freeze. Отдельного performance GO нет; O-7 остаётся unconfirmed как metadata. До решения действует разрешённый расчётный конверт 0-01 offered1000EPS; подтверждение O-7 не является дополнительным approval gate.
Launcher не является принятым stage2 runner: effective config/live full-seed eligibility,
actual guard/reaper, cancellation/discard negative paths, monitoring и все профили требуют
отдельной разрешённой runtime-проверки. Состарившийся seed нельзя объявить готовым только
по совпадающим physical hashes.

Лимит **всего эксперимента**, не каждого профиля: 3300s =3×60s warmup +60/60/300s measured
+max9×300s repeats, то есть ≤55min offered work. Drains дополнительно; classifier допускает
≤30s на phase, максимум15 phases. Только stable borderline lookup16–20ms / ACK или
scheduled-result160–200ms требует всех трёх300s PASS affected profile. Explicit FAIL
terminal; новые profiles/repeats для спасения результата не запускаются. Никакой текущий
результат не разрешает этот stage2 запуск.

Проверено: `pytest -q spikes/journal-capacity/tests` —19PASS; ruff0.14.8 check —PASS;
`cargo fmt --check` —PASS; `cargo build --release --locked` —PASS с указанным warning;
`compileall` —PASS; compose config —PASS. Synthetic tests покрывают thresholds, full-vector
counter validation, partial/errors/unresolved/drop, terminal instability/queue growth,
borderline3-repeats/no rescue, 3300s total, absolute deadline/non-renewal, typed inputs и LSN.

Коммитов, push и внешних изменений не было.

Остаток: только собственные services остановлены, собственные volumes сохранены
(primary6.2G, standby6.0G, control47M), существующий image не удалялся. Binary/build cache
около312MiB и raw около10MiB сохранены. Перед heavy steps свободное место проверялось;
в конце около591GiB. Это осознанный residue для review, не освобождённый/готовый stage2 стенд.

## Исправление guard v2

После primary review удалён только ошибочный mandatory O-7 approval gate. Physical/native
review/performance GO и статус NOT READY сохранены. Focused selftest подтверждает: только
`owner_o7_confirmed=false` при выполненных реальных gates не вызывает отказ; все четыре
реальных отсутствующих gate по-прежнему дают BLOCKED. Текущая проверка —20PASS.

Исходные `preparation-freeze.json` / ID `journal210-stage1-20261113` и `guard-refusal.json`
не изменены. Новые `preparation-freeze-v2.json` / ID `journal210-stage1-20261113-v2` и
`guard-refusal-v2.json` фиксируют исправление. В v2 current wrapper/test hashes обновлены,
а release binary и его исходные build-input hashes сохранены: Rust/Cargo inputs не менялись,
повторной сборки не было. Ресурсные/runtime observations скопированы из v1 с явной provenance;
остановленные services не читались и не запускались. Нагрузки/DDL для этой revision не было.

## Решение 2-12

Консилиум (архитектор, security, ведущий) единогласно принял (а) и (ii);
норма и обоснование — [ADR-0001 §5](../adr/0001-durable-ingestion-log.md#5-ключи-дедупликации)
и [«Проверка»](../adr/0001-durable-ingestion-log.md#проверка). Завершение — физическое
освобождение данных после committed DROP heap/всех indexes/TOAST/TOAST index:
каталог пуст, полный inventory до DROP проверен; primary — все ENOENT, кроме допустимого
сегмента 0 main fork с `st_size=0`/`st_blocks=0`; reachable standby после replay commit/fence
LSN — все ENOENT ≤1 мин. Unlink tombstone вне privacy-границы/round, >2×`checkpoint_timeout`
даёт алерт 4-08. CHECKPOINT/`pg_checkpoint`/ожидание checkpoint не добавляются;
W+89min, ресурсы, SLO и цели нагрузки не меняются. Прежнее «физическое отсутствие»
заменено по особому мнению security; secure wipe освобождённых блоков/WAL/backup и
недостижимых носителей не обещается. **Этап 1 по старой формулировке остаётся FAIL**, без
ретроспективного PASS; положительный healthy proof ещё предстоит.

Candidate B (hourly UNNEST JOIN) закрыт STOP до timed load по раннему EXPLAIN B100
432/635 мс против ANY 6,1/4,2 мс при цели lookup p95 ≤20 мс. Preparation freeze v1/v2,
статус `PREPARED_BLOCKED` и все исходные числа остаются неизменным evidence; timed load
не было. Один candidate/no ex-post tuning остаётся правилом замороженного timed experiment;
пересмотр через ADR и консилиум не разрешает автоматический следующий вариант.

В будущий **2-13**, который заведёт координатор, переданы диагностика B100 ≤30 мин на
сохранённых томах `metrilark-spike-journal-210`, tracked EXPLAIN (ANALYZE, BUFFERS, SETTINGS,
FORMAT JSON), CPU-арифметика B1/10/100 и проверка гипотез NL B×97/169 leaves, join-оценок
со stats 0 и STABLE-границ/pruning/locks. Затем консилиум ≤2 круга выбирает через ADR
ровно один последний candidate C с новыми equivalence-векторами и неизменными privacy
ограничениями либо STOP/эскалацию владельцу. После C — заново этап 1 2-10, новый freeze,
этап 2; при FAIL C — STOP и вопрос владельцу. **2-01/2-07 CLOSED**. Этот раздел фиксирует
решение и передачу, не новый запуск; исходный отчёт и evidence выше не переписаны.

## Диагностика 2-13

**Диагностический запуск PASS; производительность под нагрузкой NOT_TESTED; кандидат C не выбран.** [Диагностический скрипт](../../spikes/journal-capacity/diagnose_c.py) на сохранённом стенде выполнил 24 блока: в каждом один первый прогон и 20 тёплых. Сохранены **504 логических прогона и 1008 физических EXPLAIN JSON** в 24 файлах полных планов. Полный отчёт дополнительно содержит времена первого прогона. Сводка хранит входные данные, проверки эквивалентности, метаданные, блокировки, опросы CI и ссылку на точный сохранённый исходник запуска.

Запуск `2026-11-13T23:03:37Z` → `23:04:22Z`: **45.272 с общего времени, 0.917 с ожидания CI,
44.354 с активной диагностики** <1800 с. Выполнен `compose start` без пересоздания,
после него — ожидание `metrilark-ci=0`. Перед каждым блоком и после него выполнялся
опрос, во время измерений — мониторинг каждые 2 с. Все опросы показали 0 контейнеров CI;
блоков, загрязнённых CI-нагрузкой, нет. Это тишина по заданному критерию CI:
остальная машина не была свободна. Во время запуска ведущий видел
`metrilark-1-16-council-pg`; влияние другой нагрузки не изолировано.
Чужие контейнеры не трогались. Запрос `count(*)` для метаданных заранее прогревает кеш;
первый прогон блока не гарантирует холодный кеш.

Значение `received_at=2026-11-13T21:00:00.123457Z` зафиксировано как seedbase+123457 мкс.
Границы рассчитаны точной целочисленной арифметикой: окно event — 96 ч, business — 168 ч;
нижняя граница включена, верхняя строго `<received+1h`. B означает ровно B входных
кортежей поиска. При B1 используется одно окружение, при B10/B100 — четыре.
ANY выполняет соответственно 1/4/4 физических запроса на логический поиск, UNNEST — один.
Время планирования и выполнения суммируется по физическим запросам каждого логического
прогона **до** расчёта медианы и p95.

### Время тёплых прогонов и оценка доли CPU

Для каждой строки `qps=1000/B`. Оценка CPU в ядрах равна
`median(per-run Σ(planning+execution)ms)×(1000/B)/1000`, доля 5 CPU — `cores/5×100%`.
Это оценка по затраченному времени, а не измерение CPU или производительности под нагрузкой.
O-7 не подтверждён, цель 1000 EPS предварительная. Таблицы event и business измерены отдельно;
числа не являются совместным нагрузочным измерением. Общий p95 рассчитан по сумме времён
каждого прогона, а не сложением p95 планирования и выполнения. Медиана и p95 получены
по 20 тёплым прогонам; p95 — 19-е значение в отсортированной выборке.

| Таблица | B | SQL | Запросов/с | Планирование: медиана/p95, мс | Выполнение: медиана/p95, мс | Сумма: медиана/p95, мс | Оценка CPU, ядер | Доля 5 CPU, % |
|---|---:|---|---:|---:|---:|---:|---:|---:|
|event|1|any|1000|1.897/2.075|0.674/0.900|2.579/2.830|2.5795|51.59|
|event|1|unnest|1000|2.010/2.376|1.017/1.427|3.062/3.568|3.0625|61.25|
|event|1|any_tsparam|1000|0.927/1.058|0.457/0.563|1.398/1.597|1.3985|27.97|
|event|1|unnest_tsparam|1000|1.092/1.185|0.642/0.723|1.737/1.853|1.7370|34.74|
|event|10|any|100|5.784/6.141|2.756/2.877|8.549/9.047|0.8549|17.10|
|event|10|unnest|100|2.095/3.063|3.026/4.212|5.099/7.411|0.5099|10.20|
|event|10|any_tsparam|100|3.221/3.937|2.574/3.044|5.775/6.981|0.5775|11.55|
|event|10|unnest_tsparam|100|1.126/1.536|2.579/3.694|3.636/4.967|0.3636|7.27|
|event|100|any|10|7.101/7.583|8.312/8.791|15.373/16.477|0.1537|3.07|
|event|100|unnest|10|2.241/2.446|196.448/204.336|198.719/206.473|1.9872|39.74|
|event|100|any_tsparam|10|4.161/4.292|7.357/7.801|11.538/12.080|0.1154|2.31|
|event|100|unnest_tsparam|10|1.185/1.241|179.824/184.226|181.045/185.396|1.8104|36.21|
|business|1|any|1000|2.716/2.912|0.728/0.881|3.444/3.712|3.4445|68.89|
|business|1|unnest|1000|3.373/3.797|0.823/0.902|4.194/4.670|4.1935|83.87|
|business|1|any_tsparam|1000|1.820/2.059|0.620/0.725|2.420/2.758|2.4195|48.39|
|business|1|unnest_tsparam|1000|2.059/2.384|0.740/0.811|2.807/3.244|2.8070|56.14|
|business|10|any|100|10.551/11.389|3.245/3.587|13.785/15.087|1.3785|27.57|
|business|10|unnest|100|3.431/4.901|2.569/3.598|6.015/8.499|0.6015|12.03|
|business|10|any_tsparam|100|7.175/7.931|3.185/3.696|10.406/11.833|1.0406|20.81|
|business|10|unnest_tsparam|100|2.236/3.032|2.556/3.728|4.770/6.779|0.4770|9.54|
|business|100|any|10|12.076/12.544|6.155/6.403|18.189/18.900|0.1819|3.64|
|business|100|unnest|10|3.434/3.516|379.944/398.222|383.389/401.823|3.8339|76.68|
|business|100|any_tsparam|10|9.158/11.041|7.181/8.018|16.389/19.268|0.1639|3.28|
|business|100|unnest_tsparam|10|2.207/2.310|347.477/352.628|349.642/354.879|3.4964|69.93|

### Что показали планы

**Гипотеза 2 подтверждена частично (PARTIAL).** Операторы timestamptz±interval действительно
STABLE. Исходный SQL не отсекает партиции при планировании и даёт 71 startup
`Subplans Removed`; tsparam отсекает 71 партицию при планировании и 0 при старте выполнения.
Число блокировок листовых таблиц и индексов event меняется 169+169→98+98,
business — 241+241→170+170; дополнительно остаются две блокировки родительских объектов.
Время планирования B1 ANY: event 1.897→0.928 мс, business 2.716→1.820 мс;
прежний диапазон 3.6–7 мс не универсален. Для B100 ANY планирование логического поиска
занимает 7.101→4.161 мс / 12.077→9.158 мс — это сумма четырёх физических планов.
Одна замена границ не устраняет замедление B100 UNNEST: общий тёплый p95
составляет event 206.473→185.396 мс, business 401.823→354.879 мс при цели 20 мс.

**Гипотеза 1 подтверждена частично (PARTIAL).** Все UNNEST используют Nested Loop:
`Append loops=B`, число проходов по листовым партициям — B×98/170;
для B100 это 9800/17000. Смены стратегии соединения не наблюдалось.
Из-за смещения 123457 мкс верхняя граница пересекает ещё начало пустой p1,
поэтому фактически остаются 98/170 партиций, а не 97/169 при границах ровно по часу.
Оценка NL для event — 173 строки против фактических 1/10/100;
для business — 1/3/30 против 1/10/100. Stats 0 сохранены, их причинная роль не доказана.
Во всех тёплых планах `shared_read=0`; причинное влияние кеша не изолировано.

Дополнительный факт из полных планов: только B100 UNNEST содержит JIT.
Медиана указанного в планах времени JIT — 183.535/360.034 мс для исходного SQL
(event/business) и 166.896/327.065 мс для tsparam; медиана выполнения —
196.449/379.944 и 179.824/347.478 мс соответственно. Полное замедление нельзя приписать
только проходам по листовым партициям. Проверка с отключённым JIT и причинная проверка
порога стоимости не проводились; настройки не подбирались, новых проб не было.

**Проверка эквивалентности PASS:** 12 случаев с read-only CTE ×4 варианта на W−ε/W/W+ε
и строгую верхнюю границу ±ε, ε=1 мкс. Проверены повторный X и обязательный X/kidB
против сохранённого X/kidA плюс другой живой Y≠X без условия по stored-kid.
Ещё 6 случаев на сохранённых данных ×4 варианта возвращают ровно B одинаковых строк
по сохранённым входным данным. Для обсуждения консилиума `any_tsparam` уменьшает время
планирования и число блокировок: B100 общий тёплый p95 event 12.080/business 19.268 мс
(исходный ANY — 16.477/18.900). Это не выбор C и не нагрузочный SLO.
UNNEST_tsparam быстрее при B10, но B100 остаётся выше 20 мс.
Правок ADR, консилиума, подбора настроек по результатам, 48 писателей или нагрузки
не было. 2-01/2-07 CLOSED, прежний этап 1 FAIL; freeze, цели приватности и ресурсы неизменны.

### История попыток и завершение

История BLOCKED из-за bind2-10 сохранена в attempts, включая прежний раздел этого отчёта. Ведущий до продолжения пересоздал контейнеры с текущими bind-путями; разработчик использовал только start/stop. Первая попытка продолжения в 23:03:01 получила временный EOF при проверке готовности, до SELECT1/EXPLAIN; остановка завершилась с кодом 0. Её исходные результаты, исходник и SHA сохранены отдельно. Повтор после добавления обработки временного EOF в пределах тех же 20 с готовности успешен. SHA256 сохранённого исходника успешного запуска: `25dca243c7d9e7a21ea9cc8b23322e22abde882979c348b193d8c960487db694`. После запуска менялись только аннотации типов и уточнение Optional для mypy; SHA итогового исходника отдельно указан в сводке и не подменяет SHA исполненного. Все три собственных контейнера **exited**, код остановки 0; тома сохранены, CreatedAt всех трёх прежний — `2026-11-13T21:33:07Z`. Окружение и происхождение результатов.

Проверки: selftest/AST/mypy PASS; ruff отсутствует — lint NOT_RUN, зависимости не ставились. Офлайн-проверка ошибки и таймаута остановки подтверждает сохранение FAILED summary с обеими ошибками. Коммитов, push и внешних изменений не было. Полные JSON сохранены для QA.

### Дополнение: JIT-off, один диагностический блок

**PASS диагностики; производительность под нагрузкой NOT_TESTED; кандидат C не выбран.** Новый запуск `2026-11-13T23:29:01.627005+00:00` → `2026-11-13T23:38:14.889398+00:00`: общее время 553.260 с, ожидание CI 541.569 с, активное время **11.690 с <600 с**. Запущены только `any_tsparam_nojit` и `unnest_tsparam_nojit`: event/business × B1/B10/B100, по одному первому и 20 тёплым прогонам. Итого **12 новых JSON-файлов, 252 логических прогона, 504 физических EXPLAIN**. Старые варианты не измерялись повторно.

В каждой EXPLAIN-транзакции: `BEGIN READ ONLY` → `SET LOCAL jit = off` → EXPLAIN с передачей параметров через Parse/Bind → при последнем прогоне снимок блокировок → COMMIT. Во всех 504 физических планах `Settings.jit=off`, поле JIT отсутствует. Фактический SQL и значения связанных параметров каждого блока совпали с соответствующим историческим tsparam-блоком побайтно/по значениям. То же зафиксированное received_at `2026-11-13T21:00:00.123457+00:00`, целочисленные микросекунды, те же B входных кортежей поиска; ANY разбивает B1/B10/B100 на 1/4/4 запроса по окружениям, UNNEST на 1. Ключ поиска business и происхождение тегов двух kid неизменны.

Перед каждым блоком и после него `metrilark-ci=0`. Всего 43 опроса: 18 положительных только при ожидании после старта, затем 25 нулевых; ошибок наблюдения за CI нет. Наблюдатель с периодом 2 с был включён внутри каждого блока; все блоки завершились быстрее 2 с, поэтому отдельных опросов во время измерений не было. Это дискретная проверка заданного CI-критерия, а не доказательство непрерывного отсутствия нагрузки или простоя всего компьютера. Чужие контейнеры перечислены в сводке запуска и не трогались; после запуска оставались metrilark-live-2fb611-* и other-container/other-app-postgres/other-app-redis.

Все числа — сумма времени планирования и выполнения физических запросов внутри одного логического поиска, затем медиана и p95 по правилу ближайшего ранга по 20 тёплым прогонам. Общий p95 вычислен по суммам каждого прогона. Расчётная доля CPU при предварительных 1000 EPS: q/s=`1000/B`, cores=`median(total_ms)/B`, доля 5 CPU=`median(total_ms)×20/B`%. Это оценка по времени выполнения, а не замер загрузки CPU, пропускной способности или SLO; O-7 не подтверждён. Две таблицы замерялись отдельно.

|Таблица|B|SQL|q/s|Planning med/p95 мс|Execution med/p95 мс|Total med/p95 мс|Proxy cores|% 5 CPU|
|---|---:|---|---:|---:|---:|---:|---:|---:|
|event|1|any_tsparam_nojit|1000|0.8655/1.0030|0.4685/0.5550|1.3335/1.5220|1.3335|26.6700|
|event|1|unnest_tsparam_nojit|1000|1.1680/1.3700|0.7150/0.9200|1.9100/2.2900|1.9100|38.2000|
|event|10|any_tsparam_nojit|100|3.4090/3.9490|2.8040/3.3750|6.2315/7.1840|0.6232|12.4630|
|event|10|unnest_tsparam_nojit|100|1.1920/1.3360|2.9425/3.5760|4.1060/4.9120|0.4106|8.2120|
|event|100|any_tsparam_nojit|10|4.0425/4.3760|7.1435/7.3650|11.1420/11.7410|0.1114|2.2284|
|event|100|unnest_tsparam_nojit|10|1.1995/1.4030|10.9250/12.8520|12.1670/14.2990|0.1217|2.4334|
|business|1|any_tsparam_nojit|1000|1.8130/1.9400|0.8140/0.9420|2.6275/2.8860|2.6275|52.5500|
|business|1|unnest_tsparam_nojit|1000|2.1085/2.6940|1.1000/1.3580|3.1935/4.0190|3.1935|63.8700|
|business|10|any_tsparam_nojit|100|7.1220/8.0690|4.1080/4.8880|11.2070/13.0990|1.1207|22.4140|
|business|10|unnest_tsparam_nojit|100|2.4780/3.0380|3.6015/6.1620|6.1205/8.6250|0.6120|12.2410|
|business|100|any_tsparam_nojit|10|8.2465/10.2630|7.3550/8.7730|15.6105/18.5650|0.1561|3.1221|
|business|100|unnest_tsparam_nojit|10|2.1935/2.5260|17.0100/20.8190|19.1195/23.3450|0.1912|3.8239|

**Эффект JIT-off на B100 UNNEST_tsparam:** event: медиана выполнения 179.8240→10.9250 мс (16.46× меньше), общая медиана 181.0450→12.1670 мс; новый общий p95 14.2990 мс; business: медиана выполнения 347.4775→17.0100 мс (20.43× меньше), общая медиана 349.6425→19.1195 мс; новый общий p95 23.3450 мс. По сравнению с сохранённым предыдущим запуском большая составляющая задержки исчезла вместе с указанное в планах время JIT; соединение и отсечение партиций остались прежними. Это проверка с одним изменённым параметром, но сравнение разных запусков с неконтролируемыми кешем PostgreSQL и ОС и другой возможной нагрузкой на компьютер не измеряет точную причинную долю JIT. Business общий p95 **23.345 мс** всё ещё выше 20 мс даже в этой диагностике; нагрузочный SLO и выбор C из этого не следуют. У ANY B100 медиана выполнения исторически7.3570/7.1810 мс (event/business), сейчас7.1435/7.3550 мс: сопоставимого большого падения нет.

**Исходные ANY и ANY_tsparam:** проверены все 12 профилей обеих таблиц/B1/B10/B100, первый и 20 тёплых прогонов, всего 756 физических сохранённых планов. Полей JIT **0**; указанное в планах время JIT milliseconds для каждого профиля **не представлены**, агрегированное значение по тёплым логическим прогонам=`null`. Отсутствие поля не названо измеренным 0 мс и не доказывает само по себе нулевую стоимость JIT.

**Планы/locks/cache:** во всех новых планах представлены 98 листовых партиций event и 170 business; 71 партиция отсечена при планировании, startup Subplans Removed=0; листовых узлов без выполнения нет. У UNNEST остался Nested Loop и B×98/170 проходов по листовым узлам (при B100 — 9800/17000); смены стратегии соединения нет. Связанные границы timestamptz сохранили отсечение при планировании; вычисление границ через STABLE interval и удаление подпланов при запуске не появились. Блокировки в той же транзакции: event — 98 листовых таблиц + 98 индексов + 2 родительских объекта = 198; business — 170 + 170 + 2 = 342. Во всех тёплых логических прогонах shared_read=0. Первый прогон — первый наблюдаемый запрос блока с неконтролируемым кешем; предварительный сбор метаданных через count(*) прогревает кеш. Первые суммы и все планы сохранены отдельно от тёплых прогонов; теста с холодным дисковым кешем нет.

**Новая проверка эквивалентности PASS:**12 граничных случаев с read-only CTE × 2 новых варианта (W±1µs/W и upper±1µs/upper), повторный входной X и X/kidB против сохранённого X/kidA, другой Y≠X; ещё 6 случаев B1/B10/B100 на сохранённых данных × 2 новых варианта. Исполнялся тот же фактический SQL с заменой таблицы на CTE, в `BEGIN READ ONLY; SET LOCAL jit=off`; результаты сравнены с результатами ANY/ANY_tsparam из исходного коммита по тем же входным данным и совпали точно, число найденных сохранённых строк равно B. Старые результаты не перезаписывались и не вычислялись заново.

Перед compose start проверены ровно 3 остановленных собственных контейнера project210, метки, сервисы, образы и память, прежние 3 тома и подключения файлов только для чтения текущего worktree2-13. Только compose start; в finally остановлены только проверенные идентификаторы, код остановки 0, все 3 контейнера exited. Полные результаты volume inspect до и после совпали, включая CreatedAt `2026-11-13T21:33:07Z`. Число строк 13,824,000/4,838,400, все 1358 строк с statistics-target=0 и остальные метаданные совпали с историей и до/после. Не было изменений данных, статистики и индексов, DDL, seed, ANALYZE, VACUUM, установки расширений, нагрузки или 48 писателей. HEAD перед запуском `870856a5d860b4d3196cfb8cbf1b90e56fce7a73`; коммитов, push, изменений веток, индекса, ссылок или stash, внешних записей и следующей задачи нет.

SHA256 исполненного и итогового исходника одинаковы: `792a1e84328730353d6b38cb54860edda1bebe6ce0bd94f0a9d403b1f1c07514`; после запуска скрипт не менялся. Все 53 исторических файла совпали по SHA до дополнения; 24 прежних файла планов и все остальные исторические доказательства и манифесты сохранены байт в байт. В summary добавлено только новое вложенное поле; прежние ключи и значения сохранены. Оба отчёта дополнены только в конце, прежний текст не переписан. Старые хеши исходников в исторических манифестах относятся к прежним снимкам исходников и не заменены.

Проверки: `python3 -B spikes/journal-capacity/diagnose_c.py --selftest` PASS (включая бюджет 600 с и офлайн-проверки порядка команд в транзакции), AST PASS, `mypy --follow-imports=skip --cache-dir=/dev/null spikes/journal-capacity/diagnose_c.py` → `Success: no issues found in 1 source file`; ruff отсутствует, lint NOT_RUN, зависимости не устанавливались. Офлайн-проверки отклонения планов с отсутствующим jit или jit=on — PASS; проверка с имитацией ошибок подтверждает, что finally сохраняет ошибку старта, таймаут остановки и ошибку проверки конечного состояния в результате FAILED без реальных записей в файлы или Docker. Полный аудит 504 планов / 252 прогонов / 12 файлов, jit=off и отсутствия JIT, совпадения SQL и параметров, отсечения партиций, эквивалентности, томов, остановки контейнеров и исторических хешей — PASS.

Проверка производительности выполнена только для чтения. diagnose_c.py теперь 924 строки. Коммитов, push и внешних изменений не было.

Полные новые планы и происхождение результатов: дополнение отчёта, сводке запуска, manifest.

## Решение 2-13

**Единогласно (архитектор, security/QA, ведущий)** выбран **candidate C** вместо закрытого B: bind-only ANY на уникальную
группу `(environment_id,source_class)` / `(environment_id,name)`, точные границы
`timestamptz` в целых микросекундах, `jit = off`, `force_custom_plan`, TimeZone UTC.
Полный контракт и обязательства — [ADR-0001 §5, §7 и «Проверка»](../adr/0001-durable-ingestion-log.md#проверка).
Прежние диагностика, freeze и исторические результаты выше сохранены без изменений;
выбор до нового freeze не является ex-post tuning timed experiment.

UNNEST-nojit отклонён: business B100 общий p95 **23,3 мс >20 мс** уже в диагностическом запуске при CI=0, без изоляции остальной нагрузки;
B1 planning+execution lookup CPU proxy **38,2+63,87≈102% от 5 CPU** суммарно.
Generic plan не подходит из-за locks на отсечённых partitions; `force_custom_plan`
остаётся. Гибрид ANY/UNNEST по B не выбран; только bind, без новых расширений,
изменений stats 0, MCV/extended statistics text/bytea и stored-kid predicate.

Риск C: при B1 /1000 queries/s lookup proxy **≈27% event +53% business ≈79% от 5 CPU**;
business B100 p95 **18,6 мс** в диагностическом запуске при CI=0, без изоляции остальной нагрузки — тонкий запас. Это одиночные EXPLAIN ANALYZE,
не измерение INSERT/WAL/SyncRep/48 writers под нагрузкой. Особое мнение архитектора
и security/QA: вероятный провал — B1 CPU; число `name`-групп линейно увеличивает
число запросов, freeze фиксирует его; генератор 2-10 использует одно имя, риск
под нагрузкой не измерен. **1000 EPS — предварительная цель, O-7 не подтверждён.**

Следующий шаг — **этап 1 2-10 для C**: новые equivalence-векторы на настоящих
partitioned таблицах, session/prepared/pruning/locks checks и прежний physical
readback/lifecycle §5; затем **новый freeze**, только потом этап 2. Это обязательства,
не выполненные здесь проверки; этап 2 B не запускается. **C последний: FAIL любого
B1/B10/B100 → STOP и вопрос владельцу**; O-7/CPU/topology/generic plan — лишь
варианты владельца после STOP, сейчас не выбраны. Capacity **NOT_TESTED**,
2-01/2-07 **CLOSED**; W, due/round, SLO, цели нагрузки и ресурсы неизменны.

## Этап 1 для C (2-10c)

### Попытка 3: подготовка

2026-11-14, шаг 1 из 4: подготовлены только код, синтетические тесты и этот отчёт.
Финальное ревью (раунд 2) нашло 4 пути ложного PASS: накопленный clock drift,
нестрогие readback witnesses, несвязанные wall/monotonic anchors и неполный roster
reader marks. Исправлены ужесточением; регрессионные тесты и положительные контроли
добавлены. Допуск корреляции wall anchors заранее фиксирован: 5 мс; пороги ADR не менялись.
**Правила фаз появились после FAIL внешнего validator v1**. Это заранее закреплённые
правила нового опыта, а не пересчёт v1 или v2 на PASS. **Предложение v2 по логам НЕ принято: перенос позднего сбора logs из standby
в short после прогона отклонён. Вопросов распределения больше нет.**
Historical physical evidence, STOP/CLOCK_CONTINUITY_NOT_PROVEN, capacity NOT_TESTED,
2-01/2-07 CLOSED остаются прежними. Новый freeze не создавался, sealed manifests
и прежние physical evidence не менялись; Docker, physical и timed runs не запускались.

Решение координатора от 2026-11-14 (консилиум: архитектор, QA-скептик,
координатор) включено **дословно** в [правила фаз](../../spikes/journal-capacity/c_phase_rules.py)
и [вход попытки 3](../../spikes/journal-capacity/c_physical_attempt3.py).
Строки относятся к [ADR-0001](../adr/0001-durable-ingestion-log.md); нормы ADR
и уточнения решения указаны раздельно. Цитаты в модуле сверяются unit-тестом
с исходными строками ADR, по ≤15 слов.

| Правило | Окно | Бюджет | Строка ADR | Источник |
|---|---|---|---|---|
| width и guard | hourly leaf; due-anchor = t+1h+W+1min | 60 min + 1 min | [513](../adr/0001-durable-ingestion-log.md#L513), [524](../adr/0001-durable-ingestion-log.md#L524) | ADR |
| последний dedup READ | received_at → BEGIN → READ → drain до первого DETACH; guard ограничивает READ, не ACK/EOF | BEGIN≤2s, active SQL≤8s, clock error≤1s внутри guard; READ не обязан завершиться до due−1min | [516](../adr/0001-durable-ingestion-log.md#L516) | ADR; решение 2026-11-14 |
| dispatch, включая хвост предыдущего round | исходный due-anchor → старт round | ≤1 min от due-anchor | [514](../adr/0001-durable-ingestion-log.md#L514) | ADR; решение 2026-11-14 |
| обе keytables | один непрерывный monotonic round до конца primary readback | ≤25 min | [515](../adr/0001-durable-ingestion-log.md#L515), [525](../adr/0001-durable-ingestion-log.md#L525) | ADR; решение 2026-11-14 |
| фактические ожидания DETACH CONCURRENTLY | каждый собственный start/end внутри round; без пересечений | ≤2×11 min; original round/leaf deadlines сохраняются | [515](../adr/0001-durable-ingestion-log.md#L515) | ADR; решение 2026-11-14 |
| short: catalog, FINALIZE/restart, retries/backoff, DROP/COMMIT, оба primary свидетеля; неперечисленный шаг | весь round минус только фактические интервалы DETACH | ≤3 min; sleep, instrumentation и gaps не вычитаются | [515](../adr/0001-durable-ingestion-log.md#L515), [520](../adr/0001-durable-ingestion-log.md#L520), [530](../adr/0001-durable-ingestion-log.md#L530) | ADR; default short — решение 2026-11-14 |
| forward CREATE/ATTACH на keytable parents | due-anchor…standby readback запрещено; выполняется после standby/canary, при успешных gates | внутри запрещённого окна FAIL; снаружи вне бюджета, ожидание не вычитается | [514](../adr/0001-durable-ingestion-log.md#L514) | решение 2026-11-14 |
| preflight | завершён до due-anchor; пересечение due…round start считается dispatch | вне бюджета условно; остаток ≤1 min dispatch | [514](../adr/0001-durable-ingestion-log.md#L514), [525](../adr/0001-durable-ingestion-log.md#L525) | решение 2026-11-14 |
| fixture/ACL/canary, draft inventory | до due-anchor | вне бюджета условно; draft не завершение | [520](../adr/0001-durable-ingestion-log.md#L520), [530](../adr/0001-durable-ingestion-log.md#L530) | решение 2026-11-14 |
| финальный inventory: OID, relfilenode, forks, segments | после последнего DETACH, до первого DROP, внутри round | catalog check short; mismatch/неполнота/пустота → incident/CLOSED | [515](../adr/0001-durable-ingestion-log.md#L515), [520](../adr/0001-durable-ingestion-log.md#L520), [523](../adr/0001-durable-ingestion-log.md#L523) | ADR; решение 2026-11-14 |
| drain pg_stat_activity | в round перед первым DETACH | catalog check short | [516](../adr/0001-durable-ingestion-log.md#L516) | ADR; решение 2026-11-14 |
| primary server log truncate/remove при COMMIT DROP | после COMMIT DROP до конца primary readback | gating, short 3 min | [515](../adr/0001-durable-ingestion-log.md#L515), [523](../adr/0001-durable-ingestion-log.md#L523) | ADR; решение 2026-11-14; предложение v2 отклонено |
| standby replay, log, catalog/native/SQL | конец round → standby readback; log после replay≥commit LSN | gating ≤1 min от конца round | [521](../adr/0001-durable-ingestion-log.md#L521), [523](../adr/0001-durable-ingestion-log.md#L523), [530](../adr/0001-durable-ingestion-log.md#L530) | ADR; решение 2026-11-14 |
| post-drop canary scan | начинается не раньше standby readback, пишет отметку | вне бюджета; может только понизить итог; canary → privacy incident/CLOSED | [523](../adr/0001-durable-ingestion-log.md#L523), [528](../adr/0001-durable-ingestion-log.md#L528) | решение 2026-11-14; до скана CHECKPOINT запрещён |
| архивное копирование логов | после standby readback | вне бюджета; поздняя ошибка всё равно incident | [523](../adr/0001-durable-ingestion-log.md#L523) | решение 2026-11-14 |
| clock monitor host + vm_primary + vm_standby | непрерывно от до received_at до после standby readback; wall anchors, monotonic durations | gap>1s / step>50ms / abs(offset)+RTT/2>1s — не PASS; reserve не допуск | [516](../adr/0001-durable-ingestion-log.md#L516), [524](../adr/0001-durable-ingestion-log.md#L524), [526](../adr/0001-durable-ingestion-log.md#L526) | ADR; решение 2026-11-14 |
| checkpoint telemetry | только чтение, без CHECKPOINT/reset/cleanup slots; не заменяет readback 2 | по фактическому окну; внутри round — short; tombstone st_size=0 и st_blocks=0 внутри round | [520](../adr/0001-durable-ingestion-log.md#L520), [528](../adr/0001-durable-ingestion-log.md#L528) | ADR; решение 2026-11-14 |
| evidence | сырые отметки append-only по ходу; classify только из raw | по фактическому окну; write failure никогда PASS | [525](../adr/0001-durable-ingestion-log.md#L525) | решение 2026-11-14 |
| итоговая сумма | width+guard+dispatch+round+standby+clock reserve | W+89min<W+90min; каждый подбюджет отдельно, без заимствования | [524](../adr/0001-durable-ingestion-log.md#L524), [525](../adr/0001-durable-ingestion-log.md#L525) | ADR; решение 2026-11-14 |

[Монитор](../../spikes/journal-capacity/c_clock_monitor.py) снимает paired
CLOCK_REALTIME−CLOCK_MONOTONIC_RAW (fallback CLOCK_MONOTONIC) в VM каждые 50 ms;
на host используется тот же `time.monotonic_ns()`, что и в monotonic envelope журнала
(на macOS эпоха `clock_gettime(CLOCK_MONOTONIC)` отличается).
[Сессия](../../spikes/journal-capacity/c_clock_session.py) использует host и два
длительных непривилегированных exec в уже работающих primary/standby; установок,
start/recreate нет. SNTP: time.cloudflare.com, UDP/123, four timestamps,
проверка originate/peer/mode/stratum/leap; signed offset **reference minus local**,
RTT и monotonic reference сохраняются в raw JSONL. Метод не аутентифицирован.
References — start, каждые 60s, end; samples продолжаются во время SNTP.

[Clock classifier](../../spikes/journal-capacity/c_clock_classifier.py) приводит
границы всех трёх доменов и реальные host UTC anchors к общей reference UTC:
к local wall time **прибавляется** SNTP offset, uncertainty RTT/2 учитывается
консервативно (latest start, earliest end, host anchor envelope). Сравнение
нескорректированных wall clocks запрещено. VM local start host+1.11s при
received host+1s и VM offset +0.9s не PASS. received_at после standby readback
и невозможный порядок received/BEGIN/READ/drain/readback дают INCOMPLETE.
Шаг 51ms или error bound>1s даёт FAIL; пропуск/cadence>100ms, sequence gap,
reference gap>90s, missing reference/domain, SNTP/crash/nonzero/timeout или
неизвестная форма дают INCOMPLETE. Наблюдённый FAIL не стирается неполнотой.
Это дискретный критерий попытки 3, не историческое доказательство предыдущих опытов.

[Raw journal](../../spikes/journal-capacity/c_attempt3_evidence.py) создаётся
эксклюзивно, append-only JSONL с seq/monotonic/wall отметками, flush/fsync.
Классификатор перечитывает raw reader/anchor/DETACH/COMMIT/replay/step marks,
SQL/native readbacks, canary и gating/archive logs. Финальный native snapshot
не является источником фаз и не может скрыть нарушение. Собственные интервалы
DETACH обязаны совпасть с waits, лежать внутри round и не пересекаться;
противоречие INCOMPLETE, short считается как round минус эти интервалы.
Нет subtract sleep/backoff/IPC/instrumentation. Отсутствующие gates/marks либо
ошибка записи закрывают PASS, поздняя canary/log ошибка понижает итог до incident.

[Проверка сырых свидетельств](../../spikes/journal-capacity/c_attempt3_validation.py)
сверяет causal order обязательных marks и monotonic envelope ≥ завершения
соответствующего действия; запись после будущего действия либо невозможный порядок
дают INCOMPLETE, без добавочного допуска времени. SQL/native/catalog timestamps
обязаны лежать после COMMIT внутри primary round либо после replay до standby end.
До due/readers сохраняются два expected canary IDs; после standby требуется полная
матрица primary+standby × обе canary × data/WAL с корректными timestamps/types.
Неполнота INCOMPLETE, найденная data canary остаётся FAIL даже при неполной матрице;
WAL-only не incident. Каталог выводится из raw object/inherits counts и полного
identity-keyed набора filenode rows по inventory, а не из `gone`. Native/SQL readback
требует path/kind/errno/st_size/st_blocks для каждого пути без дублей.
SQL-свидетель не даёт st_blocks (pg_stat_file), st_blocks берётся только из native по ADR:530.
Для существующего файла SQL требует целый неотрицательный st_size и st_blocks=NULL;
подставленное значение blocks даёт INCOMPLETE. Primary segment-0 main tombstone допустим
только при SQL size=0 и native size=0/blocks=0. Расхождение ENOENT/файл или размеров —
INCOMPLETE; обнаруженные bytes>0 или native blocks>0 сохраняют FAIL. На standby
исключений нет. Drain выводится
из фактических raw pg_stat_activity rows: непустой → incident/CLOSED, отсутствующий →
INCOMPLETE, `ok=true` ничего не доказывает.

[Вход попытки 3](../../spikes/journal-capacity/c_physical_attempt3.py) по-прежнему
требует внешний sealed freeze, exact source/ADR/plan hashes и явное
`--execute-physical-attempt3`; без этого BLOCKED. `metrilark-ci`, включая
остановленные контейнеры, запрещены. `timed_load_allowed=false` во всех исходах.
Freeze не генерируется. После будущего прогона правила не переписываются.

Локальная проверка подготовки: `python3 -B -m pytest -q -p no:cacheprovider spikes/journal-capacity/tests` — **257 PASS**; `PATH=$HOME/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin:$PATH cargo test --locked --offline --manifest-path spikes/journal-capacity/Cargo.toml` — **7 PASS**. Тесты синтетические, включая все четыре review-regressions, граничные бюджеты, raw contradictions/write failures и mocked последовательность настоящего lifecycle. `git diff --check` — PASS. Docker, physical, timed workload и CI script не запускались; ADR, пороги и цели не менялись. Разработчик — исполнитель; commits, push, внешние записи и следующий тикет не выполнялись. Conflicts/waivers нет; глобальные роль/границы соблюдены, pre-existing dirty preparation сохранена. Независимый QA после исправлений: PASS, 0 находок (10 focused tests PASS). Дополнительный mypy шести модулей: 43 ошибки в c_lifecycle/c_readback из-за унаследованного `Pg.__enter__ → Pg` вместо BoundPg; типизация вне этих исправлений не менялась.

Исправление SQL/native tombstone проверено отдельно: целевая регрессия до исправления —
6 FAIL/27 PASS, после — 33 PASS; весь Python suite — **284 PASS** (временные файлы
тестов внутри `spikes/journal-capacity`, удалены после проверки). Fixture SQL исправлен
на реальный NULL blocks, прежние ожидаемые статусы сохранены. Targeted
`mypy --follow-imports=skip --cache-dir=/dev/null spikes/journal-capacity/c_readback.py`
и `git diff --check` — PASS; ruff отсутствует, установки не было. Нового physical,
Docker, freeze или timed запуска не было; прежние результаты не переклассифицированы.

**STOP `ADR_REVIEW_REQUIRED`: `CLOCK_CONTINUITY_NOT_PROVEN`. Capacity `NOT_TESTED`; 2-01 и 2-07 CLOSED.**
Непрерывная фактическая ошибка часов ≤1 с на всём пути received→READ/drain→due→DROP/replay/readback не доказана. Нагрузки B1/B10/B100 не было; этап 2, включая `--execute-stage2`, не запускался. C остаётся последним выбранным кандидатом; новые кандидаты, SLO, W и ресурсы не выбирались.

Авторитетная оценка v2 отделяет конечные наблюдения от принятого lifecycle proof. Старый внутренний `physical-summary.json` со статусом PASS означает только полученные конечные факты; его `timed_load_allowed=true` не является разрешением. Текущий aggregate и launcher закрыты по clock continuity. Статическая проверка платформы: macOS 27.2.1, `timed` работает; `systemsetup` сообщает необходимость администратора, системный журнал недоступен в sandbox (exit 64), `sysctl` запрещён. Docker Desktop Linuxkit 6.3.13 показывает `arch_sys_counter`; chronyc/adjtimex/ntpq/timedatectl в собственном контейнере отсутствуют. Это проверка доступности/происхождения, не измерение offset или time PASS. Ни проверяемого исторического rate/no-hidden-step/error bound, ни непрерывного монитора в исполненном опыте нет. Придуманный ppm, sampling и совпадение clock endpoints это основание не заменяют. Новых DDL ради повторения этого пробела не выполняли.

### SQL и equivalence

[SQL event C](../../spikes/journal-capacity/sql/event_c.sql) и [business C](../../spikes/journal-capacity/sql/business_c.sql) используют один ANY на группу `(environment_id,source_class)` / `(environment_id,name)`. Все значения — bind, включая dimension; нижняя граница inclusive `received−W`, верхняя strict `received+1h`, W ровно 96/168 часов в целых µs. Rust передаёт timestamptz бинарно как signed int64 относительно PG epoch. Stored-kid predicate, два независимых ANY-массива, hybrid и generic plan отсутствуют. Для business сохраняются теги всех live kids. Hit любого тега исключает связанное событие, обе строки tags и запись журнала; повторы event/business внутри пакета сохраняют первое событие. Один `purchase` name на пакет — ограничение генератора, стоимость дополнительных name-групп под нагрузкой не измерена.

Equivalence: **20** граничных векторов на настоящих partitioned parents/leaves (W−1µs/W/W+1µs, upper−1µs/upper × event/business × точный час/+123457µs), **10** identity/isolation/mixed/empty векторов, **4** DST-вектора. Каждый граничный/identity результат сравнивался с `enable_partition_pruning=off`. X с input kidB найден против сохранённого X/kidA, другой live Y≠X также сохранён; refund/purchase, environment/source/name isolation, bytea exact, COLLATE C, дубликаты, B100 50 hit/50 miss и пустой business проверены. America/New_York через обе DST-границы даёт те же результаты и длительности W.

**Поправка после прогона, developer round 2 по c2998cb8:** review обнаружил, что writer дедуплицировал только в `accepted()`, передавая исходные повторы в ANY; это нарушало ADR-0001 §5. Теперь отдельный `Batch::lookup_keys()` сохраняет порядок первого появления внутри единственных групп Batch `(environment_id,source_class=2)` / `(environment_id,name=purchase)` и передаёт уникальные event IDs и объединение tags всех live kids. Исходный пакет, offered/ACK-метрики и first-winner семантика `accepted()` сохранены. `Batch::new(100,94,0)` дважды выбирает slot4918: исходных IDs100, bind99. Векторы и планы этапа1 сняты **до** этого исправления: `c_equivalence.py` и `diagnose_c.seed_inputs()` не используют Batch. В сохранённых108 bind-массивах шести диагностических файлов B1/B10/B100 повторов нет; all-hit seed tuples уникальны (slot=`(index*7919+17)%34560` / `%6048`, environment=`index%4`). Prepared probes используют один ключ, combined-locks —100 разных IDs/200 разных tags. Напротив, все20 boundary и2 identity-вектора намеренно передавали повторы: их результаты сохраняют значение как SQL equivalence, но не доказывают дедупликацию writer до bind. Единственный исполненный Rust Batch probe — `Batch::new(1,999,0)`, без повторов; timed Batch-пакеты не исполнялись. Старые планы не являются измерением исправленного binary; freeze v3-r2 устарел.

**8 named statements ×6 исполнений** (fixture/live × event/business × два смещения): custom_plans=6/generic_plans=0, Settings.jit=off, JIT-блока нет, Subplans Removed=0. Live exact-hour leaves **97/169**, при +123457µs **98/170**; planning отсёк соответственно **72/71** будущих leaves. Offset relation locks **198/342**, все наблюдённые relation locks fastpath на PG18. Совместная транзакция B100: event100+business200 tags двух kids, **300 sorted advisory**, оба key INSERT и journal INSERT с rollback — **848 total locks ≤1024**. Fresh RC contention наблюдался как Lock/advisory; после COMMIT победителя проигравший нашёл строку. Atomic commit keys+journal — 1|1, rollback — 0|0.

Release roster v2: **48 разных PID**, в каждой новой writer-сессии реально прочитаны statement0/transaction8s/lock2s/force_custom_plan/synchronous_commit=on/jit=off/TimeZone=UTC/default_transaction_isolation=read committed. Старый roster из семи settings сохранён отдельно. При первом старте наблюдалось Etc/UTC; явное `ALTER ROLE ... SET TimeZone='UTC'` и новый LOGIN сохранены before/after, mismatch не скрывали session SET. `jit=off` установлен отдельно по 2-13. Release binary исполнил шесть реальных C lookup с бинарными timestamp binds и известными seed hit event/business; реальный business tag передан тому же acceptance helper, что использует writer: новое associated event и обе tag-вставки исключены. Это read-only probe, записи ingestion не выполнялись.

### Конечная диагностика C

Шесть файлов полных EXPLAIN содержат **36 логических /108 физических планов**, все шесть наблюдений каждой строки сохранены. Цифры ниже — сумма planning+execution на логический lookup; это не capacity p95, не SLO и не повтор negative baseline. B1 использует одну группу, B10/B100 — четыре. Перед каждым блоком CI=0; изоляция прочей нагрузки и холодный cache не доказаны. CPU proxy: медиана суммы ms ×(1000/B)/1000, а не измеренный CPU.

| Таблица | B | Групп | Первый, ms | Медиана всех6, ms | Max всех6, ms | CPU proxy, ядер |
|---|---:|---:|---:|---:|---:|---:|
| event | 1 | 1 | 15.762 | 1.772 | 15.762 | 1.7725 |
| event | 10 | 4 | 62.819 | 8.646 | 62.819 | 0.8646 |
| event | 100 | 4 | 69.598 | 13.098 | 69.598 | 0.1310 |
| business | 1 | 1 | 25.326 | 3.056 | 25.326 | 3.0560 |
| business | 10 | 4 | 57.934 | 12.587 | 57.934 | 1.2587 |
| business | 100 | 4 | 39.162 | 17.380 | 39.162 | 0.1738 |

Риск C не снят: INSERT/WAL/SyncRep/48 writers под offered1000EPS здесь не измерены, первые/max наблюдения не выбрасывались. 1000 EPS — предварительная цель, O-7 не подтверждён и не является дополнительным approval gate.

### Физические наблюдения и предел доказательства

Конечный native trace выполнен на изолированных fixtures; seed-таблицы не менялись. Модельный сдвиг accepted/due и связанного UTC-контекста записан явно; DDL, writers, queue, replay, stat и readback настоящие. Наблюдение конечного roster не объявляется продуктовой реализацией или непрерывной гарантией сервиса.

| Обязательство | Реально наблюдалось | Итог приёмки |
|---|---|---|
| Полный inventory | 8 объектов: оба heap, lookup indexes, TOAST и TOAST indexes; 40 paths, forks/segments перечислены на **обоих** узлах; main каждого >0 B (8192…1187840 B) | Конечный вектор получен |
| Каталог/primary/standby | После COMMIT нет OID/inherits/filenode owners; primary 8 main stubs size=0/blocks=0, прочие ENOENT; standby все ENOENT, replay≥fence | Конечный вектор получен |
| Независимые свидетели/ACL | Inventory-only SD в отдельной schema владельца existing NOLOGIN journal_owner; EXECUTE только journal_maint, PUBLIC закрыт; maint не пишет inventory/CREATE schema/прямой stat, pg_read_server_files отсутствует; native stat проверяет blocks и отличает ENOENT от ошибок | Конечный вектор получен |
| Negative controls | Один classifier отклоняет live, detached-no-DROP и empty inventory | Все3 ожидаемо FAIL |
| Canary | До lifecycle обе canary реально видны в data files обоих узлов; после DROP полные PGDATA scans без pg_wal — 0; WAL matches сохранены как WAL tail | Конечный вектор получен; secure wipe не обещается |
| Все48 readers/retirement | Все48 writers зарегистрированы до body completion каждого запроса; aggregate roster закрыт перед rotation/drain; generation SHARE до COMMIT, rotation UPDATE ждёт; distinct C keys на тех же due leaves, sorted hashes; BEGIN max12.862ms, last READ max74.557ms от body; backend drain проверен отдельно от ACK/EOF; последний READ за74.810209s до due | Конечный вектор получен |
| Kid cut | 48 old-kid rows в inventory fixture; stale generation после cut отвергнута, count/max неизменны; max-old+7d+89min<rotation+7d+4h с запасом9060.049093s | Конечный вектор; destruction не выполняли, правило «не раньше7d+4h» сохранено |
| Dispatch/old round | Обе hourly leaves имеют один due; реальное ожидание предыдущего advisory round, обслуживание через171504µs от зафиксированного due | Конечный вектор получен |
| Interrupted DETACH/restart | Phase2 wait Lock/virtualxid с backend_xid=NULL и inhdetachpending; остановлен только свой maint backend; **новый OS process** читает сохранённые исходные25/11min deadlines, reacquires lock, конкуренту false, FINALIZE завершается | Конечный вектор получен; lease не обновлялся |
| Forward/cleanup | Две cleanup jobs приоритетнее forward queue; реальный каталог <48h вызывает alert; bounded standalone CREATE/ATTACH 25 hourly leaves/table восстанавливает ≥72h внутри того же short/global budget | Конечный вектор получен |
| Суммарный бюджет | Primary round14.030371s; standby SQL/native6.869862s, полный standby canary readback17.629959s от **исходного** primary round end; все действия с поздним log observer консервативно125.771364s≤180s и внутри исходных25min. Консервативная сумма60+1+0.171504/60+125.771364/60+17.629959/60+1=W+64.39288045min<90: standby здесь посчитан дважды, поскольку125.771364s уже включает его. Это не healthy PASS при clock NOT_PROVEN. Норма60+1+≤1+≤25+≤1+1=89<90, запас1min не менялся | Конечная арифметика соблюдена; clock предпосылка отсутствует |
| Clock continuity | NTP/node endpoints давали небольшие интервалы (примерно −23…+46ms), но не контролировали весь protected interval; платформенный непрерывный bound не получен | **NOT_PROVEN → STOP ADR_REVIEW_REQUIRED** |

Первая попытка остановилась **до READ/drain/DETACH/DROP** на prepositive canary: обе canary отсутствовали в data files обоих узлов, но были в WAL. Это setup-precondition, не retained plaintext после DROP. Вторая продолжила только подготовленные изолированные fixtures; естественная материализация заняла527.497s **до** due anchor/readers/round. CHECKPOINT, pg_checkpoint, eviction, изменение checkpoint_timeout или ожидание checkpoint для privacy completion не применялись. Загруженный лимит подготовки оставался20min; разрешённый32min не понадобился, начало/lease не сбрасывали. Исходник первой попытки восстановлен обратным локальным patch и проверен byte-for-byte по сохранённому **до запуска** SHA; эта provenance записана честно. Вторая попытка хранит полные исполненные sources/dependencies в своём snapshot.

Первый внешний validator v1 дал **FAIL**; результат и исходник сохранены неизменными. Пересчёт фаз в physical-assessment-v2.json сделан **после прогона**: поздний сбор logs перенесён из standby≤1min в общий short3/global25; все125.771364s входят в исходный budget, anchor не двигался. Этот пересчёт **не принимается как PASS** и не изменил итог STOP/CLOCK_CONTINUITY_NOT_PROVEN. Truncate/remove warnings в собственных primary/standby logs —0.

Информационный поздний stat, выполненный при CI6 как static inspection: через1146.853s монотонного времени после DROP ни одного из8 main stubs уже не наблюдалось, alert >2×15min не сработал; checkpointer num_done9→10/num_timed1→2 сохранены. Это не unlink latency или новый privacy/≤60s proof.

### Freeze, сохранность и проверки

Новый v3 — **PREPARED_BLOCKED**, source/SQL/binary/config/resources/phase IDs и classifier фиксируются до любых performance-запусков. Авторитетный physical_evidence указывает на assessment v2, clock evidence читается отдельно; legacy inner PASS не открывает launcher. `run_frozen.py` без execute должен вернуть exit2/BLOCKED. `--execute-stage2 C` в этом этапе не запускался. Missing/mismatched SHOW в любой writer session даёт INCOMPLETE; startup failure/nonzero/no drain сохраняют full raw и adjacent INCOMPLETE summary (проверено mocks). Per-request vectors и CPU/IO/WAL/checkpointer/background telemetry подготовлены, под нагрузкой не исполнялись.

Лимит **всего** frozen experiment —3300 offered seconds: 3×60 warmup +60/60/300 measured +max9×300 repeats; не3300 на каждый B. До15 drains≤30s отдельно. Все B1/B10/B100 и исходные thresholds обязательны в будущем разрешённом эксперименте; явный FAIL не повторяется. Generator допускает deterministic eligible suffix неизменного seed с10% existing offers/400env/50org и двумя kids; выбор eligible suffix для runtime ещё не принят и при BLOCKED не объявлен проверенным. Received_at не сдвигали для нагрузки, reseed не делали.

До physical полный CSV stream всех18,662,400 seed rows/всех колонок повторно дал исходные SHA event `b38562c8fb8e69fa333fa4088d6eaf183d1c1f821020aefd7dea517e26bb8a4a`, business `4722f8bab1c0f234f8ca5ead4fe368303a1a4ffdd1112beb4406b6aefba23614`, combined `7c979ab8373192f679fe1b91791ad580cf8164d6181538dd0ff20a617d4da398`. Counts13,824,000/4,838,400, 400env/50org, journal0;1358 stats0 и0 sensitive pg_statistic rows. **Повтор после DROP пока PENDING_CI**: отдельный heavy integrity check ждёт CI=0, первоначальный90min deadline01:56:44UTC не продлён. Его итог и финальные hashes/stop дописываются отдельно; прежний prephysical hash не выдаётся за postphysical PASS.

Настройки закрытого logging исправлены только для privacy: terse на primary; на standby/control дополнительно log_parameter_max_length=0; reload и соответствующая compose source, без recreate. Все3 узла effective config, прежние5CPU/effective MemTotal10,697,711,616B и memory3GiB/1GiB/256MiB записаны. Номинальный Desktop10GiB не заявлен проверенным. Seed/indexes/stats/ANALYZE/VACUUM/CREATE STATISTICS не менялись; log исправление не является performance tuning.

Проверки разработчика: pytest **33PASS**, Rust **4PASS**, mypy/compileall/cargo fmt --check/compose config/git diff --check —PASS; release build `--locked --offline` —PASS, прежний nonfatal rust-objcopy/libLLVM stripping warning сохранён. Ruff отсутствует, lint NOT_RUN, зависимости не ставились. Независимые QA и ревьюер пока не объявлены выполненными.

Privacy-only config и static inspections при CI6 явно отделены от timing/proof. Коммитов, push и внешних изменений не было.

На developer handoff только собственные210 services оставлены running для read-only QA; их финальную остановку выполняет разработчик после review. Томá, attempts, raw, release/cache сохраняются по запросу без cleanup. Перед heavy work df показывал≈584GiB (во время temp work≈580GiB); target≈675MiB, новые tracked plans/evidence≈53MiB. Финальная остановка/остатки ещё не заявлены выполненными.

### Исправления после первого независимого review: v3-r2

Свежие QA и ревьюер рассмотрели actual diff. Major: live_preflight теперь непосредственно перед PERFORMANCE_STARTED читает точные own primary/standby/control через docker inspect, проверяет ID/project/service/owner и HostConfig.Memory одновременно против frozen observations и прежних RESOURCES **3GiB/1GiB/256MiB**. Отсутствующий/mismatched limit или identity → INCOMPLETE и отказ до marker; реальные ресурсы не менялись. Minоr: все48 writers зарегистрированы до body completion **каждого** запроса; aggregate roster закрыт перед rotation/drain (maxbody169655465823, maxREAD169655513033, admission_closed169655514915). Нового physical run не было.

Текущая exclusive revision v3-r2 — PREPARED_BLOCKED по прежнему CLOCK_CONTINUITY_NOT_PROVEN. Default launcher указывает на неё; фактический refusal без execute вернул exit2/BLOCKED. Исходные sealed v3 и guard-refusal-v3 не менялись: проверены все90 file hashes. Rust/Cargo build inputs, release binary и roster-v2 неизменны, повторной сборки не было.

После fixes: **47 pytest PASS**, включая14 новых mock-векторов live_preflight (все три actual/frozen limits, missing evidence и foreign identity при неизменных прочих gates); mypy11/compileall/git diff --check PASS. Дополнительно новый memory guard read-only проверил реальные сохранённые own limits. Follow-up independent review ещё не объявлен PASS.

Optional postphysical strengthening read — **NOT_RUN / WAIT_CHANNEL_LOST**, не PASS и не90minTIMEOUT: сеанс прогона недоступен, completion/exit неизвестны, artifacts full-seed-postphysical/metadata-after отсутствуют. Без blind duplicate. Safety audit waiter подтверждает исходную последовательность: gate → COPY SELECT fullhash → SELECT metadata → exclusive JSON; start/recreate/DDL/изменений seed нет. pgrep недоступен (exit3/sysmond service not found), отсутствие COPY не доказывает отсутствие ожидающего процесса. Исходный01:56:44UTC deadline не продлевался; fundamental CLOCK STOP не требует ожидать optional strengthening. Обязательный полный prephysical reverify остаётся PASS с исходными hashes. После review остановка только210 закроет возможному stale waiter доступ к DB; он не умеет запускать сервисы. На этом handoff210 ещё UP для fresh read-only reviews.

Финальное завершение текущего 2-10c: обе **fresh QA и ревьюер — PASS, findings0**, включая исправления r2. После проверки project/service/owner labels выполнен только `docker stop --time 10` для собственных трёх ID: control `9a023df06658…`, primary `29ad0a52aec4…`, standby `f54f48c13bf0…`; exit0, все три **exited/ExitCode0**. Томá `metrilark-spike-journal-210_control`, `_primary`, `_standby` сохранены: volume inspect до/после совпал, foreign stop/start/cleanup не выполнялись. Финальный snapshot с точной командой и полными ID фиксирует≈568GiB свободного места, target≈677MiB и C evidence≈56MiB; artifacts/cache/images/volumes оставлены без cleanup. Optional postphysical artifacts повторно не появились: **NOT_RUN/WAIT_CHANNEL_LOST**, не PASS и не90minTIMEOUT. Возможный неизвестный waiter умеет только read/inspect и exclusive JSON, не start/DDL; остановленный210 не позволяет его последующим DB reads успешно продолжиться. PERFORMANCE_STARTED отсутствует; новых profile/load/DDL/clock monitor и следующего тикета не было. После stop default launcher **без execute** снова вернул exit2/BLOCKED; sealed r2 SHA `df0ef2b9eb16690e58c28c665cc4f63adaa93a5e6207e6c33e341df22480b943`, все41 source/94 file hashes остались прежними. Mypy PASS относится точно к targeted `mypy --follow-imports=skip --cache-dir=/dev/null spikes/journal-capacity/c_*.py spikes/journal-capacity/run_frozen.py` (11 source files); широкая transitive проверка не заявляется. Общий STOP ADR_REVIEW_REQUIRED/CLOCK_CONTINUITY_NOT_PROVEN и capacity NOT_TESTED неизменны.

### Developer round 2: устаревший freeze и решение консилиума

После исправления дедупликации source/build-input hashes больше не соответствуют sealed v3-r2; прежние утверждения о неизменности hashes выше относятся к handoff **до** этого исправления. `c_freeze.py` и sealed manifest не менялись и не перегенерировались; release binary не пересобирался и остаётся историческим. Локальный refusal после исправления: `python3 -B spikes/journal-capacity/run_frozen.py C` без execute → **exit2/BLOCKED**, включая `source/config hashes changed after freeze`; PERFORMANCE_STARTED отсутствует. Rust `cargo test --locked --offline --manifest-path spikes/journal-capacity/Cargo.toml` — **7 PASS**, включая slot4918→99, отсутствие повторов bind для B1/B10/B100, порядок и все live tags; Python `python3 -B -m pytest -q -p no:cacheprovider spikes/journal-capacity/tests` — **48 PASS**, включая source-mismatch refusal. Docker, CI script, timed workload и physical proof в этом раунде не запускались; пороги, цели и ADR не менялись.

Итог консилиума (**2 рецензента + исполнитель, единогласно**): **CLOCK_CONTINUITY_NOT_PROVEN — пробел доказательств харнесса, не свойство кандидата C**. Текущие данные не переводятся в PASS, общий STOP сохраняется. Предлагаемая попытка3 — **только с разрешения координатора**: заранее заморозить монитор и классификатор; непрерывно выбирать `CLOCK_REALTIME−CLOCK_MONOTONIC(_RAW)` с интервалом≤100ms отдельно внутри VM и на macOS-хосте (received_at ставится на хосте, DETACH/due — в VM: это два разных часа); внешний NTP-эталон в начале, каждые≈60s и в конце. Правило PASS: нет шага>50ms, offset к эталону≤1s весь интервал, все received_at внутри покрытого интервала. Правила фаз, включая standby≤1min, фиксируются до прогона; затем нужен новый freeze. Оценка:≈1–1,5ч physical + полдня на re-hash seed и QA. Эта попытка здесь не выполнялась.

### Попытка 3: freeze

Шаг 4, worktree `.worktrees/2-10c`, HEAD `8da9e97a8734689b895849d4d467d993b1ae6a4c`. Freeze v4 — **PREPARED_BLOCKED**, physical attempt 3 **NOT_RUN**, stage 2 **NOT_AUTHORIZED / NOT_RUN**. Sealed SHA-256: `fc82fea64ff8729028afd9fa75aeb71aa10f831dc2136c22972137bebaebbc39`.

Блокировка конкретная: read-only проверка fixtures обнаружила 300 существующих объектов прежнего опыта, включая `journal_c210.writer_generation`, `retired_rows`, `physical_event`, `physical_business` и `journal_c210_witness.physical_inventory`; существует также сам witness schema. Неизменённый путь `c_physical_attempt3.execute_physical()` вызывает `c_lifecycle.run()` с `resume_prepared=False`: первые CREATE TABLE / CREATE SCHEMA конфликтуют с этими объектами. Поэтому readiness **FAIL**, статус `FROZEN_BEFORE_PHYSICAL_ATTEMPT3` не выставлен. DETACH/DROP, очистка fixtures, создание новых fixtures и изменение stats в этом шаге не выполнялись. Подготовка совместимой fixtures-стратегии требует отдельного решения; этот шаг её не подменяет.

Заморожены все **53 source/config/test файла**, SQL и shell SQL helpers, `Cargo.toml`/`Cargo.lock`, release binary и 13 файлов evidence (14 записей `file_hashes` вместе с binary). Полные списки — `source_sha256` и `file_hashes` в manifest. Дословное решение координатора взято через AST из docstring `c_physical_attempt3.py`, вместе с отдельным SHA-256 текста, `HARNESS_STEPS`, `RULES`, `STEP_RULES`, `BOUND_TERMS` и константами монитора/классификатора. Статический план записан до старта контейнеров. `freeze-v4-static-initial.json` — исторический снимок до исправления guard по первому QA; актуальные static, plan-static и manifest согласованы с итоговым кодом.

| Исходник | SHA-256 |
| --- | --- |
| `src/batch.rs` | `53687d96c15059d73735e1d88b0fdd9c813ef827f9274ae17090ae6b645f896c` |
| `src/main.rs` | `fe64ecd8e75345e72f84dfae84ac02ac2054b47d5a80e360db7f2051975f1771` |
| `Cargo.lock` | `f1d1e0584c9ad0450704d6a49288073e47108e453b569f8a2c0fcd9e08a81bac` |
| `compose.yml` | `a537ad7707bef067173dce97e77025b60c16d2fc8280376b7ff91eee6f2653e2` |
| `c_clock_monitor.py` | `3a7c3e4f7fa79d0da177d52c6b15e80b907f387b157d3017457cbd51b00f95e7` |
| `c_clock_classifier.py` | `8dcfdd0bfe72b1b38a192a8dec9ecc24427b5b1d40e3ef8e6842f1cfb936f6f6` |
| `c_clock_session.py` | `9291163633f74cf24e6f197837008fe30a3f3c7485f124a8c4de12558ea3be43` |
| `c_phase_rules.py` | `ba388f9b9ff43465740bba8edfd76499369d7771cabab15c1c723c0987540a9e` |
| `c_attempt3_evidence.py` | `3940c594d65efea72d5012e5876dc511b8a85911e9b5914513174d97c9e036bd` |
| `c_attempt3_validation.py` | `1c1c8960b5885144782d02f91e891deaf8980cd8d2d6501f44bc5f1123fcde7a` |
| `c_physical_attempt3.py` | `85261fb4b8d9e8f0173461d5eb956a6cee40fe1ffd8842b9671d98395f1b6efc` |
| `c_readback.py` | `51297b4398c6f5c7499261c290b193b383078f5285e29438e05c503e34431bb3` |
| release `target/release/journal-spike` | `ec536b0002a39274b31781c61761d7a77197b4e789009a9fb420230d416b0483` |

`src/batch.rs` и `src/main.rs` побайтно совпадают с `bb03047fcb8df256eb2f29d2801df9d3288f0194`: dedup provenance. Release пересобран именно из этих исходников командой `PATH=$HOME/.rustup/toolchains/1.99.1-aarch64-apple-darwin/bin:$PATH cargo build --release --locked --offline --manifest-path spikes/journal-capacity/Cargo.toml`, exit 0. Сохранено прежнее нефатальное предупреждение stripping: `rust-objcopy` / missing `libLLVM.dylib`; binary успешно прошёл session/bind probes. Число name-групп на пакет **1**, `purchase`; дополнительные группы не измерялись.

NTP-источник зафиксирован как **time.cloudflare.com**, SNTPv4 UDP/123 four timestamps, originate-correlated, unauthenticated. Домены: host, VM primary, VM standby. Sampling 50ms, максимум period 100ms, gap 1s; step 50ms; references каждые 60s, максимум gap 90s; offset с uncertainty ≤1s. Это замороженные правила, а не новый clock PASS: сам монитор и NTP-пробы в этом шаге не запускались. Монитор, классификатор, правила фаз, `c_attempt3_*`, readback, Rust/SQL, ADR и пороги не менялись. В `c_physical_attempt3.py` изменён только fail-closed verifier: schema v4, готовый статус, exact source/ADR/plan, обязательный binary path/hash и file hashes; явный флаг и CI guard сохранены.

Контейнерная часть началась только после пустого списка running `metrilark-ci`; CI samples, проверка в ожидании каждые 150s, общий предел 4h от первого ожидания. После первого quiet sample возвращения CI не наблюдалось. Сохранённые image/owner/mounts проверены, standby `PG_VERSION` прочитан из остановленного контейнера до start, чтобы не допустить fallback `pg_basebackup`. Выполнены только `docker compose -p metrilark-spike-journal-210 -f spikes/journal-capacity/compose.yml start`, чтение и затем `... stop`. Runtime before/after: все три контейнера stopped, IDs и mounts сохранены, volumes не удалялись; recreate не было. Будущий physical launcher по-прежнему строже preparation gate: он отказывает при **любом** CI-контейнере, включая stopped.

SHOW всех 48 одновременных ingest_writer-сессий — **PASS**, без SET и ingestion writes. Отдельно release-binary pool — **PASS**, 48 уникальных PID, восемь проверенных настроек, шесть timestamptz bind-проб и один business-hit acceptance probe; timed workload не исполнялся. Эти два набора соединений последовательны, их PID не отождествляются.

| Writer | PID | SHOW jit | SHOW plan_cache_mode | SHOW TimeZone | SHOW default_transaction_isolation |
| --- | --- | --- | --- | --- | --- |
| 00 | 37 | off | force_custom_plan | UTC | read committed |
| 01 | 38 | off | force_custom_plan | UTC | read committed |
| 02 | 39 | off | force_custom_plan | UTC | read committed |
| 03 | 40 | off | force_custom_plan | UTC | read committed |
| 04 | 41 | off | force_custom_plan | UTC | read committed |
| 05 | 42 | off | force_custom_plan | UTC | read committed |
| 06 | 43 | off | force_custom_plan | UTC | read committed |
| 07 | 44 | off | force_custom_plan | UTC | read committed |
| 08 | 45 | off | force_custom_plan | UTC | read committed |
| 09 | 46 | off | force_custom_plan | UTC | read committed |
| 10 | 47 | off | force_custom_plan | UTC | read committed |
| 11 | 48 | off | force_custom_plan | UTC | read committed |
| 12 | 49 | off | force_custom_plan | UTC | read committed |
| 13 | 50 | off | force_custom_plan | UTC | read committed |
| 14 | 51 | off | force_custom_plan | UTC | read committed |
| 15 | 52 | off | force_custom_plan | UTC | read committed |
| 16 | 53 | off | force_custom_plan | UTC | read committed |
| 17 | 54 | off | force_custom_plan | UTC | read committed |
| 18 | 55 | off | force_custom_plan | UTC | read committed |
| 19 | 56 | off | force_custom_plan | UTC | read committed |
| 20 | 57 | off | force_custom_plan | UTC | read committed |
| 21 | 58 | off | force_custom_plan | UTC | read committed |
| 22 | 59 | off | force_custom_plan | UTC | read committed |
| 23 | 60 | off | force_custom_plan | UTC | read committed |
| 24 | 61 | off | force_custom_plan | UTC | read committed |
| 25 | 62 | off | force_custom_plan | UTC | read committed |
| 26 | 63 | off | force_custom_plan | UTC | read committed |
| 27 | 64 | off | force_custom_plan | UTC | read committed |
| 28 | 65 | off | force_custom_plan | UTC | read committed |
| 29 | 66 | off | force_custom_plan | UTC | read committed |
| 30 | 67 | off | force_custom_plan | UTC | read committed |
| 31 | 68 | off | force_custom_plan | UTC | read committed |
| 32 | 69 | off | force_custom_plan | UTC | read committed |
| 33 | 70 | off | force_custom_plan | UTC | read committed |
| 34 | 71 | off | force_custom_plan | UTC | read committed |
| 35 | 72 | off | force_custom_plan | UTC | read committed |
| 36 | 73 | off | force_custom_plan | UTC | read committed |
| 37 | 74 | off | force_custom_plan | UTC | read committed |
| 38 | 75 | off | force_custom_plan | UTC | read committed |
| 39 | 76 | off | force_custom_plan | UTC | read committed |
| 40 | 77 | off | force_custom_plan | UTC | read committed |
| 41 | 78 | off | force_custom_plan | UTC | read committed |
| 42 | 79 | off | force_custom_plan | UTC | read committed |
| 43 | 80 | off | force_custom_plan | UTC | read committed |
| 44 | 81 | off | force_custom_plan | UTC | read committed |
| 45 | 82 | off | force_custom_plan | UTC | read committed |
| 46 | 83 | off | force_custom_plan | UTC | read committed |
| 47 | 84 | off | force_custom_plan | UTC | read committed |

Seed metadata: 13 824 000 event rows, 4 838 400 business rows, bench_event=0, 400 environments / 50 organizations; 0 sensitive pg_statistic rows, 1358 column statistics targets=0. Definitions, OID/relfilenode, partition bounds и все 6072 attribute records сохранены. Полный повторный SHA — **PASS**, каждый столбец каждой строки через ordered COPY CSV, без sample и без сохранения CSV:

| Seed | SHA-256 |
| --- | --- |
| dedup_event_key, 2 435 788 800 bytes | `b38562c8fb8e69fa333fa4088d6eaf183d1c1f821020aefd7dea517e26bb8a4a` |
| dedup_business_key, 861 235 200 bytes | `4722f8bab1c0f234f8ca5ead4fe368303a1a4ffdd1112beb4406b6aefba23614` |
| combined | `7c979ab8373192f679fe1b91791ad580cf8164d6181538dd0ff20a617d4da398` |

Combined SHA совпадает с исходным seed manifest. Хеш неизменного seed не подтверждает его логическую пригодность для этапа 2; этап 2 этим freeze не разрешён.

Проверка после seal: sealed SHA, все 53 source hashes, ADR, phase plan и все 14 file hashes **PASS**. Реальный запуск launcher **без флага** с точным sealed SHA → exit 2 / BLOCKED; готовность отвергнута по статусу PREPARED_BLOCKED, дополнительно требуется explicit flag. Неверный SHA → exit 2 / `freeze SHA-256 mismatch`. Тест валидного синтетического FROZEN v4 без флага подтверждает только отказ по missing flag и отсутствие вызовов Docker/physical. Каталог результатов попытки 3 не создан. Stage-2 refusal: `python3 -B spikes/journal-capacity/run_frozen.py C` → exit 2 / BLOCKED; PERFORMANCE_STARTED отсутствует.

Команда попытки 3 зафиксирована ниже **только для handoff, не выполнена**. С текущим PREPARED_BLOCKED она также откажет; после отдельного решения по fixtures потребуется новый согласованный и sealed freeze. Нельзя вручную менять статус или SHA. Перед будущим запуском должны быть подняты сохранённые spike-сервисы и отсутствовать все CI-контейнеры.

```sh
python3 -B spikes/journal-capacity/c_physical_attempt3.py --freeze spikes/journal-capacity/results/2-10c-stage1/preparation-freeze-v4.json --freeze-sha256 fc82fea64ff8729028afd9fa75aeb71aa10f831dc2136c22972137bebaebbc39 --execute-physical-attempt3
```

Оценка будущего physical-прогона после подготовки: **≈1–1,5 часа**, без времени ожидания CI и отдельной проверки seed/QA. В коде: до 20min естественной materialization preparation, 75s до due, round ≤25min, standby ≤1min, затем scans/архив evidence; это плановая оценка, попытка 3 не измерялась.

Developer verification: Python `python3 -B -m pytest -q -p no:cacheprovider spikes/journal-capacity/tests` — **285 PASS**; Rust `cargo test --locked --offline --manifest-path spikes/journal-capacity/Cargo.toml` с указанным PATH — **7 PASS**. Проверки защищённых исходников подтвердили отсутствие diff. Исправлен единственный finding первого QA: отсутствие одновременно binary_path/binary_sha256 больше не может пройти сравнение `None == None`; добавлены missing-fields и valid-v4/no-flag regression checks.

Коммитов, push и внешних изменений не было.

### Cleanup attempt2 перед freeze v4-r2

Продолжение шага 4: новый freeze v4-r2 — **PREPARED_BLOCKED**, attempt3 и stage2 **NOT_RUN**. Sealed SHA: `37f156d9144960cc4e36de25247e448012b14f5069e42fcf9247c76bb967874e`. Исторический v4 и все его 53 source / 14 evidence hashes сохранены побайтно.

Cleanup evidence: **BLOCKED до первого DROP**, выполнено **0 DROP**. Точная allowlist содержит прежние 300 relations; граф зависимостей, начатый только с их OID, обнаружил **294 дополнительных TOAST heap/index relations в `pg_toast`**. Например, `pg_toast.pg_toast_22802` (OID 22806) и его index (OID 22807). Обычный DROP TABLE удалил бы их автоматически, а пользователь запретил затрагивать любые relations вне allowlist. Поэтому очистка остановлена; расширения allowlist, CASCADE, удаления schema/function и принудительного обхода нет.

План ограничен пятью `DROP TABLE ... RESTRICT`: `journal_c210.physical_business`, `physical_event`, `retired_rows`, `writer_generation`, `journal_c210_witness.physical_inventory`. После раннего preflight потенциально разрешённый путь открывает транзакцию, с `lock_timeout=2s` берёт `ACCESS EXCLUSIVE` locks на все allowlisted tables и их recursive descendants, затем до первого DROP заново проверяет полный набор identities/schema/schema owners/OID и closure под этими locks. Любое расхождение или новая off-list dependency означает ROLLBACK и 0 DROP. Перед каждым DROP дополнительно проверяются OID/schema/schema owner; DROP исполняется от владельца schema. Этот путь не запускался: известные 294 off-list TOAST relations остановили реальный preflight ещё до BEGIN/LOCK. Снимки исходного `journal` (OID, relname, relkind, relfilenode, `reltuples`/`relpages`, owner/ACL/bounds), schemas/roles/functions до и после равны. Число строк до cleanup взято только из metadata, без COUNT/hash. Все **838 посторонних relations** в fixture schemas также сохранены и совпадают до/после.

Свежий setup по неизменённому `c_lifecycle.run(resume_prepared=False)` всё ещё конфликтует: **300 relations + witness schema + SECURITY DEFINER wrapper = 302 CREATE conflicts**. Сама fixture readiness остаётся FAIL. Существующие witness schema и `inventory_readback(text)` вне разрешённого cleanup сохранены; их безусловные CREATE остаются дополнительной причиной невозможности fresh setup. Статус `FROZEN_BEFORE_PHYSICAL_ATTEMPT3` не выставлялся.

Cleanup выполнялся как подготовительный preflight **вне measured windows**, без physical canary/DDL и без `CHECKPOINT` SQL / `pg_checkpoint`. Running CI первоначально был активен; ожидание проверяло его каждые 150s с heartbeat 50s и исходным пределом 4h (03:54:29–07:54:29 UTC). До старта spike gate стал пустым. Использовались только `docker compose -p metrilark-spike-journal-210 -f spikes/journal-capacity/compose.yml start` и затем `... stop`; все три контейнера в runtime evidence остановлены, IDs/mounts/volumes сохранены.

Повторные SHOW 48 sessions и binary probes — **PASS**. Seed metadata — прежние 13 824 000 event / 4 838 400 business rows. Полный ordered COPY SHA — **PASS**, все столбцы всех строк, 3 297 024 000 bytes; combined `7c979ab8373192f679fe1b91791ad580cf8164d6181538dd0ff20a617d4da398` совпадает с исходным seed. Статический план до start заново выводит ADR/AST decision, phase rules, bounds, constants, NTP, binary/build-input hashes; seal проверяет их согласованность и наличие текущего seed metadata.

Post-seal validation — **PASS**: SHA seal, все **56 source** / **14 file hashes**, производные descriptors, сохранность v4, dedup provenance и отсутствие physical/performance markers. Точный новый SHA без execute-флага → **exit 2 / BLOCKED**, explicit flag required. Синтетический готовый FROZEN v4 без флага также не вызывает Docker/physical (`test_valid_sealed_v4_without_flag_never_starts_docker`). Stage2 refusal: `python3 -B spikes/journal-capacity/run_frozen.py C` → **exit 2 / BLOCKED**, PERFORMANCE_STARTED отсутствует.

Первая диагностическая подготовка ошибочно начинала граф зависимостей со всех fixture-schema relations; она тоже остановилась до DROP. Ошибка исправлена: посторонние fixtures исключены из DROP plan и closure, их сохранность проверяется отдельно. Все 19 файлов прежнего диагностического bundle, включая его PREPARED_BLOCKED seal, сохранены с исходными hash в отдельном архиве. Он superseded и не является готовым freeze.

ревьюер выявил отдельную DDL race между незаблокированным preflight и DROP. Она закрыта описанными выше locks и повторной проверкой closure; regression моделирует появление dependency после initial preflight и подтверждает ROLLBACK с 0 DROP. Свежее ревью кода — PASS, findings 0. Прежний seal `73211a172b79e9f7ff0b59d9bd5feab8d787ceccd1f5f6428928985648cd5353` superseded; его BLOCKED bundle и три source snapshots сохранены побайтно в дополнительном диагностическом архиве с mapping/hash. Предыдущий архив 19 файлов и исторический v4 не изменялись. После исправления повторены все safe runtime/seed проверки и создан новый seal, указанный в начале подраздела.

Python verification: `python3 -B -m pytest -q -p no:cacheprovider spikes/journal-capacity/tests` — **296 PASS** (2.29s); `mypy --follow-imports=skip --cache-dir=/dev/null spikes/journal-capacity/c_attempt2_cleanup.py spikes/journal-capacity/c_freeze_v4_r2.py` — **PASS**, 2 files. `python3 -m mypy` недоступен в Python 3.14; проверка выполнена установленным `mypy` CLI. Защищённые launcher/monitor/classifier/phase-rule/readback/Rust/SQL исходники не менялись.

Команда ниже — **handoff, НЕ ВЫПОЛНЕНА**; текущий PREPARED_BLOCKED её отклонит. Нужна новая отдельно разрешённая стратегия cleanup/setup и последующий новый согласованный freeze, а не ручная смена статуса/SHA. Оценка будущего physical после устранения blocker: **≈1–1,5 часа**, без ожидания CI/QA.

```sh
python3 -B spikes/journal-capacity/c_physical_attempt3.py --freeze spikes/journal-capacity/results/2-10c-stage1/preparation-freeze-v4-r2.json --freeze-sha256 37f156d9144960cc4e36de25247e448012b14f5069e42fcf9247c76bb967874e --execute-physical-attempt3
```

Коммитов, push и внешних изменений не было. Итоговые независимые QA и ревью acceptance checks текущего runtime/seal выполняются координатором после developer handoff.

### Cleanup attempt2 continuation: freeze v4-r3

Freeze v4-r3 — **PREPARED_BLOCKED**, attempt3 / stage2 **NOT_RUN**. Sealed SHA: `1f76a4f80fc3f1b9e423c723a4af34b06cdcb2f702383d9be3a1173d4a89bf2f`. Исторические v4 и v4-r2, включая все их evidence hashes, не изменены.

Cleanup-r2 evidence: **BLOCKED, 0 DROP**. Разрешённый набор расширен только доказанными связями каталогов: 300 исходных relations + 147 TOAST (`original.reltoastrelid`) + 147 TOAST indexes (`pg_index.indrelid` на фактически разрешённый TOAST), всего **594**. Проверены namespace `pg_toast`, relkind и совпадение владельца. Полные исходные OID/filenode/owner/ACL совпали с историческим snapshot.

Dry-run всех пяти предполагаемых `DROP TABLE ... RESTRICT` обходит `pg_depend` между всеми catalog classes, учитывает objsubid и обратный переход INTERNAL/extension ownership. Это консервативный набор зависимостей: normal dependency может заставить RESTRICT отказать, поэтому он не выдаётся за точную эмуляцию PostgreSQL DROP. Определённый blocker — **`journal_c210.writer_generation_pkey`, OID 22796, owner postgres**: обычный индекс вне исходных 300, не TOAST index. Дополнительно обнаружены row types, constraints и column subobjects вне буквального разрешённого набора. Они не добавлялись в allowlist. Ни DROP, ни rollback-пробы DROP, ни BEGIN/LOCK не выполнялись. Перед/после совпали seed journal, schemas/roles/functions, все catalog relation identities и посторонние relations во всей базе, включая TOAST.

**302 fresh-setup conflicts = 300 relations + 2 nonrelation objects**: schema `journal_c210_witness` (OID 22801) и SECURITY DEFINER function `journal_c210_witness.inventory_readback(text)` (OID 22810). Их OID/owner/ACL и полное определение функции совпали с историческим snapshot; четыре archived source SHA проверены. Неизменённый `c_lifecycle.run(resume_prepared=False)` через `c_readback.install` создаёт эти identities, но фактическая архивная команда attempt2 — `c_lifecycle.run(resume_prepared=True)`: attempt2 **переиспользовала** их, а не создала. Inventory содержит run_id `2-10c-stage1` (40 записей); это не отдельное разрешение на удаление schema/function. Они сохранены, свежих конфликтов осталось **302**, fixture readiness **FAIL**. Роли и `journal.lock_keys` не менялись. `FROZEN_BEFORE_PHYSICAL_ATTEMPT3` не выставлялся.

Все safe runtime checks повторены: 48 SHOW sessions и native binary/session/bind probes — **PASS**. Seed metadata: 13 824 000 event / 4 838 400 business rows, bench_event=0, 400 environments / 50 organizations. Полный ordered COPY SHA — **PASS**, каждый столбец каждой строки; combined `7c979ab8373192f679fe1b91791ad580cf8164d6181538dd0ff20a617d4da398` совпадает с исходным seed. Runtime evidence: все три сохранённых контейнера остановлены, IDs и точные mounts/volumes сохранены. Start делался только при пустом gate running `metrilark-ci`; первоначальный четырёхчасовой deadline сохранён при повторной проверке.

Первый собственный r3 bundle имел ложный volume blocker: Docker переставил элементы списка Mounts. Исправлена только новая r3 проверка — сравнение полных mount dictionaries независимо от порядка; подмена mount, container ID или Running=true по-прежнему запрещены. Все 20 исходных diagnostic files/source snapshots сохранены побайтно с path/SHA mapping. После исправления и свежих QA и ревью source review повторены runtime/seed checks и создан указанный выше окончательный seal.

Verification: Python **307 PASS** (2.33s), Rust offline/locked unit tests **7 PASS** (0.95s), mypy **PASS** (2 новых production files), syntax parse **PASS** (3 новых Python files). Ruff CLI/module недоступен; dependency install не выполнялся. Post-seal validation: source/file hashes, sealed SHA и все исторические v4/v4-r2 evidence hashes совпадают. Реальный launcher с точным новым SHA **без execute-флага** → exit 2 / BLOCKED, explicit flag required. Stage2 refusal → exit 2 / BLOCKED. Physical output directory и PERFORMANCE_STARTED отсутствуют.

Команда ниже — **future handoff, НЕ ВЫПОЛНЕНА**. Текущий PREPARED_BLOCKED её отвергнет и с execute-флагом; для physical нужен новый согласованный ready freeze после отдельного решения об оставшихся объектах. Не менять вручную status/SHA. Оценка будущего physical после устранения blockers: **≈1–1,5 часа**, без ожидания CI/QA.

```sh
python3 -B spikes/journal-capacity/c_physical_attempt3.py --freeze spikes/journal-capacity/results/2-10c-stage1/preparation-freeze-v4-r3.json --freeze-sha256 1f76a4f80fc3f1b9e423c723a4af34b06cdcb2f702383d9be3a1173d4a89bf2f --execute-physical-attempt3
```

Предшествующие dirty changes сохранены. Коммитов, push и внешних изменений не было. Итоговая независимая acceptance по финальным evidence выполняется координатором после developer handoff.

### Cleanup attempt2 r3 и freeze v4-r4

Freeze v4-r4 — **FROZEN_BEFORE_PHYSICAL_ATTEMPT3**, blockers 0. Sealed SHA: `1313b138bf1567f8b5ee1809f128d556b7fcdfdc062564ea30a9446328e5b70c`. Исторические v4/v4-r2/v4-r3 и их evidence hashes сохранены.

Очистка r3 — **PASS**: только пять разрешённых table roots, `inventory_readback(text)` и пустая witness schema последней, все **RESTRICT**, одна транзакция. Семантический dry-run: **903 объекта** (595 relations, 302 types, 4 constraints, function, schema), только `journal_c210`, `journal_c210_witness`, `pg_toast`; каждый с provenance от корней. Fresh launcher path/owner/ACL подтверждены, relevant default-ACL overrides отсутствуют. После root/table и catalog locks проверены отсутствие чужих write-XID/prepared transactions и точное совпадение плана в READ COMMITTED. Before/after `journal`/roles/сохраняемые schemas/functions и **4317 unrelated relations** совпали. **Fresh setup: 0 конфликтов, PASS**; schema `journal_c210` сохранена.

Runtime: повторены 48 SHOW sessions, binary session/bind probes, seed metadata и полный ordered COPY всех строк/столбцов — **PASS**; seed combined SHA `7c979ab8373192f679fe1b91791ad580cf8164d6181538dd0ff20a617d4da398` совпал с исходным. CI gate был занят: соблюдено ожидание с исходным четырёхчасовым deadline; каждый start выполнен только при пустом gate. Все три контейнера остановлены, IDs/mounts/volumes сохранены. До cleanup выполнен отдельный read-only dry-run/lock probe с ROLLBACK и 0 DROP — PASS.

Verification: Python **327 PASS**, Rust **7 PASS**, mypy и syntax **PASS**; Ruff недоступен, установка зависимостей не выполнялась. Свежие независимые QA и ревью source reviews — **PASS, findings 0** после исправления default-ACL и DDL/XID races. Postseal — **PASS**: 62 source/22 sealed file hashes, исторические hashes, exact candidate validation; launcher с точным SHA без execute-флага и stage-2 launcher отказали (exit 2), physical/performance markers отсутствуют.

Команда попытки 3 ниже — **НЕ ВЫПОЛНЕНА**; оценка physical **≈1–1,5 часа**, без ожидания CI/QA:

```sh
python3 -B spikes/journal-capacity/c_physical_attempt3.py --freeze spikes/journal-capacity/results/2-10c-stage1/preparation-freeze-v4-r4.json --freeze-sha256 1313b138bf1567f8b5ee1809f128d556b7fcdfdc062564ea30a9446328e5b70c --execute-physical-attempt3
```

Предшествующие dirty changes сохранены. Коммитов, push и внешних изменений не было.

Итоговая независимая QA и ревью acceptance — **PASS, findings 0**: closure, snapshots, все seal/source/evidence hashes и остановленные контейнеры проверены повторно; QA независимо повторил 327 тестов и оба refusal launcher. Следующая задача не начиналась.

### Попытка 3: итог — INCOMPLETE, STOP

Окно открыл координатор 2026-11-14. Прогон запущен командой из freeze v4-r4, sealed SHA `1313b138…5b70c`. В фоне работали посторонние контейнеры other-app-postgres, other-app-redis и other-container; их не трогали. Результат: **INCOMPLETE**, failures=0.

Прогон остановился в самом начале. Монитор VM primary и VM standby не стартовал: «VM requires python3», а в образе `postgres:18.6-bookworm` python3 нет. Freeze v4-r4 не проверял наличие интерпретатора в контейнерах. Из-за этого не появились ни сырые отметки, ни reader marks, ни readbacks, ни логи gate. Монитор хоста отработал чисто: 204 выборки, максимальный шаг 9,4 мкс, error bound ≤30,4 мс. Это не доказательство охвата: без VM-доменов и received_at классификатор даёт INCOMPLETE.

DDL не выполнялся: после прогона объектов `physical_*` и схемы `journal_c210_witness` в БД нет. Seed, тома и контейнеры сохранены, контейнеры остановлены. Пороги, правила фаз, монитор и классификатор после прогона не менялись, ничего не пересчитывалось.

По условию координатора не-PASS означает **STOP**, попытки 4 нет. Итог этапа 1 для C: **STOP**, `CLOCK_CONTINUITY_NOT_PROVEN` остаётся. Capacity — NOT_TESTED, timed workload не запускался.

### Пакет 3-bis: решение владельца

**Вопрос владельцу: разрешить ли одну попытку 3-bis physical-доказательства для кандидата C на томах `metrilark-spike-journal-210`?** Ответ — «да» или «нет». Консилиум разделился 1:1: архитектор — за, QA — STOP до владельца. Координатор голосует STOP, потому что сам ставил условие «без попытки 4».

- **«Да» разрешает ровно одно:** новый freeze с preflight на трёх узлах (по этому пакету), затем один physical-прогон на томах 210 в окне, которое откроет координатор. Защищённые монитор, классификатор, правила фаз, пороги и binary остаются с хешами freeze v4-r4. Любой результат кроме PASS означает окончательный STOP, следующей попытки нет. «Да» **не** разрешает timed workload (этап 2): для него нужно отдельное решение после PASS этапа 1. «Да» не меняет ADR, пороги, W или W+89/W+90.
- **Ограничение даже при PASS.** В Docker на macOS часы всех узлов общие, одно ядро VM. PASS покажет только, что за время прогона не было скачков часов VM и хоста и что их ошибка ≤1 с по NTP-эталону. Он **не** доказывает ≤1 с между реальными независимыми узлами продакшна: это остаётся требованием к развёртыванию по ADR-0001:516.
- **«Нет»:** этап 1 для C окончательно STOP (`CLOCK_CONTINUITY_NOT_PROVEN`), capacity NOT_TESTED, 2-10 остаётся заблокированным. Дальнейший путь — пересмотр ADR или требований, это отдельный вопрос владельцу. Пакет остаётся в репозитории как подготовленный и непроверенный на evidence.

**Разрешённый пакет A–D выполнен. Disposable dry-run-2 — PASS; весь пакет и оба dry-run — НЕ evidence этапа 1.** Исторические attempt2 — **STOP**, v1 — **FAIL**, attempt3 — **INCOMPLETE / STOP** не пересмотрены. Capacity — **NOT_TESTED**, `CLOCK_CONTINUITY_NOT_PROVEN` остаётся. Этот результат не открывает evidence physical window на сохранённых ресурсах 210.

**A — исправления round1.** [Launcher](../../spikes/journal-capacity/c_attempt3bis.py) запускает monitor sidecar только под **UID/GID 65534**, отдельно от postgres **999:999**, с `--cap-drop=ALL`, `--security-opt=no-new-privileges`, read-only root и без PGDATA mount. В обоих прогонах на обеих VM доступ через `/proc/1/root` и открытие PG_VERSION на запись получили **EACCES=13**. Probe не пишет данные даже при неожиданно разрешённом открытии: такой исход блокирует подготовку. Namespace inode `time`/`time_for_children` и boot-id postgres собраны **внешним `docker exec --user postgres`** для `/proc/self/ns` и `/proc/1/ns`; sidecar читает только свои namespace inode. Launcher сравнил все значения — PASS. Python sidecar: **3.13.18**. SECURITY DEFINER/direct-denial и standby replay checks — PASS.

SHA нового freeze захватывается один раз в памяти сразу после создания freeze.json и до lifecycle записывается отдельным exclusive-create `freeze.sha256`. Обе дальнейшие проверки используют тот же ожидаемый SHA; изменение/удаление manifest и изменение `file_hashes`/`source_sha256`/status не могут дать PASS. Финальный seal failure объединяется исходным **неизменённым `decision()`**, сохраняя приоритет FAIL. Регрессии воспроизвели прежний ошибочный PASS до исправления.

**B — ровно один разрешённый pull:** `docker pull python:3.13-slim-bookworm`, 2026-11-14 **06:09:34–06:09:39 UTC**, **5,36 с**. Сразу закреплены RepoDigest/time/size и константа launcher:

`python:3.13-slim-bookworm@sha256:a5a7017efc5969e00ae2b91c8eb0631049a569652aa4ffc4501769049ae45c72`

Размер image — **145 892 945 bytes**. Других pulls не было; Compose и sidecar используют `--pull never` / `--pull=never`.

**C — два отдельных disposable прогона.** Точные profiles: dry-run-1, проект `metrilark-210p-dryrun-3b15a1110001`, порты **39432–39434**; dry-run-2, проект `metrilark-210p-dryrun-3b15a2220002`, порты **39532–39534**. Binding маршрутизирует оба PostgreSQL constructors, imported outputs/compose/seed paths и fresh FINALIZE subprocess только на эти ресурсы. CI quiet-wait заменён в disposable binding на read-only background snapshots: параллельная работа разрешена владельцем. Оригинальные phase rules, thresholds, sampler, classifier, lifecycle, SQL/readback/validators и Rust source не менялись.

| Dry-run | Домен preflight | Статус | Samples | Длительность samples |
|---|---|---|---:|---:|
| 1 | `host` | **PASS** | 128 | 6.356 с |
| 1 | `vm_primary` | **INCOMPLETE** | 112 | 5.550 с |
| 1 | `vm_standby` | **INCOMPLETE** | 110 | 5.451 с |
| 2 | `host` | **PASS** | 122 | 6.059 с |
| 2 | `vm_primary` | **PASS** | 110 | 5.450 с |
| 2 | `vm_standby` | **PASS** | 108 | 5.350 с |

Первый результат — **PREPARED_BLOCKED / classifier INCOMPLETE**, lifecycle не стартовал. Полный запуск **143,44 с** (06:11:02–06:13:26 UTC), seed **130,1 с**. Диагноз: wrapper оставлял `sys.stdout=Tee` после закрытия raw-файла; Python shutdown flush выдавал `ValueError: I/O operation on closed file` и **exit 120** на обеих VM, хотя sampler выдал end record. Это воспроизведённый launcher defect, не нагрузочный шум. Добавлен subprocess regression: до исправления exit 120, после — exit 0. Wrapper восстанавливает исходный stdout в `finally` до закрытия raw. Исправлен только wrapper; первый прогон сохранён полностью.

Повторный результат — **PASS / exit 0**, failures=0, incomplete=0; clock/phase/step classifiers — **PASS**. Полный запуск **1122,76 с (18,71 мин)**, 06:14:55–06:33:38 UTC; seed **142,4 с**, естественная canary preparation **824,55 с**, round **18,44 с**, standby confirmation после round **7,79 с**. Полный исходный seed: **13 824 000 event rows / 4 838 400 business rows**. Отработали 48 fixture reader admissions/drain, настоящий due guard, interrupted DETACH → fresh FINALIZE, обе leaves, committed DROP, primary/standby native+SQL readbacks, server-log gates, canary scans и append-only raw journal. Принудительного CHECKPOINT не было. Поле native_status=INCOMPLETE — исходное поведение continuous-clock native harness; окончательный результат получен из raw evidence неизменным classifier.

Полный clock coverage: host **19 338 samples**, primary **19 324**, standby **19 322**; все PASS. Максимальный наблюдаемый gap **60,24 мс**, step **2,957 мс**, sample error bound **114,492 мс**. Эти значения не меняют frozen thresholds и не доказывают ≤1 секунды на независимых production nodes: контейнеры Docker Desktop используют clocks общей Linux VM.

Новый dry-run seal: `94abc01e4f918f05810da2ba0d55eb465d90a8d436fbac9e12a8eb3c091c42d3`. Он имеет отдельные имя/путь и `evidence:false`; future evidence freeze с ним не совмещается. Проверка до QA зафиксировала совпадение 68 source hashes с dry-run-2 seal **на момент закрытия прогона**. После QA изменены только `c_attempt3bis.py` и `tests/test_c_attempt3bis.py`: текущая integrity/delta явно содержит old/current SHA обоих файлов и `current_sources_equal_dryrun2_seal:false`. Текущий launcher закономерно отказывает при проверке старого source snapshot. Сам seal, все его file hashes и все 25/85 артефактов обоих прогона сохранены побайтно; исторический v4-r4 SHA `1313b138…5b70c` сохранён.

**Ресурсы.** Docker envelope: **5 CPU / 10 697 711 616 bytes**. PostgreSQL limits: primary **3 GiB**, standby **1 GiB**, control **256 MiB**; два monitor sidecar — каждый **0.15 CPU / 64 MiB**, pids limit 32, отдельные preflight/physical output volumes. Измерение lifecycle: primary **1.999 GiB**, standby **445.2 MiB**, control **28.22 MiB**, monitors **14.22 / 14.16 MiB**. Это snapshots, не измеренные пики. Диск проверен до pull/запусков: **599 GiB** свободно, при seed **587 GiB**, после cleanup **599 GiB**.

Cleanup-1 и cleanup-2 — **CLEANED_EXACT_OWNED_RESOURCES**: только точные container/volume/network names из собственного binding, ownership labels проверены перед удалением. Sidecar/init containers удалились через `--rm`; очистка каждого прогона удалила остальные 3 containers, 5 volumes и network. Остаток собственных ресурсов — **0**, обе сети отдельно проверены отсутствующими. Before/after-1 и before/after-2: foreign container IDs/names/states и список трёх 210 volumes совпали, все preexisting volumes сохранились. `other-app-*`, `other-container`, остановленные 210 containers и CI не exec/inspect/изменялись. Во время второго seed через global `docker ps` наблюдались временные сторонние `metrilark-live-58e5185560d14acaf3c9a1e7-*`; к финальному snapshot они исчезли независимо от нашего cleanup. Никаких prune, pattern deletion или действий с чужими ресурсами не было.

**Обновлённая hash reconciliation:** полная таблица old/current SHA — **81 equal / 2 разрешённых launcher changes / 1 missing** из 62 frozen source и 22 file entries; новые launcher/preflight/test файлы перечислены отдельно. Missing — исторический `.pytest_cache/.gitignore`, cache не воссоздавался.

| Frozen файл | Старый → текущий SHA prefix | Сравнение |
|---|---|---|
| `c_clock_monitor.py` | `3a7c3e4f7fa7…` → `3a7c3e4f7fa7…` | equal: неизменные frozen bytes |
| `c_clock_classifier.py` | `8dcfdd0bfe72…` → `8dcfdd0bfe72…` | equal: неизменные frozen bytes |
| `c_phase_rules.py` | `ba388f9b9ff4…` → `ba388f9b9ff4…` | equal: неизменные frozen bytes |
| `c_attempt3_validation.py` | `1c1c8960b588…` → `1c1c8960b588…` | equal: неизменные frozen bytes |
| `c_final_validation.py` | `4f46c6f804b3…` → `4f46c6f804b3…` | equal: неизменные frozen bytes |
| `c_readback.py` | `51297b4398c6…` → `51297b4398c6…` | equal: неизменные frozen bytes |
| `c_clock_session.py` | `9291163633f7…` → `38ce77a371ae…` | changed: только launcher transport/config |
| `c_physical_attempt3.py` | `85261fb4b8d9…` → `e9af2fd194f2…` | changed: только launcher transport/config |

**Post-QA diagnostic-only fix.** Свежие QA и ревьюер подтвердили один minor: ошибка after-cleanup snapshot/comparison/write маскировалась повторным exclusive-create `cleanup.json`. Исправлен только cleanup reporting launcher и regressions. Успешный `cleanup.json` сохраняется; subsequent failure сохраняет исходный exception, точный stage и успешный cleanup result в отдельном уникальном `cleanup-error-N.json`, возвращает nonzero и **не рекомендует повторить успешную очистку**. Реальная ошибка cleanup имеет отдельный `CLEANUP_BLOCKED` diagnostic с recovery. Проверены snapshot/comparison и все result writes cleanup-finalizer, collision существующего diagnostic, ошибка записи самого diagnostic и сохранение original exception cause. Post-QA verification: Python **390 PASS**, mypy changed launcher **PASS**, AST **PASS**, diff/link checks **PASS**. Этот fix проверен offline на failure branches; **нового Docker-run или pull не было**, успешный live path относится к сохранённому до QA source snapshot. Финальная независимая acceptance: свежая QA — **PASS, findings 0** (390 tests, diff/link/hash checks), ревьюер follow-up — **PASS, findings 0** (6 failure branches, security/artifact checks); единственный minor закрыт.

**D — проверка и предел результата.** Проверка до QA: Python **376 PASS**, spike Rust **7 PASS**, корневой `cargo test --locked --offline` **PASS / exit 0**, mypy **6 source files PASS**, AST **6 changed Python files PASS**, `git diff --check` PASS. Rust команды использовали toolchain PATH `1.99.1-aarch64-apple-darwin`; Rust не изменялся. Ruff отсутствует; зависимости не устанавливались. NOT_EVIDENCE-1 и NOT_EVIDENCE-2 помечают **каждый артефакт**, включая raw и seal, как НЕ stage1 evidence. Синтетические fixture results остаются НЕ evidence. Первая независимая проверка вернула единственный minor, исправленный выше; повторная проверка acceptance — **PASS, findings 0**. Координатор независимо перепроверил reconciliation и 25/85 manifest hashes без расхождений. Acceptance относится к пакету и diagnostic-only fix; оба dry-run остаются НЕ stage1 evidence.

Область изменений — только `spikes/journal-capacity/**` и этот review report. Коммитов, push и внешних изменений не было.

## Согласование O-7 по решению 2-14

**2026-11-14, документальное изменение без запуска нагрузки.** Владелец выбрал цель **500 EPS** вместо прежней предварительной **1000 EPS**. [Решение консилиума 2-14](../backlog/stage-2.md#решение-консилиума-2-14) уточняет [карту последующего согласования](owner-decision-2-10-o7.md#карта-последующего-согласования). Все предыдущие разделы этого отчёта, значения, freeze и результаты сохраняются как история. Capacity остаётся **NOT_TESTED**, 2-01/2-07 **CLOSED**; изменение документов не даёт physical PASS или разрешения на нагрузку.

### Freeze 3-bis: цель только как метаданные

Разрешение владельца «те же хеши» относится к защищённым байтам **freeze v4-r4**: монитор, классификатор, правила фаз, пороги и binary не переводятся на новое расписание. Physical proof этапа 1 расписание поступления не использует. Новый freeze 3-bis записывает O-7 = **500 EPS только как метаданные**, сохраняя защищённые хеши v4-r4; historical freeze не перезаписывается. Изменение ADR-0001 тикетом 2-14 **не блокирует 3-bis**: сверка проверяет хеши исходников спайка, новый freeze фиксирует ADR на момент создания. Один physical-прогон, любой не-PASS — окончательный STOP; timed workload этим разрешением не открыт. Пауза тяжёлой нагрузки сохраняется до сигнала владельца.

### Этап 2: отдельный тикет харнесса и новый freeze

В `spikes/journal-capacity/src/main.rs`, `classifier.py:164`, `run_frozen.py`, `c_freeze.py` зашита прежняя цель **1000 EPS**. **2-14 не меняет `spikes/**` и не подтверждает готовность харнесса к 500 EPS.** До любого замера этапа 2 отдельный тикет должен перевести параметр скорости и порог очереди и создать **новый freeze этапа 2 с новыми хешами** после physical PASS и отдельного допуска. Новый код нельзя подставлять под freeze 3-bis или исторический freeze ID.

| Параметр этапа 2 | Требование после 2-14 |
| --- | --- |
| Offered B1 / B10 / B100 | **500 EPS**: **500 / 50 / 5 req/s** вместо прежних 1000 / 100 / 10 req/s |
| Measured-окна / события | **60 / 60 / 300 с**, **30 000 / 30 000 / 150 000** событий; длительности не сокращать |
| Общий лимит / drains | **3300 с** = 3×60 с warmup + 60/60/300 с measured + max 9×300 с repeats; дополнительно **≤15 drains ≤30 с каждый** |
| Latency / ошибки | lookup p95 **≤20 мс**, successful ACK и **all scheduled→result p95 ≤200 мс**; ошибки, partial success, unresolved/dropped arrivals или превышение порога — FAIL |
| Пограничный профиль | Stable borderline lookup 16–20 мс или scheduled total 160–200 мс требует **всех 3×300 с PASS** affected profile; явный FAIL не повторять ради PASS |
| Instability | last-third p95 > first-third×1,25 **и** прирост >5 мс сохраняются; queue growth **>500 событий** вместо >1000 сохраняет ≈1 с отставания при новой цели. Решение **2:1**, строгий вариант QA; особое мнение архитектора — оставить абсолютные 1000 |
| Seed | **13 824 000 event + 4 838 400 business**: из **40 EPS × окна**, не из цели теста; распределение/duplicates/two kids прежние |
| Конкурентность | **48 overlapping writers** из конверта соединений/локов; freeze обязан принудительно создавать их перекрытие **даже при B100 5 req/s** |
| Ресурсы / privacy | Primary **3 ГиБ**, standby **1 ГиБ**, control **256 МиБ**, на **5 CPU**; W-окна, locks, ACK/noCancel и physical/privacy gates прежние |
| Итог | **FULL PASS всех B1/B10/B100 в 2-10 и прежние условия gate 2-07**; полные vectors/counters/clocks/ресурсные snapshots для независимого recomputation, без ex-post tuning и стирания отрицательного baseline |

**Конверт и риски.** Пик уже **500 EPS × 30 мин**: тест теперь проверяет сам пик; прежнее «1000 EPS (2× пик), потолок поднят» не действует, 2× headroom не доказан. Глобальный admission-потолок **600 EPS** выведен из конверта и сохраняется; поднимать его для теста не нужно. Диапазон выше 500 до 600 EPS допускается, но не проверен. Квоты и abuse автоматически не снижаются: проект **100/300 EPS**, организация **200 EPS**, допуск **20 000**, trial **4 000**, резерв **64 МиБ**, abuse **5000 req/s × 10 мин** остаются. В [5-02](../backlog/stage-5.md#5-02-нагрузка-и-память) отдельный valid-тест выше 600 EPS проверяет 503 с `Retry-After`, отсутствие journal-записи сверх потолка и RSS в бюджете.

**Worker и стоимость.** Worker **≥2000 EPS** выведен из догона backlog: 4 ГиБ /800 Б ≈5,37 млн событий за 1 ч +40 EPS ≈1530 EPS, с запасом до 2000. Требования догона после outage, RTO и корректности не уменьшаются ([capacity §2](../architecture/capacity.md#2-бюджеты-памяти-rss), [3-02/3-03](../backlog/stage-3.md#3-02-worker), ADR-0006). O-1 **€101.98–121.98/мес** не пересчитывается: экономия и снижение себестоимости 5-05 **не доказаны** до измерения этапа 2 2-10.

**Исторический CPU-прокси.** Для B1 при **1000 queries/s** сохраняются обе диагностические оценки **≈79%** (20 тёплых наблюдений) и **≈96,6% от 5 CPU** (медианы всех шести наблюдений в «Конечной диагностике C»). Это planning+execution арифметика, без доказательства capacity/полного CPU; INSERT/WAL/SyncRep и конкуренция ещё не измерены. Любое «вдвое меньше при 500» — арифметика, не доказательство; риск не снят. Триггер ADR-0001 «брокер выше ≈1000 EPS» сохраняется как триггер пересмотра архитектуры с оговоркой «не проверено выше 500 EPS». Login-abuse ADR-0003 1000 req/s остаётся самостоятельной проверкой.

**Предложение отдельного тикета (не начат).** «Харнесс этапа 2 2-10 на O-7 = 500 EPS». Пишет только `spikes/journal-capacity/**` и новый раздел этого отчёта; после отдельного поручения параметризует offered rate сквозь Rust runner, launcher/freeze и independent classifier, задаёт B1/B10/B100 =500/50/5 req/s и queue growth >500, закрепляет regression cases на границе 500/501 и несовместимость старого freeze. Сохраняет все строки протокола выше, принудительное перекрытие 48 writers при B100, защищённые байты/хеши и evidence 3-bis. Готово, когда offline-проверки подтверждают расписание, totals, очередь, overlap и отказ на stale freeze, создан новый freeze этапа 2 с новыми хешами; запуск требует physical PASS и отдельного допуска владельца. Никаких замеров, нового кандидата, изменения ресурсов/порогов, коммита, push или следующей задачи автоматически.

**Проверка документов 2-14.** `python3 -I docs/contracts/fixtures/verify.py` — PASS без schema-библиотек; затем существующим `target/ci/venv/bin/python` основного проекта напрямую выполнен `-I docs/contracts/fixtures/verify.py --require-schema`: **25 vectors, 42 ids, 54 golden, 435 privacy, 54 dto, 22 csv, 63 auth, 9 tenancy**, **289 broken fixtures rejected**, exit 0. Проверены все относительные ссылки девяти изменённых файлов: **628**, в том числе **200 fragments** (из них 35 GitHub line anchors), **0 ошибок**. `git diff --check` — PASS; старый текст этого отчёта сохранён побайтно как префикс, исторические карточки 2-00/2-08/2-13 и прочие карточки вне области 2-14 не изменены. Полный поиск по `docs/` для 1000 / 1 000 / 2000 / 5000 / EPS оценён по смыслу: текущая цель 500, прежние цели/CPU-прокси и frozen thresholds — история, broker/login-abuse/кардинальность/сверки/DTO-лимиты/единицы времени — самостоятельные величины. `docs/adr/README.md:38` всё ещё описывает исторический spike 1000 EPS; индекс вне разрешённых путей, его следует отдельно уточнить как историю 2-00 со ссылкой на текущую цель. ADR-0004 и ADR-0003 поправок по O-7 не требуют. Canonical direct-documentation path и текущий запрос имеют приоритет над локальными требованиями отдельного QA, коммита и продолжения следующей задачи. Проверка diff выполнена самим исполнитель, независимое QA здесь не заявляется. Commit/push/deploy, `scripts/ci.sh`, Docker, сборки, external writes и запуск следующего тикета отсутствуют.

## Попытка 3-bis: evidence-запуск

Владелец разрешил 3-bis («да»): новый freeze с preflight на трёх узлах, затем ровно один physical-прогон на томах `metrilark-spike-journal-210` в окне координатора. После отметки старта physical любой не-PASS — окончательный STOP. Подготовка до этой отметки повторяема по решению координатора 2026-11-14. Timed workload не разрешён. O-7 = 500 EPS попадает во freeze только как метаданные.

**Подготовка 1 — PREPARED_BLOCKED из-за дефекта launcher (2026-11-14).** Реальный `docker compose config --format json` вернул `entrypoint: null` у primary/control; `get("entrypoint", image_entrypoint)` оставил None и вызвал ложный `210 command/entrypoint/loopback port bindings mismatch`. Порты и Cmd совпали, у standby entrypoint задан. Контейнеры не стартовали, DDL, physical и нагрузки не было. **Physical не начинался, попытка НЕ израсходована по решению координатора 2026-11-14** (прецедент v4…v4-r4). Повтор подготовки не даёт эффекта «повторять до PASS»: ни одного physical-исхода ещё нет. Пять исходных файлов, включая ошибочный final STOP, сохранены побайтно в preparation-1-blocked-launcher-defect; `hash-reconciliation.json` оставлен на месте.

Launcher теперь наследует entrypoint образа при null/отсутствии ключа, сохраняя явный пустой override. Реальный JSON без секретов встроен в pytest-фикстуру `resolved_compose_config` в `tests/test_c_evidence3bis.py`. Перед повторной подготовкой активные файлы и sidecar/preflight-каталоги переносятся без перезаписи в уникальный `preparation-N-archive`; архивы не входят в hashes нового freeze. Отказ блокировки, исключения подготовки/остановки, ошибки freeze/seal/completion и сигналы подготовки пишут PREPARED_BLOCKED с причиной и `final_stop: false`, без final STOP. Неподтверждённая остановка по-прежнему оставляет CI lock в карантине.

Найдены и устранены пути преждевременного STOP/расходования: `finalize_preparation` (blockers и ошибки финализации), `interrupted_evidence` (подготовка ошибочно считалась потраченной по preparation-started), terminal completion publication failure в `run_locked`, а также ранняя запись `physical-started.json` до disk/sidecar/runtime/identity/guard проверок в `_execute_locked`. Теперь эта запись находится непосредственно перед стартом physical-контейнеров после всех read-only проверок. Существующий, даже частично записанный physical marker запрещает повтор; после его записи ошибка старта/сигнал не открывает новую попытку. `record_stop` и `finalize_result` дополнительно отклоняют вызов без physical marker. Отказы до marker не создают physical-result или STOP.

В пакете 3-bis был только одноразовый dry-run. Evidence-режим добавлен в launcher (`c_evidence3bis.py`, `c_evidence3bis_checks.py`, `c_attempt3bis.py`, `c_preflight.py`). Монитор, классификатор, правила фаз, пороги, `src/**`, `sql/**`, compose и binary побайтно равны freeze v4-r4; сверка — hash-reconciliation, binary `ec536b00…0483`. Сверх пути dry-run-2 есть ровно две процедурные защиты, одобренные координатором:

- подготовка (`--prepare-evidence-freeze`) отделена от прогона (`--execute-evidence-physical`);
- повторный прогон отклоняется.

На всё время работы контейнеров launcher держит общую CI-блокировку `/tmp/metrilark-ci.lock` по протоколу `scripts/ci/lib.sh`. Если блокировка занята, launcher отказывает до start, и попытка не тратится. SIGTERM, SIGINT и SIGHUP переводятся в управляемую остановку под блокировкой. На время приобретения блокировки эти сигналы заблокированы через `pthread_sigmask`: прежняя маска восстанавливается только после регистрации владельца для финальной очистки. Свой `reap` удаляется через `finally`, в том числе при ошибке повторной проверки владельца.

**SIGKILL не перехватывается.** Если он пришёл после start, контейнеры 210 и sidecar-мониторы могут остаться работающими, а STOP и interruption evidence — отсутствовать. В блокировке может остаться числовой PID погибшего launcher-а; `lib.sh` вправе автоматически reclaim-ить его, поэтому наличие блокировки больше не защищает контейнеры. До возобновления любого CI оператор/координатор обязан выполнить `docker compose -p metrilark-spike-journal-210 -f spikes/journal-capacity/compose.yml stop`, отдельно остановить оставшиеся sidecar-ы по проверенным именам/ID, убедиться, что `docker ps --filter name=metrilark-spike-journal-210 --format '{{.Names}}'` пуст и launcher завершён. Начатая прерванная попытка остаётся STOP и никогда не становится PASS; отсутствие записанного STOP не даёт права на повтор.

### Итоги 3-bis (2026-11-15)

**Окончательный STOP C; capacity NOT_TESTED.** После первого physical INCOMPLETE (`57P03`, узел ещё запускался; архив) владелец разрешил один последний повтор (`c191563e`). Повтор 1 с freeze `65223065825f2904f626fec3ce9ce8112b6a8b51833aced45e6ab77266e2effb` прошёл подготовку, но 12-секундная проба до отметки с gate **85 мс** заблокировала physical без траты попытки: primary first/max **95,7/95,7 мс**, standby **51,6/137,8 мс**. Прежняя подготовка и блокированная проба сохранены в `preparation-4-archive`; архивы `preparation-1-blocked-launcher-defect`, `preparation-2-archive` и `preparation-3-archive` также сохранены.

**CFS-диагностика — НЕ evidence.** По записи предшествующей диагностики `diagnostic-cfs-20261115T103141Z` / `diagnostic-cfs-aprime-20261115T110147Z` вне репозитория стартовый всплеск упирался в CFS-квоту sidecar `--cpus=0.15`; при 1.0 первый gap был **≤55,4 мс**, `nr_throttled=0`. Причина и разрешение поднять квоту зафиксированы [владельцем](owner-decision-2-10-o7.md) (`126cceaf`) и commit `c91bf0ec`; это диагностика старта, не physical или capacity PASS.

**Повтор 2.** Commit `8f1fd69d` запечатал freeze **`6c429b87e68e54b310c2f1655b48ad823df304deb95c8e2332c700002a47da40`**, `FROZEN_BEFORE_PHYSICAL_3BIS`, blockers пусты, previous — `65223065…`. Подготовка завершена, 12-секундная проба **PASS**. CPU-квота как причина стартовой паузы устранена; отсутствие паузы подтверждено этим прогоном. Сэмплер, классификатор и пороги не менялись.

Все интервалы ниже пересчитаны как разность `mono_ns` **соседних `type=sample`** в соответствующих `raw/clock-*.jsonl`, округлены до 0,1 мс. В каждой ячейке **first / max**, включая прогрев; первая пара не исключается из максимума. В первой группе пути относительно `preparation-4-archive/`, во второй — относительно активного `results/2-10-3bis/`.

| Повтор / поток | host, мс | vm_primary, мс | vm_standby, мс |
| --- | --- | --- | --- |
| 1: `preparation-warmup-1794738156177181000` | 50,8 / 59,3 | 86,5 / 101,8 | 87,4 / 99,4 |
| 1: `preflight` | 58,8 / 59,2 | 55,5 / 58,9 | 92,3 / 92,3 |
| 1: `physical-prestart-warmup-1794738400892287000` | 54,0 / 59,9 | 100,7 / 100,7 | 101,2 / 101,2 |
| 1: `physical-prestart-probe-1794738400892287000` | 54,7 / 59,9 | 95,7 / 95,7 | 51,6 / 137,8 |
| 2: `preparation-warmup-1794745452392340000` | 50,1 / 57,5 | 50,3 / 53,2 | 50,5 / 53,0 |
| 2: `preflight` | 50,4 / 58,1 | 50,2 / 53,8 | 51,5 / 58,0 |
| 2: `physical-prestart-warmup-1794745497559440000` | 59,0 / 59,0 | 51,5 / 53,6 | 51,2 / 51,6 |
| 2: `physical-prestart-probe-1794745497559440000` | 53,5 / 59,3 | 50,1 / 53,4 | 50,3 / 59,0 |
| 2: physical `raw` | 54,0 / 87,7 | 52,7 / 60,4 | 51,1 / 89,3 |

**Физический итог (`6bdaf023`).** Launcher запущен **12:24:56 UTC**, physical marker — **12:25:10**, мониторинг — примерно **12:25:11–12:43:08** (≈1076 с); весь запуск завершён 12:43:08 UTC. В physical-result.json `phase_summary=PASS`, `step_summary=PASS`, часы host/primary PASS, standby INCOMPLETE, `native_status=INCOMPLETE`. Все physical sample gaps ниже частотного порога **100 мс**. В raw standby ровно одна запись `type=error`: `SNTP periodic: timed out`, без timestamp; источник монитора — `time.cloudflare.com`. Между опорными точками **+240,063…+360,055 с** от start-reference разрыв **119,991 с >90 с**; завершение `clean=false`. Время самой ошибки из этой записи не определяется. STOP.json фиксирует `missing clean monitor exit`, `monitor/reference failure`, `reference gap/order exceeds90s`, `next_attempt_allowed=false`.

Это окончательный STOP последнего разрешённого повтора C. **Ёмкость ни опровергнута, ни доказана**: timed workload не выполнялся; из таймаута SNTP вывод о базе не следует. 2-01/2-07 остаются CLOSED, условный 2-15 закрывается без работы, дальнейшее решение — за владельцем; новых прогонов нет.

**Известный красный тест исправлен после 3-bis:** `test_static_descriptors_are_derived_from_current_inputs` теперь сверяет исторический `adr_sha256` с полной константой `35ead7ac23ebd3675f333f0732e9d693c7b4c9f3ab3e522c772e6477c7ae7914`, исключая живой ADR из исторического сравнения; остальные descriptors сравниваются как прежде. Сверка `static_checks()` допускает только точный новый SHA `7301655d082b675d780ad664ea3faced1aab2d3bc0b57710307614afc2fefab1` для `tests/test_c_attempt2_cleanup.py` как явное исключение B′; остальные 83 защищённых файла побайтно прежние, 3-bis завершён, новых прогонов нет.

### Карантин CI-блокировки: как снять вручную

Если launcher не смог подтвердить остановку контейнеров 210 (или sidecar-мониторов), он не снимает блокировку. Вместо pid он пишет в `/tmp/metrilark-ci.lock/pid` метку `quarantine-3bis-<ns>`. `scripts/ci/lib.sh` считает невалидный PID занятым и не делает reclaim, поэтому ни один `ci.sh` не стартует. При ошибке записи, replace или fsync карантина срабатывает fallback: `pid` отсутствует, а `quarantine.tmp` может остаться. Отсутствующий PID CI тоже считает занятым; это отдельный случай восстановления, описанный ниже.

**Когда снимать безопасно.** Только при выполнении всех условий:

- все три контейнера проекта и sidecar-ы остановлены: сначала `docker compose -p metrilark-spike-journal-210 -f spikes/journal-capacity/compose.yml stop`, отдельно остановить оставшиеся sidecar-ы по проверенным именам/ID; затем `docker ps --filter name=metrilark-spike-journal-210 --format '{{.Names}}'` пуст (фильтр покрывает и sidecar-ы `metrilark-spike-journal-210-3bis-*`);
- процесс launcher завершён: `pgrep -f c_attempt3bis.py` пуст;
- оператор записал точную ожидаемую метку `quarantine-3bis-<ns>` из `pid` и сверил её с данным запуском 3-bis; число, чужую живую блокировку и неподтверждённое происхождение не трогать;
- координатор знает о снятии, и evidence-каталог `spikes/journal-capacity/results/2-10-3bis/` сохранён как есть.

**Сериализация обязательна.** Координатор вводит общее окно обслуживания: все CI и evidence launcher-ы завершены, новые запуски запрещены во всех сессиях, снятием занимается ровно один оператор. Сохранять это окно до завершения удаления либо расследования/восстановления. `reap` ниже совместим с сериализацией reclaim в `lib.sh`, но сам `lib.sh` не проверяет `reap` при создании нового каталога. После rename новый CI мог бы занять освободившийся путь. Поэтому ни один rename и ни одна проверка PID не заменяют общее окно; если его обеспечить нельзя, процедуру не выполнять.

**Процедура (только после проверки условий; определения и вызовы ниже — инструкция, не выполненное восстановление):** атомарно перенести каталог в уникальный `/tmp/metrilark-ci.lock.removing.<точная-метка>`, повторно сверить маркер в перенесённом каталоге и удалять только его. При несовпадении восстановить каталог и остановиться. Если исходный путь уже занят, не перемещать внутрь него и не трогать нового владельца: оставить detached-каталог для расследования, окно обслуживания не снимать.

```sh
remove_3bis_quarantine() (
    expected=$1
    source=$2
    case "$expected" in quarantine-3bis-*) ;; *) return 1 ;; esac
    ns=${expected#quarantine-3bis-}
    case "$ns" in ''|*[!0-9]*) return 1 ;; esac
    case "$source" in pid|quarantine.tmp) ;; *) return 1 ;; esac
    lock=/tmp/metrilark-ci.lock
    moved="$lock.removing.$expected"
    inode=$(ls -di "$lock" | awk '{print $1}')
    [ -n "$inode" ] || return 1
    matches() {
        [ -d "$1" ] && [ ! -L "$1" ] &&
        [ "$(ls -di "$1" | awk '{print $1}')" = "$inode" ] &&
        [ -f "$1/$source" ] && [ ! -L "$1/$source" ] &&
        [ "$(cat "$1/$source")" = "$expected" ] || return 1
        if [ "$source" = quarantine.tmp ]; then
            [ ! -e "$1/pid" ] && [ ! -L "$1/pid" ] || return 1
        fi
    }
    matches "$lock" || return 1
    [ ! -e "$moved" ] && [ ! -L "$moved" ] || return 1
    mkdir "$lock/reap" || return 1
    if ! matches "$lock"; then
        rmdir "$lock/reap" || return 1
        return 1
    fi
    if ! mv "$lock" "$moved"; then
        rmdir "$lock/reap" || return 1
        return 1
    fi
    if ! matches "$moved"; then
        if [ ! -e "$lock" ] && [ ! -L "$lock" ]; then
            mv "$moved" "$lock" || return 1
            rmdir "$lock/reap" || return 1
        fi
        printf '%s\n' 'STOP: marker mismatch; investigate before resuming CI' >&2
        return 1
    fi
    rm "$moved/$source" || return 1
    rmdir "$moved/reap" || return 1
    rmdir "$moved"
)
# Подставить ранее записанную точную метку, сохраняя окно обслуживания:
# remove_3bis_quarantine 'quarantine-3bis-<ns>' pid
```

Каждый отказ, существующий `reap`, неожиданный файл или ошибка удаления означает остановку и расследование, без рекурсивного удаления и без повторного запуска CI. Восстановление при несовпадении безопасно только при действующем общем окне; если обнаружен новый каталог блокировки, detached-каталог сохраняется, чужой каталог не меняется.

**Отдельное восстановление fallback без PID.** Только если launcher и контейнеры/sidecar-ы остановлены, а сохранённый `quarantine.tmp` содержит полную точную метку `quarantine-3bis-<ns>`, связанную именно с данным 3-bis, записать её и в том же сериализованном окне вызвать функцию с аргументом `quarantine.tmp` вместо `pid`. Функция проверяет отсутствие `pid` до переноса и после него и повторно сверяет метку. Если `quarantine.tmp` отсутствует, пуст, повреждён либо происхождение нельзя доказать, остановиться для ручного расследования: один отсутствующий PID не разрешает удаление блокировки.

Карантин не делает результат прогона PASS: прерванный или неподтверждённый прогон остаётся STOP.

## 2-17: критерии PASS/FAIL/INVALID (зарегистрированы до прогона)

**Область регистрации:** один C, один frozen experiment на **500 EPS**, обязательны B1/B10/B100: **500/50/5 req/s**, measured **60/60/300 с**, **30 000/30 000/150 000 событий**. Capacity **NOT_TESTED**; 2-01/2-07 **CLOSED**. Этот раздел не разрешает нагрузку, diagnostic/equivalence или seed: всё это возможно только после отдельного GO координатора фазы 2. Physical clock proof остаётся в 5-03 по принятому 2-16.

**PASS:** все B проходят lookup p95 **≤20 мс**, successful ACK p95 **≤200 мс** и **all scheduled→result p95 ≤200 мс**, без ошибок, partial success, unresolved/drop, нарушения очереди и instability. Квантили пересчитываются независимо по полным per-request vectors, без subsampling. Stable borderline lookup **16–20 мс** либо ACK/total **160–200 мс** требует всех **3×300 с PASS** affected profile в том же frozen experiment; это часть протокола, а не повтор проваленного порога.

**FAIL:** только непройденный порог: errors/partial success/unresolved/drop **>0**, latency breach, instability last-third p95 **>first-third×1,25** и прирост **>5 мс**, либо queue growth **>500 событий**. Ровно **500** не FAIL по очереди. Instability FAIL остаётся FAIL даже при чистых repeats. BEGIN **≤2 с** и ACK **≤25 с** считаются от полного тела по monotonic; поздний primary timestamp не продлевает их. Доказанный FAIL сохраняется при missing vectors/drain или другом дефекте evidence; reasons содержат и нарушение, и дефект измерений, а квантили неполного набора не вычисляются. Явный FAIL не повторяется ради PASS; foreign load без доказанной causality не оправдывает повтор.

**INVALID:** сбой стенда/измерения: missing vectors, mismatch настроек/плана, нарушение freeze, overlap менее **48** разных writers, превышение **1024 locks** или несоответствие fast-path PostgreSQL 18, превышение бюджета/drains. Допустимость повтора определяется независимым пересчётом сырых vectors/controls/timing/budget предыдущей попытки тем же классификатором, включая STARTED без result.json: доказанный FAIL закрывает повтор, иначе неполные данные дают INVALID; recorded result не задаёт статус, расхождение recorded/recomputed фиксируется дефектом. PASS и FAIL не допускают повтора. INVALID допускает **ровно один повтор всего эксперимента** по тому же протоколу со вторым заранее зарегистрированным run ID и сохранением обоих evidence. Второй INVALID оставляет gate **CLOSED**, требуется отдельное решение; следующего кандидата автоматически нет.

**Бюджет:** **3300 с = 3×60 с warmup +60+60+300 с measured +max9×300 с repeats** — сумма offered-окон по плану; фактический `offered_end_us` каждой фазы из drain-записи runner-а проверяется на равенство `seconds×1e6`, иначе INVALID. Межфазные накладные расходы (запуск процесса, проверки freeze) не являются offered load и не списываются в **3300 с**; monotonic start/end каждой фазы и пауз между ними записываются в evidence. Overlap **48 writers** выполняется сразу после warmup каждого B, до measured, в пределах drain-окна этого warmup: **drain+overlap ≤30 с**, иначе INVALID; тайм-аут overlap — оставшаяся часть этого окна. Это один из **≤15 drains** (**3** warmup + **3** measured + **≤9** repeats), отдельно от offered-бюджета. Полные **60 с** warmup сохраняются; overlap не входит в measured-векторы и totals.

**Новый харнесс:** [stage2.rs](../../spikes/journal-capacity/src/bin/stage2.rs), [stage2_lock_keys.sql](../../spikes/journal-capacity/sql/stage2_lock_keys.sql), [stage2_run.py](../../spikes/journal-capacity/stage2_run.py), [stage2_freeze.py](../../spikes/journal-capacity/stage2_freeze.py), [stage2_classifier.py](../../spikes/journal-capacity/stage2_classifier.py), [офлайн-тесты](../../spikes/journal-capacity/tests/test_stage2.py). Offered rate проходит через freeze/launcher/runner/classifier; принимается только **500 EPS**, остальные значения отвергаются. SQL один раз снимает primary `clock_timestamp()` до sorted advisory locks и возвращает целые UTC µs. От него берутся accepted_at, inclusive received_at−W (**96h/168h**) и strict received_at+**1h**. Host body UTC сохраняется отдельно; bind-only ANY, один name на пакет, fresh READ COMMITTED, atomic keys+journal, LOCAL statement timeout и physical discard сохраняются. Overlap удерживает все **48** настоящих C-транзакций после lookup до сбора per-backend locks, затем делает ROLLBACK; его synthetic ordinal range отделён, записи не входят в measured-векторы/totals.

**Печать до измерений:** новый freeze собственной schema/ticket фиксирует все исходники спайка, SQL, release-бинарь stage2/build inputs, config/resources/seed-спецификацию, оба run ID и независимый классификатор. Фиксируются SHA этого раздела и commit отчёта; создание freeze возможно **только после коммита этого раздела**, при чистом отчёте. `previous_freeze=null`; все исторические freeze 2-10 перечисляются с хешами и отвергаются, устаревший хеш stage-2 freeze также отвергается до старта. Full-seed hashes и runtime-факты остаются `pending_preparation`: обязательна отдельная печать подготовки фазы 2 с хешами доказательств. Seed **13 824 000/4 838 400**, **50 org/400 env**, **10% duplicates**, two kids; ресурсы **3 ГиБ/1 ГиБ/256 МиБ на 5 CPU**, резерв **64 МиБ**, admission **600 EPS** неизменны. Launcher выполняется только с отдельным GO и общей CI-блокировкой по `scripts/ci/lib.sh`; без них — BLOCKED. Фаза 1 не создаёт freeze, GO или runtime evidence и не запускает нагрузку.

**Остановка:** SIGTERM/SIGINT/SIGHUP launcher-а обрабатываются под CI lock; runner работает в собственной process group, launcher подтверждает её остановку после SIGTERM и при необходимости SIGKILL до освобождения lock, иначе сохраняет evidence с INVALID и карантинной блокировкой. При доказанном FAIL дефект остановки добавляется к reasons без разрешения повтора. Маска сигналов защищает захват lock и публикацию дочернего процесса; очистка выполняется в finally. Signal latch необратим: summary сохраняет INVALID (доказанный FAIL сохраняется), каждая граница фаз и masked pre-Popen gate запрещают новый runner после сигнала либо при неподтверждённой остановке прежнего. Обработчики остаются активны при записи summary и финальной записи result и освобождении lock до восстановления штатных handlers: поздний сигнал сохраняет исходную публикацию отдельным evidence и эксклюзивно публикует INVALID (доказанный FAIL сохраняется), а ошибка публикации не прерывает shutdown/карантин. SIGKILL launcher-а не позволяет записать финальный результат или карантин, а runner в своей process group может пережить SIGKILL launcher-а до срабатывания watchdog; watchdog runner-а проверяет ожидаемый parent PID до старта и прекращает arrivals и работу при закрытии parent pipe даже при ошибке записи stderr; переход launcher-а к финализации также входит в защищённую recovery-секцию, поэтому подтверждение остановки и восстановление блокировки после такой аварии требуют проверки evidence.

Независимый пересчёт читает append-only `lifecycle.jsonl` с UTC/monotonic: сигнал (включая публикацию), принудительная или неподтверждённая остановка, карантин либо отсутствующий/нечитаемый lifecycle при STARTED дают INVALID с сохранением приоритета доказанного FAIL; PASS требует записи нормального завершения без сигналов.
