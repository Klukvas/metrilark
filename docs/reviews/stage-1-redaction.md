# 1-13: evidence реализации redaction

Статус: **принят**, влит через `--no-ff` (`b80dc7c`). Разделы проходов ниже сохраняют историю candidate до финальной приёмки.

## Приёмка 1-13 координатором

Проверенный source — `d9122db9cc4dd5ceb6041d207beebf6d08238c97`. Свежие независимые QA и security-ревьюер проверили весь diff от `3473e8c`: **PASS, 0 findings**. Координатор проверил actual diff/разрешённые 46 файлов, исправление композиции redaction, trailers всех четырёх коммитов и чистое рабочее дерево; замечания не waived.

Финальный `scripts/ci.sh` на этом source: **exit 0, 19 PASS / 4 предусмотренных SKIP / 0 FAIL**, 2026-11-12 23:00:32–23:05:19 UTC, **287.24 с**. Rust — **178/178**, live DB — **2/2**, AST/Cargo guard — **30**, logging guard — **89**, реальный canary stdout — **204 events**, stderr — **0**. Frontend — **165 unit + 13 E2E**, build/typecheck/lint/API generation PASS; release-контроли трёх бинарников и восемь test-hook tests PASS. Координатор независимо прочитал фактический CI log и итоговый manifest, повторный идентичный прогон не выполнялся.

SKIP: get-safety/response-schemas/schemathesis ждут публичных маршрутов 1-04/2-02, compat — миграций 1-03. Существующие OpenAPI 30 warnings и dependency audit 1 moderate не объявлены исправленными. Canary данных ClickHouse остаётся 3-01, Object Lock — 6-01. Cleanup подтверждён в 23:06:13 UTC: собственных CI containers/volumes/networks/processes/listeners — **0**, чужие ресурсы не затронуты.

Публикации, push и deploy не выполнялись; следующий тикет не запускался.

## Реализованные границы

- `SafeLayer` читает native metadata до полей. Чужие разрешённые WARN/ERROR оставляют только `level` и `target`, остальные чужие события отбрасываются. Чужие поля, `error`, `reason` и panic payload не форматируются через Debug/Display.
- Подлинный LogTracer определяется его callsite. Target классифицируется по корню; backend/diagnostic token patterns применяются к обоим origins. Dynamic LogTracer target дополнительно проходит полный secondary scan; чувствительное событие отбрасывается. Native Rust module paths не подвергаются IP-эвристике. Поле `log.target` не подменяет native metadata.
- JSON и Pretty форматируют один очищенный event. Формы привязаны к полям; route и method всегда дают свои точные fallback. Метаданные и containers не подменяются полями события. Проверяются span creation, record и explicit parent.
- Route registry — независимая immutable пара reader/publisher; повтор той же snapshot допустим, расширение после публикации — нет. RegisteredRouter использует одну static literal при регистрации Axum route и каталога. Opaque `Spec.public` не подтверждает маршрут: текущие пустые public routers остаются `[unmatched]`.
- SafeLogError строит код и закрытые schema segments; DynamicKey не принимает значение ключа. В bootstrap чужой ConfigError/TelemetryError Display не печатается: остаются статические коды и известные schema keys.
- Panic hook не читает payload и не вызывает старый hook. До subscriber stderr содержит только статическое сообщение и безопасный basename:line, если его redaction не меняет.
- ClickHouse URL хранится в SecretString; validator и storage client получают исходный URL через ExposeSecret. Query и endpoint сохранены точно.
- Два новых CI шага не поднимают services/venv. Имена обязательных тестов проверяются перед запуском, поэтому пустой/переименованный filter не даёт успешную пустую проверку.

## RED до production fixes

Все значения ниже — синтетические canaries.

| Команда (все cargo с `--locked`, `CARGO_BUILD_JOBS=1`) | Наблюдение |
| --- | --- |
| `cargo test -p metrilark-core log_field_shapes -- --nocapture --test-threads=1` | 4 failed, exit 101; test 0.04 s, total 17.37 s. Stdout сохранил `/reports/canary-route`, `CanaryBrowser/5.0`, ошибку с canary-property-value, поля hyper WARN, credentials в DSN с host-IP и request_id `0b9f-11`. |
| `cargo test -p metrilark-core --test config settings_debug_hides_clickhouse_url_query_and_all_database_passwords -- --nocapture --test-threads=1` | 1 failed, exit 101; total 0.90 s. Настоящий Settings Debug показал `?password=canary_ch_url_query_value`; три password SecretString уже были скрыты. |
| `cargo test -p metrilark-core --lib ipv6_before_sentence_punctuation -- --nocapture --test-threads=1` | 1 failed: `peer 2001:db8::1.` остался неизменным. |

