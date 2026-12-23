# Предложение нарезки 4-09

Дата: **2026-12-16**. База — `main` `5557ed280`. Ветка тикета — `t/4-09` (срезы `t/4-09-sN`).

Статус документа: **черновик исполнителя**. Карточек не создаёт, статусы не меняет. Решения D-… — рекомендации; принимает координатор (пет-режим), кроме пунктов раздела «Что нужно от владельца».

**Условие входа.** 4-09 зависит от 0-02 (done) и 4-08 (в работе: S1, S3, S4, S5 влиты). От 4-08 нужны профиль наблюдаемости стенда и prod-лимиты (`ops/observability/prod/`, 4-08 S2 и D-10) — на них опирается только S12. От 4-07 нужны расписания копий (S7–S9) и адаптер standby (S19) — на них опираются S13 и снятие `forward_only` в S10. Остальные срезы идут сразу.

Нормативный источник — [карточка 4-09](../../backlog/stage-4.md#4-09-infrastructure-as-code-для-staging-и-production): «Готово, когда» (четыре шага CI), «Требования», передачи 2-28, 2-30, 2-32, 2-33, 2-34, решение 4-14 S4. Контракты:
- [ADR-0009](../../adr/0009-tech-stack-hosting.md): «Инфраструктура и эксплуатация», «Рекомендация хостинга (O-1)», раскладка памяти второго узла;
- [ADR-0008](../../adr/0008-retention-backup-restore.md) пп. 7, 8, 15 (бакеты, lock, lifecycle, ключи, ВМ учений);
- ADR-0001 §2–3, §10–11 (журнал, LV 40 ГиБ, WireGuard, heartbeat); ADR-0005 п. 3 (снимки выключены); ADR-0010 п. 6 (HSTS);
- [operations](../../operations/README.md#выкат-откат-и-совместимость-версий): порядок выката и отката;
- `decisions.md`: секреты worker только файлами (`decisions.md:404`), `exports` не цель копирования и с правилом `Expiration` 7 сут (`decisions.md:329`);
- owner-actions: K-1, K-2, K-3, K-5…K-10, R-8, R-12, R-13.

## Что уже есть и не переписывается

Проверено по `main` `5557ed280`.

- **Нет `infra/`, `deploy/main.yml`, `deploy/secondary.yml`, `scripts/release.sh`.** Нет Dockerfile ни для одного бинарника приложения: стенд 4-14 запускает Rust и Next.js процессами macOS (4-14 D-1). Есть только образы `deploy/local-staging/clickhouse-backup/Dockerfile` и `scripts/ci/pgbackrest/Dockerfile`.
- **Локальной `tofu` нет.** SOPS 3.13.3 и age 1.3.2 скачиваются и сверяются по sha256 в `scripts/ci/versions.sh:8-17` — по этому образцу закрепляется OpenTofu.
- **SOPS.** `.sops.yaml` — одно правило, только для `deploy/secrets/staging-local.enc.env` (получатель стенда). Правил staging и production нет: нужны получатели K-1.
- **`.gitignore`** не закрывает `*.tfstate*`, `*.tfplan`, `.terraform/`.
- **Настройки сервисов стенда** — эталон для развёртывания: `scripts/dev/stand_services.py` (`api_settings`, `ingest_settings`, `worker_settings:390-411`, `salt_rotator_settings`). Все пароли и ключи там — `*_FILE`/`__FILE`.
- **Роли и пароли стенда.** `scripts/dev/stand_secrets.py:33-40` `CONTROL_ROLES` — шесть логинов control plane; `cp_deletion_runner` нет (R-13, follow-up ждёт секрета). `COMPOSE_SECRETS` и `OPERATOR_SECRETS` (`stand_services.py:113-129`).
- **ClickHouse.** `config/clickhouse/users.xml` берёт пароли из `from_env="METRILARK_DEV_*"` (`:115-256`) — для prod не годится (D-6).
- **Журнал.** `replicator` и `monitor` — `NOLOGIN` (`migrations/journal/202611160001_journal_schema.up.sql:23-24`). На стенде репликация идёт под `postgres` с `trust` (`deploy/local-staging/journal-primary-init.sh:9`). Роли репликации control plane нет вовсе.
- **Gate fake-провайдера.** `DeployEnv::allows_fake_providers` (`crates/core/src/deploy.rs:43-48`) — только `test` и `staging-local`. Настоящий staging без fake (риск Р-4).
- **`forward_only`.** Временный допуск только в `staging-local`; в staging и production worker не стартует до адаптера standby (4-07 S19, ещё не влит).

### Инвентарь логинов и секретов (основа S2, S9, S10, S16)

| Процесс, узел | Логины (секция настроек → роль) | Секреты-файлы |
| --- | --- | --- |
| `api` (основной) | `CONTROL_DB` → `cp_api`; `CLICKHOUSE`, `CLICKHOUSE_QUERY` → `query_ro` | пароли; `AUTH__MASTER`, `PEPPER`, `SUPPRESSION_KEY` (K-9), `AUTH__SMTP__USERNAME/PASSWORD` (O-3); S3 `EXPORTS`, `LIFECYCLE_COPY`; ключи биллинга (O-4) |
| `ingest` ×2 (по одному на узел) | `CONTROL_DB` → `cp_ingest`; `JOURNAL_DB` → `ingest_writer`; `JOURNAL_SAMPLER_DB` → `budget_sampler` | пароли; `INGEST__FINGERPRINT_KEY_FILE` |
| `worker` (основной; standby — второй) | `CONTROL_DB` → `cp_janitor`; `COLLECTOR_DB` → `cp_collector`; `LEDGER_DB` → `ledger_writer`; **`DELETION_RUNNER_DB` → `cp_deletion_runner`**; `JOURNAL_MAINT_DB` и `_STANDBY_DB` → `journal_maint`; `JOURNAL_WORKER_DB` → `worker_reader`; `JOURNAL_LEDGER_DB` → `ledger_journal`; `CLICKHOUSE` → `worker`; `CLICKHOUSE_BUILDER` → `builder`; **`CLICKHOUSE_MAINT` → `maint`** (R-8) | пароли; S3 **`EXPORTS`**, **`LIFECYCLE_COPY`** (без DELETE, K-7), `LEDGER_ARCHIVE` (4-07 S9) — все файлами (`decisions.md:404`) |
| `salt-rotator` (основной) | `CONTROL_DB` → `salt_rotator` | пароль |
| `journal-guard` ×2 | `journal_guard` | пароль или peer-сокет (S8) |
| Реплики | journal `replicator` (сейчас NOLOGIN), роль репликации control plane (нет) | пароли — S9\* |
| `postgres_exporter` | journal/control `monitor` (сейчас NOLOGIN) — если 4-08 не активирует | S9\* |
| ClickHouse-сервер | хеши паролей `worker`, `builder`, `query_ro`, `maint`, `reprocess`, `backup`, `metrilark` | `users.d/` из SOPS (D-6) |
| Копии (4-07) | ClickHouse `backup`; pgBackRest | шифр `repo1`/`repo2` (K-5), публичный `age` копий ClickHouse (K-2), S3-ключи проекта `backup` и `repo2` |
| Наблюдаемость (4-08) | — | пароль админа Grafana, SMTP алертов, ключ API отказов (R-12) |
| **Только хост оператора** | `cp_operator_cli`, `cp_failover`, `cp_restore` (K-6), journal `failover`, `journal_operator`, ClickHouse `metrilark`, админы control-pg и journal | не попадают на узлы |
| Не приложения | WireGuard (на узле), dropbear-ключ, LUKS (K-3), ключи Tang (не копируются), токены OpenTofu и DNS (K-10) | только оператор и офлайн |

`cp_readonly` (LOGIN, только SELECT) никем из сервисов не используется — в развёртывание не входит, пока не появится потребитель.

## Принципы нарезки

S1…S17 — локальные обозначения. Срез — 300–900 изменённых строк. По режиму владельца 2026-12-16 на срезе идут только секундные офлайн-проверки своей зоны: шаги `infra-*`, `release-order`, `tofu validate`, `shellcheck`, `docker compose config -q`. Полный CI — один раз перед production.

1. **Риск первым.** S1 выясняет, проходит ли `tofu plan -refresh=false` с токеном-заглушкой. От ответа зависит вход `infra-policy`: JSON `plan` или запасной путь карточки (`validate` плюс отрисованные файлы, проверка по `plan` уходит в 6-01, находка B2-20).
2. **Каждое правило — вместе с тем, что оно проверяет.** Каркас шага `infra-policy` появляется в S3, а правила добавляют срезы, которые вводят ресурс или сервис. У каждого правила есть отрицательный пример в тестах шага. Ослаблять проверки нельзя.
3. **Ни одного обращения к провайдеру.** Нет `apply`, `import`, `refresh` и настоящих токенов (O-1, O-9). Значения сред (домены, адреса, размеры) — заглушки вида `*.invalid` и документационные адреса RFC 5737; `infra-parity` разрешает им различаться только по allowlist.
4. **Staging и production — отдельно всё:** корни OpenTofu, state, получатели age, проекты Hetzner (ключ S3 действует на весь проект, ADR-0008 п. 7), токены.
5. **Секреты только файлами.** В отрисованной конфигурации развёрнутой среды нет ни одного пароля или ключа в `environment:`. Правило `infra-policy` проверяет это по всем сервисам, а не по списку.
6. **Новые LOGIN-роли и `pg_hba` — отдельный срез владельца** (S9\*), как пакеты R-1…R-4.
7. **Стенд не трогается.** `deploy/local-staging*`, `deploy/local-staging/secrets.keys` и `staging-local.enc.env` срезы 4-09 не меняют. Follow-up R-13 — отдельно, после секрета.

Метки: **[без владельца]** — срез меняет только файлы репозитория и проверяется локально; **\*** — нужно одобрение или данные владельца.

## Срезы и порядок

```
каркас:       S1 → S2 ; S1 → S3, S4, S5
узлы:         S1 → S6 → S8 ; S7 ; S6+S7+S8 → S10 ; S8 → S9* ; S6+S5 → S11 ; S6+4-08(S2) → S12 ; S6 → S13
выкат:        S7+S10 → S14 ; S4+S14 → S15 ; S2 → S16*
закрытие:     S1…S15 → S17 (S9*, S16* — если одобрены; иначе зафиксированы как открытые)
* — требует владельца
```

### Группа «каркас и риск»

### S1 — OpenTofu: закрепление версии, два корня, проба `plan` без API (первый срез) [без владельца]

- **Файлы:**
  - `infra/.opentofu-version`, `infra/tofu.sh` — скачивание и сверка sha256 по платформам, как SOPS в `scripts/ci/versions.sh`; кеш провайдеров вне репозитория (`TF_PLUGIN_CACHE_DIR`);
  - `infra/envs/staging/`, `infra/envs/production/` — `versions.tf` (`required_version` точно, провайдеры `hetznercloud/hcloud` и `hashicorp/aws` для S3 по точной версии), `providers.tf` (S3 с `skip_credentials_validation`, `skip_requesting_account_id`, `skip_metadata_api_check`, path-style), пустой `main.tf`;
  - `.terraform.lock.hcl` обоих корней с хешами `linux_amd64` и `darwin_arm64`;
  - backend `local`, путь state вне репозитория (D-7);
  - `.gitignore`: `*.tfstate*`, `*.tfplan`, `.terraform/`, `build/infra/`.
- **Тесты:** `tofu_validate_both_envs`; `tofu_plan_without_provider_api` — `plan -refresh=false -out` с `HCLOUD_TOKEN` из 64 нулей и фиктивными ключами S3 при выключенной сети к API; результат и вывод записываются в отчёт.
- **Если `plan` без API невозможен:** `infra-policy` работает по `tofu validate` и отрисованным файлам, проверка по `plan` переходит в 6-01 (B2-20); решение записывается в `decisions.md` и ADR-0009.
- **Объём:** ~250–350.
- **Зависит от:** —.
- **Параллельно:** S7.

### S2 — манифест секретов сред и шаг `infra-secrets` [без владельца]

- **Файлы:**
  - `deploy/secrets/manifest.toml` — имя секрета, вид (`hex`, `raw`, `password`), узлы и сервисы-получатели, путь в `/etc/metrilark/secrets/`, `operator_only`; строится по инвентарю выше. Значений нет;
  - `scripts/ci/infra_secrets.py` + регистрация в `scripts/ci/steps.sh`.
- **Тесты (шаг `infra-secrets`, у каждого правила отрицательный пример):**
  - в `infra/` и `deploy/secrets/` нет файла секретов без метаданных SOPS;
  - нет строки, похожей на ключ (age, `AGE-SECRET-KEY-`, PEM, токен Hetzner из 64 символов, AWS-подобный ключ, `password = "…"`);
  - `.gitignore` закрывает `*.tfstate*`, `*.tfplan`, `.terraform/`;
  - каждый `*_FILE` отрисованной конфигурации (после S10) есть в манифесте, а секрет `operator_only` не попадает ни на один узел.
- **Объём:** ~300–400.
- **Зависит от:** S1.

### Группа «ресурсы провайдера (OpenTofu)»

### S3 — Cloud: серверы, Firewall, cloud-init, ВМ учений; каркас `infra-policy` [без владельца]

- **Файлы:**
  - `infra/modules/cloud_node/` — `hcloud_server` с `backups = false`, без `hcloud_snapshot`, `user_data` из шаблона cloud-init (S13), `hcloud_primary_ip`;
  - `infra/modules/firewall/` — deny по умолчанию; 80/443; SSH только с адреса оператора; UDP WireGuard только между узлами; порт Tang только с публичного IPv4 основного узла;
  - `infra/modules/drill_vm/` — CCX33 `count = var.drill ? 1 : 0`, том данных под LUKS, без бэкапов и снимков; срок ≤ 24 ч — метка и правило runbook (S-18);
  - корни: staging — оба узла Cloud (D-2); production — CX43 HEL1 (второй узел) и адрес AX42 как входная переменная (D-3); `infra/envs/production/robot-firewall.json` — правила Robot для AX42 как данные;
  - `scripts/ci/infra_policy.py` (каркас: вход `plan` JSON или запасной путь S1) + регистрация шага.
- **Правила `infra-policy`:** снимки и автобэкапы провайдера выключены у всех серверов, включая ВМ учений; нет ресурсов снимков; Firewall не открывает базы, Grafana, Prometheus, Loki наружу; Tang — только с IPv4 основного узла.
- **Объём:** ~600–800.
- **Зависит от:** S1.
- **Параллельно:** S4, S5, S6.

### S4 — Object Storage: `pg`, `ch`, `exports`, бакет доказательств, `repo2` [без владельца]

- **Файлы:** `infra/modules/buckets/` (провайдер S3 с эндпоинтом переменной: Hetzner FSN1, второй провайдер или запасной NBG1 по ADR-0008 п. 7); корни обеих сред.
  - проект `backup`: `pg` — versioning, Object Lock COMPLIANCE 14 дн, `NoncurrentVersionExpiration` 1; `ch` — COMPLIANCE 8 дн, страховочное `Expiration` 22, `NoncurrentVersionExpiration` 1; `ExpiredObjectDeleteMarker`;
  - проект `exports`: `exports` — **без versioning и lock**, только `Expiration` 7 дн;
  - доказательства (O-13): префиксы `registry/`, `lifecycle/`, `manifests/`, `ledger/`, `sops/` с COMPLIANCE 400 дн; `repo2` — COMPLIANCE 14 дн.
- **Правила `infra-policy`:** у `exports` versioning и lock выключены, правило `Expiration` 7 дн есть; у `pg` и `ch` включены с COMPLIANCE и сроками таблицы; ни одна цель копирования (pgBackRest, обёртка ClickHouse) не указывает на `exports` (`decisions.md:329`).
- **Объём:** ~400–550.
- **Зависит от:** S1.
- **Риск Р-2:** совместимость провайдера `aws` с Hetzner Object Storage на `apply` здесь не проверить — 6-01.

### S5 — DNS: зона, записи, токен одной зоны [без владельца; провайдер — O-2]

- **Файлы:** `infra/modules/dns/` с провайдером по D-4; записи: две A (и AAAA) `ingest.` на оба узла, кабинет и `/api` на основной, поддомен страницы статуса (4-08), CAA; TTL `ingest.` короткий для перебора адресов.
- **Тесты:** `tofu validate`; правило `infra-policy`: у `ingest.` ровно две A-записи на разные узлы.
- **Объём:** ~200–300.
- **Зависит от:** S1.
- **Если O-2 выберет другого провайдера:** меняются модуль и DNS-модуль Caddy (S11), ~100–200 строк.

### Группа «узлы (Compose и шаблоны)»

### S6 — отрисовка сред и шаг `infra-parity` [без владельца]

- **Файлы:**
  - `infra/render.py` (stdlib) — значения среды `infra/envs/<env>/values.toml` → `build/infra/<env>/{main,secondary}/`: `docker compose config --format json` по `deploy/*.yml` и шаблоны `infra/templates/` (`string.Template`: Caddyfile, `pg_hba.conf`, `users.d/`, nftables, WireGuard, cloud-init, systemd);
  - `infra/parity-allowlist.yml` — домены, адреса, размеры и `mem_limit`, HSTS, получатели age, имена бакетов;
  - `scripts/ci/infra_parity.py` + регистрация шага.
- **Тесты (шаг `infra-parity`):** отрисовка staging и production и сравнение по каждому файлу; любое расхождение вне allowlist — отказ; отрицательные примеры: лишний сервис в одной среде, другой `cap_drop`, другой порядок `depends_on`.
- **Объём:** ~400–500.
- **Зависит от:** S1.

### S7 — образы приложений [без владельца]

- **Файлы:** `deploy/images/rust.Dockerfile` (готовый бинарник `x86_64-unknown-linux-gnu` из cargo-zigbuild, `buildx --platform linux/amd64` только упаковывает; non-root, distroless или slim по digest); `deploy/images/web.Dockerfile` (Next.js standalone); `scripts/ci/versions.sh` (digest базовых образов, версия cargo-zigbuild).
  - один образ Rust на бинарники `api`, `ingest`, `worker` (он же `salt-rotator`), `metrilark`, `journal_init`; journal-guard — по образу dev-compose.
  - сборка без `fake-providers` для staging и production (gate `allows_fake_providers`).
- **Тесты:** `image_runs_as_non_root`; `image_has_no_fake_providers_feature`; `image_platform_is_linux_amd64`. Сборка — разовая, локально; в узкие проверки среза не входит.
- **Объём:** ~250–350.
- **Зависит от:** —.
- **Диск:** перед сборкой `df -h /`; образы и кеш zigbuild удаляются после проверки.

### S8 — `deploy/main.yml` и `deploy/secondary.yml`: базы, журнал, ClickHouse [без владельца]

- **Файлы:** оба compose-файла (сервисы данных), `infra/templates/` для `postgresql.conf`, `pg_hba.conf`, `users.d/`, ClickHouse `server.xml`-перекрытий.
  - control-pg: primary на основном, физическая реплика на втором; логи без данных (`log_parameter_max_length = 0` и др., 0-17);
  - `journal-pg`: primary и синхронный standby, порт слушает **только адрес WireGuard**, данные на LV 40 ГиБ (`/srv/journal`, S13); `journal-guard` на обоих узлах;
  - ClickHouse 26.8: `users.d/` без сети `::/0` у `metrilark`; пароли — хешами из SOPS (D-6);
  - у всех контейнеров `read_only`, `cap_drop: ALL`, `no-new-privileges`, `ulimits.core: 0`, `mem_limit` по раскладкам ADR-0009.
- **Правила `infra-policy`:** `journal-pg` слушает только WG-адрес; у контейнеров `cap_drop: ALL` и `no-new-privileges`; `mem_limit` у всех; ни один сервис не получает пароль ClickHouse `metrilark`, у него нет `::/0` в `users.xml` (B2-5).
- **Объём:** ~700–900.
- **Зависит от:** S6.
- **Репликация до S9\*:** шаблоны используют имена ролей S9\*; без одобрения реплики не описаны полностью, а правило «репликация только с WG-IP» стоит с пометкой «ждёт S9».

### S9\* — роли репликации и мониторинга, `pg_hba` production (требует владельца)

- **Файлы:** миграция journal: `replicator` → LOGIN, вход только с WG-IP standby; миграция control plane: новая роль репликации (`cp_replicator`, REPLICATION, NOINHERIT, без грантов на таблицы); `monitor` → LOGIN для `postgres_exporter`, если 4-08 его не активирует; `journal_policy.json`, `cp_policy.json`, `cp_behavior.py`; шаблоны `pg_hba` обеих сред (адреса WireGuard, хост оператора для `cp_failover`/`cp_restore`/`journal_operator`).
- **Тесты:** policy-проверки ролей; `replicator_login_only_from_wireguard` (отрицательный — вход с другого адреса); up→down→up.
- **Объём:** ~300–450.
- **Зависит от:** S8.
- **Почему владелец:** новые LOGIN-роли и роль с REPLICATION, правка policy и checker-ов (как R-1/R-2).

### S10 — приложения на узлах: api, ingest ×2, worker ×2, salt-rotator, web [без владельца]

- **Файлы:** сервисы приложений в `deploy/main.yml` и `deploy/secondary.yml`; `infra/envs/<env>/values.toml`.
  - настройки — те же ключи, что у стенда в `stand_services.py`; все секреты — `*_FILE` из `/etc/metrilark/secrets/` (compose `secrets:`), включая `EXPORTS`, `LIFECYCLE_COPY`, `LEDGER_ARCHIVE`, `DELETION_RUNNER_DB`, `CLICKHOUSE_MAINT`;
  - `METRILARK__ENV` = `staging` или `production` у каждого сервиса; у `ingest` разные `JOURNAL_SAMPLER__INSTANCE_ID`, `INGEST__JOURNAL_EPOCH`, `CONTROL_DB__MAX_CONNECTIONS` ≥ 3, `budget_sampler` из файла;
  - `JOURNAL_MAINT__ROUNDS = enabled`. Пока 4-07 S19 не влит, worker в staging и production не стартует — это записанный блокер, а не повод разрешить `forward_only`;
  - бинарник и его конфигурация выкатываются и откатываются вместе (2-32).
  - **worker на втором узле** (решение 4-07 S19, вариант B, `decisions.md`): фаза Standby раунда жизненного цикла журнала идёт локально у standby-слота, результат пишется в primary по WireGuard под тем же `journal_maint`; новых секретов нет. Почему в S10: без этого worker фаза Standby не исполняется нигде, а B отверг SSH-адаптер и новый сетевой endpoint. Правило `standby-worker`: worker есть на обоих узлах, у второго standby — локальный слот, primary — адрес WireGuard основного.
- **Правила `infra-policy`:** `METRILARK__ENV` задан у каждого сервиса и равен среде; разные `INSTANCE_ID` у `ingest`; `CONTROL_DB__MAX_CONNECTIONS` ≥ 3; в `environment:` нет значения секрета (только `*_FILE`); набор ключей каждого сервиса ⊇ набора стенда той же роли (расхождения — только по allowlist в коде шага, например `DELETION_RUNNER_DB`, пока стенд ждёт R-13).
- **Тесты:** `rendered_settings_load` — бинарник с отрисованным окружением и тестовыми файлами секретов падает на соединении, а не на разборе конфигурации (по сообщениям каталога, как `crates/worker/tests/process.rs`).
- **Объём:** ~600–800.
- **Зависит от:** S6, S7, S8.
- **Открыто (Р-4):** настоящий staging не принимает fake-провайдера; нужен sandbox O-4 или конфигурация без провайдеров, если API её допускает. Проверяется в этом срезе.

### S11 — Caddy: своя сборка с DNS-модулем и Caddyfile сред [без владельца]

- **Файлы:** `deploy/images/caddy.Dockerfile` (xcaddy, Caddy 2.11.9 + DNS-модуль провайдера D-4, по digest); `infra/templates/Caddyfile` со сниппетом `tls_dns`.
  - `request_body max_size`; `ingest.` → оба экземпляра `round_robin` с активным health-check (ADR-0001 §10, ADR-0004 п. 5); без cookies и access-лога;
  - кабинет: лог без client IP, `User-Agent`, `Referer`, `X-Forwarded-For`, query; без логгеров `http.stdlib` и `events` (2-34);
  - HSTS 300 в staging, 63072000 в production, без `includeSubDomains`.
- **Правила `infra-policy`:** HSTS по среде; нет `includeSubDomains`; у `ingest.` нет access-лога.
  - **Как сделано:** развёрнутый Caddyfile — сниппет `tls_dns` (`dns hetzner {file./run/secrets/dns-acme-token}`, модуль `caddy-dns/hetzner/v2` — Cloud DNS API) и `import` репозиторного Caddyfile без изменений; второй узел обслуживает только `ingest.` (`METRILARK_DASHBOARD=off`, переключатель в репозиторном Caddyfile, по умолчанию `on` — dev и стенд адаптируются в тот же JSON). Каждый Caddy балансирует на оба ingest: ingest публикует 8081 и ops 9102 только на WireGuard, доверенные прокси ingest — свой Caddy и WireGuard-адрес другого узла. Порты 80/443 без capability: `net.ipv4.ip_unprivileged_port_start=80`, uid 2200. Правила `caddy-hsts`, `caddy-ingest-log`, `caddy-edge`; `data-ports` расширено на все службы, кроме Caddy.
- **Тесты:** `caddy validate` отрисованных файлов в образе.
- **Объём:** ~350–450.
- **Зависит от:** S5, S6.

### S12 — наблюдаемость на узлах [без владельца]

- **Файлы:** сервисы Prometheus, Loki, Grafana, Alloy, экспортёров и `blackbox_exporter` во втором узле и агенты на основном — из `ops/observability/` и prod-лимитов 4-08 (D-10 4-08).
- **Правила `infra-policy`:** Grafana, Prometheus, Loki и `/metrics` слушают только loopback или WG; анонимный вход Grafana выключен.
  - **Как сделано:** второй узел — Prometheus, Loki, Grafana, blackbox; оба узла — Alloy, node_exporter, cAdvisor (сеть `observability`, отдельно от `data`). Лимиты, хранение и порты — из `ops/observability/prod/observability.override.yml`, правило `observability-prod` держит их равными; конфиги `ops/observability/` копируются без изменений, `prometheus.yml` развёртывания — шаблон с целями основного узла по WireGuard (там же опубликованы ops-порты 9101–9104, Caddy 2020, node 9100, cAdvisor 8080; правило `prometheus-targets`). Alloy и cAdvisor читают Docker API через сокет в группе docker (`host.docker_gid`, фиксирует S13), не root; правило `docker-socket` — только они и только `:ro`. Не собирается, как и на стенде: journal-guard, ClickHouse, postgres_exporter (ждёт роль monitor, R-14). Цели `ingest_probe` — файл `ingest-probe.json` после создания проекта-пробы.
- **Объём:** ~400–500.
- **Зависит от:** S6, 4-08 S2 (и S11 4-08 для дашбордов).

### S13 — хост: сеть, диски, шифрование, таймеры [без владельца]

- **Файлы:** `infra/hosts/`:
  - cloud-init Cloud-узлов и `installimage`-конфиг AX42 (RAID1, LUKS, LVM, journal LV 40 ГиБ XFS на каждом узле, без LVM-снимков);
  - nftables (deny по умолчанию, базы только на `wg0`), WireGuard-шаблон (ключи генерируются на узле);
  - Clevis + Tang (Tang v16 на втором узле, публичный порт), dropbear в initramfs с отдельным ключом, статический `ip=`;
  - `kernel.core_pattern` без дампов; `/etc/metrilark/secrets` root 0400 на LUKS;
  - systemd timers копий 4-07 (pgBackRest вс/ежедн. 04:30, ClickHouse 03:30, архив `ledger/`, продление lock).
- **Тесты:** `nft -c` в контейнере; `systemd-analyze verify`; `shellcheck`; **`linkat_supported_on_described_fs`** — loop-файл, LUKS, XFS в привилегированном контейнере, `linkat` проходит (передача 2-33; D-8); правило `infra-policy`: в `infra/` нет `lvcreate --snapshot` и ресурсов снимков.
- **Объём:** ~700–900.
- **Зависит от:** S6; расписания — 4-07 S7–S9.
- **Разбит на S13a и S13b** (объём и разная проверка: S13a проверяется `nft -c` и `systemd-analyze verify` в контейнере, S13b — привилегированным контейнером с dm-crypt):
  - **S13a — конфигурация хоста:** `infra/hosts/apply.sh` (идемпотентно, от root на узле): учётки и группы с фиксированными id (слоты 2101/2102, `metrilark-worker` 65532, `docker` из `host.docker_gid`); каталоги данных и владельцы файлов секретов из рендера (`host/data-dirs`, `host/secret-owners`: файл секрета принадлежит единственному читающему uid, 0400, — compose-секреты это bind-монтирования, «root 0400» из D-6 контейнер не прочтёт); sysctl, `daemon.json` (`userland-proxy: false` — адрес клиента на WG-портах сохраняется), nftables (`nft -c` перед заменой), WireGuard (ключ генерируется на узле; `wg0` не поднимается, пока ключ в values `PENDING`); systemd: сокеты-лончеры актёров слотов (readback и seed sink, `Accept=yes`, `User=metrilark-journal-{a,b}`, группа `metrilark-worker`, решение 4-07 S19b), таймер страницы статуса на основном (4-08 S17, каждые 5 мин, только локально). Оператор — по SSH-туннелю: Hetzner Firewall пускает в WireGuard только второй узел (правило S3), поэтому отдельного пира оператора нет. Правила: `host-firewall`, `worker-isolation`, `slot-actors`, `no-snapshots`.
  - **S13b — диски и шифрование:** `installimage` AX42 (RAID1, LUKS, LVM, journal LV 40 ГиБ XFS), журнальный LV Cloud-узлов, Clevis + Tang, dropbear, `linkat_supported_on_described_fs`. `apply.sh` S13a отказывается работать, пока `/srv/journal` не смонтирован.
    - **Сделано:** `host/installimage.conf` рендерится из values (`nodes.*.disks`: два диска — RAID1, один — без него; `/boot` вне LUKS, всё остальное — один LUKS-том с LVM: журнальный LV XFS `host.journal_lv_size` на `journal.root`, затем корень на весь остаток — свободных экстентов под снимки нет). Cloud-узлы тоже переставляются из rescue тем же `installimage` (cloud-init LUKS не умеет), поэтому `cloud-init.yaml` только охраняет образ провайдера до переустановки, а настройки SSH перешли в `apply.sh`. `host/install.sh` спрашивает фразу LUKS в rescue и держит её только в памяти (в git — заглушка); `host/unlock.sh` на установленном узле: dropbear в initramfs с отдельным ключом и принудительной командой `cryptroot-unlock`, `ip=` в параметрах ядра (`nodes.*.initramfs_ip`; на Cloud — `dhcp`), на основном — `clevis luks bind` к Tang с отпечатком из values; удаляет остатки `installimage` с фразой. Tang — пакет Debian на втором узле, drop-in `tangd.socket` переносит его с `:80` (это порт Caddy) на публичный адрес и `host.tang_port`, nftables пускают туда только IPv4 основного (подключаемый файл `/etc/nftables.d/metrilark-*.nft`). Таймер `metrilark-tang-check` на основном раз в минуту пишет `metrilark_tang_up` в textfile-коллектор. Правила `host-disks` и `tang`. Конфиги актёров — по решению координатора: `/etc/metrilark/slot_{a,b}/<actor>.conf`, путь зашит в `ExecStart` юнита, владелец — uid слота.
    - **D-8 без отступления:** dm-crypt в VM Docker есть, `linkat_supported_on_described_fs` проходит на XFS поверх LUKS2 (loop-файл в привилегированном контейнере), публикация `create_once` от uid слота: ссылка, отказ `EEXIST` на повторную, удаление временного имени.
    - **Отступление по версии Tang:** ADR-0009 называет v16, в Debian 13 — 15-2 (16 только в forky/sid). Между 15 и 16 нет изменений протокола, в v16 — сборка и исправление утечки памяти; `tangd` запускается на каждое соединение (`Accept=yes`), утечка не копится. Берём пакет Debian; сборка v16 из исходников — если владелец потребует.
    - **6-01:** образ rescue (`host.installimage_image`), `initramfs_ip` AX42 из Robot, публичный ключ dropbear (K-3), отпечаток Tang (`tang-show-keys 7500`), режим загрузки AX42 (если UEFI — `installimage` потребует ESP), проверка перезагрузки с Tang и без него. Алерт `metrilark_tang_up == 0` — правило 4-08 (закрытый список `alert-metrics`).
  - Таймеры копий 4-07 и `archive_mode=on` уходят в S15 вместе с образом pgBackRest (привязка координатора).

### Группа «выкат»

### S14 — `scripts/release.sh` и шаг `release-order` [без владельца]

- **Файлы:** `scripts/release.sh`; `scripts/ci/release_order.py` + регистрация шага.
  - сборка образов под git sha и закрепление по digest; доставка `docker save | zstd | ssh … docker load`;
  - секреты: `sops -d` на машине оператора → файлы 0400 в `/etc/metrilark/secrets/` по манифесту S2;
  - порядок: `metrilark migrate` (expand) → `metrilark migrate-clickhouse` → worker → api и ingest по одному → Next.js → алиас `/js/script.js`; откат — предыдущий тег в обратном порядке, без отката схемы;
  - `--dry-run` печатает шаги и не открывает ни одного соединения.
- **Тесты (шаг `release-order`):** вывод `--dry-run` равен порядку из абзаца operations, включая `migrate-clickhouse` до старта API; отрицательные: перестановка worker и API, пропуск `migrate-clickhouse`, откат с down-миграцией.
- **Объём:** ~450–600.
- **Зависит от:** S7, S10.
- **Сделано:**
  - `scripts/release.sh <env> [--rollback <sha>] [--dry-run]`: подготовка (`preflight`, `build`, `render` через `infra/render.py --release <sha>` — только четыре образа Metrilark меняют тег `unreleased` на sha, `secrets`, `ship-node` — каталог узла и `apply.sh`, который ставит закреплённый Docker, — `ship-images` со сверкой id образа на узле, `data`), затем порядок operations, затем `record`. Каталог узла хранится в `/var/lib/metrilark/releases/<sha>` и копируется в `deploy_dir`; откат берёт его оттуда (последние 3 релиза с образами), идёт в обратном порядке без миграций и возвращает алиас трекера на версию того релиза.
  - Секреты (`scripts/release_secrets.py`): `sops decrypt` на машине оператора → tar файлов узла по манифесту S2 (без `operator_only`; `pending` может отсутствовать) → `ssh tar -x`, владельцев раздаёт `apply.sh`. `clickhouse-password-hashes.xml` выводится из `users.d` рендера: SHA-256 каждого пароля, который он включает. Двоичное значение в dotenv пишется `base64:<…>` (для S16: `ingest-fingerprint`).
  - Миграции: одноразовые контейнеры образа релиза на основном узле, пароль идентичности миграции — в stdin (`PASSWORD_FILE=/dev/stdin`), на диск узла не попадает; ClickHouse — в сетевом пространстве сервера (`metrilark` только на loopback). После миграций — пароли логинов обоих кластеров верификаторами SCRAM-SHA-256 (миграции создают логины без пароля), затем `journal-guard`. Абзац operations дополнен `metrilark migrate-journal`.
  - Трекер: `/js/vX.Y.Z/script.js` публикуется один раз (другой файл с той же версией останавливает выкат), алиас `/js/script.js` — копия по rename последним шагом; Caddy обоих узлов монтирует `/srv/tracker` только для чтения.
  - Бинарники актёров слотов собираются вместе с остальными, в образы не входят, ставятся в `/usr/local/lib/metrilark/bin` вместе с каталогом релиза.
  - Docker на узлах (привязка координатора): `apply.sh` ставит Docker Engine 29.10.2, containerd 2.4.3 и Compose 5.7.0 из репозитория Docker точными версиями (`[docker]` в values), держит их `apt-mark hold`, отказывает при ключе с другим отпечатком и при расхождении установленной версии; `daemon.json` — после установки, с `dockerd --validate` и перезапуском. Правило `docker-pins`: точные версии для suite узла, Compose = ADR-0009, ключ и репозиторий Docker.
  - Исправлено из S13a: `nftables.conf` больше не делает `flush ruleset` — он сносил таблицы Docker и с ними все опубликованные порты; теперь заменяется только `table inet metrilark`.
  - Шаг CI `release-order` (`scripts/ci/release_order.py`): абзац operations → шаги, сухие прогоны обеих сред, откат без миграций; `ssh`, `docker`, `sops` и прочие инструменты, уходящие с машины, подменены заглушками — сработавшая заглушка роняет шаг.
- **6-01 и владельцу:** `/etc/metrilark/compose-profiles` (слот журнала узла, `journal-a`/`journal-b`) пишется при bootstrap узла и меняется только процедурой promote 4-07 — `host/compose.sh` без него не запускает ничего; пароль суперпользователя PostgreSQL обоих кластеров (`control-pg-admin`, `journal-admin`) задаётся при первом `initdb` — это bootstrap, не выкат; первый живой прогон `release.sh` — 6-01.

### S15 — `sops/` бакета доказательств и state OpenTofu [без владельца]

- **Файлы:** `infra/state.sh` (state шифруется SOPS/age и хранится вне git: расшифровать во временный каталог → `tofu` → зашифровать → удалить открытый файл); шаг в `release.sh`: SOPS-бандл, снимок IaC на дату и зашифрованный state кладутся в `sops/` бакета доказательств.
- **Тесты:** на Garage стенда: объект появляется, открытого state нет ни на диске, ни в бакете; проверка на настоящем lock — 6-01.
- **Объём:** ~250–350.
- **Зависит от:** S4, S14.
- **Сделано (S15a):**
  - `infra/state.sh <env> <команда> [--initial]`: зашифрованный state лежит в `METRILARK_STATE_DIR` (по умолчанию `~/.local/share/metrilark/state`, внутри репозитория — отказ); на время одного запуска он расшифровывается в каталог 0700 и подаётся `infra/tofu.sh` через `-state`; каталог удаляется при любом выходе. Если команда изменила state, даже упав (частичный apply), state шифруется для получателей среды (values `age.recipients`, те же, что у бандла; заглушка K-1 — отказ) и кладётся в `sops/<env>/state/<UTC>.sops.json`. Без state запуск возможен только с `--initial` и только пока локальной копии нет: потерянная копия возвращается из `sops/`, а не планируется заново. Какие команды проходят, решает `infra/tofu.sh` (в 4-09 — plan и show).
  - Шаг `evidence` в `release.sh` (подготовка, после render): `sops/<env>/releases/<UTC>-<sha>/` — `bundle.enc.env` из коммита, `iac.tar.gz` (`git archive`: infra, deploy/main/secondary.yml, deploy/images, манифест, `.sops.yaml`), `state.sops.json`, последним `index.json` с sha256 каждого. Без зашифрованного state выкат останавливается. PUT через `curl --aws-sigv4`, ключи из бандла в файле 0600, `Content-MD5` для Compliance lock; ключ объекта пишется один раз.
  - `scripts/release_evidence.py` отказывает до запроса: бандл не SOPS, state не SOPS или с открытым значением (кроме null и пустой строки, которые SOPS не шифрует), в снимке `*.tfstate*`, `*.tfvars`, открытый `.env`, ключ вне `sops/`.
  - Тесты `release_evidence_test.py` (17): содержимое и отказы, PUT со stub curl (файл 0600, секрет не в argv, Content-MD5), `state.sh` со stub `tofu.sh`, настоящими sops/age и одноразовым ключом — нет state без `--initial`, изменённый state зашифрован и отправлен, неизменённый не перезаписан, упавшая команда сохраняет изменения, заглушка получателей ничего не оставляет, во временном каталоге пусто. Живой тест на Garage стенда (`METRILARK_LIVE_EVIDENCE_*`) написан, не запускался; настоящий lock — 6-01.
  - Реальный `infra/state.sh staging plan --initial` с заглушками провайдеров: 34 ресурса к созданию, state не появился, временный каталог удалён.
- **6-01:** первый apply — `infra/state.sh <env> apply --initial` после того, как `infra/tofu.sh` начнёт пропускать apply; нужны K-1 в `age.recipients` и бандл среды (S16).
- **S15b — архив WAL control-pg (привязка координатора к S8):**
  - Образ `metrilark-control-pg:<sha>` (`deploy/images/control-pg.Dockerfile`): тот же PostgreSQL, что `images.postgres`, плюс pgBackRest `PGBACKREST_PACKAGE` из `versions.sh`; `image_checks.py image control-pg` сверяет `pgbackrest version` с пином. Собирается и выкатывается вместе с остальными образами Metrilark (`--release` меняет и его тег), работает на control-pg обоих узлов.
  - `control.conf`: `archive_mode = on`, `archive_command = 'pgbackrest --stanza=metrilark archive-push %p'`, `archive_timeout = 60s` — в staging и production одинаково; реплика с `on` не архивирует, новый primary после promote — да. Журнал не архивируется (ADR-0001).
  - `pgbackrest/pgbackrest.conf` из values (`[pgbackrest]`: stanza, хосты и регионы repo1 FSN1 / repo2 NBG1 до O-13, `backup_standby = "n"`; бакеты `buckets.pg`, `buckets.repo2`) — опции стенда (`config/pgbackrest/pgbackrest.conf.tmpl`) один в один, кроме мест; ключи S3 и пароли шифра — в `conf.d/secrets.conf`, который `release_secrets.py` собирает из бандла там, где compose его монтирует (владелец 999, 0400). Очередь async — `/srv/pgbackrest-spool` на диске узла, лог — tmpfs.
  - Правило `pg-archive`: образ, три настройки архива, монтирования; опции против стенда (новая, пропавшая или перенастроенная опция — отказ), TLS, бакеты pg/repo2 и никогда exports/evidence, ни одного ключа или пароля в отрендеренном файле — ровно те опции, что пишет `release_secrets.py`; журнальный stanza — отказ. Тесты `infra_backup_test.py` (14).
  - Проверено локально: образ собран (amd64), `pgBackRest 2.60.0`; pgBackRest в образе (read-only root, uid 999, без сети) читает отрендеренный конфиг с файлом секретов и упирается только в DNS хранилища; образ удалён.
  - Решения координатора: копии с primary до S9* (запасной путь ADR-0008 п. 4); `backup-standby=y` и TLS-сервер pgBackRest на main — вместе с репликой. `manifest done` требует `cp_restore` и journal `failover` (operator_only): вариант 1 (пароли на узел) отклонён, вариант 2 (отдельные роли только на чтение) — пакет владельца R-19, до него вариант 3 (S15c).
- **S15c (следом):** таймеры (pg вс full / ежедн. diff 04:30, ClickHouse 03:30) пишут копию и `manifest start`; `manifest done` — оператор; метрика textfile и алерт «копия старше 26 ч без .done.json» (правило — 4-08 alert-metrics); шаг runbook; параметры `ch_backup.sh` из values.
  - Сделано: `infra/hosts/backup.sh` (`pg` вс full / иначе diff, `ch`, `metrics`, `cli`) и таймеры main `metrilark-backup-{pg,ch,metrics}` (04:30 и 03:30 UTC, Persistent; метрики каждые 5 мин). Обёртки 4-07 в режиме `MANIFEST_DONE=operator` пишут запись в `/var/lib/metrilark/backups/pending` вместо `done`; `scripts/backup_done.sh <env> [--dry-run]` пишет `.done.json` с хоста оператора. CLI — образ worker релиза, root только с `DAC_READ_SEARCH`, четыре ключа S3 только на чтение. Сайдкар `clickhouse-backup` в `deploy/main.yml` (profile backup, образ `metrilark-ch-backup` = сайдкар стенда под uid 101); `ch_backup.sh` берёт `CH_S3_BUCKET_URL`/`CH_S3_REGION`, по умолчанию стенд. values: `s3.backup_endpoint`/`backup_region`, `images.ch_backup`, `data.ch_backup_textfile_dir`. Шаг `data` в `release.sh` делает `stanza-create` и `check`. Правило `backup-schedule` (29 правил). Метрики `metrilark_backup_done_pending`, `…_oldest_age_seconds`, `metrilark_backup_last_success_timestamp_seconds` в `exporters.json`; алерт `max by (store)(metrilark_backup_done_pending_oldest_age_seconds) > 26*3600` — 4-08. Runbook `backup-done-pending`, TBD S15 в четырёх runbooks закрыты.

### S16\* — секреты staging и production в SOPS (требует владельца)

- **Файлы:** `.sops.yaml` — правила `deploy/secrets/staging.enc.env` и `production.enc.env` с получателями K-1; сами зашифрованные файлы по манифесту S2.
- **Тесты:** `infra-secrets` зелёный; каждый ключ манифеста есть в файле среды; ни одного `operator_only`.
- **Объём:** ~100–200 (без значений).
- **Зависит от:** S2; K-1 и значения (раздел ниже).

### Закрытие

### S17 — локальный dry-run целиком, отчёт, записи в ADR [без владельца]

- **Файлы:** `scripts/ci/infra_dryrun.sh` (одна команда: отрисовка обеих сред → `tofu validate` и `plan` по ответу S1 → `infra-policy`, `infra-parity`, `infra-secrets`, `release-order` → `release.sh --dry-run`); `docs/reviews/4-09-report.md`; ADR-0009 (версия OpenTofu, D-2…D-8); operations «Окружения»; передачи в 6-01.
- **Тесты:** dry-run зелёный на чистом клоне; каждый отрицательный пример правил ещё красный.
- **Объём:** ~250–350.
- **Зависит от:** S1…S15.
- **Сделано:** `scripts/ci/infra_dryrun.sh` — отрисовка, `infra/check.sh`, `infra-policy`, `infra-parity`, `infra-secrets`, `release-order` и наборы тестов 4-09 с нижними границами CI (список берётся из `steps.sh`); зелёный на чистом клоне. Отчёт `docs/reviews/4-09-report.md`, поправка 4-09 в ADR-0009 (версии, D-2…D-8, Tang 15), строки staging и production в operations «Окружения», передача в 6-01 (`stage-6.md`).
- **Не входит:** подъём отрисованных `main.yml`/`secondary.yml` на машине разработчика. Две полные ноды не помещаются в бюджет VM стенда (10 GiB, 4-14 D-1); загрузку конфигурации бинарниками проверяет S10.

## Что нужно от владельца

Срезы **[без владельца]** (S1–S8, S10–S15, S17) пишут только файлы репозитория и проверяются локально; ни один не обращается к провайдеру. Без владельца стоят только S9\* и S16\*. Остальные пункты нужны к `apply` — это 6-01 (O-9).

| # | Что | Категория | Почему владелец | Самый ранний срез | Если отложено |
| --- | --- | --- | --- | --- | --- |
| W-1 | Одобрить S9\*: journal `replicator` LOGIN, новая control-plane роль репликации, `monitor` LOGIN, `pg_hba` prod, правки policy | роли и гранты | новые LOGIN-роли и REPLICATION, изменение checker-ов (как R-1/R-2) | **S9\*** | реплики описаны без входа; правило «репликация только с WG-IP» ждёт; S17 фиксирует как открытое |
| W-2 | Пары `age` для SOPS staging и production (K-1), публичные части — в `.sops.yaml` | секреты | приватный ключ только у оператора и офлайн у владельца | **S16\*** | нет `staging.enc.env`/`production.enc.env`; всё остальное идёт |
| W-3 | Значения секретов сред: пароли всех логинов инвентаря, `cp_deletion_runner` и S3-ключи `exports`/доказательств (K-7), ClickHouse `maint` (R-8), шифр `repo1`/`repo2` (K-5), `email_suppression_key` (K-9), публичный `age` копий ClickHouse (K-2), Grafana/SMTP алертов/API отказов (R-12) | секреты | production-учётные данные | **S16\*** (можно разрешить сгенерировать исполнителю под получателями K-1) | то же |
| W-4 | Секрет стенда `cp_deletion_runner` (R-13) | секреты | секрет | S10 (сверка ключей со стендом) | расхождение в allowlist шага; worker стенда не стартует |
| W-5 | Хостинг: аккаунт Hetzner, DPA в панели, Cloud-проекты staging и production, AX42 через Robot (O-1) | провайдер, аккаунт, траты | новый аккаунт и ежемесячные траты (€101.98–121.98 + €49) | 6-01 (`apply`); код S3 — на заглушках | ничего в 4-09 |
| W-6 | Топология и размер staging (D-2: оба узла Cloud, удаляемые) | траты | выбор размера — деньги | S3 (по рекомендации), подтверждение — до 6-01 | S3 пишется по D-2 |
| W-7 | Объектное хранилище: проекты `backup` и `exports` (FSN1), ключи S3 на проект; второй провайдер O-13 или запасной NBG1 | провайдер, траты | новый провайдер, DPA, субпроцессор; проекты и ключи Hetzner не создаются API | S4 (эндпоинт — переменная), нужно к 6-01 | бакет доказательств и `sops/` — только на Garage стенда |
| W-8 | Домен и DNS-провайдер с API и модулем Caddy, токен одной зоны (O-2, K-10) | домен, DNS | аккаунт, деньги, зона | **S5** (провайдер по D-4), значения — 6-01 | S5 и S11 по D-4; смена — ~100–200 строк |
| W-9 | Токены OpenTofu: Hetzner Cloud на каждый проект, Robot webservice для AX42, ключи S3 (K-10) | секреты | учётные данные провайдера | 6-01 (S1 — заглушка) | `plan` только с заглушкой |
| W-10 | Email-провайдер (O-3), heartbeat и внешний зонд (O-12), канал пейджинга (R-12) | провайдеры | аккаунты, траты | S10/S12 (значения — заглушки), нужно к 6-01 | SMTP и зонд — заглушки |
| W-11 | Биллинг в настоящем staging: sandbox O-4 (K-11 sandbox) или конфигурация без провайдера | провайдер | юрлицо и аккаунт провайдера | S10 (Р-4) | staging API без оплаты, если сервер это допускает |
| W-12 | LUKS-фразы, коды восстановления, dropbear-ключ (K-3) | секреты | офлайн у двух хранителей | 6-01 (S13 — только шаблоны) | — |
| W-13 | Подтвердить в панели, что снимки и автобэкапы провайдера выключены (AUTH-COHERENT-WHOLE-NODE-ROLLBACK, O-1/O-9) | hosting config | физический enforcement вне IaC | до production; IaC — S3, S13 | 4-10 не выходит без записи |
| W-14 | CI/CD: удалённый репозиторий и облачный CI (O-8), GHCR после него | CI/CD | публикация кода | не блокирует: шаги `infra-*` идут в локальном `scripts/ci.sh`; секретов деплоя в CI нет (ADR-0009) | облачного прогона нет до этапа 5 |
| W-15 | `apply` staging, потом production (O-9) | деплой | внешняя система | 6-01 / этап 7 | вне 4-09 |

## Риски и расхождения

| # | Что | Где | Что делаем |
| --- | --- | --- | --- |
| Р-1 | AX42 — dedicated, им управляет Robot, а не `hcloud`; Hetzner Cloud Firewall к нему не применяется, у Robot свой stateless-фильтр с коротким списком правил (лимит сверить в 6-01) | ADR-0009 «Сеть между узлами» | D-3: AX42 — входные переменные; правила Robot — данными в `robot-firewall.json`, применяет оператор в 6-01; основной слой — nftables (S13). Запись в ADR-0009 |
| Р-2 | `apply` бакетов с Object Lock провайдером `aws` на Hetzner не проверить локально; Garage не умеет lock и versioning | ADR-0008:513 | 6-01; модуль без зависимостей от ответов API |
| Р-3 | `plan` без API может не пройти (провайдер проверяет токен при настройке) | карточка, B2-20 | S1 первым; запасной путь карточки |
| Р-4 | Настоящий staging не принимает fake-провайдера | `crates/core/src/deploy.rs:43-48` | S10 проверяет, стартует ли API без провайдеров; иначе W-11 |
| Р-5 | Worker в staging и production не стартует до адаптера standby | 4-07 S19, решение 4-14 S4 | S10 описывает `enabled`; блокер прод-готовности, не 4-09 |
| Р-6 | `users.xml` с `from_env` раскрыл бы пароли в окружении контейнера | `config/clickhouse/users.xml:115-256` | D-6 |
| Р-7 | Роли репликации control plane нет; журнальные `replicator` и `monitor` — NOLOGIN | миграции | S9\* (W-1) |

## Решения (рекомендация → координатор)

- **D-1 (S1).** OpenTofu — бинарник по sha256 в `infra/tofu.sh`, а не образ: так же закреплены SOPS и age, и CI не зависит от Docker. Провайдеры — по `.terraform.lock.hcl` с хешами двух платформ.
- **D-2 (S3).** Staging — два Cloud-узла (основной CCX33, второй CX43), удаляемые после 6-01 и учений. Почему: AX42 не создаётся API и стоит помесячно; размеры есть в allowlist parity. Подтверждает владелец (W-6).
- **D-3 (S3).** AX42 вне OpenTofu: адрес и имя — переменные корня production, правила Robot — данные (Р-1).
- **D-4 (S5).** DNS — Hetzner DNS: тот же аккаунт, есть провайдер и модуль Caddy. Окончательно решает O-2.
- **D-5 (S6).** Отрисовка — `docker compose config` плюс `string.Template` в `infra/render.py`. Почему: интерполяцию compose проверяет сам compose, а остальные файлы не требуют движка шаблонов и новой зависимости.
- **D-6 (S8).** ClickHouse в развёрнутых средах берёт пароли хешами `password_sha256_hex` из `users.d/` — файл собирает `release.sh` из SOPS на узле, root 0400, монтируется только для чтения. `from_env` остаётся в dev и на стенде.
- **D-7 (S1, S15).** State — локальный backend во временном каталоге оператора, между запусками — только зашифрованный SOPS/age в `sops/`. Встроенное шифрование state OpenTofu не берём: карточка требует SOPS/age и один ключ с бандлом.
- **D-8 (S13).** `linkat_supported_on_described_fs` — в привилегированном Linux-контейнере на loop-устройстве с LUKS и XFS. Если dm-crypt в VM Docker недоступен — XFS без LUKS: семантику `linkat` задаёт ФС, а не слой шифрования. Отступление записывается.

## Оценка объёма и критический путь

Тикет **≈ 6,5–8,5 тыс. строк**, 17 срезов (2 — владельца: S9\*, S16\*).

**Критический путь:** S1 → S6 → S8 → S10 → S14 → S15 → S17.

**Без владельца сразу:** S1 и S7; после S1 — S2–S6; почти весь тикет. S12 ждёт 4-08 S2.

**Режим «3 параллельно»:**
1. (S1, S7) + подготовка пакета S9\* к ревью владельца;
2. (S2, S3, S6);
3. (S4, S5, S8);
4. (S10, S11, S13);
5. (S12, S14) + S9\*, если одобрен;
6. (S15, S16\*, если есть K-1);
7. S17.

## Матрица покрытия

### «Готово, когда»

| Пункт карточки | Срез |
| --- | --- |
| OpenTofu закреплён в `infra/`, ресурсы Cloud, Firewall, Object Storage, DNS | S1, S3, S4, S5 |
| Compose с шаблонами для узлов, staging и production отдельно | S6, S8, S10–S13 |
| Секреты через SOPS и age | S2, S14, S16\* |
| `tofu validate` и `plan -refresh=false` с заглушкой (или запасной путь B2-20) | S1, S17 |
| Образы собираются локально, `release.sh` в порядке operations | S7, S14 |
| `infra-parity` | S6 |
| `infra-policy`: снимки и автобэкапы, LVM-снимки | S3, S13 |
| `infra-policy`: `METRILARK__ENV`, `INSTANCE_ID`, `MAX_CONNECTIONS` ≥ 3 | S10 |
| `infra-policy`: `journal-pg` только WG; `cap_drop`, `no-new-privileges`; пароль `metrilark`, `::/0` | S8 |
| `infra-policy`: наблюдаемость loopback/WG, Grafana без анонимов | S12 |
| `infra-policy`: HSTS по среде | S11 |
| `infra-policy`: `exports` без versioning и lock; `pg`/`ch` COMPLIANCE | S4 |
| `infra-secrets` и `.gitignore` | S1, S2 |
| `release-order` | S14 |

### «Требования» и передачи

| Требование | Срез |
| --- | --- |
| AUTH-COHERENT-WHOLE-NODE-ROLLBACK: снимки и автобэкапы выключены, LVM-снимков нет; подтверждение O-1/O-9 | S3, S13; W-13 |
| Вариант A: AX42 + CX43, WireGuard, Clevis + Tang, dropbear, усиленные контейнеры | S3, S8, S13 (Р-1) |
| Журнал: LV 40 ГиБ LUKS/XFS на каждом узле, `journal-pg` только WG, `replicator` с WG-IP, внешний heartbeat | S8, S9\*, S13; W-10 |
| Caddy: `max_size`, `round_robin`, HSTS 300 / 63072000 без `includeSubDomains` | S11 |
| Проекты `backup` и `exports`, бакеты и lifecycle ADR-0008 п. 7; ВМ учений CCX33; бакет доказательств и `repo2` | S3, S4 |
| `release.sh` кладёт SOPS-бандл и снимок IaC в `sops/` | S15 |
| Локальный staging — 4-14, здесь только настоящие среды | принцип 7 |
| State зашифрован вне git; токены с минимальными правами | S15, D-7; W-8, W-9 |
| Сниппет `tls_dns` и своя сборка Caddy | S11 |
| 2-28: actor и конфигурация на обоих узлах, вход `journal_maint` для worker | S8, S10 |
| 2-30: `METRILARK__ENV` явно, разные `INSTANCE_ID`, `budget_sampler` из файла, `journal_maint` на обоих узлах | S10 |
| 2-32: `JOURNAL_EPOCH`, `MAX_CONNECTIONS` ≥ 3, бинарник и конфигурация вместе | S10, S14 |
| 2-33: `linkat_supported_on_described_fs` локально | S13 (D-8); на узле — 6-01 |
| 2-34: замер `cold_record_load` через WireGuard | 6-01 (нужны два узла) |
| 4-14 S4: снять `forward_only`, когда есть адаптер standby | S10 описывает `enabled`; снятие — 4-07 S19 (Р-5) |
| `decisions.md:404`: секреты worker `EXPORTS`, `LIFECYCLE_COPY`, `DELETION_RUNNER_DB`, `CLICKHOUSE_MAINT` — файлами | S10, правило «нет секрета в `environment:`» |
| `decisions.md:329`: `exports` не цель копирования, `Expiration` 7 сут | S4 |
