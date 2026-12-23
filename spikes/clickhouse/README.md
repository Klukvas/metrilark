# ClickHouse 3-00 spike

Изолированные эксперименты [тикета 3-00](../../docs/backlog/stage-3.md). Продуктовые миграции не создаются, следующий тикет автоматически не запускается.

## Сырые данные

Покомандные записи запросов (41 568 файлов: 41 442 `.json` и 126 `.response.gz`), манифесты и индексы доказательств прогонов хранятся вне репозитория: это сырые данные экспериментов, содержащие локальные пути и состояние машины. В репозитории остались харнесс, тесты, конфигурация и отчёт [review](../../docs/reviews/spike-clickhouse.md). Новые сырые записи в git не попадают: каталог `results/` исключён `.gitignore`.

Диски виртуальных машин `vm/runtime/*/guest.qcow2` (около 34 ГБ, вне git) удалены 2026-11-13 с разрешения владельца. Повторить VM-прогоны можно только после новой подготовки образа.

Текущий итог — **PARTIAL**, пока есть пропущенный эксперимент, BLOCKED, ERROR или parent resource gate. Валидный контрпример получает `REFUTED`: эксперимент завершён, предпосылка ADR опровергнута. Когда все проверки выполнены, контрпримеры дают overall `FAIL` и требуют пересмотра ADR до 3-01/3-02. `MEASURED_UNQUANTIFIED` — замер без численного критерия принятия, не all-PASS.