Первое fresh QA и ревью review вернуло семь находок; дополнительная проверка bootstrap подтвердила восьмую. Перед их исправлением получены новые RED:

- `cargo test -p metrilark-core --lib review_`: четыре failures — dynamic LogTracer target `hyper::mlk_prod_sk_canary_dynamic_target`, IPv6 перед `:`, exact route/method fallbacks и ошибочный отказ presence filter.
- `cargo test -p metrilark-core --lib review_panic_location`: basename `203.0.113.9.rs` ошибочно возвращался без очистки.
- `cargo test -p metrilark-tracing-lint --test fixtures review_nested`: внутренний event не найден, report имел `findings=[]`, `macros=1`.
- `cargo test -p metrilark-tracing-lint --test production`: два failures — настоящий CLI пропускал secondary binary и static include input; положительный контроль прошёл.
- Дополнительный native-target RED: `cargo test -p metrilark-core --lib review_native_targets` — 1 failed, exit 101; stdout содержал backend/diagnostic canaries в native foreign/own target. Положительные `hyper::face::add`, `hyper::client::connect` и public-key target сохранены. Вторичный writer отдельно скрывает token patterns в target и span name, даже если они прошли бы formatter shape.
- `cargo test -p metrilark-server --lib review_bootstrap`: настоящий child stderr содержал ``unknown field `canary_opaque_property` ... for key `control_db` ``.

## Полный CI до этих review fixes

`CARGO_BUILD_JOBS=1 CARGO_TARGET_DIR="$PWD/target" scripts/ci.sh` на первой замороженной реализации: exit 0; **19 passed, 4 skipped, 0 failed**, real 345.24 s, user 134.31 s, sys 32.14 s.

Лог: `target/1-13-full-ci-20261112T185953Z.log` (ignored artifact worktree).

- Rust: 119/119 unit/process, 2/2 live database integration.
- Release: положительный marker в трёх feature binaries; marker отсутствует в трёх default release binaries.
- Frontend: 165 unit tests и 13 e2e; production/mock builds, lint, types и API types прошли.
- Caddy и ADR-0008 прошли. CI resources после завершения удалены; `docker ps -a --filter label=com.docker.compose.project=metrilark-ci` пуст. Чужие containers не менялись.
- Skips: get-safety, response-schemas, schemathesis — public routes ещё нет; compat — migrations ещё нет.
- Существующие сообщения: OpenAPI 30 warnings; pnpm audit 1 moderate; ClickHouse data canary сообщает известные неочищенные значения до config тикета 3-01; Garage Object Lock проверяется в 6-01. Это не доказательство их устранения этим тикетом.

Этот результат относится к предыдущему frozen patch. Полный CI после review fixes не заявляется.

## Scoped GREEN после review fixes

- Logging guard runner: **47 core + 1 config + 2 bootstrap + 2 Axum/bind**, все PASS. Время тестов: 0.20/0.00/0.01/0.03 s.
- Собственный canary stdout: 7 events, 161 field assertions; каждый из 23 ключей сверяется с таблицей privacy.md.
- Чужие targets: 196 metadata-only events в каждом JSON/Pretty режиме; 308 lower-level/unknown events в каждом режиме отброшены.
- Настоящий child stdout: **204 events** = 196 foreign + 7 own negative + 1 positive; **stderr 0 bytes**. Panic child: preinit/JSON/Pretty по 5 location-only событий, оба fd проверены на opaque payload.
- Syn: 7 fixture tests и 6 real-Cargo-CLI inventory tests PASS. Audit: **35 source contexts, 16 Cargo roots, 19 event macros, 18 messages, 18 catalog entries**.
- Scoped `cargo clippy -p metrilark-core -p metrilark-server -p metrilark-tracing-lint --all-targets --all-features --locked -- -D warnings`: PASS, final 1.40 s.

## Явные ограничения

Source checker проверяет actual Cargo lib/bin roots, modules и literal include! inputs, включая feature-gated production код. Он не является доказательством безопасности произвольного macro expansion: unsupported wrappers, dynamic/aliased/nested-macro includes, direct/conditional `#[path]` modules, production glob imports и `extern crate`/macro_use imports требуют явной поддержки или отклоняются. Test-only items/modules исключаются узко, `test-hooks` не исключается.

Каждый macro invocation проходит закрытый classifier: tracing events разбираются по grammar; конечный exact catalog builtin/foreign/Tokio macros рекурсивно инспектируется; неизвестный origin получает `unsupported-macro-origin`. Для нового поддержанного macro нужны явная canonical identity в `origin.rs` и положительный real-CLI control. Это сопровождаемый список, а не доказательство безопасности произвольного expansion. Leading `::` сохраняется; shadowing проверяется в lexical scope, conditional/циклические bindings и first-party macro definitions отклоняются. Type-only imports допустимы до macro use. Literal include наследует bindings получателя; декларации, способные затенить разрешённый origin/alias, отклоняются, если их bindings нельзя перенести обратно в scope.

