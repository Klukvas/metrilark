# 0-37 — Пересмотр ADR журнала по результатам 2-00

Статус: **принят**, merge `17002fa`, source `66581ab`. Это контрактный пересмотр,
не исполнение 2-08/2-01 и не новый runtime PASS. 2-01 **CLOSED** до принятого 0-37,
полного PASS 2-08 (включая design preflight), 1-10 и входного gate 2-07. Новый 2-08 — только карточка `todo`.

> **Позднее изменение.** Условия открытия 2-01 в этом отчёте — на момент приёмки 0-37. Потом 2-08 закрыт с отрицательным итогом, а его обязательства перешли в 2-09 и 2-10. Действующие условия ведёт только [карточка 2-01](../backlog/stage-2.md#2-01-журнал-приёма).

Source freeze входа: base `a328121`, worktree `.worktrees/0-37`, branch `t/0-37-journal-adr-revision`. Принятый 2-00: merge `cbbd938`, final source `6a15dad`. [Исторический отчёт](spike-journal.md), [RESULTS](../../spikes/journal/RESULTS.md) и все `spikes/journal/**` immutable: **55 valid /49 PASS /6 CONTRADICTED /0 INVALID**, 35 pure tests, `ADR_REVIEW_REQUIRED`. Их отрицательные результаты не исправлялись. Source freeze результата — commit HEAD в финальном RESULT исполнителя; самоссылочного хеша этого отчёта нет. Финальные QA и ревью и приёмка приведены в следующем разделе; описания проходов ниже сохраняют историю до приёмки.

## Приёмка 0-37 координатором

Принят source `66581ab34decfb5dd8fc49c1a5b3e6f94cc8068c`, влит через `--no-ff` (`17002fa`). Свежие независимые QA и ревьюер проверили весь actual diff: **PASS, 0 findings**. Координатор сверил конечный контракт H/commit_processing с принятым решением консилиума, границы полномочий и staged ownership, закрытые gate и неизменность отрицательных результатов 2-00. Предыдущие отметки review/pending в этом отчёте сохраняют историю до приёмки.

Собственные проверки координатора: полный diff-check PASS, 17 разрешённых документов, **759 локальных ссылок / 0 missing**, все девять обязательных commit trailers, диапазоны bigint и immutable 2-00 PASS. `verify.py --require-schema` — exit 0: 25 vectors, 37 ids, 23 golden, 435 privacy, 44 DTO, 22 CSV; **97 broken fixtures rejected**, без пропусков schema. Отчёт исполнителя дополнительно содержит проверку 188 anchors, append-only prefixes и receiving DAG.

Это приёмка документации, **не runtime/MODEL/performance PASS**. 2-08 остаётся todo; 2-01 CLOSED до полного PASS 2-08, 1-10 и 2-07. Не введены новые pricing/SLO/O-решения, роли, sparse exposure log или внешний authority service. Код, SQL и физические сценарии проверят названные receiving tickets. Push/deploy не выполнялись.

## Два раунда консилиума

Консилиум уже проведён координатором: architect, security, QA/measurement. Здесь зафиксированы переданные позиции, новых голосов нет.

| Вопрос | Первый раунд | Второй раунд / принято |
| --- | --- | --- |
| A — SyncRep и границы ACK | Все три за разделение наблюдений и сохранение noCancel/deadline/discard | 3/3: исправить причинность statement_timeout, без общей гарантии bound SyncRep при dead guard |
| B — scalar ranges и authority | Architect/QA за bounded ranges/eligible chain. Security требовал независимую nonrollback registry **либо полную индукцию** | Все три за ranges/eligible chain; security принял полную induction без нового сервиса. QA **условно**: unknown authority не разрешает resume; unimplemented allocator NOT_TESTED |
| B — actual sequence owner / SD слои | Owner ALTER SEQUENCE должен совпадать с фактическим identity owner | Architect и security явно описали external `journal_owner` NOLOGIN + internal installer под existing `journal_maint`. QA в одной фразе R2 предпочёл actual NOLOGIN sequence owner. Это различие детали сохранено: новый owner/membership не выдуман, принята существующая trusted DDL boundary, не объявляется единогласием owner-деталей или новым голосованием 2:1 |
| C — performance follow-up | Все три за один bounded pre-product кандидат и сохранение negative baseline | 3/3: условная 4h `ANY`→deduplicated `unnest JOIN` при equivalence, frozen protocol, все batches и stop-on-negative. Поздний verified retention counterexample получил отдельную disposition координатора ниже, не третий раунд и не новые голоса |
| D — настоящий downstream | Все три за честную границу offline prototype / integration | 3/3: обязательство 3-07→3-08, receiving 3-02/3-03/4-07/4-08/5-03; без 2-01→3-07 цикла |

Технический выбор не меняет owner-gated O-1…O-14, pricing/billing policy или SLO.
Сроки хранения ключей/HMAC и принятый риск degraded tail остаются прежними.

## A. Наблюдение не равно runtime гарантии

На pinned PG18.6 эффективные 500ms `statement_timeout` отменили контрольный `pg_sleep`
той же сессии, но COMMIT в подтверждённом SyncRep остался без wire response за сроком;
после release — успешный COMMIT **без WARNING**. Отдельный `pg_cancel_backend`
дал COMMIT+WARNING SQLSTATE01000 **до** flush. Terminate — EOF без ACK;
transaction_timeout500ms — ожидание до release. Поэтому прежняя общая фраза
«statement_timeout/cancel возвращают COMMIT+WARNING» заменена раздельными фактами.

Сохранены role statement0, LOCAL5→0 перед COMMIT, transaction8с/lock2с,
BEGIN≤2с и absolute ACK≤received_at+25с. EOF/timeout/drop/unknown→503 и **physical
discard**, не возврат в pool; later COMMIT не даёт late ACK. NoCancelRequest и запрет
pg_cancel_backend сохраняются. LSN/NULL fail closed и published degraded exception,
guard10с, reaper>20с с polling1с остаются. При dead guard bound SyncRep не обещается.

| Typed source | Что действительно подтверждено | Где осталось NOT_TESTED |
| --- | --- | --- |
| 2-00 `postgres_fact`: sync-statement_timeout/cancel/terminate/transaction_timeout | Конкретные PG18.6 wire/wait предикаты | Продуктовый lifecycle/pool/deadlines 2-01/2-02 |
| 2-00 `driver_fact`: driver.json | SQLx0.9 query/COMMIT начались, uncertain checkout discarded, новый PID, CancelRequest0; positive control обнаруживает cancel | Реальный продуктовый pool path 2-01 |
| 2-00 `postgres_fact`: partition-plans/statistics | generic locks pruned partitions; stats0 не наследуется/не удаляет старую статистику | force_custom и parent/все leaf stats0 до данных — 2-01 |
| 2-00 `prototype_policy` | Guard/cache/LSN/watermark и offline replay — только исполняемые прототипы | Продуктовые процессы/DDL, настоящий CH/ledger restore |

Phases 2-00 выполнялись отдельно: монолитный fresh `run.py full` не заявлен. Full
latency vectors жили в памяти; опубликованы systematic subsamples, из которых полный
p95 точно не восстанавливается. Локальный Docker (~5CPU/10GiB) не проверяет независимость
узлов/дисков, network faults или production isolation. Фоновая активность наблюдалась,
CPU/IO причинность не установлена; это не объяснение FAIL и не повод стереть baseline.

## B. Конкретный контракт offset, authority и восстановления

Нормативный источник — [ADR-0001 §4а](../adr/0001-durable-ingestion-log.md#4а-диапазоны-seq-и-полномочие-на-следующую-генерацию).
Вместо недоказанного B+10⁹: W=2^40, R(e)=[(e−1)W+1,eW], e=1…8388607,
checked wide math перед bigint, PG-enforced MIN/MAX, INCREMENT1/NO CYCLE/CACHE1.
Для a<b старый x≤aW<(b−1)W+1≤новый y; CACHE>1/abort/unbounded disconnect не
пересекают диапазоны. Последний max=9223370937343148032; следующий e запрещён,
exhaustion/overflow→CLOSED. Durable published offsets immutable; transient nextval
до crash/COMMIT не получает гарантии ([PG18 sequence](https://www.postgresql.org/docs/18/functions-sequence.html)).
`RESTART` транзакционен, ALTER требует owner, чужой preallocated cache может пережить
изменение параметров ([PG18 ALTER SEQUENCE](https://www.postgresql.org/docs/18/sql-altersequence.html));
поэтому new range только в fenced staged operation с закрытыми/drained sessions.

Authority: два registered physical slots, один writer, ≤1 single-use eligible standby;
LOGGED meta/append-only lineage и отдельный fsynced host record вне PGDATA/backup/CP
PITR/basebackup copy. Это предположение physical continuity/trusted lifecycle, **не**
абсолютная nonrollback registry. Fresh basebackup только от latest activated writer
после activation, exact dataset/systemID/incarnations/parent activation/timeline ancestry
и replay за exact assignment WAL marker. UUID/hash/timeline сами не authority.
Consuming durable до promote/выдачи; infrastructure fence и pools close/drain обязательны.
Сразу после activation eligible кандидата нет: degraded work лишь после CP coordination;
fresh candidate восстанавливает вторую ступень индукции. ≥3 promote — будущий MODEL case.
Singleton loss до fresh candidate, stale disk/snapshot, clone/whole-node rollback,
unknown lineage/record loss или обе PGDATA loss→CLOSED в том же namespace. Нельзя
bootstrap e1 существующего namespace, выбрать большое e или использовать max CP/CH.
Живой allocator не откатывается CP PITR. Будущий resume после потери всех witnesses
потребовал бы отдельной nonrollback authority; здесь она не выбрана/не реализована.

После обнаруженного registration API seam координатор одобрил конкретизацию принятой
registration phase, без третьего раунда: `journal.register_candidate(expected_epoch integer,
expected_activation uuid, expected_assignment uuid, target_slot text, target_incarnation uuid,
assignment_id uuid) RETURNS void`. SD owner journal_owner, EXECUTE only failover,
точный session_user/fixed path/PUBLIC closed. Active epoch/activation, row lock, fixed2slots,
target≠active, exact new-assignment retry без write; иначе expected_assignment CAS
(NULL=нет старого), conflict reject. CLI доказывает old retire/fence и wipe/fresh basebackup.
**После COMMIT** регистрации primary L=pg_current_wal_flush_lsn(), target replay≥L,
readback generation/activation/assignment/target_incarnation, затем fsync eligible host record.
L+identity fields сохраняются как evidence; RETURN внутри функции не commitLSN.
SQL не аутентифицирует external fencing по параметрам, direct meta UPDATE не выдаётся.

`reserve_generation(expected_epoch, expected_activation, assignment_id, operation_id, evidence jsonb)→integer`
создаёт exact pending/immutable fork/new bounds+transactional RESTART одной DB transaction;
exact retry без DDL, другой operation consumed parent отвергается. CLI отдельно,
идемпотентно согласует CP ledger/mirrors/readbacks; атомарности двух БД нет.
`publish_generation(epoch,operation_id)→void` активирует exact pending **без RESTART**;
лишь затем expected config epoch/seed/admission. Same proven volume продолжает phase,
не reset. SQL не может доказать hardware fencing или аутентифицировать внешние факты
из параметров — они доверены shared recovery core 4-07 и provider-fencing adapter 4-08.

Три external helpers register/reserve/publish — SD `journal_owner` NOLOGIN; internal fixed
`install_generation_bounds(integer)→void` — SD под actual identity owner `journal_maint`,
EXECUTE только journal_owner, same pending/cap checks, без arbitrary OID/bounds.
Это явное исключение owner, existing `journal_maint` trusted DDL bypass — принятый риск.
No raw setval/meta allocator UPDATE/owner membership у failover. Реальный ingest LOGIN
проверяется column INSERT без seq/txid, без table-wide/leaf/COPY+seq/OVERRIDING SYSTEM
VALUE/setval/meta UPDATE/owner membership: GENERATED ALWAYS сам по себе не enforcement.
Все SD fixed path, PUBLIC EXECUTE/schema CREATE/TEMP закрыты.
**Окончательная staged grants disposition координатора по actual 19-step restore:**
2-01 создаёт failover NOLOGIN/no runtime grants, все четыре DDL/signatures/ready bodies;
internal installer EXECUTE только journal_owner, external EXECUTE закрыт. Bootstrap
proven new empty dataset — trusted migration/init actor, не full restore.
2-01 negative audit NOLOGIN/no external EXECUTE; isolated positive fixture симулирует
future grants только как test policy. **4-07 — первый actual consumer**: LOGIN/base restore
SELECT/pause/cursor/mirrors **и external register/reserve/publish EXECUTE**, общий idempotent
allocator/lineage/local-record recovery core, actual positive ACL/phase tests на owned local
fixture/trusted fence receipt и CP readbacks. **4-08 переиспользует** core для operator
failover/provider-fencing/rejoin/runbook; full physical drills 5-03. SQL не hardware proof,
обратной зависимости 4-07→4-08 нет, новых ролей/ownership/membership нет. До O-1/O-9 provider adapter использует только owned fixture/fake, не production infrastructure proof.
Матрица: (1) live journal/CP PITR — unchanged allocator; (2) proven eligible PGDATA/witness
survivor — fenced e+1 через тот же core с CP/readbacks/publish/seed; (3) ALL current PG
lineage lost/только stale copies/local certificate без current PG proof — **restore
INCOMPLETE/admission CLOSED**. Ledger_gap лишь фиксирует потери, не разрешает e1/highwater.
Это явное отрицательное ограничение viability/RTO/availability старого journal_lost→recreate
case, **не успешный restore**; числовые цели/SLO не снижены.
Новый owner или broad membership не создаётся этим документационным тикетом.

Checkpoint contract: immutable surviving prefix/bottom **до нового ingestion**;
CH checkpoint с прежним overlap10мин, затем **обе** независимые ancestry normalization
с clamp каждого fork, лишь потом worker min под leader lock. Ledger сохраняет свой
transactional cursor/usage, не rewind до CH. Lost tail xid150 не исключает новый xid120.
Unknown/sibling lineage STOP/CLOSED; missing row не классифицирует retention/lost tail.
Valid known position без accepted_at→первый цикл без time pruning; uncovered retention
требует explicit gap/restore. Timestamps/membership не выдумываются. Degraded-tail
повторный учёт остаётся принятым риском, event_id ledger не требуется.

## C. Отрицательная capacity и единственный follow-up

[RESULTS](../../spikes/journal/RESULTS.md) — исходные точные quantiles/counters и опубликованные subsample vectors.
Ни один unlimited результат не является acceptance. Ранние lookup p95 batch1/10/100
168.40/44.05/33.88ms; full-path30,076.26/50.09/43.06ms. Batch1:40,913 success,
19,087 errors/60,000, successful EPS с drain454.58; историческая метрика «achieved»
нормализована в 2-00 без переписывания original.

| Strict topology | Batch | lookup p95 ms | ACK p95 ms | Success /reject | Вывод |
| --- | --- | --- | --- | --- | --- |
| hourly | 1 | 135.806 | 2123.459 | 25,687 /34,313 | FAIL |
| hourly | 10 | 98.024 | 107.478 | 60,000 /0 | FAIL lookup |
| hourly | 100 | 54.467 | 64.120 | 300,000 /0 | FAIL lookup |
| 4h | 1 | 6.030 | 16.617 | 60,000 /0 | PASS только профиля |
| 4h | 10 | 212.211 | 339.972 | 60,000 /0 | FAIL |
| 4h | 100 | 32.564 | 43.186 | 300,000 /0 | FAIL lookup |

Unresolved0 во всех strict profiles. Ни hourly, ни 4h полный B не прошли; одного b1
недостаточно. Цели1000EPS/lookup20ms/ACK200ms и ресурсы неизменны. Нельзя объяснять
negative background containers без causality, снижать availability или owner решения.

Новый [2-08](../backlog/stage-2.md#2-08-модель-allocator-и-ограниченная-проверка-4h)
зависит **только 0-37+2-00**, блокирует 2-07 и 2-01; не ждёт 2-01/1-10. Future paths
`spikes/journal-followup/**` + новый follow-up report, immutable 2-00 не затрагивается.
Первая часть — executable allocator/eligibility **MODEL**, пока NOT_TESTED. R2 0-37
поддержал условную 4h vector hypothesis ANY→deduplicated unnest JOIN при прежних
semantics/locks/W/environments/two kids. После раундов найден проверенный **известный**
retention counterexample к BOTH-4h whole-partition DROP (source: текущий
[repartition.py](../../spikes/journal/coordinator/repartition.py) создаёт 4h обеим keytables): ключи в t и
t+4h−ε; поздний действует до t+4h−ε+7d, значит ранний физически хранится ≥7d+4h−ε,
что >7d+1.5h при ε<2.5h. Grace/job delay только ухудшают. Это математический вывод,
не новая runtime reproduction и не переписывание 2-00.

**Disposition координатора после факта:** bounded design/council preflight **внутри
будущего 2-08**, до freeze/timing. Его новый консилиум должен назвать **ровно один**
эквивалентный candidate и **точную topology**, доказав исходные physical retention обеих
keytables/HMAC destruction/locks/deadlines. Иначе STOP negative ADR_REVIEW_REQUIRED,
**без timed load**, отдельный contract-fix/решение координатору. 0-37 не выбирает новую
production TTL/DDL/topology, business-hourly или следующий SQL-кандидат; голоса R2
не меняются, третьего раунда 0-37 нет. Для одного допущенного candidate — ≤30min
original/one candidate plans + equivalence W bounds/environments/new/existing/two kids;
если unsupported, STOP negative. Заведомо непроходимая BOTH-4h не получает timed load.

Freeze SQL/source/binary/config/resources/seed/hash/run IDs/classifier до timing;
full seed13,824,000+4,838,400,50org/400env,10% duplicate distribution/two kids, stats0
parent+all leaf до данных, force_custom,48 writers, реальные2/25/8s deadlines/noCancel.
Workload cap3300s=3×60warm+60/60/300measured+max9×300repeats. Все batch1/10/100;
errors/partial success/unresolved/drop/threshold violation→FAIL. Stable borderline
lookup16–20ms или scheduled total160–200ms требует всех3×300PASS affected profile.
Baseline last-third p95>first×1.25 **и** +>5ms либо queue growth>1000 остаётся FAIL
даже при clean repeats. Full compact per-request outcomes/errors/stages/UTC+monotonic,
counters/EPSwindow+drain/CPU-IO-WAL-checkpoints/background retained для recomputation.
FAIL/INCOMPLETE сохраняет 2-01 CLOSED; дальнейшее — отдельное решение/тикет, не поиск
следующего кандидата. Никаких runtime измерений 0-37 не проводит.

## D. Сквозная передача ADR → роль → grant/function → ticket/test

| Обязательство / ADR | Роль и owner | Grant/function | Ticket / обязательный test; состояние |
| --- | --- | --- | --- |
| ACK/SyncRep, ADR-0001 §7 | ingest_writer, journal_guard | role timeouts/noCancel; terminate/reaper; standby_flush_lsn | 2-01/2-02: BEGIN2/ACK25, EOF/timeout/drop/unknown physical discard, no late ACK, NULL closed; product NOT_TESTED |
| Stats/plans, §5/§12 | journal_maint; guard | actual owner DDL; stats0 parent/все leaf before data; force_custom | 2-01: stats/48 writers/DDL/FINALIZE/reaper/grants; spike PG facts отдельно |
| Allocator, §4а | external owner journal_owner; caller failover | register/reserve/publish; no direct allocator UPDATE/setval/membership | 2-08 MODEL сначала; 2-01 DB phase/CAS/retry/no-restart/pending/last-cap tests; NOT_TESTED |
| Sequence bounds, §4а | actual owner journal_maint | fixed internal installer, EXECUTE only journal_owner; no arbitrary OID/bounds | 2-01: actual LOGIN column grants, direct leaf/COPY/OVERRIDING/sequence/meta negatives, cache>1/abort/exhaustion/crash; NOT_TESTED |
| Eligible chain / external authority, §4а | trusted failover CLI; SQL cannot prove hardware | host lifecycle/fsync/exclusive lock, one-use consuming certificate, infra fence, fresh marker/rejoin | 2-08 assumptions MODEL; 4-07 LOGIN/base+allocator EXECUTE/shared core/phase tests; 4-08 provider-fencing/operator adapter/runbook reuse; 5-03 ≥3 physical promote, singleton/all-witness loss closed; NOT_TESTED |
| Restore positions, §8; metering «Эпохи» | worker_reader / ledger_journal / failover; CP ledger_writer/cp_failover | exact ancestry reads; journal CAS leader lock; ledger_set_epoch and independent usage+cursor transaction | 3-02 writes/checkpoint/CAS, 3-03 own ledger transaction; 4-07 shared restore normalization/CP mirrors/readbacks; 4-08 runbook reuse; actual NOT_TESTED |
| Accepted identity replay, ADR-0002 §7 /0006 §10 | worker / worker_reader, ledger_writer | CH raw→checkpoint→CAS; own ledger cursor; unchanged ver/identity, no event_id ledger | 3-07: CH-behind/ledger-behind/equal, both restored positions, two full replay/different batching, exact identity membership/reports/usage, crashes/missing row/retention/epochs/lost tail; wrong MAX and min-before-normalization must miss rows; 3-08 receiving evidence; NOT_TESTED |
| Follow-up acceptance, ADR-0001 «Проверка» | isolated harness, no product grants | frozen MODEL + one equivalence-proven candidate after design preflight/classifier | 2-08 todo; 2-07/2-01 blocked until full PASS plus existing gates; NOT_TESTED |

Двусторонние receiving требования добавлены в 2-01, 3-02/3-03/3-07,
4-07/4-08 и 5-03 (карточка3-08 не меняется). 2-01 **не** ждёт 3-07: продукт создаёт проверяемую реализацию,
а 3-08 не принимает downstream без настоящего integration evidence 3-07.
Собственные 3-00 CH privacy/backup/powercut findings этим тикетом не закрываются.

## Область и инструкции

Явно расширены только metering «Эпохи журнала»/related normalization,
stage-4 receiving4-07/4-08, stage-5 receiving5-03 и stage-3 только 3-02/3-03 named lineage SELECT migration paths/ACL tests. Остальные scope exclusions соблюдены:
main/другие worktrees, code/config/Cargo/migrations/CI/scripts/spikes/history,
policy files, owner decisions/secrets, merge/push/deploy/external writes и следующая
задача не затронуты. Ничего автоматически не запущено после 0-37.

## Фактическая проверка 0-37

Документационный DOCS_ONLY_GO: Docker/VM/load/build/workspace/release/fullCI и
install не запускались. Новых executable SQL functions или model tests в 0-37 нет.
Actual before/after diff всех 16 файлов прочитан; исправлены обнаруженные при self-review
неясные owners, типы metadata, registration post-COMMIT barrier и staged first consumer.
Runtime/model obligations таблицы выше не выдаются за PASS.

| Точная команда | Фактический результат |
| --- | --- |
| `git diff --check` | exit0, без output |
| `python3 -I docs/contracts/fixtures/verify.py` | exit0:25 vectors,37 ids,23 golden,435 privacy,44 dto,22 csv; **WITHOUT schema checks**,91 broken fixtures rejected,6 skipped without schemas; jsonschema/pyyaml отсутствуют, install не делался |
| Read-only Python ниже, запущенный `python3 -I -` loader-командой | exit0: **717 local links,176 anchors,16 owned docs**, без ошибок; существование/anchors всех local links в 16 touched docs, ranges/last overflow/seed/3300s/retention proof,37/9 cards,unique2-08,18-edge dependency subgraph acyclic,append-only handoff,immutable2-00 diff |

Точная повторяемая команда из корня этого worktree:

```sh
python3 -I - <<'PY'
from pathlib import Path
text = Path('docs/reviews/journal-adr-revision.md').read_text()
source = text.split('<!-- 0-37-read-only-check -->', 1)[1].split('```python\n', 1)[1].split('\n```', 1)[0]
exec(compile(source, '<0-37-read-only-check>', 'exec'))
PY
```

<!-- 0-37-read-only-check -->

```python
from pathlib import Path
import re, subprocess, unicodedata
paths = sorted(set(subprocess.check_output(['git', 'diff', '--name-only', 'a328121'], text=True).splitlines() + ['docs/reviews/journal-adr-revision.md']))
def anchors(path):
    seen, result = {}, set()
    for line in path.read_text().splitlines():
        match = re.match(r'^#{1,6}\s+(.+?)(?:\s+#+)?$', line)
        if not match:
            continue
        title = re.sub(r'\[([^]]+)\]\([^)]*\)', r'\1', match[1])
        title = re.sub(r'<[^>]*>', '', title).replace('`', '').replace('*', '').lower()
        title = ''.join(c for c in title if c in '-_ ' or unicodedata.category(c)[0] in 'LN').replace(' ', '-')
        count = seen.get(title, 0)
        seen[title] = count + 1
        result.add(title + ('-' + str(count) if count else ''))
    return result
links, anchored = 0, 0
for name in paths:
    path = Path(name)
    for target in re.findall(r'\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*\")?\)', path.read_text()):
        if re.match(r'^(?:https?://|mailto:)', target):
            continue
        relative, _, anchor = target.partition('#')
        destination = path.parent / relative if relative else path
        links += 1
        assert destination.exists(), (name, target)
        if anchor and destination.suffix == '.md':
            anchored += 1
            assert anchor in anchors(destination), (name, target)
W, last, imax = 2**40, 8388607, 2**63 - 1
assert W == 1099511627776
assert last * W == 9223370937343148032 < imax < (last + 1) * W
for a, b in [(1, 2), (2, 3), (1, last), (last - 1, last)]:
    assert a * W < (b - 1) * W + 1 <= b * W
assert 3 * 60 + 60 + 60 + 300 + 9 * 300 == 3300
assert 40 * 96 * 3600 == 13824000
assert 4 * 7 * 86400 * 2 == 4838400
for epsilon in [.1, 1, 2]:
    assert 7 * 24 + 4 - epsilon > 7 * 24 + 1.5
s0 = Path('docs/backlog/stage-0.md').read_text()
s2 = Path('docs/backlog/stage-2.md').read_text()
assert len(re.findall(r'^### 0-\d+ ', s0, re.M)) == 37
assert len(re.findall(r'^### 2-\d+ ', s2, re.M)) == 9
assert len(re.findall(r'^### 2-08 ', s2, re.M)) == 1
edges = [('2-00','0-37'), ('0-37','2-08'), ('2-00','2-08'), ('2-08','2-07'), ('1-10','2-07'), ('2-07','2-01'), ('2-08','2-01'), ('1-10','2-01'), ('2-01','2-02'), ('2-02','2-03'), ('2-03','3-03'), ('3-02','3-03'), ('3-02','3-07'), ('3-03','3-07'), ('3-07','3-08'), ('4-07','4-08'), ('2-01','4-07'), ('2-01','3-02')]
graph = {}
for before, after in edges:
    graph.setdefault(before, []).append(after)
def visit(node, stack, done):
    assert node not in stack, node
    if node in done:
        return
    for child in graph.get(node, []):
        visit(child, stack | {node}, done)
    done.add(node)
done = set()
for node in graph:
    visit(node, set(), done)
old = subprocess.check_output(['git','show','a328121:docs/reviews/stage-0-fix-handoff.md'], text=True)
assert Path('docs/reviews/stage-0-fix-handoff.md').read_text().startswith(old)
assert len(paths) == 17 and all(name.startswith('docs/') for name in paths)
assert set(paths) == {
 'docs/adr/0001-durable-ingestion-log.md','docs/adr/0002-event-time-and-dedup.md',
 'docs/adr/0004-quota-admission-control.md','docs/adr/0006-clickhouse-dedup-aggregates.md',
 'docs/adr/0008-retention-backup-restore.md','docs/architecture/data-model.md',
 'docs/architecture/capacity.md','docs/operations/README.md','docs/contracts/metering.md',
 'docs/backlog/README.md','docs/backlog/stage-0.md','docs/backlog/stage-2.md',
 'docs/backlog/stage-3.md','docs/backlog/stage-4.md','docs/backlog/stage-5.md',
 'docs/reviews/journal-adr-revision.md','docs/reviews/stage-0-fix-handoff.md'}
# Parent-approved ADR0004 extension is confined to sections3/10.
quota_before = subprocess.check_output(['git','show','6f45fba:docs/adr/0004-quota-admission-control.md'], text=True)
def quota_sections(text):
    parts = re.split(r'(?=^### [0-9]+[а-я]?\. )', text, flags=re.M)
    return {re.search(r'^### ([0-9]+[а-я]?)\.', part).group(1) if part.startswith('### ') else 'preamble': part for part in parts}
qb, qa = quota_sections(quota_before), quota_sections(Path('docs/adr/0004-quota-admission-control.md').read_text())
assert qb.keys() == qa.keys() and all(qb[key] == qa[key] for key in qb if key not in {'3','10'})

assert not subprocess.check_output(['git','diff','--name-only','a328121','--','spikes/journal','docs/reviews/spike-journal.md'], text=True)
# Fix-pass scope and simple formula checks; these do not execute the allocator model.
prior = subprocess.check_output(['git','show','d99eb6c:docs/reviews/stage-0-fix-handoff.md'], text=True)
assert Path('docs/reviews/stage-0-fix-handoff.md').read_text().startswith(prior)
for name, allowed in [('docs/backlog/stage-3.md', {'3-01','3-02','3-03','3-07'}), ('docs/backlog/stage-4.md', {'4-07','4-08'}), ('docs/backlog/stage-5.md', {'5-03'})]:
    previous = subprocess.check_output(['git','show','a328121:' + name], text=True)
    def cards(text):
        pieces = re.split(r'(?=^### [0-9]-[0-9]{2} )', text, flags=re.M)
        return {re.search(r'^### ([0-9]-[0-9]{2}) ', piece).group(1) if piece.startswith('### ') else 'preamble': piece for piece in pieces}
    before, after = cards(previous), cards(Path(name).read_text())
    assert before.keys() == after.keys()
    assert all(before[key] == after[key] for key in before if key not in allowed), name
frozen_r2 = subprocess.check_output(['git','show','bbcdccc:docs/reviews/stage-0-fix-handoff.md'], text=True)
assert Path('docs/reviews/stage-0-fix-handoff.md').read_text().startswith(frozen_r2)
frozen_r3 = subprocess.check_output(['git','show','67afa03:docs/reviews/stage-0-fix-handoff.md'], text=True)
assert Path('docs/reviews/stage-0-fix-handoff.md').read_text().startswith(frozen_r3)
frozen_r4 = subprocess.check_output(['git','show','e06f09f:docs/reviews/stage-0-fix-handoff.md'], text=True)
assert Path('docs/reviews/stage-0-fix-handoff.md').read_text().startswith(frozen_r4)
frozen_r5 = subprocess.check_output(['git','show','6f45fba:docs/reviews/stage-0-fix-handoff.md'], text=True)
assert Path('docs/reviews/stage-0-fix-handoff.md').read_text().startswith(frozen_r5)
frozen_r6 = subprocess.check_output(['git','show','1c4e79d:docs/reviews/stage-0-fix-handoff.md'], text=True)
assert Path('docs/reviews/stage-0-fix-handoff.md').read_text().startswith(frozen_r6)
frozen_r7 = subprocess.check_output(['git','show','95ae9f4:docs/reviews/stage-0-fix-handoff.md'], text=True)
assert Path('docs/reviews/stage-0-fix-handoff.md').read_text().startswith(frozen_r7)
frozen_independent = subprocess.check_output(['git','show','a089db9:docs/reviews/stage-0-fix-handoff.md'], text=True)
assert Path('docs/reviews/stage-0-fix-handoff.md').read_text().startswith(frozen_independent)
C, S = 90, [110]
def floor_position(p):
    return p if p <= C else max([C] + [row for row in S if row <= p])
assert [floor_position(p) for p in [80,90,105,150]] == [80,90,90,110]
assert 120 > floor_position(150) and 256 * 2**20 == 268435456
# R7 endpoint/signed integer examples only; no runtime SQL/model execution.
assert 12 <= 11 + 1 and int(12 + 34 / 60) == 12 and int(12) == 12
assert not 13 <= 11 + 1
assert max(0, 3 - (-1) - 0) == 4 and max(0, 1 - 3 - 0) == 0
assert max(0, (2**63-1) - (-1)) > 2**63-1

print(f'PASS: {links} local links; {anchored} anchors; {len(paths)} owned docs; 4 range boundary pairs + last-band overflow; seed/cap/retention arithmetic; 37/9 cards; unique2-08; {len(edges)}-edge acyclic subgraph; append-only handoff; immutable2-00 unchanged; receiving scopes exact; d99eb6c handoff prefix unchanged; piecewise arithmetic4cases; bbcdccc/67afa03/e06f09f/6f45fba/1c4e79d/95ae9f4/a089db9 handoff prefixes unchanged; R7 endpoint/signed arithmetic examples')
```

Initial implementation d99eb6c RESULT read-only checker: **PASS**,717 local links/176 anchors/16 owned docs,4 boundary pairs+last-band overflow,seed/cap/retention arithmetic,37/9 cards,unique2-08,18-edge acyclic subgraph,append-only handoff,immutable2-00 unchanged. Это механическая проверка документации; allocator MODEL/performance/product/runtime/physical fencing остаются NOT_TESTED.

## История исправлений R1 (superseded контрактом R2 ниже)

Исходный source freeze `d99eb6c`; завершённые QA/отчёт ревьюераs переданы координатором. Это fix pass того же 0-37: новых council votes/третьего раунда/следующего тикета нет. Следующая таблица уточняет initial текст отчёта выше по фактическому fix diff.

| Finding | Диспозиция / receiving owner |
| --- | --- |
| QA major — missing seq удалял retained raw | Raw≤replayed processed CAS C сохранять; missing может быть retention. Raw>C lost только при authenticated origin + complete frozen untouched S>C, WAL/§9 no-purge proof. Нет coverage→raw/usage сохранены, INCOMPLETE/CLOSED.3-07/4-07 retained-CH-row negative |
| F1 — seqstart1 вне нового MIN | Fixed **MINVALUE lo MAXVALUE hi START WITH lo RESTART WITH lo** одной transaction;2-01 first e1→e2/seqmin,max,start,next/readback/retry-noDDL |
| F2 — SD не имеет источника fork fields | reserve fifth evidence jsonb, closed v1/4096-byte shape, explicit types/meta/CAS/digests/readback ADR0001§4а. Physical systemID/timelines/forkLSN — LOCAL actor; C и S — failover RR snapshot/narrow SELECT(txid,seq,accepted_at), не новый event/file grant owner |
| F3 — numeric tuple не origin | Dataset/activation UUID NOT NULL на CH checkpoint/CP ledger/journal cursor+mirrors, atomic exact-position binding; trusted ancestor до rebase, equal numbers foreign/sibling/unbound CLOSED. Trusted CH restore manifest + seq-band→activation связывает raw без смены raw schema |
| F4 — HEL1/full-RTO contradiction | Обе ADR0008 матрицы/criterion согласованы: ALL-witness-loss/ambiguous proof INCOMPLETE/CLOSED/no202, component recovery не successful full restore/RTO. Numerical1ч/4ч/24ч/availability unchanged |
| F5 — pg_promote privilege/order | Fixed LOCAL PGDATA-owning actor/registered2 paths/services/pg_ctl promote; local peer-admin pause/status только frozen replay cut. Pre consuming/fence/drain+parent/candidate snapshot, post child timeline/forkLSN receipt до reserve/admission. No arbitrary path/command, SQL failover pg_promote/file/network-superuser denied;4-07/4-08 positive/negative tests |
| F6 — introduced base-role NOLOGIN | Сверен a328121:2-01 владеет base worker_reader/ledger_journal LOGIN/grants, introduced NOLOGIN удалён.3-02/03 только новый named lineage SELECT/ACL migration. Failover NOLOGIN2-01→LOGIN4-07 отдельно |
| Scope minor —3-08 hunk | Карточка3-08 восстановлена побайтно к a328121; stage3 меняет только3-02/03/07. Receiving obligation в3-07 и existing dependency3-08 сохранены |

Дополнительные parent seam clarifications, **conditional proof NOT_TESTED до2-08**:

- Replayed **processed** LOGGED journal_cursor C из txid<h worker cycle + persisted closed_h/origin — closed-prefix certificate. CAS WAL следует parent COMMITs; replayed §9 purge>C потребовал бы replayed higher cursor, поэтому frozen complete suffix S>C не очищен. MAX retained row/firstnew сами этого не доказывают. Low100 in-progress запрещает processedCAS110; при реальном C90/S110 mixed100 hole классифицируется membership, не расширяет prefix до110. Если предпосылки/полнота/происхождение не доказаны — CLOSED. Parent inventory fallback, **не обязательный** source при sufficient CAS certificate; unplanned deadparent без CAS/других полных sources не получает обещания reconstruction.
- Rebase piecewise **p≤C→p**, **p>C→max(C,greatest S≤p)** при exact complete coverage. Это cursor floor, не prefix и не MAX вместо membership. На каждом proven fork CH/ledger независимо, ledger сохраняет собственный floor+usage; потерянный tail usage остаётся accepted risk §11. C90/S110/p150lost→110/new120 processed; p105→90; p<C обоих сохраняется. Negative forcedadvance p<C misses, oldclampC double ledger110, numericMAX/min-before-proof misses; unknown lineage CLOSED. New child rows строго после frozen survivor positions; reuse immutable pre-admission S, не live child suffix.
- Restore_floor не processed certificate: требуется исходный processed CAS/closed_h и все ancestry/cut receipts. ≥3fork vectors проверяют composition. Missing row при p≤C→first-cycle no pruning/explicit retention gap, timestamp не выдумывается.
- **Body, не только hash:** full sorted S `(txid,seq,accepted_at)` streamed NDJSON, manifest operation/dataset/ancestry/C/closed_h/cut/partition inventory/count/bytes/SHA256. Immutable CLI files вне PGDATA/basebackup/CP PITR, fsync/atomic rename/dirfsync; full bodies+manifests всех ancestors copy/validation fresh candidate **до ELIGIBLE**, повторный readback до promote. Retention proof files не удаляет; hash-only/missing/corrupt/partial copy CLOSED. Safety caps256MiB/body,1GiB retained store,8MiB buffer внутри прежних resource limits/2GiB free, не новые budgets/заменаSLO; переполнение/no space CLOSED.2-08 full-seed/resource envelope tests, first-release autoGC не вводится.
- Immutable cut body фиксирует C/S/ancestry **без ещё неизвестного CH source checkpoint**. Отдельный operation-bound rebase receipt binds consumer/exact source p+origin/body hash/path/result; ledger receipt до admission, CH receipt после restore/10мин overlap. Cut body поздними receipts не переписывается. Early ingestion после authenticated fork freeze+ledger normalization сохранён, CH pure rebase/worker min позже.

Все восемь findings получили fixes/receiving tests; фактический runtime/model/physical PASS этим не заявлен. Полный CAS/WAL/cleanup/noholes/floor/body proof получает fresh ревьюер audit.

Фактическая проверка fixes:
`target/ci/venv/bin/python -IB docs/contracts/fixtures/verify.py --require-schema`
→ **exit0**,25 vectors,37 ids,23 golden,435 privacy,44 dto,22 csv, **with schema checks**,
97 broken fixtures rejected,0 skipped. Existing venv read-only, script usage прочитан,
install/venv edits/bytecode writes не выполнялись. Initial WITHOUT-schema результат выше
исторический; final scoped checker/diff результаты приведены ниже после фактического запуска.

Final fix-pass observed checks: `git diff --check` exit0. Read-only report loader `python3 -I -`
exit0: **717 local links/176 anchors/16 owned docs**, receiving scopes exact (3-02/03/07,
4-07/08,5-03), a328121 and d99eb6c handoff prefixes unchanged, immutable2-00 unchanged;
range4pairs/lastoverflow/seed/3300s/retention/37-9cards/unique2-08/18-edge DAG and piecewise
arithmetic4cases PASS. Schema command above repeated after final edits: WITHschemas,
97 broken fixtures rejected,0 skipped. These are mechanical docs checks, not executable
allocator/CAS/coverage/physical runtime tests. Final source freeze — fix commit HEAD in RESULT;
0-37 stays review, 2-08 todo, 2-01 CLOSED; no merge/push/deploy/external write/next task.

## История исправлений R2 (superseded контрактом R3 ниже)

Source freeze R2 входа **bbcdccc**. QA FINAL1major + ревьюер FINAL4majors завершены; это пять actionable fixes того же0-37, без нового council vote/третьего консилиума. Предшествующие R1 proof-shapes выше — история; нормативный источник после этих исправлений ADR0001§4а/model/receiving cards и таблица ниже. Positive parent-inventory fallback отменён.

| Finding | Конкретное исправление / receiving owner |
| --- | --- |
| A1 — current CAS не lifetime-monotone | LOGGED processing_highwater H ownerjournal_owner, separate from rewindable cursor. Fixed SD commit_processing atomically cursor+maxH in same outer txn org_processed_bytes/worker_restart; direct worker cursor/H UPDATE denied, false retry no writes.2-01 DDL/ready body/initial deny ACL, first3-02 helper EXECUTE/LOGINifgated+negative ACL/producer tests; approved narrow scope extension. H never lowers on restore, origin/ancestry preserved across forks. H150/purge100/J50/CAS80 remainsH150, frontier strictly>max(H,S).2-08/R3 audits conditional proof, not runtimePASS |
| A2 — prepaused S не final image | Pre identity/snapshot context only. POST verified promotion/recovery with allwriters/maint/DDL/guard closed, single RR snapshot H+entire S+catalog; actor actual child timeline/history/forkLSN/postimageLSN binds stable final image. Received115 appears; preS misdelete negative. Freeze body before reserve/admission, exact retry readback; shared4-07/adapter4-08/2-08 vectors |
| A3 — ledger API couldn’t write provenance | Typed SD ledger_set_epoch exact expected source UUID/epoch/tuple + target UUID/epoch/tuple +operation/receipt. cp_owner/session_usercp_failover/fixed path/PUBLIC closed; singleton lock then existing-op exact retry **before source CAS**, conflicts reject. Readybody+LOGGED operation table3-03, grantEXECUTE/SELECT operation readback4-07, no directCPUPDATE. Atomic targetprovenance+position/audit; usage/sealed_until unchanged. NULL/NULL legal initial bottom with known provenance; cross-DB CLI validation/readbacks, no atomic2DB claim |
| A4 — fallback not representable | Parent explicit narrow choice: positive parent-inventory fallback **disabled**. Only valid monotone H/bootstrap+complete exact post S and copied ancestry bodies; unsupported coverage_kind/input rejects/CLOSED. No paired body/newservice/parentproofpromise |
| Q1 — stale unconditional mixed CLOSED | Receiving3-02/03/07,4-07/08,5-03/metering/operations now supported H90/S110/deadparent/mixed100 positive when exact certificate/ancestry/coverage valid; only insufficient proof CLOSED. Retainedmissing≤H survives, numeric goals unchanged |

H enforcement includes fixed active meta/source CAS/session leader checks/txid<h, no raw
H mutation, conditional next=maxH write and immutable old processed origin when next≤H.
Restore-floor cursor never replaces H; post-fork ancestry receipts bind inherited H.
First-consumer3-02 new helper activation/ACL tests approved; baseline foundation roles/rights
2-01 remain subject rule6/closed role majors, not implicit early runtime grant.3-03 CP body/
operation table paths narrowly explicit. Exact receiving checker scopes remain3-02/03/07,
4-07/08,5-03; all earlier handoff bytes append-only.

Known restored nonbottom timestamp missing is legal: cursor timestamp_state restored_missing
with verified origin/source receipt, empty cycle unchanged position can keep NULL/no time
pruning while updating watermark/registry; advancing nonbottom requires real-row timestamp.
No timestamp invention/unknown jump. CP bottom pairNULL/NULL legal with known init provenance.

All5 findings and conditional proof obligations have named receiving tests; no Docker/model/
load/install/fullCI/runtime execution. Final schema/link/scope/arithmetic results below are
mechanical checks, not H/CAS/body/promotion runtime proof.0-37 staysreview,2-08todo,2-01CLOSED.

R2 final mechanical checks: `git diff --check` exit0; exact report loader `python3 -I -`
exit0 **718 local links/177 anchors/16 owned docs**, exact receiving scopes3-02/03/07,
4-07/08,5-03; a328121/d99eb6c/bbcdccc handoff prefixes unchanged, immutable2-00 unchanged;
range4pairs/last-overflow/seed/3300s/retention/37-9cards/unique2-08/18-edgeDAG/piecewise4cases
PASS. Existing root venv `.../target/ci/venv/bin/python -IB docs/contracts/fixtures/verify.py
--require-schema` exit0 WITHschemas25/37/23/435/44/22,97broken rejected,0skip. No install/
bytecode/venv edits. Actual diff self-reviewed, instruction sources unchanged and followed;
new3-02 receiving grant/ACL scope extension explicit. Five R2 findings disposed; freshR3
reviews still required, conditional H/CAS/body/physical model/runtime remain NOT_TESTED.

## Исправления третьего независимого ревью

Входной freeze **67afa03**. ревьюер FINAL5major+1minor, QA CP-ACL duplicate FINAL; шесть actionable findings исправлены в том же0-37, без нового council/голосов. Предшествующие R1/R2 proof/staging тексты — история, приоритет у текущих ADR/model/receiving и этой диспозиции.

| Finding | Исправление / конкретные receiving tests |
| --- | --- |
| 1 major — cleanup могла пройти вышеH после restore_floor | Вся journal event cleanup явно≤min(currentcursor,agedledgerhistory,sampler,**H**) с provenance, включая DROP/DELETE/purge/break-glass. Нельзя полагаться на current≤H.2fork H90/S110→restorefloor110/stalledworker/historyaged/unpause→cleanup110DENIED→nextS110, затем processedH≥110 допускает; journal_maint SELECTH actual2-01. Key TTL unchanged |
| 2 major — actual restore7 CPwrite до promotion8 | Eligible path7 read/sourcehold/maintpause only;8 verified physical promotion→authoritative postH/S/catalog→reserve→typedCPcas/readback→mirrors/history/readback→publish/seed, admission11. Live unchanged journal может sameactivation rebase7. Pending115/faults/order receiving4-07/08/5-03; existing CP/registry/salt/auth/export19step contract preserved |
| 3 major — CPledger_writer broad UPDATE | Actual role row/model458/metering71 согласованы: SELECT ledger_cursor + column U(txid,seq,sealed_until), **без** direct U(dataset_id,activation_id,epoch); только typedCLIrebase меняет provenance.3-03 actualLOGIN negative каждую колонку + positive accounting usage/cursor transaction; financial logic unchanged |
| 4 major — rule6/fullbase firstconsumer gap | Parent explicitly approved FULL existing base journal grants/LOGIN receiving3-02worker/3-03ledger.2-01bothNOLOGIN/ZERO runtime grants, readyDDL/bodies/namedowners untouched, isolated synthetic-grant fixture не prodPASS. Exact worker/ledger allowlists ADR0001§12/model; worker no directcursor/H/event DML, ledger no payload. Actualpositive/negativeACL tests, no2-01→stage3dependency; sampler/maint/ingest unchanged |
| 5 major — tuple/time comparisons NULL blocked first row | Mathematical⊥ less than realpairs + explicitSQL branches ADR0001§8. Lowerbottom omits lower AND time; realmissingtime omits only time; upperJbottom no rows; Hbottom capture scansall; IS NOT DISTINCT FROM tuple+origin for empty/CAS; min/rebase/maxH bottom branches; cleanupbottomclosed. All-empty/first101 worker/ledger/sampler/capture/missingtime/normalknown vectors MODEL2-08 NOT_TESTED, runtime2-03/3-02/3-03 receiving |
| 6 minor —3-03 'только' excluded baseline | ONLY clarified as incremental0-37 CPtypedCAS/op addition; standing3-03 ledger_writer grants/ledger_archive_load/ledger_expire/ledger_restore_gap/usage_adjustment_insert baseline owners preserved. No newroles/pricing/adjacentlogic |

Scope approvals now include FULL journal runtime LOGIN/base ACL ownership3-02/03 in their
existing cards and necessary receiving migration paths; DDL/readybody2-01/preexisting named
owners retained. Report/README trace updated. Zero-grant initial audits explicitly include
schema/table/function/membership inventories, not just new helper EXECUTE. Exact staged
allowlists remain least scoped; CPledger_writer activation3-03 otherwise unchanged.

No new council votes, owner decisions, external writes, code/runtime/model/load/ Docker/install/fullCI/next task.0-37review,2-08todo,2-01CLOSED; freshR4 required.

R3 final observed checks: `git diff --check` exit0. Exact report loader `python3 -I -`
exit0: **718 local links/177 anchors/16 owned docs**, receiving scopes3-02/03/07,4-07/08,
5-03 exact; a328121/d99eb6c/bbcdccc/67afa03 handoff prefixes unchanged, immutable2-00 unchanged;
range4pairs/lastoverflow/seed/3300/retention/37-9cards/unique2-08/18-edgeDAG/piecewise4cases PASS.
`target/ci/venv/bin/python -IB docs/contracts/fixtures/verify.py --require-schema`
exit0 WITHschemas25vectors/37ids/23golden/435privacy/44dto/22csv, **97broken rejected,0skip**.
No install/venv/bytecode writes. Actual before/after fix diff self-reviewed; schema/arithmetic/
link checks не runtime grant/model/SQL proof. Full-base receiving approval and R3 scope trace
named above; all6 findings disposed, fresh R4 reviews pending. Final source freeze=commitHEAD
in RESULT, ticketreview/2-08todo/2-01CLOSED. No nexttask/merge/push/deploy/externalwrite.

## Fresh review R4 — исправления перед R5

Входной freeze **e06f09f**. QA FINAL checkpoint major совпадает с ревьюер; уникальные ревьюер FINAL3major+1minor actionable findings исправлены. Старые review dispositions выше — история; текущие ADR/model/receiving и эта таблица имеют приоритет. Новых council votes нет.

| Finding | Конкретный fix / receiving owner |
| --- | --- |
| 1 major — seed на8 уничтожает OLD hourly source до9 | Publish на8 без seed/admission. OLD quota hourly source immutable hold/unchanged через9, ledger restore/corrections/readbacks завершены; existing budget_sampler seed-only/leaderlock, existing cp_ingest quota_seed final CP snapshot, atomic quota_usage+sampler_cursor+verified seeded_epoch marker непосредственно перед11 после9(/10), CH12 позже. Exact operation/input/cut/receipt durable staging; before/after marker crash, exact retry already_verified/no reseed even resumed sampler advanced. Empty suffix cut=verified CP cursor, nonempty last included row; paired bottom explicit. CP40h/journal30h covered10h/h₀/overlap tests2-03/2-08/4-07/08/5-03. ≥2 seed/promote folded aggregate не true-hourly evidence: missing exact coverage CLOSED, raw-hourly first path positive. Existing billing formulas/resources unchanged |
| 2 major — checkpoint cannot encode legal bottom/missing timestamp | Checkpoint-only Enum8 position_kind bootstrap_bottom/known/restored_missing, paired Nullable txid/seq and Nullable accepted_at, nonnull origin/epoch/watermarks; exact producer+reader validation/RowBinary roundtrip. Nonnullable ORDER BY(stream,written_at)/partition/TTL compatible. Empty ≤5s INSERT before PG CAS, all-empty→first101, restored_missing/no newrow→realrow known; no fake timestamp/raw identity/ver/schema changes. DDL3-01, producer3-02, E2E3-07 |
| 3 major — maint cannot read/verify H lineage | Parent explicitly approved journal_maint SELECT processing_highwater+generation_lineage2-01, activation unchanged. Concrete readonly snapshot traversal current meta child→parent to exact H origin/epoch, same dataset/generation−1/unique links/first H receipt/digest shape; missing/sibling/structurally corrupt chain DENIED, ≥2fork positive/negative actual-role tests2-01. SQL metadata validation distinguished from trusted CLI filesystem-body acquisition/hash/copy/promote checks4-07/08; no broad/file-read/new allocator/sequence/meta DML grant; existing identity owner trust boundary retained |
| 4 minor — worker_restart DELETE missing grant | Startup DELETE removed. Oldepoch rows inert/currentepoch PK point lookup and allowed S/I/U reset, DELETE negative and oldrow coldstart positive3-02; one row/epoch and existing disk/free-space limits, no new cleanup service/grant |

Approved scope extension теперь включает **3-01 только checkpoint projection DDL/invariants**;
3-02/03 full existing base role activation paths остаются approved, 3-07 receiving tests,
3-08 unchanged. Maint metadata SELECT/check tests принадлежат2-01, seed state DDL/logic2-03;
actual migrations/functions/CLI не реализованы в0-37. Report checker allowlist обновлён на
3-01/02/03/07 и добавляет append-only prefix e06f09f. Из16 owned docs внешних/неowned edits
нет; historical2-00 evidence immutable. Runtime/model/body/seed correctness NOT_TESTED,
2-08todo,2-01CLOSED,0-37review до acceptance. Ни новая задача, ни merge/push/deploy не начаты.

Фактическая R4 verification (source freeze — следующий local commit HEAD):

| Точная команда | Наблюдаемый результат |
| --- | --- |
| `git diff --check` | exit0, no output |
| `git diff a328121 --check` | exit0, no output |
| `python3 -I -` loader выше, извлекающий `0-37-read-only-check` из этого report | exit0:718 local links,177 anchors,16 owned docs;4 range boundary pairs+last overflow;seed/cap/retention arithmetic;37/9 cards,unique2-08,18-edge acyclic subgraph; exact receiving scopes3-01/02/03/07,4-07/08,5-03; append-only prefixes a328121/d99eb6c/bbcdccc/67afa03/e06f09f;immutable2-00;piecewise4cases |
| `target/ci/venv/bin/python -IB docs/contracts/fixtures/verify.py --require-schema` | exit0:25 vectors,37 ids,23 golden,435 privacy,44 dto,22 csv **WITH schema checks**;97 broken fixtures rejected,0 skips; no install/venv/bytecode changes |

Actual before/after R4 diff всех12 изменённых docs self-reviewed, remaining4 owned docs
не требовали R4 изменения. Эти проверки текста/fixtures не доказывают runtime seed/ACL/
checkpoint/body protocol, всё новое остаётся NOT_TESTED до named receiving tests. All4 R4
findings disposed; fresh R5 pending, no new council/next task. Staged/final diff checks и clean
source freeze HEAD сообщаются в RESULT.

## Fresh review R5 — исправления перед R6

Вход **6f45fba**. Уникальные4major+1minor accepted; ниже фиксация исправлений, без нового
council vote. R4/ранние dispositions — исторические, текущие ADR/model/эта таблица приоритетны.
Parent явно подтвердил window-fold/evidence-adapter и scope metering verification, ADR0004
**только §§3/10**. Он использован для устранения unconditional recreate/hourly-source ambiguity;
теперь17 owned docs, checker сверяет точный allowlist и неизменность остальных ADR0004 sections.
Цены/лимиты/credits/overage/O decisions/anomaly cooldown не меняются.

| Finding | Исправление / receiving owner |
| --- | --- |
| QA major — seed fields DDL owner gap | Initial journal budget_snapshot seed operation/phase/target/cut/digest fields+constraints/isolated fixtures принадлежат2-01, existing owner всего journal DDL.2-03 только producer logic/testing/standing CP migrations, no new journal migration path. Model owner matrix/metering/cards synchronized |
| QA minor — stale exclusive lineage readers | Exactly maint2-01,worker3-02,ledger3-03,failover4-07 во всех normative summaries; full failover row explicitly SELECT generation_lineage. Другие grants не добавлены |
| ревьюер major — public sampler writes privileged proof root/CLI budget SELECT | Budget_sampler uses existing DB role pools and bounded typed stream; existing trusted one-shot local actor/service launcher owns seed namespace/files/fsync/no-replace publication. Distinct fixed service UIDs, kernel PID/UID peer/exact op binding, fixed kinds/source/input/overlap/verification, no arbitrary paths/other-op/authority overwrite, strict content/hash/caps. Marker post-COMMIT SQL SELECT под budget_sampler returns typed IPC to CLI, no failover budget_snapshot SELECT/raw DML.2-03 producer tests,actual sink4-07/reuse4-08; no daemon/commonUID/SQL file-read/new broad OS grants |
| ревьюер major — h₀ dimensions unavailable to failover | Actual budget_sampler column SELECT в одном RR snapshot old quota+sampler_cursor+dimensioned retained R by org/project/env_kind/source_class/bill_class/hour, exact source/cut/origin/lower-hour evidence. Every R row≤sampler_cursor with true-hourly coverage and grouped retained_count≤held_count; pending overlap/partial/unknown hour CLOSED before correction, no source catch-up mutation/new formula. A/Bswap sameposition/time must flip corrections. Existing cp_restore formula used with verified projection; first actual adapter4-07,producer2-03,MODEL2-08/drills5-03 |
| ревьюер major — folded totals used as hourly verify | Existing window-fold stays. Typed HourlyEvidence Covered(scope/cut/dimensions/counts/receipt) or Unavailable, never empty=zero. Existing SQL quota_usage_hourly same arguments/owners/ACL, readonly tagged projection/readybody2-01: known initial-e1 unfurled source only, folded/unknown unavailable; consumer/provider3-03 has operational coverage alert/cooldown and independent CP per-hour snapshot under existing ledger_writer. Actual restore adapter4-07/reuse4-08 original true-hourly bodies+exact retained increments, no3-03→4-07 dependency. Verify15 requires covered scope, separate final seed WINDOW consistency vs final CP seed snapshot+suffix/image/marker; CP-derived seed is not independent hourly evidence. CP40h/journal30h positive reaches16, equal total2k+2k vs4k+0 detects wrong hour; ≥2seeds/missing body/gap unavailable/INCOMPLETE, no full-RTO success |

Dismissed agg_day-bottom candidate: ревьюер confirmed ADR0006§6 has no empty-day marker; не finding, изменений по нему нет. All new provider/OS/overlap/seed contracts **NOT_TESTED** до named receiving implementations. No runtime SQL/MODEL/load/install/fullCI;2-08todo, 2-01CLOSED,0-37review.

Фактическая R5 verification, final source freeze — следующий local commit HEAD:

| Точная команда | Наблюдаемый результат |
| --- | --- |
| `git diff --check` | exit0, no output |
| `git diff a328121 --check` | exit0, no output |
| `python3 -I -` loader `0-37-read-only-check` выше | exit0:780 local links,188 anchors,17 exact owned docs;4range pairs+last overflow;seed/cap/retention arithmetic;37/9 cards/unique2-08/18-edge acyclic graph; exact receiving scopes3-01/02/03/07,4-07/08,5-03; ADR0004 outside§§3/10 unchanged; append-only a328121/d99eb6c/bbcdccc/67afa03/e06f09f/6f45fba;immutable2-00;piecewise4cases |
| `target/ci/venv/bin/python -IB docs/contracts/fixtures/verify.py --require-schema` | exit0:25vectors,37ids,23golden,435privacy,44dto,22csv WITHschemas;97broken fixtures rejected,0skips; no install/venv/bytecode changes |

Actual before/after R5 diff self-reviewed;13docs changed in this fix,17owned total.
R1–R4 16doc/count records выше — historical observed checks, не current scope promise.
New provider/OS/overlap/seed behavior runtime NOT_TESTED; scalar arithmetic не executable
MODEL proof. All5 accepted findings disposed; fresh R6 pending. Staged/final diff checks,
clean tree/source freeze сообщаются в RESULT. Работа остаётся только0-37.

## Fresh review R6 — исправления перед R7

Вход **1c4e79d**. QA FINAL PASS0; ревьюер FINAL4major accepted и исправлены. Это review fixes существующих contracts, без нового council/голосов/O decisions/изменения billing formulas. Предыдущие R1–R5 dispositions/counts — история, текущие normative docs/эта таблица приоритетны.

| Finding | Конкретный fix / receiving owner |
| --- | --- |
| 1 major — firstrestore lower hour invented | CP2-03 initial LOGGED ordinary certificate/violation tables+protected cursor pointers/initial deny; normal3-03 SD cp_owner ledger_record_ordinary_seal, EXECUTE only ledger_writer, same accounting C=J seal txn. CP row сохраняет normal worker anchorT_k/X_k и later observing h/J/P receipt, h_later≥X_anchor/P=T_k−31s; не timestamp C/arg bool/currentX proof. Producer acquisition3-02 in-process receipt→3-03 before first failure/CP PITR. Archive raises sealed_until without minting ordinary bound; actual late violation blocks use, unknown/bootstrap/archive-only CLOSED. Rebase preserves immutable origin/bound/receipt chain. SQL restore_gap reads actual stored bound/hour guard, not nonexistent cursor accepted_at. First CP40h/J30h fixture gets normal-producer certificate+CP restore snapshot; model/runtime NOT_TESTED |
| 2 major — pre9 CP actuals missing permissions | SAME fixed readonly3-03 ledger_writer consumer on worker host also BEFORE correction9; distinct fixed seed_gap_actuals kind, typed stable CP RR snapshot of cursor/ordinary cert/open/sealed/late/correction excluding credits/tombstone mapping/All scope/hours. Prearchive source receipt retained, postarchive actuals matched to held cursor/ordinary proof. cp_restore uses result/no new open/environment SELECT/credential delivery/SQL files/daemon. ledger_restore_gap adds closed proof jsonb, owner reads actual per-hour counts under SQL lock; immutable LOGGED gap-operation audit3-03 exact retry before live-count check/no doublecorrection; inputs/digest/scope conflicts reject. Actual restore adapter4-07/reuse4-08, unsealed alreadycounted1 and A/Bswap vectors5-03/2-08 |
| 3 major — window seed mandatory on legitimate no-seed restore | Typed WindowConsistency VerifiedSeed or NotApplicable. NA only independently verified live unchanged dataset/activation/epoch+no new seedop in this restore, operation/scope/readback receipt+exact resume. e1 no marker legal/no fake empty marker/reseed; changed/unknown/partialseed never NA. Eligible/newgeneration requires VerifiedSeed. Hourly Covered mandatory even NA; live e1PITR+allhoursmatch→16 positive, epochchange missingmarker and unavailablehourly negatives4-07/08/5-03/2-08 |
| 4 major — missing organization filter provenance | HourlyEvidenceRequest +SQL header **separate** organization_scope_kind/organization_scope_id (All iffNULL/One exactUUID), optional SQLarg NULL→All/UUID→One unchanged inputs. Covered/Unavailable/CP actuals+verification/source/sink body/hash/resume require same scope, row membership/domain checks. GlobalverifyAll, emptyB/nonemptyA cannot masquerade All; dailyOne exact CP matching okay. Scope changed retry/wrongCPscope/orgrow mismatch negative receiving2-01/3-03/4-07/2-08/5-03 |

Signature/body/ACL trace: ordinary CP metadata initial2-03/normal SD body+EXECUTE3-03; worker-cycle receipt logic3-02 without new service/journal metadata grants; readonly CP provider 3-03/actual actor adapter4-07 reuse4-08; restore_gap body/op-table3-03 EXECUTE cp_restore4-07. Proof JSON adds operational source/actuals/ordinary/op bindings, preserves six original dimension/ hour/units arguments and existing financial max/h₀ subtraction; no new billing policy or broad SELECT. SQL checks stored facts/shape/CAS/counts, trusted worker/CLI source acquisition and filesystem evidence remain separate boundaries, NOT_TESTED before named owners implement. Scope17docs unchanged; ADR0004 outside§§3/10 still unchanged. No runtime SQL/MODEL/Docker/ load/install/fullCI, 2-00 immutable and handoff append-only. 0-37review,2-08todo,2-01CLOSED.

Фактическая R6 verification (source freeze — следующий local commit HEAD):

| Точная команда | Наблюдаемый результат |
| --- | --- |
| `git diff --check` | exit0, no output |
| `git diff a328121 --check` | exit0, no output |
| `python3 -I -` report loader `0-37-read-only-check` выше | exit0:780 local links,188 anchors,17 exact owned docs;4range pairs+last overflow/seed/cap/retention arithmetic;37/9 cards/unique2-08/18-edge DAG; scopes3-01/02/03/07,4-07/08,5-03 exact, ADR0004 outside§§3/10 unchanged;7 append-only prefixes a328121/d99eb6c/bbcdccc/67afa03/e06f09f/6f45fba/1c4e79d;immutable2-00;piecewise4cases |
| `target/ci/venv/bin/python -IB docs/contracts/fixtures/verify.py --require-schema` | exit0:25vectors,37ids,23golden,435privacy,44dto,22csv WITHschemas;97broken rejected,0skips; no install/venv/bytecode changes |

Actual before/after R6 diff11docs self-reviewed,17owned total. New ordinary helper/certificate/ late branch, source/actuals body acquisition, correction proof/retry, NA and orgscope vectors remain runtime/MODEL NOT_TESTED; schema/text/arithmetic checks не runtime SQL proof. All4 reviewer findings disposed, QA prior PASS0 recorded, fresh R7 pending. Staged/final checks and clean HEAD/tree in RESULT; work stops for review, no next ticket/merge/push/deploy.

## R7 independent fix freeze — findings1/3/4, source finding2 PENDING

Вход **95ae9f4**. QA FINAL PASS0; F3major+1minor. Родитель поручил отдельный **узкий source-only консилиум** по major2 после освобождения developer slot; его outcome ещё не получен, votes не придуманы. Этот commit фиксирует **только independent1/3/4**, не закрывает весь R7/0-37. Новой late-exposure witness metadata/helper/grants архитектуры здесь **нет**.

| Finding | Диспозиция |
| --- | --- |
| 1 major — endpoint/normal accounting rollback | sealed_until сохраняет inclusive lastsealedhour semantics; ordinary_until exclusive UTC next-hour boundary, guard≤sealed_until+1h и≤P. P12:34/12:00+lastkey11→ordinary12 valid,13 unsupported. Known missing/unsupported proof returns NULL=no_certificate/no mint, financial usage/cursor/sealed txn commits; invalid shape/conflicting identity отдельно programmer error. Model/metering/receiving2-03/3-03/2-08/4-07/08/5-03 synced; runtime NOT_TESTED |
| 2 major — PITR can erase post-snapshot late violation | **OPEN/PENDING source-only council/adjudication.** CP40h snapshot may lose later late/violation after row expires from journal30h; restored absence of violation is not proof safe lower range. Independently surviving exposure/full-hourly coverage required; pending decision, no provisional sparse witness/helper/grant/false PASS. Existing normal-seal proof не объявлен достаточным для этого negative vector. Этот partial freeze не acceptance/readiness |
| 3 major — signed CP net | expected_cp_units signed full INT64, CP actual/header/body/proof/reader/windowinput sections retain signed manual corrections; source/retained accepted counts≥0. Existing max(0,source−CPnet−overlap) computed checked-wide, validate net/units BIGINT fit, no UInt/wrap/CP0 clamp. Source3/CP−1/overlap0→4, retry/overflow vectors receiving2-08/3-03/4-07/08/5-03 NOT_TESTED |
| 4 minor — stale six args | stage3-03 now names7arg ledger_restore_gap proofrequired. No six-arg overload/compat callable or PUBLIC/cp_restore EXEC; actualLOGIN sixarg-dispatch negative and proof-positive receiving3-03 isolated fixture/4-07 actual grants. Standing other3-03 functions unchanged |

Scope17docs/ADR0004§§3/10 unchanged; prior reviewed freezes remain append-only, 2-00 immutable. No runtimeSQL/MODEL/Docker/load/install/fullCI, policy/O/billingfinancial rule changes, nexttask/ merge/push/deploy/externalwrite. Local commit explicitly authorized by parent for this stable independent packet; затем developer становится idle для source-only council. 0-37review,2-08todo,2-01CLOSED.

Partial R7 observed checks:

| Exact command | Observed result |
| --- | --- |
| `git diff --check` / `git diff a328121 --check` | both exit0/no output |
| `python3 -I -` report loader above | exit0:780links188anchors17exactdocs;8 frozen prefixes incl95ae9f4,immutable2-00/exactreceiving+ADR4scope/37+9cards/18edgeDAG/range+piecewise+endpoint/signed arithmetic examples PASS |
| `target/ci/venv/bin/python -IB docs/contracts/fixtures/verify.py --require-schema` | exit0:25vectors37ids23golden435privacy44dto22csv WITHschemas;97broken rejected0skip;noinstall/venv/bytecode changes |

Actual independent before/after diff9docs self-reviewed. Staged/final checks/clean HEAD in
RESULT. No SQL/runtime/MODEL assertion passed: tests named above remain future obligations.
This terminal packet completes only independent fixes, source2 unresolved and no witness
architecture/grant edits; developer idle next for parent source-only council scheduling.

## R7 finding2 — PARENT ADJUDICATION после узкого source-only консилиума

Вход independent freeze **a089db9134610bc6bb2e452d2e329a7ea5358b98**. Parent явно утвердил
B: reuse existing LOGGED H/commit_processing, O(1) sticky source. Это **отдельная узкая
source-only консультация**, не третий раунд исходного0-37 A/B/C/D и не новые votes исходного
консилиума. Report факты из parent disposition:

| Узкий раунд/роль | Фактическая позиция, сообщённая родителем |
| --- | --- |
| R1 QA | Изначальный mirror-plan; после source seam review пересмотрен в R2 |
| R2 architect | FINAL: reuse existing H/commit_processing, no sparse/new mirrorhelper |
| R2 security | FINAL: reuse H, explicit init/unknown/fork boundary, no new authority/role/service |
| R2 QA | FINAL: revised to reuse H; full unpruned advancing interval, previous-floor comparison, negative vectors |
| Parent adjudication | Unanimous final narrow B accepted; implement current17docs, no additional council round |

Отдельные R1 architect/security votes не переименованы/не реконструированы; исходные0-37
R1/R2 positions в начале отчёта сохранены. Новых audit/council calls developer не делал.

**Что закрывает finding2.** CP PITR может убрать late/violation, но surviving journal H уже
committed exposure BEFORE CP accounting. Normal accepted_at<B невозможен по causal horizon/
BEGIN2/txn8/clock1, SyncRep delay alone не counterexample; outside assumptions/history UNKNOWN.
Existing H fields exact state/origin/coveredcut/qualified_floor_p/continuity, only trusted new
empty dataset initial clear; sticky poison/unknown не reset CP/archive/seed/new child health.
Mandatory closed exposure JSON existing commit_processing: actual whole advancing interval ALL
accepted hours unpruned MIN/count/cut, compare OLD floor THEN atomic H/cursor/proof/newP.
No retroactive poison for belowNEW/notOLD; already-covered replay distinguished, missed time-
filter row bounded unpruned retry/no unchecked H advance, unknown incomplete proof. O(1) state,
old8GiB/RAM/WAL/stream budgets, no sparse log/mirrorhelper/roles/new service/authority.

CP normal mint3-03 reads same-J committed H known_clear/source/floor binding readonly under
existing ledger_journal; candidate B≤protected floor. CP metadata stores exact binding, SQL
checks shape/source/CAS, trusted producer acquisition explicit, no magical cross-DB SQL.
Recovery4-07 before9 reads current sticky H+ALL-hours retained post-covered suffix and ancestry;
poison/unknown/unsupported rewind/jump/fork/degraded tail CLOSED unless EACHedge exhaustive
no-loss/exposure proof. Lost row AND marker may vanish together: no retained-row promise.
≥3fork defaultnegative when edge unproved, old identity/replay positives conditional only.
FIRST HEALTHY LIVE CP40h/J30h realnormalproducer/no journalfork+full hourly/h₀ coverage is
separate supported positive through16. Negative availability boundary explicit, goals unchanged.

Owners/tests bilateral:2-01 H DDL/init/ready existing helper/no legacy bypass;3-02 typed actual full-interval producer;3-03 readonly normal candidate binding;4-07 recovery reader,4-08 reuse; 2-08 futureMODEL/3-07 integration/5-03 drills. Vectors: normal causal proof; clockregression accepted11:59 after oldB12 outsidefilter; belowNEWnotOLD; CPsnapshotBEFOREpoison+rowexpiry+ PITR; CPcommit/mirrorcrash; initclear/missing; full checkedgap; ≥3fork lossROWandMARKER; retry atomicity; valid accounting/no certificate. All runtime/MODEL **NOT_TESTED** in0-37. Previous independent fixes1/3/4 stay fixed; finding2 disposition now implemented docs-only, fresh QA и ревью review required, ticket0-37review/2-08todo/2-01CLOSED. Instructions/explicit исполнитель/trailer authorizations remain as previously recorded; no nexttask/merge/push/deploy.

Observed checks для parent-adjudicated source packet:

| Exact command | Observed result |
| --- | --- |
| `git diff --check` / `git diff a328121 --check` | both exit0/no output |
| `python3 -I -` report loader `0-37-read-only-check` | exit0:780local links188anchors17exact-owned-docs;9frozen handoff prefixes through a089db9;immutable2-00/exactreceiving+ADR4scope/37+9cards/18edgeDAG/range+piecewise+endpoint+signed arithmetic PASS |
| `target/ci/venv/bin/python -IB docs/contracts/fixtures/verify.py --require-schema` | exit0:25vectors37ids23golden435privacy44dto22csv WITHschemas;97broken rejected0skip; no install/venv/bytecode changes |

Actual before/after source packet diff13docs self-reviewed,17owned total; no main/otherworktree merge/rebase or1-13 status row edit (parent main coordination remains separate). These checks are documentation/fixtures/arithmetic only, not runtime SQL/exposure/clock/fork/MODEL proof. Source-only adjudication implementation complete, original requirements + confirmed counter- examples still require fresh QA и ревью review on frozen HEAD. Final staged/base diff checks, clean tree/HEAD in RESULT; no nexttask/push/merge/deploy/externalwrite.
