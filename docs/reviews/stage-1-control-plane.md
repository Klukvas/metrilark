# 1-03: evidence control plane

Статус: implementation candidate; независимые QA и ревью остаются обязательными. Этот отчёт не открывает следующий тикет.

Проверены [карточка 1-03](../backlog/stage-1.md#1-03-миграции-control-plane),
[модель](../architecture/data-model.md#роли-control-plane), владельцы миграций,
ADR-0003/0007 и передача 0-36. Созданы ровно 29 таблиц, две sequence, два
представления, 11 ролей и 26 product functions, включая четыре trigger functions.

Нормализованная политика — `scripts/ci/cp_policy.json`: обычные колонки перечислены
явно, чувствительные имеют отдельный read allowlist. Генератор `cp_policy.py`
создаёт только миграцию 003; неизвестная колонка или расширение sensitive SELECT
останавливают генерацию. S/I/U — column grants; terminal_at исключён из I/U.
Роли будущих этапов остаются NOLOGIN без product grants; cp_owner — NOLOGIN.

`cp_ready_inventory.json` фиксирует полные source fingerprints готовых функций и
представлений, relation references и sensitive NULL writes текущего этапа.
Fail-closed заглушки не обращаются к отношениям или sequence. Они не считаются
реализацией будущих lifecycle/export/restore операций.

SQL access lint использует небольшой закрытый grammar, а не доказательство
безопасности произвольного SQL. Неизвестные конструкции, dynamic SQL, CTE и JOIN
отклоняются. Именованные parameterized auth predicates не разрешают hash
projection/RETURNING. Прямой sqlx query inventory фиксирует текущие SELECT 1 и
готовый G5 call; новые запросы требуют расширения inventory и corpus.

## Проверки

- `python3 -I scripts/ci/cp_schema.py --source-only`: PASS после финальных правок;
  **7 SQL positive / 19 negative**, два policy negative, пять migration negative;
  ready function/view source inventory и application query inventory PASS.
- `black --check scripts/ci/cp_*.py`: восемь файлов PASS;
  `mypy --ignore-missing-imports scripts/ci/cp_*.py`: no issues in 8 source files.
  `bash -n scripts/ci.sh scripts/ci/steps.sh`, `git diff --check`: PASS.
- Прямой `cp_schema.py --container metrilark-103-checks-a132`: PASS на PostgreSQL
  **18.6**, один CPU, 512 MiB; native CLI up/redrive, полный down/up/redrive.
  После изменения guards в 002 CLI пересобран: storage/CLI build **0.77 s**.
- Завершившийся локальный `scripts/ci.sh --only postgres-schema,compat`:
  **postgres-schema PASS 42 s, compat PASS 8 s, failed none**. Новый schema cluster
  проверил восстановление исходных PUBLIC TEMP/schema USAGE/CREATE и pgcrypto
  prestate после down. Native `_sqlx_migrations` SHA-384 совпали с тремя текущими
  `*.up.sql`; checksum проверяется при каждом up/redrive. Shared runner subset
  завершился до уточнения координатором resource boundary; повторов после
  уточнения не было. Полный CI и Linux/GitHub runner не запускались.

Live catalog audit сравнил table/column/routine ACL, overload inventory, owner,
PUBLIC/default EXECUTE, отсутствие memberships, sequence grants, CREATE/TEMP,
stats0 у text/bytea/jsonb/arrays и expression indexes. Стандартный PUBLIC CONNECT
и generic builtin/pgcrypto EXECUTE сохранены: это не product grants. Для четырёх
LOGIN проверено `session_user = current_user`; шесть будущих ролей и cp_owner
отвергнуты настоящим TCP login. Временная активация будущих ролей не выполнялась.

Live state/concurrency checks: каждый callable product routine × четыре реальных
LOGIN; fail-closed ошибки без изменения точного row-content digest; G5 future /
expired / repeat, атомарная видимость и request-before-outbox locks; временно
ошибочный G5 EXECUTE отдельно проверил session_user guard и был отозван. G6
проверил terminal INSERT, переход, повтор, возврат адреса, reopening/другой terminal,
неизменность первого timestamp, caller clock/write denials. Owner transfer,
пустая организация и последний owner проверены; два REPEATABLE READ sessions
вынуждают parent row write и serialization failure. Private allocator проверен
через удалённую после теста fixture wrapper: общий transaction lock, порядок
commit, допустимый gap после rollback. Проверены hold-aware views, property-key
tombstone, uniqueness, SQL-generated 32-byte salt и отсутствие sensitive pg_stats.

Отдельное решение родителя сохранено: `deletion_registry` / `registry_hold` могут
содержать UUID сущностей, отсутствующих после PITR; native positive inserts таких
ID и negative malformed kind/shape PASS. Готовность restore helpers не заявляется.

## N−1

`compat_evidence.json` фиксирует tested source
`d9122db9cc4dd5ceb6041d207beebf6d08238c97`, baseline
`b80dc7cc13155d690be14b4d59202d2b60a3f115` и factual report commit
`529944f1807eb854d18010056d64f6ef63336e0c`. Проверены ancestry, report acceptance
19 PASS / 4 предусмотренных SKIP / 0 FAIL и точный замороженный список 160
изменённых путей: 156 nested spike files и четыре prose files. Explicit workspace
members и отсутствие CI references исключают spike из runtime build inputs.
Исторические source/baseline reports не объявляются финальной приёмкой.

`cp_compat.py --container metrilark-103-checks-a132`: реальный `git archive`
baseline, single-job build трёх N−1 binaries **23.67 s**, затем api/ingest/worker
startup и настоящий control_db readiness на N schema PASS. Baseline не содержит
business SQL; эта проверка ограничена startup/readiness. Неверный
`CI_COMPAT_REF=HEAD` отвергнут с exit 1; fallback на HEAD/main отсутствует.

Собственные PG containers, archive directories, child processes и CI lock после
проверок отсутствуют; `target/ci` пуст. Чужие сервисы не затрагивались.

Работа выполнена исполнителем в назначенном ownership. Коммитов, push и внешних изменений не было.

## SQLx macro-origin correction

Координатор запустил обязательный `log_canary.py --tracing` на candidate: все
**30/30** существующих тестов PASS, actual production audit RED ровно на двух
новых вызовах — `sqlx::migrate!` (`storage/src/migrations.rs:19`) и `sqlx::query!`
(`storage/src/registration.rs:49`). Исходный Unknown policy не ослаблен:
`origin.rs` добавляет только эти два exact Recurse origins и namespace `sqlx`.
Аргументы по-прежнему проверяются рекурсивно; существующий Cargo validator
проверяет canonical crates.io package/lib identity для нового namespace.

По явному расширению ownership изменены только `origin.rs` и два existing test
files. Существующие required test functions расширены positive CLI control с
canonical SQLx и lexical aliases, тремя normal/optional/target Cargo hijacks,
двумя fake custom library bindings, shadowed query/migrate, nested tracing в
аргументах обоих macros и alias, а также unknown `sqlx::query_as!` negative.
Список 30 required names и `log_canary.py` не изменены.

`CARGO_BUILD_JOBS=1 python3 -u -I scripts/ci/log_canary.py --tracing` после fix:
**exit 0, selected=30 / required=30**, три Cargo tests PASS (3.56 s), восемь
fixtures PASS, 19 real CLI tests PASS (4.66 s); actual production audit
**43 sources / 17 roots / 19 macros / 18 messages / 18 catalog** PASS.
`cargo clippy --locked -p metrilark-tracing-lint --all-targets -- -D warnings`
с одним build job — exit 0, **2.02 s**. `rustfmt --check --edition 2024 --config
skip_children=true` трёх owned Rust files и `git diff --check` — PASS.

SQL, CLI и ACL после завершившегося bounded subset не менялись. Последнее
решение родителя отменило его повтор ради этого catalog fix; новый shared runner
не запускался. Полный CI ждёт fresh clean review и отдельного resource GO.
Тестовые owned fixture directories удалены; PG/ClickHouse/app starts в этом fix
не выполнялись. Candidate снова frozen, staging/commit не выполнялись.

## R1: восемь findings

Свежие QA и ревью reviews нашли восемь уникальных проблем candidate `7b8b86f`. Это новый correction pass, предыдущий PASS не используется как доказательство отсутствия этих дефектов.

| Finding | Исправление и проверка |
| --- | --- |
| SQL ORDER BY обходил классификацию доступа | ORDER BY отклоняется до отдельного расширения grammar; export-key и auth-hash controls PASS |
| Whole-row projection/RETURNING и непрочитанный suffix | Projection/RETURNING полностью потребляют только явные колонки, `*` либо numeric constant; whole row, alias, nested row expression и trailing expression отклоняются |
| `notification_outbox.kind` — открытый text | Удалён из обоих stats exemption lists, stats target 0; native canary + ANALYZE не создаёт pg_stats row |
| Неявный PUBLIC default EXECUTE | Fallback `acldefault` для отсутствующей global row и additive public-schema defaults; ALTER DEFAULT PRIVILEGES negative controls и actual CREATE probe PASS, без прямых записей в каталоги |
| `sensitive_access` не проверялся | Бounded ready-body classifier сопоставляет действительные read/write kinds с inventory, отдельно от fingerprint/relation checks; dropped/mislabelled entry и NULL→SET-RHS read mutations отклоняются |
| INSERT organization → UPDATE id допускал ownerless COMMIT | Constraint trigger проверяет также UPDATE OF id; actual cp_api transaction отклонена после fix |
| NULL property_keys проходил CHECK через UNKNOWN | Явный IS NOT NULL; native NULL property_keys insert отклонён |
| CREATE под migration login наследовал чужие default ACL | CREATE product objects выполняется под свежим cp_owner с временным public CREATE, затем RESET/REVOKE; named/PUBLIC global/schema table/sequence/function grants не попадают на product objects; foreign ACL/defaults сохраняются |

Сначала `python3 -I scripts/ci/cp_review_regressions.py` на старом checker дал
**exit 1**: приняты export ORDER BY, whole-row projection/RETURNING, qualified row,
trailing suffix и dropped/mislabelled inventory. После fix — **9 SQL regression
controls + два inventory mutations + SET-RHS sensitive-read mutation PASS**;
исходные **7 positive / 19 negative** cases остались PASS. Это небольшой закрытый
grammar и classifier текущих ready bodies; доказательство произвольного SQL или
PL/pgSQL не заявляется.

После нового явного resource GO выполнен native RED **до production SQL fixes**:
`python3 -u -I scripts/ci/cp_review_native.py --expect-red` — exit 0 в режиме
ожидаемых дефектов. Старый source принял ownerless id mutation и NULL keys,
ANALYZE создал row открытого kind; custom migration login перенёс named/PUBLIC
global/schema default ACL на authenticator.secret, registry sequence и
export_open. Настоящий TCP login r1_reader выполнил SELECT secret LIMIT 0.
DDL developer получил RED_DONE до правок 001/002/manifest. Две предварительные
ошибки самого fixture (unix-only startup readiness и UNION char/text) исправлены
до завершившегося RED; их containers удалены finally. Readiness теперь ждёт TCP,
которым выполняются все psql sessions.

После DDL fixes `python3 -u -I scripts/ci/cp_review_native.py` — **exit 0**, все
шесть native exposure flags false, global implicit/schema explicit default
EXECUTE negative controls PASS; foreign ACL/default snapshots совпали до/после
up/down. Новый fixture создаёт global и public-schema defaults на r/S/f для
named outsider и PUBLIC, а также три foreign control objects. Их ACL и defaults
не меняются миграциями.

Финальный прямой `CARGO_BUILD_JOBS=1 python3 -u -I scripts/ci/cp_schema.py`:
**exit 0**, CLI пересобран со свежими 001/002 (**2.38 s**), native up/redrive и
три SHA-384 checksums совпали с текущим SQL. Полный catalog/ACL/login/stats audit,
G5/G6, owner/allocator concurrency, views/registry, down/up/redrive PASS. Затем
второй owned cluster **последовательно**, после закрытия первого, повторил R1
custom migration-role/default-ACL fixture и down PASS. Этот fixture включён в
тот же postgres-schema gate; нового CI step нет. Использован один PostgreSQL
18.6 cluster одновременно, один CPU, 512 MiB; shared/full CI не запускался.

`black --check scripts/ci/cp_*.py`, `mypy --ignore-missing-imports
scripts/ci/cp_*.py` — **11 files PASS**; shell syntax, deterministic 003 и
`git diff --check` PASS. Production SQL bodies и signatures не изменяли
fingerprints ready-function bodies; их actual sensitive-kind checks PASS также
на живом pg_proc source. Staging/commit остаются у назначенного владельца index.

## R2: три CI-only findings

Новые reviews candidate `ef464a3` подтвердили закрытие восьми R1 findings и
выделили три самостоятельных проблемы CI. Production SQL, schema, CLI/storage,
`.sqlx` и tracing-lint в этом correction pass не менялись.

1. Auth paths теперь связывают точные name, cp_api, table и operation:
   `auth_session_lookup` — SELECT auth_session; `one_time_token_lookup` — SELECT
   one_time_token; `one_time_token_consume` — UPDATE one_time_token. Predicate
   содержит ровно одно affirmative `hash = $parameter` и только явные AND terms:
   session revoke/expiry и token consumed/expiry checks. NOT, complement, IS FALSE,
   OR, CASE, несовпадающие DELETE/UPDATE/SELECT и произвольные suffix expressions
   отклоняются; algebraic SQL normalization не добавлялась.
2. SQLx source inventory имеет закрытую canonical boundary вместо Rust resolver.
   Сохраняются два текущих type imports; query constructor imports, globs,
   namespace/extern aliases, неизвестные SQLx execution forms и непотреблённые
   qualified constructor references отклоняются с SQLx-specific diagnostic.
   Два literal query calls и один migration call должны совпасть с inventory;
   literal argument не может скрывать `.trim()` или другую execution expression.
   Rust strings/comments маскируются с сохранением source offsets.
3. Standalone `cp_compat.py` применяет каждый up file внутри собственного
   BEGIN/COMMIT, как SQLx и native fixture. SET LOCAL ROLE больше не теряется из-за
   psql autocommit. Исправление production helper — одна строка, без смены
   мигратора или новых зависимостей.

До исправлений `python3 -I scripts/ci/cp_review_regressions.py` дал **exit 1**:
старый validator принял пять неверных auth operations, NOT/IS FALSE complements,
а scanner пропустил harmless imported `sqlx::query as q` с `SELECT 2`. После
исправлений исходные 7/19 и R1 controls PASS; R2 — **3 affirmative auth positives /
12 operation/predicate negatives / 8 harmless SQLx boundary mutations PASS**.
Мутации production source выполняются только в памяти при чтении файла.

После отдельного parent resource GO выполнен настоящий normal standalone entry
`cp_compat.main()` с argv без `--container`. Harness меняет только подготовку
owned PostgreSQL fixture: для реального postgres migration login добавляет
named/PUBLIC global/schema defaults; SQL/application/runtime responses не
подменяются. `python3 -u -I scripts/ci/cp_review_native.py --compat-red` на старом
helper — **exit 0 в expected-RED mode**, N−1 build **4.89 s**: outsider получил
authenticator.secret SELECT (настоящий TCP query), sequence USAGE и routine
EXECUTE. RED был получен до transaction patch. Успешность startup в RED не
заявляется: native ACL probe остановил run на установленном дефекте.

Та же команда с `--compat-green` после patch — **exit 0**, N−1 build **3.93 s**,
все три outsider privilege flags false, temporary cp_owner CREATE отсутствует;
api, ingest и worker прошли настоящие startup/control_db readiness probes.
Исполнен тот же normal entry с собственным новым cluster, без предварительно
мигрированной базы. Оба runs удалили archive и owned PG через finally.

`git diff --exit-code ef464a3 -- migrations/postgres .sqlx crates/cli
crates/storage` — exit 0. Все три up-file SHA-384 сохранились после R1 native
checksum acceptance; нового embedded CLI/schema изменения нет. Полная PG suite
не повторялась. Финальные source controls, `black --check` и mypy для 11 Python
files, shell syntax и `git diff --check` — PASS. Shared/full CI не запускался;
own PG/processes отсутствуют, `target/ci` пуст. Source снова frozen, staging и
commit не выполнялись; fresh targeted review/full CI остаются за координатором.

## R3: Rust character literal в source masker

QA review — PASS 0; ревьюер выявил один scanner defect: обычный Rust char literal с double quote принимался за начало string и скрывал следующий SQLx query. Сначала новые pure controls на старом checker дали **exit 1**: скрылись все четыре harmless third queries после char, byte-char и их escaped variants. Замороженный scanner из `b9aa2df` также воспроизвёл RED с теми же четырьмя controls, где `query("SELECT 2").execute(pool)` задаёт настоящий PgPool type.

В `cp_source_checks.py` complete char/byte-char literals потребляются перед
double-quoted strings; closing apostrophe обязателен. Lifetimes и labels не
считаются char literals. Нового resolver, nested-language audit или framework нет.
Existing regressions содержат **четыре third-query negatives** и positive с
lifetimes, label, quote/backslash/single-quote/hex-byte literals без третьего SQL.
Positive оставляет исходные два query calls неизменными.

`python3 -I scripts/ci/cp_schema.py --source-only` — **exit 0**, исходные 7/19,
R1, R2 и R3 controls PASS. Targeted `black --check` и mypy двух Python files —
PASS; `git diff --check` PASS. Изменены только scanner, existing regressions и
этот evidence. SQL/native/PG/app/build/shared/full CI не запускались и не
изменялись; native compatibility повторно не выполнялась. Source frozen;
staging/commit остаются у центрального владельца index.

## Приёмка 1-03 координатором

Принят source `5722da7276e254d77494b769fc6e1e88a7fdc86c`, fresh QA и ревьюер security — FINAL PASS, 0 findings. Все подтверждённые R1–R3 исправления закрыты. После review принятому fork добавлен только main-sync `14b69187de8b53a0d79ce53b639b50bad0219968`: implementation 1-03 не изменился, frontend совпал с принятым 1-08. Merge в main — `42bcdff`.

Единственный явно разрешённый combined `scripts/ci.sh` на `14b69187`, tree `3b901c710720bcac71369cb24a9c5f02669a1e8e`, завершён **exit 0; 21 PASS / 3 planned SKIP / 0 FAIL**, 2026-11-13 01:11:11–01:23:50 UTC (759 с). Rust 182/182, frontend 185 unit + 33 E2E, integration 2/2; postgres-schema 50 с, compat 11 с (три настоящих N−1 startup/control_db readiness), ADR0008 133 с. get-safety/response-schemas/schemathesis ждут public routes 1-04/2-02. Собственные Docker удалены, семь чужих контейнеров сохранены.

Координатор прочитал actual diff/evidence и завершённые manifest/log, проверил scope, clean tree, пять trailers и diff check. Повторный тождественный full CI не запускался. Ранее раскрытый преждевременный subset-run не объявляется задним числом разрешённым; текущий full run имел явный resource GO.

Границы: 20 будущих бизнес-функций закрыты до своих владельцев; compat доказывает текущие startup/readiness, без будущих business routes. Deployment/remote writes не выполнялись. Новая задача в fork 1-03 не начиналась.