Field-value directives RUST_LOG отклоняются: EnvFilter мог бы вызвать Debug до SafeLayer. Metadata/presence directives сохранены и проверены counter control.

Контракты, ADR, backlog и process не редактировались. Коммитов, push и внешних изменений не было.

## Fresh review round 2: пять групп

Перед исправлением `cargo test -p metrilark-core --locked --lib round2_ -- --nocapture --test-threads=1` дал **3 failed**, exit 101, 0.05 s: Debug counter **60** вместо 0 с `canary_opaque` в code/service/span fields; duration_ms от u128 был `[redacted]`, а code — строкой `"0"`; single-quoted csrfToken остался открытым. После фикса eligible Debug остался только у event message, span message Debug тоже отклоняется без форматирования; i128/u128 идут отдельными typed hooks с проверкой representability. Bind преобразует конкретный SocketAddr в str до записи; реальный listener control прошёл.

`cargo test -p metrilark-tracing-lint --locked --test production round2_ -- --nocapture --test-threads=1` дал **3 failed**, exit 101, 0.51 s. Все шесть import vectors, четыре nested-include contexts и два conditional path variants ошибочно возвращали successful nonempty audit. Теперь glob/extern imports и unsupported include/path forms получают явные policy diagnostics с source location, без попытки считать syntax error успешным отрицательным контролем. `cfg_attr` без path и узкие cfg(test) imports имеют положительные controls. Alias include и span-message Debug дополнительно получили собственный RED до фикса.

Последние проверки после fixes:

- `python3 -I scripts/ci/log_canary.py`: **47 + 1 + 2 + 2 PASS**, selections проверены как 47/16, 1/1, 2/2, 2/2 (selected/required). Реальный stdout canary по-прежнему 204 events, stderr 0 bytes.
- `python3 -I scripts/ci/log_canary.py --tracing`: **13 selected / 13 required**, 7 fixture tests + 6 real CLI inventory tests PASS; audit **35 sources / 16 roots / 19 macros / 18 messages / 18 catalog**.
- Scoped clippy трёх затронутых packages с all-targets/all-features и `--locked -- -D warnings`: **PASS, 1.40 s**.
- Formatter применён только к затронутым Rust files. Повторный полный CI после этих fixes не запускался; нужен новый resource window и fresh review.

## Fresh review round 3 и закрытый classifier

Actual RED до fixes:

- AST fixtures ошибочно пропускали `r#message`, `r#error`, `r#reason` и raw macro/import identifiers: findings были пусты, raw macro не учитывался. Теперь Rust identifiers нормализуются через `unraw()` во всех сегментах; quoted keys остаются буквальными. Runtime control подтверждает действительную семантику tracing: message Debug вызывается один раз, error/reason — ноль. Явный raw formatted message запрещается source gate; Visitor не заявляет невозможного различения его от implicit format arguments.
- Real CLI ошибочно принимал named `self::t` aliases/direct calls и block-local external modules при отдельном успешном catalog event. Теперь они разбираются либо получают policy diagnostic с file/line; block-local declarations проверяются и внутри поддержанного macro expression.
- `round3_registered_routes_must_also_pass_secondary_redaction` показал backend/diagnostic token templates в event и span JSON/Pretty. Reader теперь требует одновременно регистрацию и неизменность после secondary scan. Public project key и `/p/{id}` проходят, включая настоящий Axum listener.
- `round3_ipv6_ranges_and_label_suffixes_hide_every_address_in_all_text_sinks` показал `2001:db8::1..2001:[redacted]` и открытый адрес перед `:timeout`. Scanner теперь проверяет bounded substrings через std IpAddr и продолжает поиск всех адресов; длина одного parse input ограничена 45 bytes. Rust module, DSN и прежние punctuation controls сохранены.
- Дополнительный header RED сохранил `'x__csrf--token': 'opaque_sep'`. Canonical header names теперь допускают любое число `-`/`_` между буквами, case-insensitive; direct redaction и ModeText проверяют оба separator vectors и обычный безопасный текст.

После согласования Arch / QA / Dev (3–0) добавлен общий закрытый classifier вместо следующих частных alias patches. Первый real-CLI прогон новых origin controls получил RED: семь unknown/reexport/shadow/conditional contexts возвращали успешный audit. Финальный набор проверяет также include shadowing, вложенные calls, trusted-spelling impostors, scoped metrics, absolute paths и обычные type imports. Исторически зависавший `use log::log; log!()` до исправления не запускался без ограничения; положительный subprocess control после fix имеет deadline 3 s и убивает только своего child при регрессии. Alias resolution ограничен глубиной и повторными binding identities.

