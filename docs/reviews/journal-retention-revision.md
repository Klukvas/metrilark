# 0-38 — узкая поправка physical retention ключей

**Source-only contract, review; runtime/MODEL/physical capacity NOT_TESTED; 2-01/2-07 CLOSED.** Base `af7c5554d10f589344e2a6e5a83a1a256dd5fcfd`. Исполнитель передаёт actual diff свежим QA и ревью; до их проверки acceptance не заявляется. Никакой новой SQL, модели, load или product implementation в этом тикете нет.

## Вход и неизменённый отрицательный результат

[2-08 report](spike-journal-followup.md) и оба historical `spikes/journal/**`,
`spikes/journal-followup/**`/reports immutable. BOTH-4h не совместим с cap W+90min:
для двух rows `t`, `t+4h−1µs` earliest whole-leaf DROP `t+W+4h` позже deadline
`t+W+90min` на 150min. Прежний hourly schedule остаётся допустимым counterexample:
threshold `t+97h15m`, grid `:04/:14/:24`, first run `t+97h24m`, old snapshot9min
→ `t+97h33m > t+97h30m` на3min. FINALIZE/retry/skips это не исправляли.
Negative STOP не переписывается в PASS и не приписывается новой physical проверке.

## Два раунда консилиума

Роли/голоса переданы родителем; исполнитель не запускал новый консилиум.

| Раунд/роль | Позиция |
| --- | --- |
| R1 architect | Первоначально staggered hourly plan с распределением maintenance. |
| R1 PostgreSQL/security | Первоначально staggered hourly plan; требуются last-reader, глобальный deadline и physical/HMAC proof. |
| R1 scientific QA | Исходные обе UTC-aligned hourly leaves; stagger требует нового accounting и выходит за узкую поправку. |
| R2 все три роли | **3/3 candidate B:** обе исходные UTC-aligned hourly keytables, без offset/stagger/нового key usage; typed deduplicated composite UNNEST JOIN и explicit conditional maintenance bounds. R1 stagger dissent withdrawn; финальных особых мнений нет. |

