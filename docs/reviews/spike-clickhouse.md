# 3-00 — проверка ClickHouse до реализации

> Примечание: сырые результаты прогонов (каталоги `results/`) хранятся вне репозитория; пути к ним в этом документе остаются идентификаторами доказательств.

Статус: **PARTIAL, остановлено без retry/resume**. Единственный compound tail исчерпан; 3-00 не завершён, **3-01 BLOCKED**. До остановки native `full-distribution` зафиксировал 195 млн distinct identities, но storage и последующие обязательные группы не выполнены. Валидные прежние REFUTED сохранены; инфраструктурная остановка не является опровержением engine SLO.

Область: [3-00](../backlog/stage-3.md), [ADR-0006](../adr/0006-clickhouse-dedup-aggregates.md) «Проверка», ADR-0007 §5/8/12, ADR-0008 §6. Воспроизведение — [README](../../spikes/clickhouse/README.md); структурированное evidence — functional manifest.

Фактическая версия — **ClickHouse 26.8.36.3**, build `b47359294fe0f498ee19c5e31f18a9155b6dedae`, тот же pinned image digest, что в dev/1-12. Functional Docker имеет **2 ГиБ / 2 CPU**. Это доказательства семантики и прав; производительность на 195 млн строк и потеря памяти VM пока не проверены.

## Приёмка PARTIAL snapshot координатором

Принят только source/evidence snapshot `d147fc1db13acaa121f13f087c07e675e0881003`, reviewed tree `c9cbce4d58863f6010d3bb0a49900d0a8b832366`, merge `80a5e65`. **3-00 не завершён; 3-01 BLOCKED.** Исходные REFUTED/ERROR/PARTIAL сохранены; observed distribution PASS не означает post-kill durability, storage или performance PASS. Следующие прогоны здесь не разрешены.

Свежие final QA и ревьюер — PASS0 только по последним фактам/closure, без нового аудита неизменённого ранее reviewed source. Root прочитал actual three-document delta и inventory, проверил 25 critical SHA256/bytes, точный reviewed tree, scope всех 41 749 branch files, семь trailers и diff check. Повторного full CI для отдельного spike не делал; product CI принят отдельно в 1-03. Единственное style waiver — full.py 805/800, без behavioral waiver.

После принятия root сохранил обе ignored runtime directories атомарным rename на той же файловой системе из удаляемого worktree в основной проект: `spikes/clickhouse/vm/runtime/` и `spikes/clickhouse/runtime/`. Исторические proofs и их старые paths не переписаны. **Текущий диск:** `spikes/clickhouse/vm/runtime/8b04e240e47d48dfb284d43ea9613833/guest.qcow2`. До/после совпали device `16777232`, inode `8971699`, size **31 410 225 152 B**, allocated **31 411 798 016 B**. Содержимое не читалось/не хешировалось, boot/recovery не выполнялся; сохранность данных внутри остаётся UNKNOWN. Затем worktree/ветка убраны, fork архивирован. Необходимые recovery/transport fix и недостающие эксперименты требуют новых отдельных тикетов/исполнителей; owner O-решения не принимались.

## Финальный compound run: подтверждено и неизвестно

Run/source pin — **`f18b605d8cf925bb5f37a1eb1a5232107e9ba1f7`**, tree `638d119d0957ea5229f45e1cd17607d68623d450`, source60 aggregate `9c4dcb92e3265006b6cf202edd5329d8489949c48b6df1c22302b053ad372598`. Это состояние **на момент прогона**, не будущего документационного commit. Финальный inventory содержит относительные proof paths, SHA256/bytes, public artifact pins и ограничения.

Исходный CLI manifest остаётся PARTIAL / exit 1: 111 ACK-дней и 54 193 549 raw rows. Compound manifest до shutdown наблюдал **195 000 000 distinct identities / 377 аналитических дат — full-distribution PASS**. Дата fixture заморожена первым native `current_utc_date`: **2026-10-12**, а не host 13 ноября. Полный historical builder получил ACK для 216 дней до **2026-05-04** включительно. За 5 мая есть 21 полный HTTP write ACK, последний — `agg_dim_daily REPLACE`, query 4c77397f…. Следующие четыре REPLACE и cleanup **не отправлены**. Сохранность после незапланированного hard kill **UNKNOWN**: recovery не выполнялся; это не доказательство потери данных.