Последний focused checkpoint (после всех перечисленных fixes):

- `python3 -I scripts/ci/log_canary.py`: **51 core + 1 config + 2 bootstrap + 3 Axum/bind PASS**; selected/required **51/20, 1/1, 2/2, 3/3**. Реальный fd1 canary: **204 events**, fd2: **0 bytes**; own field matrix **161 assertions**, foreign **196 JSON + 196 Pretty**, lower/unknown **308 + 308**; panic — по **5** payload-free cases на preinit/JSON/Pretty.
- `python3 -I scripts/ci/log_canary.py --tracing`: **20 selected / 20 required PASS**, **8 fixture + 12 real CLI tests**; production audit **37 source contexts / 16 Cargo roots / 19 event macros / 18 messages / 18 catalog entries**.
- `CARGO_BUILD_JOBS=1 CARGO_TARGET_DIR="$PWD/target" cargo clippy -p metrilark-core -p metrilark-server -p metrilark-tracing-lint --all-targets --all-features --locked -- -D warnings`: **exit 0**, cached finish 0.04 s, `/usr/bin/time -p` real **0.10 s**, user 0.05 s, sys 0.03 s.

Все cargo commands используют Rust PATH `/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH`, `--locked`, один build job и собственный worktree target. Полный CI/release после этих review fixes не запускался. Нужны fresh independent review и новое resource window; старые 19/4 не выдаются за результат текущего diff.

## Fresh review round 4: четыре группы

QA вернул PASS, ревьюер — четыре actionable major findings; ни одна не waived. Parent явно расширил ownership только на pre-runtime panic protection в трёх существующих `src/main.rs`, трёх существующих process suites и минимальном testkit helper.

**Actual binary RED.** Последовательно выполнены `cargo test -p metrilark-{api,ingest,worker} --locked --test process round4_runtime_ -- --nocapture --test-threads=1`. Все три дали **1 failed, exit 101**; общий `/usr/bin/time -p` real **8.74 s**. Настоящие binaries, без DB и с очищенным environment: stdout пуст, stderr каждого содержал default panic Tokio 1.54.1:

```text
"TOKIO_WORKER_THREADS" must be usize, error: invalid digit found in string, value: canary_opaque_tokio_worker_threads
```

`#[tokio::main]` строил runtime до установки hook в async body. Теперь три sync entrypoints вызывают общий `service::run`: payload-free hook ставится до Builder/env parsing, далее используется тот же multi-thread runtime с `enable_all` и прежний async service flow. Runtime BuildErr печатает только статический diagnostic, без Display.

**Actual CLI RED.** `cargo test -p metrilark-tracing-lint --locked --test production round4_ -- --nocapture --test-threads=1`: **3 failed, exit 101**, test **0.44 s**, total **4.97 s**. Inherited alias chains меняли origin на call scope; owner module shadow и include alias capture терялись; `helper::test`, shadowed `tokio::test` и bare re-export `test` ошибочно исключали production bodies. CLI возвращал exit 0 с nonempty audit вместо policy diagnostic.

Исправления:

- При входе в child scope inherited aliases canonicalize против полного parent scope и замораживаются как origin/result до сбора local bindings. Forward imports, nested capture, ambiguity и bounded termination controls сохранены. Отдельный RED положительного `use log::log; log::warn!()` поймал различие macro/namespace; после исправления qualified facade и imported macro проходят вместе.
- Literal includes поддержаны в плоском file scope без production module declarations. Owner module/block contexts явно получают `unsupported-include`, вместо неполного восстановления только imports. Reverse include→owner shadow guard сохранён. Это намеренная fail-closed граница; перенос полного lexical snapshot для остальных includes не заявляется.
- Inventory и checker используют один predicate: только явный built-in `#[cfg(test)]` исключает item/module. Любые `...::test` и bare `#[test]` сами по себе не освобождают body от аудита. Существующие test modules уже имеют cfg(test); test-hooks и прочие feature-gated production bodies проверяются.

Focused GREEN после fixes:

- `python3 -I scripts/ci/log_canary.py`: **77 PASS** = прежние **51 core + 1 config + 2 bootstrap + 3 Axum/bind**, плюс полные default process suites **8 API + 3 ingest + 3 worker** и **2 test-hooks diagnostics на каждый binary**. Required-name guards сверяют все новые process tests, normal startup/SIGTERM, marker/refusal и API config/RUST_LOG/password diagnostics.
- Все три runtime-panic child: **stdout 0 bytes, stderr 1 location-only event, opaque payload отсутствует**. Реальный logging fd canary по-прежнему **204 events / stderr 0 bytes**, own matrix 161 checks, foreign/lower-level и panic controls сохранены.
- `python3 -I scripts/ci/log_canary.py --tracing`: **23 selected / 23 required**, **8 fixtures + 15 real CLI tests PASS**. Production audit: **37 sources / 16 roots / 19 event macros / 18 messages / 18 catalog**. Negative controls проверяют policy rule и source location, отдельный safe event сохраняет nonempty audit.
- Последний post-format прогон обоих guards: **exit 0**, общий real **17.63 s**; ignored log `target/1-13-round4-focused.log`.
- Scoped clippy: `cargo clippy -p metrilark-core -p metrilark-server -p metrilark-tracing-lint -p metrilark-api -p metrilark-ingest -p metrilark-worker -p metrilark-testkit --all-targets --all-features --locked -- -D warnings`: **exit 0**, finish **2.61 s**, real **2.67 s**. `rustfmt --check --config skip_children=true` для **31 owned Rust files** и `git diff --check`: PASS.

