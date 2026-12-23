# Предложение нарезки 4-14 «Локальный staging-стенд»

Дата: **2026-12-10**. База: `main` `adca310a9` (после 3-08 fixes; `7267dddac` уже научил `live_stack.py` запускать `metrilark migrate-clickhouse` и передавать API `CLICKHOUSE_QUERY__*`).

Статус: **черновик исполнителя** (scratchpad). Карточек и статусов не меняет. Нормативный источник — [карточка 4-14](../../backlog/stage-4.md#4-14-локальный-staging-стенд), решения входа — [stage-4-entry-gate.md](../../reviews/stage-4-entry-gate.md), строка «local staging» в [operations «Окружения»](../../operations/README.md#окружения). Согласовано с `4-04-slicing.md` (D-1 4-04: форма `DeployEnv::StagingLocal`, `check_fake_providers`, маркер `MLK_FAKE_PROVIDERS_BUILD`, обобщённый `release_features.py` — «кто влит первым, тот вводит»).

Потребители стенда: живые E2E 4-01…4-05 и 4-13 (шаг `live-e2e`), учения restore 4-07 (`restore-drill`), проход runbooks и замер 504 4-08, путь клиента и нагрузка портфеля 4-10.

---

## 1. Что уже есть (инвентарь) и чего не хватает

| Есть | Где | Что из этого берём |
| --- | --- | --- |
| Лёгкий живой стек: per-run контейнеры с меткой `metrilark.live.stack=<id>`, случайные loopback-порты, хост-процессы `api` (debug, `ENV=test`) и Next standalone, Caddy с настоящим Caddyfile (`tls internal`), `stack.env` (`METRILARK_LIVE_*`), безопасный `down` по метке и проверке PID+lstart | `scripts/dev/live_stack.py` (779 строк) | Механику процессов, state-файл, очистку, Caddy-ожидание, `migrate_clickhouse`. Файл почти у потолка 800 строк → нужен вынос (S0) |
| Шаги `live-e2e`, `stage1-gate`, `stage1-enumeration` поднимают `live_stack.py` | `scripts/ci/steps.sh` `run_live_checks` | Каркас шага (проверки pnpm/Docker/Chromium, trap c `down --keep-logs`) — переиспользовать для `staging-smoke` |
| `response-schemas`, `privacy-canary`, `caddy`, `sdk-live` поднимают настоящий `ingest` за Caddy | `scripts/ci/ingest_fixture.py` + `journal_e3.TwoNode` (primary 1g + sync standby 512m), `ingest_real_path.control_plane()`; тенанты — `cargo test --features test-hooks` (на стенде нельзя) | Состав env `ingest` (`JOURNAL_EPOCH`, ключ fingerprint файлом, `SDK_RELEASES`, sampler, `sdk_release` seed); топологию лёгкого журнала |
| Журнал «как в dev-compose 2-01»: `journal-pg` 3g/`shared_buffers` 1GB, standby 1g, `journal-guard`×2, `journal-migrate`, `journal-init`; бинарники — Linux из `./target/journal-s8` (debug **test-hooks**, сборка `journal_e8.py` в rust-образе) | `docker-compose.dev.yml` профиль `journal` | Определения сервисов через `extends` (S6); Linux-сборку — по образцу `journal_e5.build_actor` (release, **без** features, проверка маркеров) |
| Release-проверка `test-hooks` с обеих сторон | `scripts/ci/release_features.py` (BINARIES = api, ingest, worker) | Обобщить на `fake-providers` и все `[[bin]]` (S4) |
| Garage init (layout, ключ, бакеты `exports backups evidence`) | `scripts/dev/garage-init.sh` (жёстко `docker-compose.dev.yml`) | Параметризовать файлом compose (S1) |
| Хелперы регистрации/сессии через Mailpit | `tests/stage1_gate/support.py` (`Stack`, `Client`, `person`), `scripts/ci/auth_http.py`, `mailpit_pages.py` | Bootstrap демо-аккаунта только через API (S2) |

**Не хватает (находки чтения кода):**

1. **Нет `ingest`, `worker`, `salt-rotator` ни в одном «полном» стеке с API и сессией.** `live_stack.py` — только API; `ingest_fixture` — без API и сессии. Путь «событие сайта → отчёт кабинета» на одном стенде строится впервые.
2. **`salt-rotator` — это бинарник `worker` под именем `salt-rotator`** (`crates/worker/src/main.rs::started_as_salt_rotator`, по `argv[0]`). Стенд запускает жёсткую ссылку `salt-rotator → worker`; release-проверка `worker` покрывает его.
3. **`DeployEnv` не знает `staging-local`**; `rename_all = "lowercase"` дал бы `staginglocal` → нужен `#[serde(rename = "staging-local")]`. Проверки окружения разбросаны `matches!` по 8 местам (`config/auth.rs` ×3, `lifecycle_copy.rs`, `journal.rs`, `config.rs`, `ingest/main.rs` ×2, `ingest/startup.rs`); новый вариант в `matches!(…, Staging | Production)` **молча** выпал бы из staging-требований → предикаты (S3).
4. **Staging-правила, которые стенд не может выполнить буквально** (см. D-3, D-4): SMTP вне dev/test требует STARTTLS + AUTH, а `lettre` с `tokio1-rustls-tls` доверяет только `webpki-roots` (локальный CA Mailpit не пройдёт); `lifecycle_copy.endpoint` вне dev/test — только `https`, Garage — `http`.
5. **B2-5 уже частично нарушается в нынешнем live/dev:** API использует секцию `[clickhouse]` (по умолчанию `user = "metrilark"`, admin) для `/readyz`-пробы, worker — для записи raw; `live_stack.py` и `.env.example` дают им пароль admin. На стенде: `api.[clickhouse].user = query_ro`, `worker.[clickhouse].user = worker` (гранты `worker` в `users.xml` покрывают INSERT/SELECT raw, staging, quarantine, dirty_days, checkpoint, `system.detached_parts`). Кодовых изменений не требует; проверяет тест `staging_local_services_have_no_clickhouse_admin_password`.
6. **`live_stack.py` монтирует только `users.xml`**, без `config/clickhouse/server.xml` (masking rules, логгер). Стенд монтирует оба; `max_server_memory_usage = 12 GiB` в `server.xml` больше лимита контейнера — риск R-2.
7. **Caddyfile знает `METRILARK_ENV = local | staging | production`**; `tls_staging` = `tls_dns` (нужны DNS-креды) → стенд запускает Caddy с `local` (D-7), Caddyfile не меняется.
8. **`fake-provider` и адаптеры ещё не существуют** (4-04 S5, 4-08). Feature `fake-providers` пустая до них.
9. **sops/age не установлены** на машине (`which` пусто); ADR-0009 закрепляет SOPS 3.13.3 + age 1.3.2.

---

## 2. Принципы нарезки

1. Срез ≈ 300–900 изменённых строк, после merge `main` зелёный на шагах среза; полный CI — на gate/deploy (speed mode).
2. **Первый пользуемый стенд для 4-01 — после S2** (S0 → S1 → S2), ещё до Rust-части. До S4 процессы стенда идут с `METRILARK__ENV=test` и release-сборкой без features (D-2); переключение на `staging-local` + `fake-providers` — одна строка env и флаги сборки в S4. Спеки 4-01 пишутся на S2-стенде; формально live-часть 4-01 закрывается прогоном на финальном стенде (как и записано в шапке stage-4).
3. **Не дублировать**: механика процессов — из `live_stack.py` (вынос в модуль, S0); журнал в финале — `extends` из `docker-compose.dev.yml` (S6), а не копия; Garage — `garage-init.sh`; регистрация — `tests/stage1_gate/support.py`/`auth_http.py`; каркас шага — `run_live_checks`.
4. **Никаких test-hooks на стенде**: ни в бинарниках, ни в засеве (тенанты — только через публичный API; SQL — только bootstrap-строки, которые карточка поручает `staging-up.sh`, от владельца миграций).
5. Rust-сервисы — **хост-процессы macOS** (D-1); контейнеры — только данные и прокси. Linux — 5-04.
6. Файлы ≤ 800 строк (`live_stack.py` уже 779).

### Общие проверки каждого среза

`fmt`, `clippy` (`--all-features` — значит и `fake-providers`), `test` (nextest тронутых крейтов), `ci-lib` (офлайн-тесты Python-скриптов стенда в `scripts/ci/tests/`), tracing-lint pre-commit; + шаг среза из таблицы ниже.

---

## 3. Бюджет памяти (Docker Desktop VM 10 GiB, недавний OOM под полным CI)

Лимиты контейнеров (`mem_limit`/`--memory`), не фактический RSS. Хост-процессы (api, ingest, worker, salt-rotator, Next, fake-provider, Chromium Playwright) — **вне VM**, ~1.5–2 GB RAM macOS.

| Компонент | Лёгкий журнал (S1–S5, `--journal light`) | Журнал dev-compose (S6+, `--journal full`) |
| --- | --- | --- |
| control-pg | 512m | 512m |
| journal-pg primary | 1g (`shared_buffers` 256MB, как E3/E5) | 3g (`shared_buffers` 1GB, dev-compose) |
| journal-pg standby (sync) | 512m | 1g |
| journal-guard ×2 | — | 2×64m |
| ClickHouse (`config/clickhouse/`) | 2g (`STAND_CH_MEMORY`, override для 4-10) | 2g |
| Garage | 256m | 256m |
| Mailpit | 96m | 96m |
| Caddy | 128m | 128m |
| demo (caddy `file_server`) | 32m | 32m |
| **Итого лимитов** | **≈ 4.5 GiB** | **≈ 7.1 GiB** |
| + профиль `observability` (4-08: Prometheus/Loki/Grafana, оценка) | +≈1.25 GiB | +≈1.25 GiB → ≈ 8.4 GiB |

Правила (в `staging-up.sh` preflight и в шаге):
- **Один стенд на машину** (лок-файл + проверка контейнеров с меткой стенда) (D-9).
- **Стенд не живёт рядом с compose `metrilark-ci`** (journal-профиль 3g+1g, ClickHouse без лимита): `staging-smoke` сначала гасит сервисы CI (новый хелпер `release_ci_services` в `lib.sh`, удаляет флаг `services-up`, следующие шаги поднимут заново) и стоит **последним** в `STEPS` (D-16).
- Preflight: `docker info` → `MemTotal`; если `MemTotal − Σлимитов запущенных контейнеров < бюджет режима` — отказ с понятным текстом, ничего не создавая. `df -h /` < 10 GiB — отказ сборки Linux-бинарников (как `journal_e5.MIN_FREE_GIB`).
- `live-e2e` (UI на настоящем API) идёт на `--journal light`; `staging-smoke`, 4-07 и 4-08 — на `--journal full` (D-8).

---

## 4. Секреты: что генерируется, что даёт владелец

Два режима `staging-up.sh` (D-11):

- **`--secrets generated` (по умолчанию; CI, исполнители).** `scripts/dev/stand_secrets.py` генерирует **свежие локальные тестовые значения** на каждый подъём в `<state>/secrets/` (каталог 0700, файлы 0600), по манифесту `deploy/local-staging/secrets.keys`: пароли ролей control-pg (`cp_api`, `cp_ingest`, `cp_collector`, `cp_janitor`, `salt_rotator`, …), ClickHouse (`metrilark` admin, `worker`, `builder`, `query_ro`, `maint`, `reprocess`, `backup`), journal-ролей; `auth` master/pepper/suppression (≥32 байт), fingerprint-ключ ingest (32 байта), ключ/секрет Garage (`GK`+24 hex / 64 hex), SMTP-логин Mailpit, **ключ подписи fake-провайдера (≥32 байт)**, пароль демо-владельца. Значения никогда не печатаются и не попадают в `stack.env` (там только пути к файлам).
- **`--secrets sops` (владелец).** `sops -d --output-type dotenv deploy/secrets/staging-local.enc.env` → те же файлы 0600; проверка «ключи == манифест», длины. Ключ age берётся только из `SOPS_AGE_KEY_FILE`/`~/.config/sops/age/keys.txt` владельца.

Пароль ClickHouse `metrilark` лежит только в `<state>/secrets/clickhouse-admin` и читается только `staging-up.sh` (миграции) и `staging-up.sh operator-env` (учения 4-07, S7). Сервисам — никогда (тест в S1).

**Что должен дать владелец (и только это):**
1. **Публичный получатель age стенда** (`age1…`) — новая пара `age-keygen`, отличная от staging/production; приватный ключ остаётся у владельца. Нужен только для S5 (создание `deploy/secrets/staging-local.enc.env` и `.sops.yaml`). До этого всё работает в режиме `generated`.
2. Ничего больше: настоящих кредов, платных сервисов, DNS, аккаунтов стенд не требует. Установка sops/age — закреплёнными версиями через `scripts/ci/install-tools.sh` (ADR-0009), не новый провайдер.

---

## 5. Срезы

### S0 — вынос механики процессов из `live_stack.py` (рефакторинг без поведения)

- **Цель:** освободить место под профиль стенда, не дублируя код. Поведение `live_stack.py` байт-в-байт то же.
- **Файлы:** `scripts/dev/live_stack.py` (остаются CLI, `up/down/status`, Caddy, контейнеры лёгкого стека), новый `scripts/dev/stack_processes.py` (state: `read_state/write_state/remember`; процессы: `spawn/start_process/start_ready_process/stop_process/is_ours/process_start/startup_listening/BindCollision`; `free_port/mapping/published/wait_for/http_status/LoopbackTLS/via_caddy`), `scripts/ci/tests/live_stack_test.py` (импорты), `cleanup_stack` — роли процессов из state (`METRILARK_LIVE_<ROLE>_PID`), а не жёсткий список `("WEB","API")`.
- **Запуск/остановка:** как сейчас.
- **Доказательство:** `ci-lib` (`live_stack_test.py` зелёный без правки ожиданий), `live-e2e` (тот же прогон, что на `main`).
- **Зависимости:** нет. **Параллельно:** с S3.
- **Объём:** ≈ 350–500 строк диффа (в основном перенос).

### S1 — каркас стенда: данные, хост-процессы, `/readyz`, шаг `staging-smoke` (фаза 1)

- **Цель:** `staging-up.sh up` с нуля поднимает control-pg, лёгкий журнал (primary + sync standby, без guard), ClickHouse с `config/clickhouse/{server,users}.xml`, Garage, Mailpit, Caddy (тот же Caddyfile, хосты `app.` и `ingest.`), и хост-процессы `api`, `ingest`, `worker`, `salt-rotator`, Next; все `/readyz` = 200; сервисы не получают пароль ClickHouse `metrilark`.
- **Файлы:**
  - `deploy/local-staging.yml` (новый, compose, проект `metrilark-stand-<id>`, метка стенда, все порты `127.0.0.1::<port>`; HTTPS-порт Caddy выделяется заранее и передаётся явно (D-9); Mailpit с `--smtp-auth-accept-any --smtp-auth-allow-insecure`; Caddy `METRILARK_ENV=local` (D-7), upstreams `host.docker.internal:<порт>`; профиль `observability` — пустой каркас, S7).
  - `scripts/dev/staging-up.sh` (новый, bash 3.2: `up | down | status | env`; preflight §3; `--journal light|full`, `--secrets generated|sops` (sops — заглушка до S5 с понятной ошибкой); compose `up --wait`; миграции: `metrilark migrate` (control), `migrate-journal` + `journal.bootstrap_dataset()` (как E5), `migrate-clickhouse` паролем admin из файла; `garage-init.sh`; затем `python3 -I scripts/dev/live_stack.py up --profile staging-local --services-file <state>/services.env`).
  - `scripts/dev/stand_secrets.py` + `deploy/local-staging/secrets.keys` (генератор и манифест, §4).
  - `scripts/dev/stand_services.py` (новый: env каждого процесса из `services.env` + путей секретов: все секреты `*_FILE`, даже при `ENV=test` — чтобы переключение в S4 было одной строкой; `api.[clickhouse].user=query_ro`, `worker.[clickhouse].user=worker`; `ingest`: `JOURNAL_EPOCH` из `journal_meta`, `TRUSTED_PROXIES=["127.0.0.1"]`, `SDK_RELEASES`, sampler volume/instance id, `CONTROL_DB__MAX_CONNECTIONS=4`; worker: `journal_maint.rounds` (при `ENV=test` — `forward_only`, в S4 — `enabled`), `processing.*` по умолчанию; `salt-rotator` — жёсткая ссылка на `worker`).
  - `scripts/dev/live_stack.py` — только диспетчер `--profile staging-local` (≈ 30 строк), всё остальное — в `stand_services.py` + `stack_processes.py`.
  - `scripts/dev/garage-init.sh` — `METRILARK_GARAGE_COMPOSE_FILE`/`COMPOSE_PROJECT_NAME` вместо жёсткого пути (≈ 10 строк).
  - `scripts/ci/staging_smoke.py` (новый: фаза 1 — `/readyz` 200 у `api`, `ingest`, `worker`, `salt-rotator` по ops-портам и через Caddy (`/api/session` → 401, `OPTIONS ingest./v1/events` → 204); тест `staging_local_services_have_no_clickhouse_admin_password`: (а) в окружении каждого хост-процесса (`ps eww -p`) нет ключа `*CLICKHOUSE*PASSWORD*` со значением admin и нет значения admin ни в каком ключе; (б) ни один `*_FILE` процесса не указывает на `secrets/clickhouse-admin`, а содержимое ни одного переданного файла не равно паролю admin; (в) `docker inspect` контейнеров стенда кроме `clickhouse` не содержит значения admin; контроль: тот же поиск по контейнеру `clickhouse` **находит** значение — поиск работает).
  - `scripts/ci/steps.sh` (`step_staging_smoke`, на Linux — `skip_because` «host upstreams, ticket 5-04»), `scripts/ci.sh` (`STEPS` += `staging-smoke` последним), `scripts/ci/lib.sh` (`DEFERRED_STEPS` += `staging-smoke`; `release_ci_services`).
  - `scripts/ci/tests/stand_secrets_test.py`, `stand_services_test.py` (офлайн: манифест ↔ генератор, права файлов, ни один env-билдер не выдаёт пароль admin, все секреты — `*_FILE`).
- **Запуск/остановка:** `scripts/dev/staging-up.sh up [--journal light] [--state-dir DIR]` → печатает state-dir и URL; `scripts/dev/staging-up.sh down --state-dir DIR` (процессы по PID+lstart, `docker compose -p … down -v`, затем файлы); `status`; `env` печатает путь к `stack.env`. Шаг CI сам вызывает `down --keep-logs` при падении (trap, как `run_live_checks`).
- **Доказательство:** `staging-smoke` (фаза 1), `ci-lib`. `live-e2e`/`stage1-gate` не тронуты.
- **Зависимости:** S0. **Параллельно:** S3 (Rust) идёт рядом.
- **Объём:** ≈ 800–900 строк.

### S2 — демо-сайт, bootstrap через API, событие в `getOverview`; `live-e2e` на стенде → **стенд пригоден для 4-01**

- **Цель:** демо-сайт с браузерным SDK шлёт событие через Caddy → `ingest` 202 → журнал → `worker` → ClickHouse → `getOverview` проекта показывает его; Playwright-спеки кабинета получают готового пользователя и проект с ненулевыми числами.
- **Файлы:**
  - `deploy/local-staging/demo/index.html` (статическая страница, SDK из `sdk/browser/dist` только чтением, конфиг `demo-config.js` из state-dir), сервис `demo` в `deploy/local-staging.yml` (образ caddy уже закреплён, `file_server`, хост `demo.metrilark.localhost:<порт>` — localhost→localhost, без Private Network Access).
  - `scripts/dev/stand_bootstrap.py` (новый: регистрация владельца через API + подтверждение письма в Mailpit (хелперы `tests/stage1_gate/support.py`/`scripts/ci/auth_http.py`), организация → проект с доменом `demo.metrilark.localhost` (фильтр hostname работает по-настоящему) → среда → публичный id; `demo-config.js`; в `stack.env` — `METRILARK_LIVE_DEMO_EMAIL`, `METRILARK_LIVE_DEMO_PASSWORD_FILE`, `METRILARK_LIVE_DEMO_PROJECT_ID`, `METRILARK_LIVE_DEMO_URL`; совместимые ключи `METRILARK_LIVE_BASE_URL`/`MAILPIT_URL`, чтобы существующие хелперы Playwright работали без правок).
  - `deploy/local-staging/bootstrap/sdk_release.sql` (строки `browser 0.1.0`/`node 0.1.0`, от владельца миграций, `ON CONFLICT DO NOTHING`) (D-12).
  - `frontend/e2e-live/staging-smoke.live.spec.ts` (открыть демо → дождаться 202 запроса SDK → войти → опрос `getOverview` за «сегодня» в timezone проекта до `pageviews ≥ 1`, таймаут 120 с; R-3).
  - `scripts/ci/steps.sh`: `staging-smoke` фаза 2 (спека выше); `run_live_checks live-e2e` поднимает стенд `staging-up.sh up --journal light` вместо `live_stack.py` (D-10); `stage1-gate`/`stage1-enumeration` остаются на лёгком стеке.
- **Запуск/остановка:** как S1; для ручной работы 4-01: `scripts/dev/staging-up.sh up --journal light`, затем `cd frontend && METRILARK_LIVE_STATE_DIR=<dir> pnpm e2e:live overview.live.spec.ts`.
- **Доказательство:** `staging-smoke` (фазы 1+2), `live-e2e` (существующие `auth-management`, `mailpit` на стенде зелёные), `ci-lib`.
- **Зависимости:** S1. **Параллельно:** S3, S5 (после S1).
- **Объём:** ≈ 500–700 строк.

### S3 — Rust: `staging-local`, предикаты окружения, gate `fake-providers`, тест конфигурации

Если 4-04 S3 влит раньше — здесь остаётся только то, чего у 4-04 нет (предикаты, исключения D-3/D-4, тест конфигурации); форма общая (D-1 4-04).

- **Цель:** `METRILARK__ENV=staging-local` = все требования `staging` + допуск `fake`; сборка с `fake-providers` не стартует вне `test`/`staging-local`; `test-hooks` в `staging-local` — отказ.
- **Файлы:**
  - `crates/core/src/deploy.rs`: `StagingLocal` (`#[serde(rename = "staging-local")]`); предикаты `is_deployed()` (Staging|StagingLocal|Production), `is_disposable()` (Development|Test), `allows_fake_providers()` (Test|StagingLocal); `hooks_allowed` — `StagingLocal` → отказ (D-5); `FAKE_PROVIDERS_COMPILED`, `check_fake_providers(env, signing_key)` (нет/`<32` байт — отказ); юнит-таблица по всем вариантам для каждого предиката (новый вариант без решения не скомпилируется: `match` без `_`).
  - `crates/core/src/fake_providers.rs` (маркер `MLK_FAKE_PROVIDERS_BUILD`, `announce_build`), `crates/core/Cargo.toml` (`fake-providers = []`).
  - Замена `matches!` на предикаты: `config/auth.rs` (секрет значением — отказ при `is_deployed`), `config/journal.rs` (`forward_only` только `is_disposable`), `config.rs` (pretty-лог), `config/lifecycle_copy.rs`, `crates/ingest/src/main.rs` ×2, `startup.rs`.
  - Исключения `staging-local` **только для loopback-хоста** (D-3, D-4): `auth.smtp.starttls = false` допустим, если `smtp.host` ∈ {127.0.0.1, ::1, localhost}; AUTH остаётся обязательным; `lifecycle_copy.endpoint` `http://` допустим только на loopback. Хелпер `plain_loopback_allowed(env, host)` — его же возьмёт 4-06 для бакета `exports`.
  - `Cargo.toml` `api`, `ingest`, `worker`, `cli`: `fake-providers = ["metrilark-core/fake-providers"]` (4-04/4-08 добавят свои крейты); проверка при старте в общем `crates/server/src/service.rs` (до пулов) + `cli` для `journal-guard`.
  - Тесты: `crates/core/tests/config.rs::config_staging_local_is_staging_plus_fakes` (при `staging-local` требуются эпоха журнала, `CONTROL_DB__MAX_CONNECTIONS ≥ 3` у ingest, `rounds = enabled` у worker, секреты только файлами, JSON-лог, `trusted_proxies` у ingest; `fake` в списке провайдеров — ок; при `staging`/`production` `fake` — отказ; два loopback-исключения — ок на loopback, отказ на не-loopback и при `staging`); процессные `fake_providers::refuses_to_start_outside_test_env` для api/ingest/worker (production, staging, development, unset), `test_hooks::refuses_staging_local`.
  - `config/default.toml`, `.env.example` — комментарий со списком окружений.
- **Запуск/остановка:** —.
- **Доказательство:** `test`, `clippy` (`--all-features`), `fmt`, `doctest`; `release-features` (существующая проверка `test-hooks` остаётся зелёной).
- **Зависимости:** нет (только D-1 4-04). **Параллельно:** S0, S1, S2.
- **Объём:** ≈ 500–700 строк.

### S4 — артефакт `staging-local`, `release_features.py` в обе стороны, стенд на `staging-local`

- **Цель:** стенд запускает release-сборку с `fake-providers` без `test-hooks` при `METRILARK__ENV=staging-local`; production-артефакт не содержит ни того, ни другого — проверено для всех бинарников.
- **Файлы:**
  - `scripts/ci/release_features.py`: таблица features → маркер (`test-hooks` → `MLK_TEST_HOOKS_BUILD`, `fake-providers` → `MLK_FAKE_PROVIDERS_BUILD`); бинарники — все `[[bin]]` воркспейса из `cargo metadata` (api, ingest, worker, metrilark, metrilark-journal-init, metrilark-journal-readback; `salt-rotator` = файл `worker`, записано в docstring); `check_staging_local`: сборка стенда содержит маркер `fake-providers` и не содержит `test-hooks`; release — ни одного; `cargo tree` release-графа не включает ни одну feature. Если файл > 400 строк — вынести маркеры/метаданные в `scripts/ci/release_markers.py`.
  - `scripts/ci/staging_build.py` (новый, ≈ 60 строк): **единственный** источник команды сборки стенда (`cargo build --release --locked --target-dir target/staging-local -p metrilark-api -p metrilark-ingest -p metrilark-worker -p metrilark-cli --features metrilark-api/fake-providers,metrilark-ingest/fake-providers,metrilark-worker/fake-providers`); его зовут и `release_features.py`, и `staging-up.sh` — проверка гарантированно смотрит на тот же артефакт.
  - `scripts/dev/stand_services.py`: `METRILARK__ENV=staging-local`, `rounds=enabled`, SMTP `starttls=false` на loopback (D-3), бинарники из `target/staging-local/release`.
  - `scripts/ci/staging_smoke.py`: в логе каждого процесса — маркер `fake-providers` и `env=staging-local`; ни одного `test-hooks`.
  - `scripts/ci/tests/release_features_test.py` (офлайн: разбор `cargo tree`, контроль парсера маркеров).
- **Запуск/остановка:** `staging-up.sh up` сам вызывает `staging_build.py` (флаг `--no-build` для повторов).
- **Доказательство:** `release-features` (обе стороны), `staging-smoke` (фазы 1+2 на `staging-local`), `live-e2e`, `test`.
- **Зависимости:** S1, S3. **Параллельно:** S5, S2 (если S2 ещё не влит — порядок merge S2 → S4, конфликт только в `stand_services.py`).
- **Объём:** ≈ 450–650 строк.

### S5 — SOPS/age: `deploy/secrets/staging-local.enc.env`

- **Цель:** секреты стенда в git зашифрованы получателем стенда; `staging-up.sh --secrets sops` расшифровывает и кладёт файлами; CI проверяет форму файла без приватного ключа.
- **Файлы:** `.sops.yaml` (правило только для `deploy/secrets/staging-local.enc.env`, получатель стенда); `deploy/secrets/staging-local.enc.env` (зашифрованные сгенерированные тестовые значения по манифесту); `scripts/dev/staging-up.sh` (режим `sops`; подкоманда `secrets-init <age1…>`: генерирует значения `stand_secrets.py` и шифрует сразу в файл, plaintext — только в pipe); `scripts/ci/versions.sh` + `install-tools.sh` (SOPS 3.13.3, age 1.3.2, sha256); `scripts/ci/tests/stand_secrets_sops_test.py` (офлайн, в `ci-lib`: ключи файла == манифест; каждое значение `ENC[AES256_GCM,…]`; получатели в метаданных == получатель из `.sops.yaml`; получатель не равен никакому другому получателю репозитория (staging/production появятся в 4-09)); в `staging-smoke` — проверка пути расшифровки на **эфемерном** age-ключе, созданном шагом в state-dir (фикстурный enc-файл, тот же код, что в режиме `sops`).
- **Что даёт владелец:** публичный получатель `age1…` стенда (§4). Решение D-11: исполнитель выполняет `secrets-init` с этим получателем (значения — тестовые, не креды; приватный ключ не покидает владельца).
- **Запуск/остановка:** `staging-up.sh up --secrets sops` (только у владельца); CI — всегда `generated`.
- **Доказательство:** `ci-lib` (статическая проверка файла), `staging-smoke` (эфемерная расшифровка), `workflows` (если тронут install-tools в workflow).
- **Зависимости:** S1 (манифест). **Блокер:** получатель от владельца — без него срез влит частично (код и тесты с эфемерным ключом; сам `enc.env` и `.sops.yaml` — отдельным мелким коммитом после ответа владельца). **Параллельно:** S2, S3, S4.
- **Объём:** ≈ 300–450 строк.

### S6 — журнал как в dev-compose 2-01: guards, init, `pg_hba`, Linux-артефакт

- **Цель:** `--journal full`: `journal-pg` + синхронная реплика + `journal-guard` на обоих узлах + `journal-migrate`/`journal-init` — те же определения, что в `docker-compose.dev.yml`, с release-бинарниками **без features** под Linux. Нужен 4-07 (promote, сценарий (г)) и 4-08 (runbooks promote/очистка журнала).
- **Файлы:** `deploy/local-staging.yml` (сервисы журнала через `extends: {file: ../docker-compose.dev.yml, service: …}`; `METRILARK_DEV_JOURNAL_BIN`/`INIT_BIN` → `target/staging-local/linux/…`; лёгкие определения S1 остаются только для `--journal light`); `scripts/ci/staging_build.py` (`--linux`: сборка `metrilark` и `metrilark-journal-init` в закреплённом `RUST_IMAGE` с кешем-томом `stand` этого worktree — по образцу `journal_e5.build_argv`; проверка, что маркеров `test-hooks`/`fake-providers` нет); `staging-up.sh` (порядок как `journal_e8.py --services`: primary → standby → migrate → init → guards; миграция журнала — сервисом `journal-migrate` через сокет, не TCP-суперюзером); `staging_smoke.py` (оба guard healthy, `pg_stat_replication.sync_state = 'sync'`, ingest 202 после этого).
- **Запуск/остановка:** `staging-up.sh up --journal full` (по умолчанию для `staging-smoke`); preflight памяти (§3) и диска (≥ 10 GiB).
- **Доказательство:** `staging-smoke` на `--journal full`; `journal-schema` не тронут (dev-compose не меняется — только читается `extends`).
- **Зависимости:** S4 (каталог артефакта, `staging_build.py`). **Параллельно:** S5, S7 (кроме общих правок `staging-up.sh` — сливать по очереди).
- **Объём:** ≈ 400–600 строк.

### S7 — крючки для 4-07/4-08, `fake-provider`, профиль `observability`, документация

- **Цель:** стенд годится для учений и runbooks; запускает `fake-provider`, как только 4-04 его влил; строка «Окружения» описывает реальное.
- **Файлы:**
  - `staging-up.sh stop|start` (тома сохраняются; событие, видимое до `stop`, видно после `start`); `down` удаляет всё; `staging-up.sh operator-env` — файл 0600 с паролем ClickHouse admin, доступом суперпользователей control-pg/journal-pg (сокет) для учений 4-07, явно вне env сервисов; `--ingest-replicas 2` (`METRILARK_INGEST_UPSTREAMS` из двух процессов) для замера 504 зависшего тела 4-08.
  - `scripts/dev/stand_services.py` + `live_stack.py --profile staging-local`: процесс `fake-provider` (бинарник `crates/testkit`, 4-04 S5) — слушает `127.0.0.1:<свободный>`, ключ подписи файлом из секретов стенда, `/readyz`; обязательность — по `cargo metadata` (есть `[[bin]] fake-provider` в `metrilark-testkit` → обязателен; нет → в отчёте «not built yet (4-04)», не ошибка) (D-14). Сборка `fake-provider` — в `staging_build.py` с `required-features` testkit.
  - `deploy/local-staging/bootstrap/email_bounce_cursor.sql` — строка провайдера `fake`, только если `to_regclass('public.email_bounce_cursor')` не NULL (4-08, находка B2-12) (D-12).
  - Профиль `observability`: флаг `staging-up.sh --observability` → `--profile observability`, сеть и имена томов зарезервированы; сервисы и правила кладёт 4-08 (D-15).
  - `docs/operations/README.md` «Окружения» (команды, режимы журнала и секретов, бюджет памяти, «только macOS до 5-04», loopback-исключения D-3/D-4); правка текста карточки 4-14 про исключения D-3/D-4 — через координатора.
- **Доказательство:** `staging-smoke` (stop/start сохраняет данные; `operator-env` не попал ни в один процесс — тот же тест B2-5), `ci-lib`.
- **Зависимости:** S2, S5 (ключ подписи из манифеста); часть `fake-provider` активируется после 4-04 S5 без новой правки. **Параллельно:** S6.
- **Объём:** ≈ 450–650 строк.

**Итого:** ≈ 3.8–5.6 тыс. строк, 8 срезов.

---

## 6. Граф и параллельность («3 параллельно»)

```
Волна 1:  S0 ──────────┐        S3 (Rust) ─────────────┐
Волна 2:  S1 (после S0) ┤                              │
Волна 3:  S2 (после S1) │  S5 (после S1, +получатель)  S4 (после S1+S3)
Волна 4:  S6 (после S4)    S7 (после S2+S5)
```

- **4-01 получает стенд после S2** (S0 → S1 → S2; S3 не блокирует).
- 4-02/4-03/4-13 — тот же S2-стенд; 4-05 — после S4 + 4-04 S15 (fake-адаптер в стенде).
- 4-07 — после S6 + S7 (`operator-env`, `stop/start`, guards); 4-08 — после S6 + S7 (+ свои сервисы `observability`); 4-10 — финальный стенд.
- Конфликтные файлы: `staging-up.sh`, `stand_services.py`, `steps.sh` — S2/S4/S5/S6/S7 сливать по одному, ребейз перед merge.
- Полный CI (`--full`) — на закрытии 4-14 (gate), со `staging-smoke` последним шагом.

---

## 7. Открытые решения (решает координатор; рекомендация и почему)

- **D-1. Rust-сервисы и Next — хост-процессы macOS, в compose только данные/прокси/демо.** Почему: VM 10 GiB и OOM; механика `live_stack.py` проверена; Linux-контейнеры release-сборки всего воркспейса — дорого по памяти/диску и это 4-09/5-04. Следствие: `staging-smoke` и стенд — только macOS, на Linux CI — `skip_because`.
- **D-2. Временный `METRILARK__ENV=test` + release без features в S1–S2, до S4.** Почему: 4-01 не ждёт Rust-часть; переключение — одна строка env и флаги сборки.
- **D-3. SMTP в `staging-local`: `starttls=false` допустим только к loopback-хосту, AUTH обязателен (Mailpit `accept-any`).** Почему: `lettre` доверяет только `webpki-roots`, локальный CA не пройдёт; путь к своему CA — новый продовый код доверия.
- **D-4. `lifecycle_copy` (и далее `exports` 4-06): `http` только к loopback в `staging-local`.** Почему: та же проблема доверия у rustls; Garage без TLS.
  - D-3/D-4 расходятся с буквой теста «требуют всё, что при staging» → тест явно перечисляет два исключения; текст карточки поправить.
- **D-5. `test-hooks` при `staging-local` — отказ старта.** Почему: B2-2, совпадает с D-2 4-04.
- **D-6. «`fake` в списке провайдеров»: до 4-04 S3 — через core-хелпер `allows_fake_providers()` и стартовый gate `check_fake_providers`; список `billing.providers` приносит 4-04.** Почему: конфигурации провайдеров ещё нет; форма зафиксирована D-1 4-04.
- **D-7. Caddy стенда — `METRILARK_ENV=local` (`tls internal`, HSTS 0), Caddyfile без правок.** Почему: `tls_staging` = DNS-01 с настоящими кредами.
- **D-8. Журнал: `light` (E3/E5, 1g/512m, без guard) для `live-e2e` и ежедневной работы frontend; `full` (dev-compose через `extends`, 3g/1g + guards) — для `staging-smoke`, 4-07, 4-08.** Почему: карточка требует «как в dev-compose 2-01», но UI-спекам это не нужно, а бюджет VM экономится на ≈ 2.6 GiB.
- **D-9. Один стенд на машину; случайные loopback-порты; HTTPS-порт Caddy выделяется до `compose up`.** Почему: память; без «танца» ожидания env внутри Caddy, как в `live_stack.py`.
- **D-10. Шаг `live-e2e` переезжает на стенд (S2); `stage1-gate`/`stage1-enumeration` — на лёгком стеке.** Почему: карточки 4-01…4-05 называют именно `live-e2e`; второй раздел спек не нужен.
- **D-11. Секреты: режим `generated` по умолчанию (CI, исполнители), `sops` — у владельца; владелец даёт только публичный `age1…`, `secrets-init` выполняет исполнитель.** Почему: приватный ключ не покидает владельца; значения тестовые.
- **D-12. Bootstrap-строки `sdk_release` и `email_bounce_cursor(fake)` — SQL-файлы `deploy/local-staging/bootstrap/`, от владельца миграций, с проверкой существования таблицы.** Почему: карточка поручает это `staging-up.sh`; API для них нет; форму строки курсора уточняет 4-08.
- **D-13. Release-проверка — по всем `[[bin]]` из `cargo metadata`; `salt-rotator` — тот же файл `worker`.** Почему: «проверяется для всех бинарников» без ручного списка.
- **D-14. Обязательность `fake-provider` в смоуке — по наличию `[[bin]]` в `metrilark-testkit`.** Почему: до 4-04 ровно пустая feature, после — без флага, который забудут включить.
- **D-15. Профиль `observability` в 4-14 — только флаг, сеть и имена томов.** Почему: сервисы и правила по карточке кладёт 4-08.
- **D-16. `staging-smoke` — отложенный (`--full`/`--only`), последний в `STEPS`, сначала гасит сервисы `metrilark-ci`.** Почему: недавний OOM под полным CI.
- **D-17. Демо-проект создаётся с доменом `demo.metrilark.localhost`.** Почему: фильтр hostname работает по-настоящему, а не «нет доменов — фильтр не действует».

---

## 8. Риски и что проверить первым

- **R-1. Гранты ClickHouse `worker`** могут не покрыть какой-то запрос worker через `[clickhouse]` (сейчас везде admin). Проверяется в S1 первым же подъёмом; нехватка → поправка `config/clickhouse/users.xml` отдельным коммитом с шагом `clickhouse-schema`, не обход паролем admin.
- **R-2. `max_server_memory_usage = 12 GiB` в `server.xml` при лимите контейнера 2 GiB.** Если ClickHouse не ограничит себя по cgroup — OOM-kill контейнера. Смягчение: `deploy/local-staging/clickhouse/memory.xml` (override только для стенда, `max_server_memory_usage_to_ram_ratio`), проверить в S1.
- **R-3. «Сегодня» в `getOverview`** — если незакрытый день читается не из raw, событие не появится без сборщика дня. Проверить в S2 (портфель уже читает сегодня из raw — ожидаемо так же); иначе смоук ждёт сборку дня или запрашивает realtime.
- **R-4. Задержка обработки:** `watermark_lag_ms` 31 с + flush до 5 с → таймаут смоука 120 с, не меньше.
- **R-5. Время сборки:** release-воркспейс в `target/staging-local` + Linux-сборка guard (S6) — минуты и несколько GiB диска (сейчас свободно 194 GiB); `--no-build` для повторов; `CARGO_BUILD_JOBS=4` в rust-образе.
- **R-6. `ps eww` на macOS** показывает env только своих процессов — достаточно (процессы стенда — наши); на Linux (5-04) — `/proc/<pid>/environ`.
- **R-7. Конфликты с 4-04** в `deploy.rs`, `release_features.py`, `live_stack.py` (4-04 S15 добавляет свою live-сборку `target/live-fake`) — правило D-1 4-04 «кто первый, тот вводит», второй ребейзит на готовую форму.