Точная failure causality triage, SHA256 `2f1348c5b0171e23aa5b9d0b297bbe40dfff3711cf629034c2a51bd73436cb8a`: owner identity READ `e4bb738a…` получил ConnectionReset в **2026-11-13T01:26:06.799461Z**. Его monotonic timestamp **86584129350375**, последний write ACK — **86584133231000** (+3,880625 ms), guardian начал SIGKILL точного QEMU PID 66180 в **86584135268333** (+2,037333 ms после ACK), rc −9. Наблюдаемая последовательность: READ reset → BLOCKED metadata → `serve` finally / requested_shutdown; tail остановился на post-query provenance verification (`full.execute:116`). Внутренняя причина transport reset **не установлена**; OOM/heartbeat/keepalive не объявляются причиной. Это не controlled powercut и не engine SLO refutation; точный порядок первого BLOCKED write и tail exception отдельно не timestamped.

Tail stop — **01:26:06.929152Z**, operator exit 0 / worker exit 1, PTY 68164 завершён. По сохранённому terminal proof и финальному наблюдению владельца **01:26:25.502950Z** PID 65515/66179/66180 и tail 6874/6939 отсутствовали, порты 18320/52726 не слушали, extraction label `8b04` — 0. После потери endpoint HTTP-проверка «0 own queries» **не выполнена**; VM termination остановила execution. Новых recovery/retry/restart/resume/reseed не будет в этой closure.

Фактическая среда: private QEMU **8.0.2**, kernel **6.8.0-147**, CH **26.8.36.3 arm64**; run `8b04e240e47d48dfb284d43ea9613833`, boot `0255a2b8-3f20-430b-98a8-943761d8056b`, server `d3412317-ffff-4d99-8afc-b26ae60135e4`. Configured guest 16 GiB / 4 CPU / 128 GiB, service и cgroup 12 GiB; ratio 0,9 даёт effective **11 596 411 699 B (10,8 GiB)**. Memory option A сохранён, SLO/bytes критерии не изменялись. Reviewed guard повторяет только UUID SELECT при TransportError, максимум 3 попытки, без INSERT retry. Единственное style waiver родителя — `full.py` 805 против 800 строк для узкого +6 guard; иных waiver нет.

Операционные пределы не превышены до остановки: load **2307,639 s < 45 min** с idle, от distribution/build entry до stop **1078,228 s < 35 min**, всего **3385,867 s < 90 min**. Это не продуктовые SLO. Storage **NOT ENTERED**; query-performance, builder-all-projects, full mutation/fallback, parts-retention peak, fsync-powercut, fault-sensitive negative control и ABBA **NOT RUN**. Параллельные 1-03 CI/frontend исключают quiet-host, timing и causal benchmark claims.