Полный CI, workspace/release после этого раунда не запускались. Default process startup проверен на обычной focused test build; историческая release marker проверка не заявляется повторённой. Нужны fresh independent review и отдельный parent CI window. Коммитов и внешних записей нет.

## Fresh review round 5: namespaces и source directories

QA: PASS, ревьюер: две major compile-guard findings; runtime leak через текущие production calls этим review не установлен. Обе исправлены в прежнем ownership, без waiver.

Actual RED: `cargo test -p metrilark-tracing-lint --locked --test production round5_ -- --nocapture --test-threads=1`: **3 failed / 1 positive passed**, exit **101**, test **0.45 s**, total **1.16 s**. Все три namespace-collision vectors возвращали exit 0/nonempty audit. Nested `feature/main.rs` и `feature/lib.rs` открывали безопасный `feature/child.rs`, пропуская настоящий dynamic event в `feature/{main,lib}/child.rs`; оба файла в каждом fixture существовали. Include fragment с `mod child` тоже ошибочно считался Cargo root. Controls настоящего mod.rs и Cargo custom root уже проходили до fixes.

Первый narrow qualified-shadow guard закрыл прямые vectors, но новый transitive control `original → log` в более глубоком block получил собственный **1 failed / exit 101**: canonicalization bare macro origin стирала ambiguity type/module namespace. Финальный fix хранит и замораживает **отдельно macro origin и namespace origin/result** против declaration scope; заменённый inherited capture получает qualified ambiguity до известных shortcuts, включая aliases последующих scopes. Неоднозначные namespace shadows отклоняются явно; полноценный Rust namespace resolver не заявляется. Положительные imported `log!` + qualified `log::warn!`, ordinary type imports, captured aliases, leading `::`, scope/conditional и termination controls сохранены.

Inventory теперь различает `SourceKind::{CargoRoot, Module, Include}`. Parent directory используется только для настоящего Cargo root либо `mod.rs`; остальные module files используют `parent/stem`. Production module declarations внутри include fragment явно дают `unsupported-include` с fragment location до обхода children; include не получает фиктивный Cargo-root статус. Conservative owner/block include restrictions предыдущего раунда сохранены.

Focused CLI после fix: **19/19 real CLI PASS**, test **1.58 s**, total **2.87 s**. Required-test guard расширен на четыре новых named tests. Scoped clippy семи packages той же командой с all-targets/all-features/locked и `-D warnings`: **exit 0**, finish **0.50 s**, real **0.56 s**. Formatter ограничен теми же **31 owned Rust files**.

Финальные post-format guards: `python3 -I scripts/ci/log_canary.py` — **77 PASS**; `python3 -I scripts/ci/log_canary.py --tracing` — **27 selected / 27 required**, **8 fixtures + 19 CLI PASS**, production **37 sources / 16 roots / 19 macros / 18 messages / 18 catalog**. Обе команды exit **0**, общий real **15.43 s**, ignored log `target/1-13-round5-focused.log`. Runtime logging/binary canaries предыдущих раундов остаются GREEN. Полный CI/release после fixes по-прежнему не запускался.

## Fresh review round 6: dynamic targets и Cargo extern identities

QA: PASS, ревьюер: две major findings; без waiver. Runtime RED `cargo test -p metrilark-core --locked --lib round6_bridge -- --nocapture --test-threads=1`: **1 failed, exit 101**, test **0.05 s**, total **1.51 s**. Настоящий LogTracer→subscriber→writer оставил в JSON и Pretty `hyper::fdab::beef`, `hyper::client::fdab::beef`, `metrilark_core::fdab::beef`; обе безопасные контрольные строки присутствовали. Dynamic bridge targets теперь проверяются на complete IpAddr между segment boundaries до generic Rust-module exemption. Один parse input ограничен 45 bytes; native static `hyper::face::add` сохраняется. Обычный bridge `hyper::client::connect` остаётся exact two-key event. Backend token guard обоих origins и authentic LogTracer callsite checks сохранены.