Это поправка только [ADR-0001 §5](../adr/0001-durable-ingestion-log.md#5-ключи-дедупликации)
и прямых receiving последствий. §4а allocator/H/CP/restore и §9 pause не перепроектируются;
owner O-1…O-14 не решались. Ресурсы, роли, сервисы, sessions и SLO не увеличены/не снижены.

## Принятый условный контракт

Для обеих keytables остаются UTC `[t,t+1h)`, W=96h/168h и точные predicates:
`accepted_at>=received_at−W`, `accepted_at<received_at+1h`. Sorted advisory locks,
fresh READ COMMITTED snapshot, оба kid и atomic keys+journal неизменны.
UNNEST обязан сохранить полный typed key и устранить повторы входных tuples.

Healthy physical upper bound первой row: **W+89min = W+60min width+1min guard
+≤1min dispatch (вся queue/остаток old round)+≤25min global round обеих due leaves
+≤1min reachable standby replay/confirm+1min clock reserve < W+90min**.
Global25 =2×11min DETACH waits+3min **всех** catalog/FINALIZE/retry/DROP/COMMIT/verify;
restart не выдаёт новый lease. Cleanup slots резервируются в прежних maint sessions,
§9 journal cleanup и bounded forward precreation не могут их монополизировать;
72h precreate/48h alert не меняются.

Guard1min требует positive bound/drain **последнего dedup READ** при BEGIN2s/active
SQL txn8s/received_at после тела/actual closed clock error≤1s. ACK25s, EOF или physical
discard не завершают backend SyncRep; unresolved readers → CLOSED/no early DROP.
Extra1min reserve не ослабляет clock1s. Успех — committed DROP heap/**всех indexes**,
physical absence readback primary и reachable standby после replay; отсутствие
`pg_inherits` row само по себе недостаточно. Нет обещания secure wipe disk/WAL/backup
или недостижимой копии. Retired-kid cut подтверждает no further old-kid inserts у всех
writers/in-flight и max-old-accepted_at+7d+89min<rotation_at+7d+4h; normal rows уходят раньше прежнего destruction threshold
**«не раньше чем через 7 дней +4ч после ротации»**, который остаётся неизменным.
Unknown inventory/kid/cut → CLOSED/privacy incident, не extend-key-policy workaround.

Это healthy-service assumptions, пока без physical proof. Arbitrary outage, restore,
§9 pause, lag/unreachable media не гарантируют physical deadline. Pause сохраняется,
privacy deadline не продлевает; любой missed bound → alert/privacy incident/CLOSED,
retain proofs, без success/erasure или сокращения W/ослабления HMAC/retention/SLO.

## Полный receiving и DAG

[2-08 original card](../backlog/stage-2.md#2-08-модель-allocator-и-ограниченная-проверка-4h)
сохранена дословно как frozen normative obligation anchor; добавлен только redirect.
[2-09 MODEL](../backlog/stage-2.md#2-09-allocator-eligibility-restore-model) наследует
**все** незавершённые R2–R7/allocator/eligibility/restore obligations по полному exact
reference и явной checklist mapping. Owns только будущие `spikes/journal-model/**` и
`docs/reviews/spike-journal-model.md`; depends0-37/2-00, не capacity.
[2-10 capacity](../backlog/stage-2.md#2-10-bounded-hourly-capacity) owns только будущие
`spikes/journal-capacity/**` и `docs/reviews/spike-journal-capacity.md`; depends0-38/2-00,
не MODEL. Supersedes только negative4h topology/design disposition. До frozen timed
run обязательны ≤30min equivalence/physical healthy-boundary diagnostic и STOP без
load при отсутствии доказательства. Весь исходный3300s protocol B1/10/100@1000EPS,
lookup20ms/ACK+all-scheduled200ms, full18,662,400rows seed, original resources/48writers,
stats0/all leaves/custom plan, full vectors/borderline/instability/no-retry правила сохранены.

Оба **2-09 PASS +2-10 FULL PASS** обязательны до2-01/2-07 вместе с1-10; ни один не ждёт
другого/2-01/1-10. Historical2-08 не обязан статьPASS. Новые receiving тикеты не исполнялись;
настоящая downstream интеграция остаётся3-07→3-08.

## Проверки и инструкции

Фактически выполнено из worktree, без файлов/check artifacts вне9docs:

| Команда | Наблюдаемый результат |
| --- | --- |
| `git status --short`; `git rev-parse HEAD` | исходно clean; HEAD/base `af7c5554d10f589344e2a6e5a83a1a256dd5fcfd`, ветка не менялась |
| `git diff --check` | exit0, без вывода |
| `git diff -- <owned docs>`; чтение нового report | actual before/after self-review; только9owned docs, original2-08 body/old handoff prefix не переписаны |
| `python3 -B -` (inline pathlib/subprocess/re/urllib source checker) | exit0; exact9docs, frozen original2-08 body, append-only handoff, ADR вне§5/directchecks unchanged, historical paths immutable; **363 local links/105 anchors PASS** |
| `python3 -B -` (тот же inline checker, integer-µs arithmetic/DAG) | W96/168:89<90/global25; original4h gap150min, old97h33>97h30; workload3300s/seed18,662,400; receiving DAG acyclic, MODEL/capacity independent, оба mandatory2-01/2-07 — PASS |

Fixtures/schema не менялись: тождественный fixture verifier не повторялся, не заявляется. Никаких Docker/PostgreSQL/app/install/network/load/build/fullCI/линтера/typechecker: source-only scope не требует их; MODEL/runtime physical capacity **NOT_TESTED**. Fresh QA и ревью actual-diff review остаётся pending у родителя; этот self-check его не заменяет.

Parent freeze запрещает commit до review; local commit отдельно разрешён владельцем, но здесь ещё не выполнен. Никаких push/merge/deploy/external writes/следующей задачи; иных waivers нет.

## Fresh review R1 — два точечных исправления

Родитель передал FINAL: ревьюер CHANGES_REQUESTED (1 major, 1 minor), QA подтвердил те же два пункта, дополнительных findings0. Major ADR-0001§5: stored `kid` ошибочно добавлялся в business lookup identity. Исправлено на исходную тройку `(environment_id, name,bk_tag)` для JOIN/dedup; kid только для генерации всех live tags/provenance/inventory. В2-10 передан synthetic inputX/kidB vs persistedX/kidA при другом tagY≠X: old ANY и candidate оба находятX. Minor direct-check wording теперь явно2-09PASS+2-10FULLPASS+ 1-10→2-07→2-01, без self-dependency gate. Ни один historical source не изменён. Это closure implementation, fresh targeted QA и ревью review pending; runtime NOT_TESTED.

Tiny-fix verification: `git diff --check` exit0; inline `python3 -B -` exit0,
170local links/47anchors в4tiny-fixdocs, original business triple/synthetic receiving/
gate wording, frozen2-08/handoff prefix/ADR bounds/historical sources и total9doc scope PASS.

## Финальный review freeze перед локальным commit

Родитель передал свежие FINAL: исходный whole-diff R1 дал ровно два actionable findings (F1major/1minor; QA подтвердил теже2, дополнительных0). После tiny closure свежие **QA targeted PASS0 и ревьюер targeted PASS0** проверили эти два исправления и adjacent source integrity; это targeted scope, не повторный whole-corpus audit. QA дополнительно подтвердил170local links/47anchors, frozen old2-08 card/handoff prefix/historical evidence, exact9doc scope и diffcheck; ревьюер подтвердил closure без новых findings. Родитель прочитал полный actual delta и tiny closure, сообщил0findings. Sole final append фактический; технический контракт/статусы не меняются. Пакет ждёт parent acceptance/merge, не marked done. Runtime/MODEL/physical capacity остаются NOT_TESTED; receiving tasks не исполнялись.

## Приёмка 0-38 координатором

Source `2507f9f7ec105f698e936354050139a17e711514` принят, merge `881182e`. Координатор прочитал actual ADR/receiving/report и два исправления, проверил committed diff/scope/trailer; новых findings нет. Исходный whole review и свежие targeted QA и ревью FINAL PASS0 приняты с указанными выше границами. Проверки документации повторно не запускались без новой причины.

При merge совпали только два append-блока handoff. Сохранены обе последовательности дословно, prefix старого handoff не изменён; семь остальных reviewed documents побайтово совпали с source, README сохранил принятые 1-03 done и 1-04 in progress. Mechanical union и staged diff check PASS. Код не менялся, повтор build/tests не требовался. Новый контракт принят только как conditional source contract: 2-09/2-10 ещё todo, 2-01/2-07 CLOSED, runtime/physical proof NOT_TESTED. Инструкции и исключения перечислены выше, новых waiver нет.