Финальная граница: **PARTIAL_STOPPED, ONE tail исчерпан, 3-01 BLOCKED**. До остановки compound run наблюдал 195 000 000 distinct identities / 377 дат (`full-distribution PASS`), но storage и последующие группы не выполнены. Все собственные процессы/порты остановлены по сохранённым наблюдениям владельцев; новых restart/retry/resume/reseed не разрешено. Диск/runtime/logs сохраняются на месте (диски VM удалены 2026-11-13, см. «Сырые данные»). Ниже предыдущие NOT RUN/PENDING статусы описывают исторические preflight-границы; актуальный итог — в final inventory и [отчёте](../../docs/reviews/spike-clickhouse.md#финальный-compound-run-подтверждено-и-неизвестно).

Исходный CLI `full-083204…` остаётся PARTIAL / exit 1 (111 ACK-дней / 54 193 549 raw rows). Единственный tail `full-tail-11d021…` заморожен на native VM date **2026-10-12**, source HEAD `f18b605d8cf925bb5f37a1eb1a5232107e9ba1f7`, tree `638d119d0957ea5229f45e1cd17607d68623d450`; source60 aggregate `9c4dcb92e3265006b6cf202edd5329d8489949c48b6df1c22302b053ad372598` относится к моменту прогона. Historical builder: 216 полных ACK-дней до 2026-05-04; за 5 мая 21 write ACK, затем четыре REPLACE и cleanup не отправлены. После owner identity READ ConnectionReset `serve` опубликовал BLOCKED и запросил shutdown точного QEMU (rc −9). Последний ACK был через 3,880625 ms после reset и за 2,037333 ms до SIGKILL. Причина transport reset и сохранность после hard kill **UNKNOWN**; это не controlled powercut, не доказательство потери данных и не engine SLO refutation. HTTP «0 own queries» после потери endpoint не подтверждён.

Storage **NOT ENTERED**; query-performance, builder-all-projects, mutation/fallback, parts-retention peak, fsync-powercut/negative control и ABBA **NOT RUN**. Load 2307,639 s < 45 min, до infrastructure stop от distribution/build entry 1078,228 s < 35 min, всего 3385,867 s < 90 min — только operational caps с idle и фоновыми 1-03 CI/frontend, без benchmark/SLO claims. Guest 16 GiB / 4 CPU / 128 GiB; service/cgroup 12 GiB, ratio 0,9, effective 11 596 411 699 B. Только UUID SELECT TransportError имеет 3 попытки; INSERT не повторяется. Единственное style waiver — явное родительское разрешение `full.py` 805/800 для узкого guard. Сохранённый `vm/runtime/8b04e240e47d48dfb284d43ea9613833/guest.qcow2`: file 31 410 225 152 B, allocated 31 411 798 016 B, virtual 137 438 953 472 B; содержимое диска не хешировалось и не перемещалось.

Консилиум: архитектор, security и QA — три независимые позиции, два раунда, единогласно за отдельные **functional/full/powercut** профили и fail-closed evidence. Особых мнений нет. Это одобрение методики, не source QA или runtime acceptance. Первый staged diff получил QA PASS (0 findings) и пять findings независимого ревьюера; свежая проверка исправленного VM-протокола и повторная приёмка ревьюером ещё ожидаются.

Backup с глобальным regex из ADR вернул DDL `UUID '[masked]'`; restore упал с кодом 376. Исходный ERROR-run сохранён и отдельно классифицирован как REFUTED. Кандидат без глобального regex прошёл encrypted roundtrip/negative checks на новом томе; cleanup подтверждён отдельной коррекцией, сохраняя первый ERROR. Это совместимость backup, не принятие privacy-конфигурации продукта.

Ресурсная история: pause **17:57:04.337436Z**, разрешённый LIGHT resume **18:42:30.614428Z**, STOP собственных четырёх контейнеров **18:57:35.203736Z** 2026-11-12. Данные/тома сохранены. Для нового restart требуется явный parent GO. Поздний server-only VM bootstrap описан ниже; full/performance/powercut не запускались и требуют отдельного профильного разрешения.

Позже отдельный LIGHT GO разрешил только существующий source CH для native tiny; после GREEN он штатно остановлен **20:21:22.265486345Z**, exit 0. Остальные три контейнера оставались остановлены. Этот smoke не является запуском полного профиля.

## Isolation and tools

- Compose project: `metrilark-spike-clickhouse-300`; only `127.0.0.1:18300` and restore `18301` are published. Own named volumes/network, no privileged containers, host networking or Docker socket mounts.
- Functional source: ClickHouse `26.8.36.3`, requested digest `sha256:d426d2f612e1e189c90f9a3f8dcd85a03c6851273833817a296bb327e63aa7a7`; actual image ID/resources/build hash are in the manifest. Functional Docker has **2 GiB / 2 CPUs**. Its server memory setting of 12 GiB does not make the container a 12 GiB performance environment.
- `clickhouse-backup` `2.8.3`, arm64 manifest `sha256:252ffbe19b5059c5080d087c0c822d406d4878318f9a71b56862c4060209bb9b`; version command is recorded in backup evidence.
- Portable `age 1.2.1` is downloaded from the official release into ignored `runtime/tools/`. The controller alone reads private test identities, stored ignored with mode `0600`; no secret identity is passed in argv, logs, environment or container mounts. Backup encryption receives only a public recipient. Plaintext tar is streamed and never saved.
- Account names and no-password authentication are synthetic fixture configuration inside the isolated localhost stack. They are not deployable account configuration.
- Full data and powercut use an **owned QEMU guest**, never Docker Desktop's shared VM. Full VM budget is 16 GiB RAM / 4 vCPU / 128 GiB sparse disk, with actual ClickHouse 12 GiB budget. Resource evidence for each environment is separate.

Изоляция относится только к собственным данным/guest, не ко всему хосту. Посторонние контейнеры на хосте не изменялись. Фактический read-only Docker CPU/memory/block-I/O snapshot перед STOP сохранён вместе с сырыми результатами вне репозитория. Будущие timed-профили должны записывать свой актуальный CPU/I/O/resource/background context; текущая functional-среда не является production SLO proof.

Check `df -h /` before downloads/builds/full runs; below 10 GiB stop heavy work. Avoid other projects' resources and the `metrilark-dev` / `metrilark-ci` projects. Never use prune, reset Docker Desktop, or kill processes by broad name.

## Functional reproduction

Run from the ticket worktree:

```sh
docker compose -p metrilark-spike-clickhouse-300 -f spikes/clickhouse/compose.yaml up -d ch
python3 spikes/clickhouse/run.py --profile functional --output spikes/clickhouse/results/recheck-functional
python3 spikes/clickhouse/backup.py
python3 -m unittest discover -s spikes/clickhouse/tests -v
```

The ordinary runner runs only small functional tests. `--only <test-id> ...` selects a correction pass; unexecuted requirements stay incomplete in that pass's manifest. Preserve earlier raw evidence when a harness changes. Final aggregate evidence must select the actual valid pass for each ID, rather than turning missing IDs into PASS.

`backup.py` requires the functional fixtures and a small full-schema fixture prepared by the full-profile developer. It creates a named local full backup with `--rbac --configs`, streams `tar | age` to a localhost HTTP receiver, GETs/decrypts it into a new volume, restores data/DDL/RBAC/config, restarts the restored server and checks positive/negative rights. Recipient bootstrap has no source macro/user and a different XML value (173); only restore supplies the macro and query_ro XML value 411. It independently checks wrong identity, corrupted ciphertext and failed upstream stream without deleting the source backup, then tests `delete local` and live-part readability. `shadow/increment.txt` is audited as a numeric control file with nlink=1; all shadow entries are listed with type/nlink/size and data hardlinks must be zero. This is not S3, Object Lock or the real provider verification of 6-01.

FREEZE измеряется отдельно через synthetic `spike_admin` с effective `log_queries=1`; у шести candidate fixture-ролей `log_queries=0`. Это измерительный канал, не сертификация документированной backup-роли. На малом наборе сумма FREEZE-only server durations — 25 ms, total create — 5.410235417 s; это не замер на 195 млн строк.

A repeated backup run needs a **fresh owned restore volume**. Do not reuse a previous nonempty target and call it a new-volume proof. Cleanup only the IDs/volumes recorded in this project's manifest after checking labels.

## Native tiny: RED и GREEN

Сохранён RED run-context: `today('UTC')` дал Code 42 до первого INSERT (0 INSERT). Это ошибка harness, не новый REFUTED предпосылки ADR. Исправленный общий UTC helper использует `toDate(now('UTC'))`; tiny и full builders используют общий native `cityHash64`/UInt64 constructor вместо клиентской SHA256-подмены.

GREEN smoke и run-context: 100 входных строк = 98 target + 2 controls; наблюдаемый пик с копиями/неактивными частями 500 ≤ 1000. Покрытие трёх scrub-колонок 65/14/6 → 0/0/0; controls и digest совпали. Независимая проверка QA охватила 70 query records, 19 row observations и совпадение семи source hashes. Это только SQL/correctness smoke; 195 млн строк, performance, VM durability и powercut остаются NOT_RUN_PARENT_GATE.

Повтор допустим только после отдельного LIGHT GO: gate внутри spike с точным содержимым `{"ticket":"3-00","profile":"full-scrub-tiny","authorized":true}`, один source CH (2 GiB / 2 CPU), новый output; после проверки CH штатно остановить. Заменить `<new-uuid>` новым значением, прежние результаты не перезаписывать:

```sh
python3 spikes/clickhouse/full_scrub.py --parent-gate spikes/clickhouse/runtime/full-scrub-tiny-go.json --rows 100 --port 18300 --user spike_admin --output 'spikes/clickhouse/results/full-scrub-tiny-<new-uuid>'
```

## Server-only VM: ROM RED → GREEN

Первый native bootstrap `8fc5bc2fe53941a9bc83e242fbe100d1` после download/extract/convert завершился exit 1: отсутствовал `efi-virtio.rom`; подтверждено 0 оставшихся собственных процессов, все bytes сохранены. Однострочный `romfile=` fix в `guest.py` закоммичен как `c77c8c6`, scoped ruff/diff и fresh QA PASS (0 findings); 105 tests после него не повторялись.

Retry `ec9e18cca10d462d888054b114752139` (session 39695) стартовал 2026-11-12 **23:14:28Z** и достиг SERVING в **23:15:35.515877Z**, повторно подтверждено **23:16:05.723605Z**. Это server-only readiness ClickHouse 26.8.36.3: 4 CPU, MemTotal 16 734 904 320 B (~15,59 GiB), CH cgroup 12 GiB, диск 128 GiB. Локальные доказательства находятся только в ignored `spikes/clickhouse/vm/runtime/8fc5bc2fe53941a9bc83e242fbe100d1/` и `spikes/clickhouse/vm/runtime/ec9e18cca10d462d888054b114752139/`; они не входят в переносимую committed evidence closure. Наблюдение idle обновлялось через 30 с; параллельное frontend-окно 1-08 исключает benchmark claims. Full schema/195 млн строк/performance/ABBA/powercut не запускались; alignment с принятой 0-37 и отдельный GO ещё ожидаются. Общий статус — **PARTIAL**.

## Full and powercut gate

Preparation does not grant execution. Parent GO must be explicit. Only then may the developer create an ignored `runtime/<profile>-gate.json` containing `{"ticket":"3-00","profile":"full","authorized":true}` (or `powercut`) and pass `--parent-gate`.

Full runner flags: `--full-port`, `--full-user`, `--full-database`, `--full-monthly-rows` (15,000,000), `--full-warmups` (5), `--full-samples` (100), `--full-part-cycles`, and `--full-resources` (JSON recording real VM limits). A reduced row count is a syntax smoke, never full acceptance. Query cache is disabled. No host cache dropping is permitted. Bootstrap требует отдельного gate `full-bootstrap`; разрешение сервера не разрешает 195 млн строк. Протокол VM: [шесть правил и 12 групп cut](vm/README.md).

The profiles preserve 195 million distinct raw identities over 13 calendar months, all raw columns, high entropy identities/daily visitors/properties, meaningful paths and multiple events per visit; storage baseline precedes destructive mutation. Thirteen-month derived storage and the longer 25-month aggregate topology are reported separately. A topology snapshot does not replace a bounded worker series: warmup then at least 300 cycles / ten minutes, 3–5 INSERT per two-second cycle across 1–3 analytic-day partitions, actual cadence and maximum all-node active parts. Here “1–3 days” means partition boundaries per cycle, not a 24–72 hour endurance test. This is the preliminary spike method; production endurance belongs to 5-02. Benchmarks need actual query result checks, server query-log metrics, wall time and sample distributions.

The powercut profile controls its private guest through QMP and restarts the **same disk**. The ACK set and hashes live outside the guest. A real guest-memory loss and a fault-sensitive negative control are required. A Docker restart, SIGKILL of a container/ClickHouse process, or cache drop does not satisfy the durability test. Hard-cutting the owned QEMU process is the intended guest-memory-loss mechanism. This proves the recorded guest/storage stack, not physical host power loss. Any valid missing acknowledged row remains a counterexample even if later repetitions pass.

## Evidence and findings

Each test result has source/profile, expectation, observation, status/blocker, timestamps, command, role, seed and raw evidence references. HTTP records include query ID, SQL and hash, parameters/settings, status, duration and response hash. Replies over 4 KiB use `response_path` pointing to gzip-compressed raw bytes; smaller replies use `response_base64`. These are synthetic fixtures only. Evidence paths must exist under this spike for PASS/REFUTED/MEASURED.

Сохраняется полная переносимая история evidence: ~75 MiB на диске; логический размер первого indexed snapshot — 71 699 661 bytes = 68,378 MiB. Три исторических metric logs уже gzip: 38 219 569 bytes = 36,45 MiB (38,22 MB decimal). Исходные REFUTED/ERROR и raw references сохранены. Первый index audit завершён: 1687 evidence refs, 23 локальные MD-ссылки и 119 gzip — PASS; runtime keys/images не индексированы и остаются ignored. После исправлений и отдельного RESTAGE требуется повторный audit.

Use [the review report](../../docs/reviews/spike-clickhouse.md); the raw run manifests are kept outside the repository. New findings already reproduced on the configured image:

- Default true-empty `REPLACE PARTITION` refuses with 36 `BAD_ARGUMENTS`; explicit `allow_replace_partition_from_empty_source=1` works through the separate builder fixture with concurrent readers.
- ADR masking hides query text but dynamic Map subcolumn names leak through `query_log.columns` / `used_privileges`; `query_ro` reproduces it. The separately tested `log_queries=0` fallback prevents the new canary from entering discovered log tables.
- `readonly=2` with bounded constraints protects the bounded values but does not automatically whitelist all other settings. `profile`, `compatibility`, and `max_threads` remain changeable in the tested profile.
- `system.processes` has `elapsed`, not `query_start_time`; the documented maint grant set cannot observe/kill worker queries. A separate candidate with explicit grants kills the exact visible worker INSERT while its neighbor survives.
- KILL MUTATION requires SELECT on `system.mutations` and the matching mutation privilege (ALTER UPDATE for an UPDATE), not a `KILL MUTATION` grant. Cancellation does not roll back a part already mutated.

Observed worker-compatible RowBinary errors include 33 `CANNOT_READ_ALL_DATA` and 131 `TOO_LARGE_STRING_SIZE`. Code 33 can also represent transport truncation: only a complete controlled singleton buffer that reproduces the failure can support quarantine. `CANNOT_PARSE_*` is not an allowlist. Unknown codes, parts (252), memory/resource failures and network errors retry by default. A raw Enum8 value outside the declaration was accepted in the probe; mapping invariants must be validated before serialization.

Primary references: [ClickHouse permissions](https://clickhouse.com/docs/concepts/features/configuration/settings/permissions-for-queries), [official error definitions](https://github.com/ClickHouse/ClickHouse/blob/master/src/Common/ErrorCodes.cpp), [backup 2.8.3 source](https://github.com/Altinity/clickhouse-backup/tree/v2.8.3), [age 1.2.1 release](https://github.com/FiloSottile/age/releases/tag/v1.2.1). Numeric/symbolic codes are proven against the actual pinned server; an exact build-hash raw GitHub source request returned 404 and is not claimed as retrieved evidence.