Actual Cargo CLI RED `cargo test -p metrilark-tracing-lint --locked --test cargo_bindings -- --nocapture --test-threads=1`: **2 failed / 1 positive passed, exit 101**, test **0.69 s**, total **1.30 s**. Настоящий cached tracing **0.1.44**, переименованный в `log` в normal/optional/target-specific declarations, возвращал успешный nonempty audit с отдельным safe catalog event. Пять local custom lib names (`log`, `tracing`, `std`, `core`, `alloc`) также принимались. Это compile-guard RED; runtime leak через текущие production calls по Cargo finding не заявляется.

Inventory использует `cargo metadata --all-features --locked --offline --format-version=1` без target filter. Проверяются все manifest dependency declarations, включая optional/target-specific, и фактический Cargo resolve `dep.name → package → lib target/source`. Доверенные external roots finite catalog должны принадлежать одноимённому canonical crates.io package/lib; `std`/`core`/`alloc` не могут быть Cargo aliases. Подмена через local workspace lib target тоже отклоняется. Неподдержанная identity получает `unsupported-cargo-binding` у Cargo manifest; полный Rust resolver и произвольные macro expansions не заявляются. Новый approved origin/source требует явного изменения catalog/identity policy и положительного real-CLI control. Offline metadata/cache/lock failure не считается успешным audit.

Дополнительные GREEN controls проверяют custom lib targets и внутри workspace, и у исключённого из workspace dependency, чтобы проверить actual resolve mapping; прямые builtin aliases; обычный `observer` alias реального tracing и unrelated local custom lib/type alias. Никаких настоящих project dependencies не добавлено: fixture locks создаются offline только внутри owned target и удаляются вместе с fixture. Некорректный feature label у добавленного optional-builtin fixture был исправлен как ошибка harness, без заявления его failure как RED finding. Shared existing CLI fixture helper вынесен в tests/support.

Новый checkpoint commit перед fresh review разрешён parent явно, заменив прежний запрет commit до clean review. Это candidate, не acceptance и не подтверждение актуального full CI. Actual developer executor — исполнитель; запрошенный owner footer коммита сохранён дословно. Fresh review должен читать полный diff от **3473e8c** до candidate HEAD, а следующие fixes — отдельные commits без amend/rebase.

Финальные проверки: logging guard **78 PASS** (**52 core + 1 config + 2 bootstrap + 3 Axum/bind + 14 default binary process + 6 test-hooks**); AST guard **30 selected / 30 required PASS** (**3 Cargo identity + 8 fixtures + 19 real CLI tests**). Production audit **38 sources / 16 roots / 19 macros / 18 messages / 18 catalog**. Оба post-format guards exit **0**, общий real **26.53 s**; log `target/1-13-round6-focused.log`. Scoped clippy тех же семи packages all-targets/all-features/locked, `-D warnings`: **exit 0**, finish **1.72 s**, real **1.78 s**. Formatter/check ограничены **34 owned Rust files**; полный CI/release после review fixes не запускался.

## Fresh review round 7: percent-encoded prefixes и target segments

Candidate `d79719f`: QA PASS, ревьюер нашёл две major findings, ни одна не waived. Actual RED `cargo test -p metrilark-core --locked --lib round7_ -- --nocapture --test-threads=1`: **2 failed, exit 101**, test **0.06 s**, total **1.52 s**. Direct redaction, diagnostic и ModeText сохраняли `/%6Dlk_prod_sk_canaryvalue_12-AB%2F%39` и остальные encoded-byte prefixes. Реальные published registry event/span в JSON и Pretty также показывали encoded canary целиком. Native и genuine LogTracer events сохраняли `hyper::123456789`, nested numeric segment и own target; shared writer сохранял numeric-first root `123hyper::client`.

Теперь единый backend/diagnostic matcher строится из каждого literal ASCII prefix byte: raw, percent-encoded lowercase ASCII и percent-encoded uppercase ASCII. Case-insensitive regex учитывает также hex digit case. Это один encoding pass без рекурсивного decoding. Общий matcher используется direct redaction и contains_secret_token; тело credential поглощается целиком, а не только prefix. Матрица: **100 samples × 3 text sinks = 300 exact whole-secret replacement checks**, **14 registered route event/span events** JSON/Pretty, **8 public route controls** с raw/encoded public PK. Явный double-encoded-prefix control остаётся неизменным.

Shared target shape теперь требует ASCII letter/underscore первым символом каждого segment, затем ASCII alnum/underscore. Numeric-first root/nested, empty segments и trailing `::` отклоняются в formatter, writer и native/bridge subscriber tests. `h2`, `hyper::client2` и native `hyper::face::add` остаются положительными controls. Других metadata classifications, Cargo identities или closed classifier изменений в этом fix нет.

