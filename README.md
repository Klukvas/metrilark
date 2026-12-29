# Metrilark

Публичный SaaS веб-аналитики и событий внутри приложений: backend на Rust, кабинет на Next.js, PostgreSQL для управляющих данных, ClickHouse для событий.

**Статус.** Проверка релиза выполнена локально, размещение готовится. В кабинете доступны проекты, отчёты, цели, воронки и диагностика. [Последние проверки](docs/plans/stage-4/recovery-2026-12-19.md) · [Восстановление](docs/plans/stage-4/recovery-2026-12-18.md) · [Решения владельца](docs/plans/owner-actions.md).

## С чего начать

| Кто вы | Что читать |
| --- | --- |
| Любой новый участник | [Глоссарий](docs/glossary.md), затем [обзор архитектуры](docs/architecture/overview.md) |
| Архитектор | [Реестр ADR](docs/adr/README.md), [конверт нагрузки](docs/architecture/capacity.md), [модель данных](docs/architecture/data-model.md), [threat model](docs/architecture/threat-model.md) |
| Backend / SDK | [Контракты](docs/contracts/README.md): схема события, OpenAPI, словарь метрик |
| Frontend / дизайн | Раздел «Фронтенд и UI UX» в [плане](production-saas-plan.md#фронтенд-и-ui-ux) |
| QA | Раздел «Обязательные проверки запуска» в [плане](production-saas-plan.md#обязательные-проверки-запуска) |

Полная карта документов: [docs/README.md](docs/README.md).

## Исходные документы

- [План разработки, редакция 2](production-saas-plan.md) — требования, границы релиза, этапы. Источник истины для всего, что ещё не вынесено в `docs/`.
- [Отчёт ревью плана](production-saas-review.md)
- [Исследование Plausible](plausible-research.md)

## Локальная разработка

Ниже описан запуск серверных процессов и их зависимостей. Для просмотра кабинета на демонстрационных данных см. [инструкции frontend](frontend/README.md).

### Что нужно

| Инструмент | Версия | Откуда |
| --- | --- | --- |
| Rust | 1.99.1, закреплён в `rust-toolchain.toml` | `brew install rustup`, затем `rustup` ставит нужную версию сам при первой сборке |
| Docker с Compose | Compose 5.7 по [ADR-0009](docs/adr/0009-tech-stack-hosting.md), подойдёт и v2 | Docker Desktop |

`rustup` из Homebrew не попадает в `PATH` сам: добавьте `/opt/homebrew/opt/rustup/bin` и `~/.cargo/bin`.

### Первый запуск

```bash
cp .env.example .env
```

Впишите в `.env` пароли и ключи Garage. Берите только буквы и цифры, например вывод `openssl rand -hex 16`: compose и `source .env` по-разному понимают `$`, `#`, кавычки и пробелы, и база с приложением получат разные пароли. PostgreSQL берёт пароль только при первой инициализации тома, поэтому после смены паролей пересоздайте тома (`down -v`, данные пропадут). Затем:

```bash
docker compose -f docker-compose.dev.yml up -d --wait
```

```bash
set -a; source .env; set +a
```

```bash
cargo run --bin api
```

`ingest` и `worker` запускаются так же. Все порты слушают только `127.0.0.1`. Обоим нужен журнал: поднимите профиль `journal` (ниже), иначе `ingest` отвечает 503 на любой запрос.

| Сервис | Адрес | Зачем |
| --- | --- | --- |
| `api` | `:8080`, ops `:9180` | Control и query API |
| `ingest` | `:8081`, ops `:9181` | Приём событий |
| `worker` | ops `:9182` | Обработка журнала |
| `salt-rotator` | ops `:9183` | Ротация соли посетителей ([ADR-0005](docs/adr/0005-visitor-identification.md) п. 3). Это бинарник `worker`, запущенный под именем `salt-rotator` (символьная ссылка); работает рядом с `worker` на том же узле |
| control-pg | `:5432` | PostgreSQL 18.6, управляющие данные |
| journal-pg | `:5433` | PostgreSQL 18.6, журнал приёма; профиль `journal`, primary с синхронной репликой ([ADR-0001](docs/adr/0001-durable-ingestion-log.md)) |
| journal-pg-standby | `:5434` | Профиль `journal`, синхронная реплика primary |
| journal-guard, journal-guard-standby | без host-портов | Профиль `journal`, по одному guard на каждом узле |
| ClickHouse | `:8123` | 26.8, HTTP. Другой порт — `METRILARK_DEV_CLICKHOUSE_PORT` вместе с `METRILARK__CLICKHOUSE__URL` |
| Mailpit | SMTP `:1025`, UI `:8025` | Письма в разработке |
| Garage | S3 `http://127.0.0.1:3900`, регион `garage` | Локальный S3 вместо Hetzner Object Storage ([ADR-0009](docs/adr/0009-tech-stack-hosting.md)). После первого `up` выполните `scripts/dev/garage-init.sh`: он создаст раскладку, ключ из `.env` и бакеты `exports` и `backups`. Versioning и Object Lock Garage не поддерживает |
| Caddy | `https://app.metrilark.localhost:8443`, `https://ingest.metrilark.localhost:8443`; HTTP `:8088` | Заголовки, CORS и маршруты по [ADR-0010](docs/adr/0010-http-headers-cors.md); проксирует в процессы на хосте. Сертификат от локального CA Caddy, браузер его не знает — `curl -k` |

Обычный `docker compose -f docker-compose.dev.yml up` не запускает профиль `journal`. Для пары PostgreSQL и двух guard включите `--profile journal`; `journal-sampler-auth` проверяет только собственные login/settings и не запускает ingestion или фоновые runtime loops.

Задания журнала запускают сами процессы:

- **`ingest`** в каждом экземпляре ведёт sampler бюджетов под ролью `budget_sampler`; лидер среди них пишет снимок бюджетов, без которого приём отвечает 503. Без `METRILARK__JOURNAL_SAMPLER__INSTANCE_ID` и `METRILARK__JOURNAL_SAMPLER__VOLUME_BYTES` процесс не стартует.
- **`worker`** под ролью `journal_maint` создаёт партиции на 72 часа вперёд и ведёт очистку. Режим задаёт `METRILARK__JOURNAL_MAINT__ROUNDS`, значения по умолчанию нет. `forward_only` отключает раунды удаления ключей. Он разрешён для разработки и тестов, а также временно для `staging-local`. Для `enabled` укажите локальные слоты, настройте подключение к резервному журналу и сокет службы проверки на узле. Требования к конфигурации проверяются [при запуске](crates/worker/src/main.rs).

У кластера журнала два вида учётных записей. Суперпользователь — он же учётная запись миграций — задаётся для compose переменными `METRILARK_DEV_JOURNAL_ADMIN_USER` (по умолчанию `metrilark`) и `METRILARK_DEV_JOURNAL_ADMIN_PASSWORD`; по TCP его не пускают. Процессы входят под рабочими ролями из секций `METRILARK__JOURNAL_DB__*` (`ingest_writer`), `METRILARK__JOURNAL_SAMPLER_DB__*` и `METRILARK__JOURNAL_MAINT_DB__*`; dev compose доверяет им без пароля, поэтому пароль в `.env` должен быть просто непустым.

Caddyfile один на все среды: [`config/caddy/Caddyfile`](config/caddy/Caddyfile). Различия задаются переменными, их список — в начале файла. `METRILARK_ENV` обязательна: она выбирает TLS и HSTS, а без неё Caddy не стартует. Для `staging` и `production` нужен сниппет `tls_dns` (DNS-01), он появится в 4-09. Для загрузки трекера по `/js/script.js` нужны [файлы SDK](sdk/), для страниц кабинета — запущенный [frontend](frontend/README.md).

Caddy в контейнере ходит к процессам через `host.docker.internal`. Docker Desktop на macOS пробрасывает это имя на `127.0.0.1` хоста. На Linux это адрес моста Docker, поэтому процессы должны слушать не только loopback. `scripts/ci.sh` на Linux так их и запускает (`0.0.0.0`): CI-машина одноразовая. Адреса upstream Caddy задаются переменными `METRILARK_*_UPSTREAM*` и `METRILARK_*_OPS_PORT` из compose.

У каждого процесса на ops-порту есть:
- `GET /healthz` — процесс жив; зависимости не опрашиваются;
- `GET /readyz` — `SELECT 1` в каждую зависимость, которую процесс использует. Ответ 200 или 503 с перечнем проверок; причина отказа пишется только в лог.

Ops-порт отделён от публичного, чтобы маршрут Caddy на весь хост (`ingest.`) не открывал имена зависимостей. Caddy сам проверяет `/readyz` на ops-порту и не шлёт трафик в неготовый процесс.

`request_id` в логах Rust берётся из заголовка `X-Request-Id`, который ставит Caddy (ADR-0010 §2). У запроса напрямую в процесс, мимо Caddy, он пустой.

### Конфигурация

Значения по умолчанию лежат в [`config/default.toml`](config/default.toml). Любое из них переопределяется переменной `METRILARK__<РАЗДЕЛ>__<КЛЮЧ>`, например `METRILARK__CONTROL_DB__PORT=6543`.

Конфигурация проверяется при старте. Процесс останавливается с кодом 78, если:
- ключ неизвестен;
- значение неверно;
- у используемой базы нет секрета; пустое значение считается отсутствующим;
- `RUST_LOG` не разбирается.

В сообщении указан ключ, значение секрета не выводится.

Секреты в развёрнутых средах читаются из файлов: `*_PASSWORD_FILE`. Переменная `*_PASSWORD` — только для локальной разработки, задавать обе нельзя. Формат логов — JSON; `METRILARK__LOG__FORMAT=pretty` для терминала. Уровень логов задаёт `RUST_LOG`, по умолчанию `info`.

По SIGTERM процесс перестаёт принимать соединения и даёт текущим запросам 8 секунд, потом выходит с кодом 0.

### Проверки

Обычный прогон, его же вызывает задание `ci` в GitHub Actions, укладывается в 10 минут и обязательно выполняет `postgres-schema` и `journal-schema`: миграции журнала на настоящем PostgreSQL, точный аудит ACL и три канонических красных контроля (grant, membership, overload). Запрещённый grant или сломанная миграция журнала делают его красным. Тяжёлый `journal-live` — сначала `ingest` и `worker` процессами на пустом двухузловом журнале, затем все 108 красных контролей, SQL fixtures, S6 и E2, E3 → E4 → E6 → E7 (в E3 — настоящий `ingest` на настоящих базах), E5, набор совместного запуска и E8 на dev compose, около 50 минут — до первой выкатки на сервер сам не включается: обычный прогон только сообщает, что ветка трогает пути журнала или бинарники `ingest` и `worker`. Запустить его отдельно — `scripts/ci.sh --only journal-live`; вернуть автоматическое включение — `JOURNAL_LIVE_AUTO=1` в `scripts/ci/lib.sh`. `--full` запускает все живые ворота. Шаг `frontend` (линт, типы, тесты, сборки, Playwright e2e в закреплённом образе, `pnpm audit`) локально ждёт `--full`, но GitHub гоняет его отдельным заданием `frontend` (`scripts/ci.sh --only frontend`) на каждый push в `main` и каждый pull request; красное задание блокирует выкатку. `--only` и `--skip` помечают сводку как частичную. Свидетельство завершённых шагов журнала сохраняется в `target/ci/evidence/journal-schema.json` и `journal-live.json`, путь и SHA-256 печатаются в выводе; тест собранного стека в `journal-live.json` не учтён, но при его отказе шаг завершается раньше записи файла:

```bash
scripts/ci.sh
scripts/ci.sh --full
```

Сначала один раз поставьте закреплённые инструменты (cargo-nextest 0.9.151 и cargo-deny 0.20.2). Ещё понадобятся Node 24 для `npx @redocly/cli`, Python 3.11+ и Docker:

```bash
scripts/ci/install-tools.sh
```

Короткий прогон на прогретом кеше занимает около пяти минут; потолок — 10. Сервисы скрипт поднимает в своём compose-проекте `metrilark-ci`: у него свои порты (25432, 28123, 28443 и т. д.), одноразовые пароли и тома, которые в конце удаляются. Ваши контейнеры и данные разработки CI не трогает, поэтому можно держать их запущенными.

- `scripts/ci.sh --list` — список шагов.
- `--only a,b` и `--skip a,b` — запустить часть.
- `--keep-services` — оставить контейнеры CI после прогона, переменные будут в `target/ci/ci.env`.

Отдельный шаг `live-e2e` после `frontend` собирает обычный Next (без моков) и Rust API, затем запускает общую auth/management-проверку через настоящий Caddy, Mailpit, PostgreSQL, Garage и ClickHouse. Он использует свой стек с меткой `metrilark.live.stack`, свободные loopback-порты вне dev/CI-набора и одноразовые тома; compose-проект `metrilark-ci` ему не нужен. Состояние и логи находятся в уникальном каталоге `target/ci/live-e2e-*`; после завершения, ошибки или Ctrl-C собственные контейнеры, процессы и тома удаляются. После успешного прогона удаляются и собственные логи; при ошибке или прерывании логи API/Next и stdout/stderr каждого собственного контейнера сохраняются в `logs/`, а путь печатается в конце. Повторная очистка сохранённые логи не удаляет; чужие файлы сохраняются и не меняют итоговый статус шага. `--keep-services` этот стек не сохраняет. Нужны запущенный Docker Desktop, закреплённый `pnpm` из `frontend/package.json` и заранее установленный Chromium (`cd frontend && pnpm exec playwright install chromium`). Шаг сам браузер не скачивает. На Linux он явно пропускается с причиной: поддержка живого стека на Linux относится к 5-04. Docker-free проверки безопасности стека входят в `ci-lib`.

Отложенный шаг `restore-live` (только `--full` или `--only restore-live`) гоняет живые тесты шага 9 восстановления, которые `integration` запустить не может: им нужна сборка с `metrilark-ops/test-hooks`, одноразовые пары PostgreSQL и изолированный Linux-контейнер, где тест работает от root. Шаг по очереди запускает режимы запускателей из `scripts/dev` по таблице `MODES` в `scripts/ci/restore_live.py` (`python3 -I scripts/ci/restore_live.py --list`), печатает итог каждого и падает, если упал, не уложился в свой срок или оставил контейнер хотя бы один режим. Контейнеры режимов помечены `metrilark.restore-live`, оставленные шаг удаляет. Шаг `integration` исключает ровно эти тесты (`restore_live.py --integration-filter`), а `scripts/ci/tests/integration_orphans_test.py` проверяет, что каждое имя действительно вызывает запускатель режима. Для режима `services-openssh` нужен заранее собранный локальный образ из `scripts/dev/restore_openssh.py`. Нужны закешированные образы и зависимости Cargo: запускатели работают без сети.

Шаги `sdk-server-ts` и `sdk-browser` входят в обычный прогон и вместе занимают около минуты: lint, типы, тесты, сборка и `pnpm audit` каждого SDK, у трекера ещё бюджет бандла и Playwright против своего мока на `localhost:3184/3185`. Нужен закреплённый `pnpm` (`corepack enable`) и заранее установленный Chromium (`cd sdk/browser && pnpm exec playwright install chromium`); тесты серверного SDK используют `python3` и `openssl`. Контрактные тесты против настоящего ingestion в шаг не входят (2-32).

Локальный MCP-сервер [`sdk/mcp`](sdk/mcp/README.md) даёт ассистенту (Claude Code, Claude Desktop) читать отчёты по токену чтения; его проверяет шаг `sdk-mcp` обычного прогона.

Шаг, которому пока нечего проверять, пропускается с причиной и включается сам, когда появляется предмет:
- `frontend` ждёт `frontend/`;
- `get-safety`, `response-schemas` и `schemathesis` ждут маршрутов API;
- `compat` ждёт `migrations/`.

Шаг, который включился, но ещё не дописан, падает с подсказкой, а не проходит молча. Строки `known` в выводе — известные отклонения от ADR, которые ждут решения; новое отклонение того же рода роняет шаг. Одновременно на машине идёт только один прогон: проект и порты общие для всех worktree. Изменения `event.schema.json`, `payload_format`, `mapping_v` и `cleaner_version` требуют метку `release:…` у PR, локально — `CI_RELEASE_LABEL=release:…`.

Отдельные команды для быстрой проверки:

```bash
cargo fmt --check
```

```bash
cargo clippy --workspace --all-targets --locked -- -D warnings
```

```bash
cargo nextest run --workspace --locked
```

Тесты против живых баз помечены `#[ignore]`. Чтобы их запустить, поднимите compose, загрузите `.env` и выполните:

```bash
cargo nextest run --workspace --locked --run-ignored ignored-only
```

Остановить контейнеры, сохранив данные:

```bash
docker compose -f docker-compose.dev.yml down
```

Флаг `-v` дополнительно удаляет тома с данными.