Диск сохранён **на месте** (позже, 2026-11-13, удалён с разрешения владельца — см. [README spike](../../spikes/clickhouse/README.md#сырые-данные)), без чтения/хеширования содержимого, перемещения или удаления: `.worktrees/3-00/spikes/clickhouse/vm/runtime/8b04e240e47d48dfb284d43ea9613833/guest.qcow2`. Зафиксированные размеры: file **31 410 225 152 B**, allocated (`st_blocks*512`) **31 411 798 016 B**, virtual по прежнему QMP proof **137 438 953 472 B**. Worktree/runtime/logs и все прежние ERROR/BLOCKED/OWNER_LOST proofs сохраняются до отдельного решения родителя; cleanup диска не выполняется. Ниже сохранена история предыдущих source/preflight этапов; её NOT RUN/PENDING формулировки относятся к тем границам.

Методика пика частей полного профиля: warmup и минимум 300 циклов / 10 минут, 3–5 INSERT каждые 2 с, данные 1–3 аналитических дней в цикле, фактический cadence и максимум всех активных частей узла. «1–3 дня» означают границы партиций, не 24–72-часовой endurance. Это предварительный spike; production endurance относится к 5-02.

Backup с глобальным regex из ADR завершился контрпримером: исходная metadata events_raw содержит `UUID '[masked]'`, реальный restore на новом томе падает с кодом 376. Первый runner классифицировал ненулевой exit как ERROR; эта история сохраняется при выделении engine REFUTED и отдельном candidate rerun.

Кандидат backup выполнен: roundtrip/negative manifest. Новый recipient **до restore** имел macro count=0, query_ro count=0 и bootstrap XML `max_ast_depth=173`; **после `--rbac --configs` и restart** появился source macro, query_ro XML value=411, данные/DDL/RBAC и положительные/отрицательные права совпали. Этот PASS подтверждает совместимость backup при отдельной конфигурации без глобального regex, не privacy-решение продукта. У query_ro/worker/builder/maint/maint_candidate/backup_reader effective `log_queries=0`; synthetic admin остаётся `1` только как измерительный канал FREEZE, не certification backup-роли.

Cleanup проверен отдельным correction manifest: named backup отсутствует, live canonical data/DDL snapshot сохранён. Полный shadow listing: каталог (nlink=2, 4096 bytes) и `increment.txt` (regular file, nlink=1, 3 bytes, числовой counter), **0 data hardlinks**. Первый cleanup ERROR в candidate1 вызван слишком широким assert «любой файл в shadow»; ещё один промежуточный ERROR — unsupported `find -printf` в tool image. Оба сохранены как harness provenance; повторный create/restore не выполнялся без основания. FREEZE-only server duration sum=**25 ms**, total create=**5.410235417 s**; UNFREEZE не включён в FREEZE-only сумму. Это малые fixtures, не full-scale timing.

Свежий privacy correction использовал независимые новые key/value и захват живого query ID; fallback с `log_queries=0` проверен по всем 20 найденным лог-таблицам, stdout, system.processes и system.mutations — без утечки новых canaries. Исходный metadata REFUTED сохранён. Принятые profile/compatibility overrides не обошли проверенные memory/time/rows/readonly limits; whitelist-контракт всё равно опровергнут. Evidence: LIGHT correction.

## Native tiny: сохранённый RED и исправленный GREEN

RED 393179… завершился Code 42 на `today('UTC')` до первого INSERT: 0 INSERT, harness ERROR, не новый контрпример ADR. Точный query/error record сохранён. Исправление использует общий для full builders и tiny UTC helper `toDate(now('UTC'))` и общий native `cityHash64`/UInt64 constructor; клиентская SHA256-подмена удалена из этой методики.

GREEN 9f44… smoke, run-context: 100 input = 98 target + 2 controls, пик всех наблюдаемых копий/active/inactive строк 500 ≤ 1000; coverage 65/14/6 → 0/0/0, controls и digest совпали. Независимый QA проверил 70 query records, 19 row observations и все семь source hashes. Это только bounded SQL/correctness smoke, не проверка 195 млн строк, performance, VM или powercut. Узкий reproduction gate `full-scrub-tiny`, `--rows 100` и новый output описаны в [README](../../spikes/clickhouse/README.md#native-tiny-red-и-green).

| Functional-проверка | Результат | Наблюдение / следствие |
| --- | --- | --- |
| Хешированный UInt64 ключ в Map/Array, одна партиция | PASS | Три колонки изменены; другой ключ/tenant/day сохранён; точный mutation ID завершён без ошибки |
| Literal String key parameter в ALTER | PASS capability | Проверен отдельно; literal metadata не является privacy design |
| Metadata/log canary hashed mutation | REFUTED privacy | Команда/файлы мутации чисты; настроенные логи раскрывают Map subcolumn |
| Конкурентный REPLACE целого дня | PASS | Три читателя; барьер гарантирует A и B; каждый SELECT видит целую count/hash signature; контрольная партиция сохранена |
| Настоящий пустой источник, default | REFUTED | 36 BAD_ARGUMENTS, target сохранён; DROP не подменял проверку |
| Пустой источник, отдельный builder-кандидат | PASS candidate | Явное setting, нужные grants; два читателя видят только полный день или ноль |
| FINAL | PASS | 303 физических копии / 101 identity под STOP MERGES; полный RowBinary fixture равен независимому Python и байтам после OPTIMIZE |
| DELETE и физические части | PASS | Нужных FINAL-строк нет; controls сохранены; inactive/detached = 0; исходные пути исчезли после реального lifetime/cleanup |
| Пороги мутаций | PASS | Defaults delay 500 / throw 1000; малые пороги показывают delay/throw; нули отключают их; candidate batch ниже порога |
| readonly=2, HTTP GET/POST | REFUTED whitelist | Сужение работает; raise/zero/DDL/payload/file/url отклонены; profile/compatibility/max_threads разрешены |
| Настроенный query_ro, privacy | REFUTED | `query_log.columns` / `used_privileges` раскрывают ключ; отдельный `log_queries=0` предотвращает новый canary во всех найденных логах |
| DateTime64 TTL / toDateTime fallback | PASS / PASS | Естественное истечение; смешанная активная часть сохранена; boundary проверен без OPTIMIZE |
| Текущая maint-модель fence | REFUTED | `query_start_time` отсутствует; документированные grants запрещают system.processes/KILL |
| Отдельный минимальный KILL-кандидат | PASS candidate | Видимый worker INSERT убит по query ID; соседний запрос проходит; повтор пуст |
| Точный KILL MUTATION | PASS candidate | Одна часть уже изменена, другая падает; точная отмена/повтор не откатывают применённую часть |
| Одиночный worker RowBinary | PASS, эмпирический список | 33 CANNOT_READ_ALL_DATA, 131 TOO_LARGE_STRING_SIZE; хороший контроль проходит; Enum8 принимает 99 |
| Временные ошибки | PASS | TOO_MANY_PARTS 252, resource и dead-loopback network; неизвестные коды повторяются |
| tzdata | PASS, прежнее доказательство | Same-image allowlist 1-12 и исторический negative control Monrovia; новый полный scan не заявлен |

Независимый Python RowBinary-эталон покрывает все колонки focused fixture с требуемыми Map/LowCardinality/Array и ReplacingMergeTree. Полная схема и масштаб проверяются отдельно. Два privacy test-ID (admin и query_ro) — независимые подтверждения одной причины, не два дефекта.

## Для координатора

1. **Пустая партиция:** до 3-01/3-02 пересмотреть default-контракт. При выборе проверенного кандидата явно включить/constrain `allow_replace_partition_from_empty_source=1` у builder; исходный REFUTED сохранить.
2. **Privacy metadata:** текстовое маскирование не закрывает Map subcolumn в `columns` / `used_privileges`. Учесть все лог-таблицы/колонки; `log_queries=0` — отдельно проверенный кандидат по privacy.md. Это новый gap после ADR-конфигурации, не прежний unconfigured baseline 1-02.
3. **Whitelist settings:** bounded constraints не отклоняют все неупомянутые настройки при readonly=2. Нужен проверяемый механизм. Непроверенный readonly=1 с разрешёнными изменениями не принимается молча.
4. **Fence/роли:** указанного timestamp в system.processes нет. Нужен безопасный протокол по фактическим полям/записанным query ID и явные grants. Admin engine proof не сертифицирует maint-роль. KILL MUTATION требует SELECT system.mutations и соответствующий ALTER UPDATE/DELETE; отдельного grant `KILL MUTATION` нет.
5. **Backup:** модель роли пока содержит только «бэкап» — нужен явный перечень прав. Глобальный regex также портит возвращаемый DDL и backup metadata. No-global-regex + per-role `log_queries=0` прошёл только как кандидат совместимости backup; этот PASS не отменяет исходный REFUTED и не означает принятие продуктовой privacy-конфигурации.
6. **Worker codes:** нужен эмпирический явный список с воспроизведением на полном принадлежащем worker singleton buffer. Код 33 бывает при обрыве транспорта — тогда повтор; неизвестные коды всегда повтор. Wildcard `CANNOT_PARSE_*` не политика. Инварианты enum валидирует mapping.
7. **Неизмеримые слова:** у fsync «незаметна» и builder «секунды» нет численного критерия. Реальные ABBA/≈1,7 млн строк можно отметить `MEASURED_UNQUANTIFIED` с `claim_not_validated=true`; ADR нужны измеримые границы и нагрузка 5-02. Объективная ACK durability, корректность builder и sustained cadence проверяются отдельно.

Консилиум родителя (ревьюер / QA / QA) завершил два независимых раунда, единогласно за functional/full/powercut и fail-closed evidence, без особых мнений. Это одобрение методики, не source QA или runtime acceptance. Первый post-council staged diff получил QA PASS (0 findings); ревью вернуло пять findings. Свежая проверка исправленного VM-протокола и повторное ревьюер acceptance ещё ожидаются; статус тикета остаётся PARTIAL.

## Подготовка и проверка исходников

Подготовлены три независимых runtime-профиля. Общая часть: `harness.py`, `run.py`, `functional.py`, `security.py`, `backup.py`, `backup_cleanup.py`, отдельные `prepare_backup_candidate.py` / `record_backup_baseline.py`, `bundle_evidence.py`, compose и fixture-конфигурация с отдельным recipient bootstrap. Полный профиль: `full.py`, `full_scrub.py`, `generator.py`, `full_schema.sql`, `full_queries.sql`, `tests/test_full.py`, `tests/test_full_scrub.py`. VM-профиль: `powercut.py`, модули и тесты `vm/**`, `tests/test_powercut.py`; [VM README](../../spikes/clickhouse/vm/README.md) содержит шесть правил и 12 cut-групп. Общие guards проверяют `tests/test_harness.py`, `tests/test_gate_integration.py`, `tests/test_transport.py`.

После Manifest containment: **10 manifest-unit + 3 gate-integration tests PASS**, ruff PASS, mypy по **9 общим модулям PASS**. Затем **7 transport tests PASS**, targeted QA PASS: обрыв ответа сохраняет query ID и ограниченные partial bytes в `PROTOCOL_INCONCLUSIVE`, не создаёт ложный Reply/ACK. Guards отклоняют не-bool authorization, лишние поля, неверный профиль, внешний gate/symlink до любых Manifest/runtime действий; сам Manifest отклоняет resolved output вне spike до записи, сохраняет прежний REFUTED и пишет атомарно. Историческая VM source baseline до последних findings: **77 units, AST 22, shell syntax, ruff и mypy 22 — PASS**, runtime не запускался. Эти counts не сертифицируют текущие исправления. Review отдельного профиля не заменяет combined acceptance; повторная проверка исправленного staged diff ещё предстоит.

После пяти fixes VM owner сообщил финальный source freeze: **88 units PASS (4,019 s), AST 23 / shell syntax / ruff / mypy 23 / scoped diff — PASS**, 37 README test references валидны. Это source checks; свежие QA и ревью acceptance и runtime-проверки ещё ожидаются.

Следующая VM source correction после четырёх findings ревью: **94 units PASS (8,762 s), AST 24 / shell syntax / ruff / mypy 24 / scoped diff — PASS**, 43 README test references валидны. Свежая проверка staged diff ещё ожидается; runtime не запускался, тикет остаётся PARTIAL.

После следующих трёх findings VM owner зафиксировал source freeze: **98 units PASS (8,800 s), AST 25 / shell syntax / ruff / mypy 25 / scoped diff — PASS**, 47 README test references валидны. Это source checks; свежие QA и ревью reviews ещё ожидаются, PARTIAL сохранён.

Последние VM source checks после исправлений: **105 units PASS (9,758 s), AST 25 / shell syntax / ruff / mypy 25 / scoped diff — PASS**, 54 README test references валидны. Свежие QA и ревью reviews ожидаются; runtime не запускался, PARTIAL сохранён.

Сохраняется полная переносимая история evidence **~75 MiB на диске**, включая исходные REFUTED/ERROR. Логический размер первого indexed snapshot — **71 699 661 bytes = 68,378 MiB**; три исторических metric logs уже gzip: **38 219 569 bytes = 36,45 MiB (38,22 MB decimal)**. Raw references не переписываются и прогоны не удаляются. Первый index audit дерева `d1d8f23cd97f7d8e132ff30df225236acb5f3495` завершён: **1687 evidence refs / 23 локальные MD-ссылки / 119 gzip — PASS**, критические raw files индексированы, runtime keys/images не индексированы и остаются ignored. После исправлений и отдельного RESTAGE требуется повторный audit.

Ресурсная история: pause `17:57:04.337436Z`, LIGHT resume `18:42:30.614428Z`, STOP **2026-11-12T18:57:35.203736Z**. Все четыре собственных контейнера exited/not running/not paused; оба CH завершились с exit0, два idle tool sleep — exit137 после `docker stop --time20`. Тома/evidence сохранены; restart требует нового parent GO. Никакая чужая нагрузка не выключалась: изоляция относится к private data/guest, не ко всему хосту. Read-only Docker CPU/memory/block-I/O snapshot фиксирует фактический background перед STOP; для будущего timed-run нужен новый соответствующий snapshot.

На границе исходного preflight full/performance/VM durability/powercut не выполнялись. Подготовка закоммичена локально как `e902be8`, ROM fix — `c77c8c6`; merge и push нет. Тикет в целом остаётся PARTIAL.

Позднее отдельный LIGHT GO разрешил только source CH для native tiny RED/GREEN; остальные три контейнера оставались остановлены. Финальный graceful STOP source CH — **2026-11-12T20:21:22.265486345Z**, exit 0, записан в GREEN run-context. На этой границе все четыре снова остановлены; нового runtime GO ещё не было.

## Server-only VM: native ROM RED → GREEN

Первый bootstrap `8fc5bc2fe53941a9bc83e242fbe100d1` завершился exit 1 после download/extract/convert: отсутствовал `efi-virtio.rom`. Собственный cleanup подтвердил 0 оставшихся процессов; bytes не удалены. Однострочный `guest.py` fix `romfile=` — commit `c77c8c6`, scoped ruff/diff и fresh QA PASS (0 findings), без повторного запуска 105 tests.

Retry `ec9e18cca10d462d888054b114752139`, session 39695: старт **2026-11-12T23:14:28Z**, SERVING **23:15:35.515877Z**, второе наблюдение **23:16:05.723605Z**. Фактически ClickHouse **26.8.36.3**, server UUID `9cbbd320-dc36-4c75-8230-751db235ad2c`, boot ID `f7de78ed-239d-4b5a-8ef1-405ffd2473da`; 4 CPU, MemTotal **16 734 904 320 B (~15,59 GiB)**, CH cgroup **12 884 901 888 B (12 GiB)**. QMP и vda показывают **137 438 953 472 B (128 GiB)**, backing=0, writeback, no-flush=false. Изоляция относится к private guest/data, не ко всему хосту.

Локальные доказательства: ignored `spikes/clickhouse/vm/runtime/8fc5bc2fe53941a9bc83e242fbe100d1/` и `spikes/clickhouse/vm/runtime/ec9e18cca10d462d888054b114752139/`, не committed portable evidence. Idle мониторился с обновлением через 30 с; параллельное frontend-окно 1-08 не позволяет делать benchmark claims. Это **SERVER_ONLY_READY**: full schema/full195m/performance/ABBA/powercut **NOT RUN**; alignment с принятой 0-37 и отдельный GO ожидаются. Общий статус **PARTIAL**.

До отдельного dispatch stage/commit не выполняются. Нет изменений main, merge/push/deploy, external writes, реальных секретов, соседней задачи или автоматического следующего тикета.