Первый focused GREEN новых tests: **2 passed**, test **0.06 s**, total **1.31 s**. Scoped clippy прежних семи packages all-targets/all-features/locked, `-D warnings`: **exit 0**, finish **1.50 s**, real **1.56 s**. Новый fix сохраняется отдельным candidate commit поверх `d79719f`, без amend/rebase; actual executor исполнитель и requested footer указаны в commit body. Full CI/release остаются pending после fresh review.

Финальные post-format guards: logging **80 PASS** (**54 core + 1 config + 2 bootstrap + 3 Axum/bind + 14 default binary process + 6 test-hooks**), AST **30 selected / 30 required PASS** (**3 Cargo identity + 8 fixtures + 19 CLI**). Production audit неизменен: **38 sources / 16 roots / 19 macros / 18 messages / 18 catalog**. Оба exit **0**, общий real **24.82 s**, ignored log `target/1-13-round7-focused.log`. Изменены только core telemetry, два required test names в runner и этот evidence file; Cargo identity/closed classifier не менялись.

## Fresh review round 8: email, container context, span/time shapes

Candidate `305a92e`: QA PASS; ревьюер нашёл две major и две minor findings, без waiver. `cargo test -p metrilark-core --locked --lib round8_ -- --nocapture --test-threads=1`: **4 failed, exit 101**, test **0.05 s**, total **1.42 s**. Это четыре независимых actual RED:

- Email: `canary!@example.org` сохранился целиком в direct/diagnostic/ModeText и registered route event/span JSON/Pretty. Другие ASCII atext punctuation оставляли recoverable local-part fragments, например `canary![redacted]` и `canary#[redacted]`. Rule теперь содержит весь ASCII atext punctuation class и прежние Unicode/%40 forms; выполняется после DSN userinfo, до header/query/fragment/IP rules. **23 адреса × 3 sinks = 69 whole-address checks**, восемь registered-route events, public key/ordinary text/version controls и DSN userinfo с IP host сохранены. Quoted local parts и recursive decoding не добавлялись; это privacy scanner, не email validator.
- Public writer context: JSON/Pretty сохраняли `fields.name=customer_slug`, fields arrays и вложенные `fields.span.name`. Теперь структурная grammar использует Root/Fields/Span: только root `span` object и root `spans` array имеют span-name shape; `fields` — обычный object с allowed scalar fields. Вложенные containers и неверные object/array forms redacted. Проверены genuine `span.name`/`spans[].name`, UUID, numeric status, unknown bool/null и unknown-object rejection. Fields formatter-key strings также не получают root metadata privileges. JSON shape не аутентифицирует происхождение metadata: это делает SafeVisitor до writer.
- Span name: genuine own `info_span!("123456789")` попадал в JSON/Pretty. Shape теперь lowercase words с embedded digits и одним underscore между словами, без leading/trailing/double underscore. Шесть native events проверяют numeric fallback и `http_request`/`http2_request` positives; backend/diagnostic guard остаётся первым.
- Timestamp: public writer сохранял `2026-99-99T29:99:99Z`, неверные leap/date/time components и Unicode digits. Это helper/writer shape finding, не утверждение об утечке через настоящий SystemTime. Малый validator ограничен **20–30 ASCII bytes**, четырёхзначным Gregorian year, UTC `Z`, календарём/leap-year, time components и 1–9 fractional digits. **10 positive / 26 negative writer checks** включают реальный formatted SystemTime, 2000/1900/2100 boundaries и невозможные dates. Новых dependencies/framework нет; offsets и leap-second notation, которые SystemTime не генерирует, не принимаются.

Первый focused GREEN четырёх regressions: **4 passed**, test **0.06 s**, total **1.70 s**. Финальные post-format guards: logging **84 PASS** (**58 core + 1 config + 2 bootstrap + 3 Axum/bind + 14 default binary process + 6 test-hooks**), AST **30 selected / 30 required PASS**. Audit прежний: **38 sources / 16 roots / 19 macros / 18 messages / 18 catalog**. Оба exit **0**, общий real **27.25 s**, log `target/1-13-round8-focused.log`. Scoped clippy семи packages all-targets/all-features/locked, `-D warnings`: **exit 0**, finish **1.91 s**, real **1.98 s**. Изменения ограничены telemetry/tests, required names runner и evidence; полный CI/release по-прежнему pending после fresh review. Fix commit новый, без history rewrite; executor исполнитель и owner footer сохраняются.

## Fresh review round 9: композиция detectors и context-bound listener

Candidate `bcc830d`: QA PASS, ревьюер нашёл три major findings, без waiver. Actual RED `cargo test -p metrilark-core --locked --lib round9_ -- --nocapture --test-threads=1`: **3 failed, exit 101**, test **0.05 s**, total **1.87 s**:

- `/report?email=alice@example.org&token=opaque_tail` становился `[redacted]&token=opaque_tail`, аналогично fragment; во всех direct/diagnostic/ModeText оставался tail. Последовательный email replacement удалял URL marker до применения query/fragment rule.
- UTS-46 dot variants `。．｡` и combining mark в `José@example.org` оставались целиком, punycode `alice@example.xn--p1ai` — частично `[redacted]--p1ai`. Registered Unicode routes попадали в JSON/Pretty event/span.
- `10.23.45.67:4321` сохранялся в fields/span/spans helper output и native own Span creation/late record. Root listener positive и Debug counter zero уже проходили, что отделяет context defect от форматирования Debug.

Arch / QA / Dev, два раунда: **3–0 за вариант B**, dissent нет. Реализация ограничена private `redact::text`, без deps/decoder/new public API:

1. Escaped breaks нормализуются один раз. Userinfo authority заканчивается на `/`, `?`, `#`, whitespace/end; только последний literal `@` внутри authority отделяет host. `%40` остаётся credential data. Credentials заменяются с сохранением `scheme://[redacted]@host`.
2. Если proper authority userinfo отсутствует, но legacy candidate пересекал `?/#` до `@`, ambiguous URI от scheme до физического конца строки маскируется целиком, включая spaces/tails. Старый prefix fallback не вызывается. Уже покрытые whole-line anchors пропускаются, чтобы не сканировать хвост повторно.
3. После prepass view неизменен: email/token whole ranges, sensitive payload ranges header/dt/cookie/query/fragment и bounded parsed IP ranges собираются одновременно. Overlap/adjacent intervals объединяются, затем один render. Другой detector может маскировать retained context, если оно тоже sensitive. Zero-tail markers и unchanged/idempotent Cow::Borrowed проверены. Это finite detector composition, не общий taint/parser framework; over-redaction ambiguous context принята консилиумом.

International matcher покрывает Unicode marks, все три UTS-46 separators и complete mixed ASCII/A-label domain boundaries. All-digit `pkg@0.24.6`, `retry@3`, обычный Unicode text, public keys, module paths и userinfo controls сохранены. Privacy local-part дополнительно расширен на весь UTF8-non-ascii class согласно [RFC 6531 §3.3](https://www.rfc-editor.org/rfc/rfc6531.html#section-3.3), без изменения product email validation. Перед этим narrow fix `cargo test ... --lib round9_utf8` получил **1 failed / exit 101**, total **1.24 s**: `💌@example.test`, `%40` variant сохранялись целиком, `a💌b@…` оставлял prefix. Все три проверены whole-address в трёх sinks и registered JSON/Pretty routes.

Global local_addr exception удалён из ordinary safe_field. Только Root formatter и Visitor event context допускают validated private SocketAddr string; Fields/Span и on_record redacted. Настоящий bind/listener положительный control остаётся, неизвестные bool/null и no-Debug semantics сохранены. Callsite authentication/новый taint API не добавлены.

Самопроверка того же composition class нашла оставшийся diagnostic quote postfix: `redact_diagnostic("'alice@example.org' and 'opaque_tail'")` дал `[redacted]"[redacted]"opaque_tail'`. Actual **1 failed / exit 101**, total **1.29 s**. Существующий quoted-payload detector перенесён в тот же frozen-view union через private diagnostic mode; public function signature прежняя, key-name context сохраняется. Нет отдельного replacement по уже изменённому тексту.

Focused `round9_` после всех fixes: **5 passed**, test **0.13 s**, total **1.19 s**. Controls включают host-only URL query/fragment email tail, ambiguous URI spaces/nested scheme, standalone local parts с `#/?/=`, proper/encoded username, IP host plus email query, simultaneous header/dt/cookie/email/IPv6 range, zero-tail/idempotence/Cow, public/module/version и event-only bind. Scoped clippy семи packages all-targets/all-features/locked, `-D warnings`: **exit 0**, finish **1.68 s**, real **1.74 s**. Полный CI/release ещё не запускался; этот fix сохраняется новым candidate commit для fresh whole-diff review.

Финальные guards: logging **89 PASS** (**63 core + 1 config + 2 bootstrap + 3 Axum/bind + 14 default binary process + 6 test-hooks**), AST **30 selected / 30 required PASS**. Production audit: **39 sources / 16 roots / 19 macros / 18 messages / 18 catalog**; дополнительный source — private text helper. Оба exit **0**, общий real **23.85 s**, ignored log `target/1-13-round9-final-focused.log`. После усиления exact userinfo controls до всех трёх sinks и standalone `alice#@example.org`: targeted **5 PASS**, test **0.14 s**, total **1.34 s**; повторный scoped clippy **exit 0**, real **0.55 s**. Scope остаётся telemetry/test/runner/evidence; full CI/release pending, candidate не означает acceptance.
