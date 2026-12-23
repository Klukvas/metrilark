# Этап 6: один узел Hetzner, деплой из GitHub Actions

**Решение владельца (2026-12-23):** сегодня — один сервер Hetzner Cloud CCX33 (8 выделенных vCPU, 32 ГБ, 240 ГБ), весь продукт в контейнерах за Caddy (`app.<domain>`, `ingest.<domain>`), публичный репозиторий GitHub, CI на pull request, на merge в `main` — сборка образов, push в Docker Hub, деплой по SSH; настройки в GitHub Environment `production`; чистка старых образов на хосте; копии обоих кластеров PostgreSQL и ClickHouse в Hetzner Object Storage. Первые пользователи — собственные проекты владельца, оплаты нет (`METRILARK__BILLING__PROVIDERS: '[]'`, deploy/main.yml:287).

- **Статус:** контракт для WP1–WP4, редакция 2 (после независимого ревью); каждое решение ниже окончательное. Пути без префикса — от корня репозитория. **Связано:** [ADR-0009](../../adr/0009-tech-stack-hosting.md), [ADR-0001](../../adr/0001-durable-ingestion-log.md), [ADR-0008](../../adr/0008-retention-backup-restore.md), [operations](../../operations/README.md), `scripts/release.sh`, `deploy/main.yml`.
- **В git нет настоящих имён:** домены, namespace реестра, имена бакетов, адрес отправителя хранятся в git как заглушки; настоящие подставляются при рендере из переменных GitHub Environment (п. 2). Команды деплоя, отката и smoke живут в `docs/operations/runbooks/single-host-deploy.md`.

## 1. Объём и что сознательно не делаем

| Не делаем сегодня | Цена отказа | Где полный дизайн |
|---|---|---|
| Второй узел, реплика control-pg, второй ingest | Потеря сервера = простой до восстановления из копий; RPO control-pg — WAL-архив (≤ 60 с, `archive_timeout`, control.conf.tmpl:23) | ADR-0009 «Развёртывание», deploy/secondary.yml |
| Failover, promote журнала на другой узел | Журнал и его standby на одном диске (п. 3): потеря диска теряет хвост журнала, не перенесённый в ClickHouse | runbooks/promote-control-plane-journal.md |
| LUKS, Tang, dropbear | Данные на диске не зашифрованы; защита — только доступ к аккаунту Hetzner | ADR-0009, infra/hosts/install.sh, unlock.sh |
| WireGuard | Не нужен на одном узле; операторские порты — только `127.0.0.1` и `docker exec` | common/host/etc/wireguard/wg0.conf.tmpl |
| Evidence-бакет с COMPLIANCE lock, `ledger/`-архив | Нет неизменяемого архива ledger на 400 дней; восстановление ledger из архива невозможно | ADR-0008 п. 7, crates/worker/src/ledger_archive.rs |
| repo2 pgBackRest | Одна копия control-pg у одного провайдера | ADR-0008 п. 4, pgbackrest.conf.tmpl repo2 |
| Object Lock на бакетах копий | Копии можно удалить ключом бакета | infra_policy.py `bucket-lock` |
| cosign | Хост верит Docker Hub; доверие держится на digest из того же прогона CI (п. 4) | ADR-0009 «Supply chain» |
| `tofu apply` | Ресурсы Hetzner создаёт владелец в консоли (WP5); OpenTofu-код и его проверки не трогаем | infra/modules, infra/tofu.sh |
| Prometheus/Loki/Grafana, внешний heartbeat O-12 | Алертов нет; смотрим вручную (п. 11) | ADR-0009 «Дашборды», deploy/secondary.yml |
| `metrilark-host` (шаги восстановления на узле) | Он принимает в `compose-profiles` только `journal-a`/`journal-b` (crates/ops/src/host/node.rs:136-139) и на `single` откажет; восстановление — вручную по runbook | 4-07, 4-09 S13 |
| HTTP-01 | TLS только DNS-01 (п. 9); без зоны в Hetzner DNS запуска нет | infra_caddy_rules.py |

**День 2 (не сегодня):** чистка тегов в Docker Hub (`scripts/deploy/dockerhub_retention.py`), плановая проверка доступности (`.github/workflows/uptime.yml`), restore-drill, `.done.json`.

**Отступления, требующие датированных дополнений** (текст ADR не переписывается, добавляется раздел «Поправка 6 (2026-12-23, один узел)»; пишет WP3):
- ADR-0009: один узел вместо AX42 + CX43; деплой из CI с секретами деплоя в CI — его же триггер пересмотра (ADR-0009:94, :201), cosign по-прежнему нет; реестр Docker Hub вместо `docker save | ssh docker load`; нет LUKS/Tang/WireGuard; секреты не через SOPS с машины оператора, а «сгенерирован на хосте + эскроу» (п. 5); операторские логины K-6 лежат на хосте; нет мониторинга; публичный репозиторий.
- ADR-0001 §2: standby журнала на том же хосте (отдельный слот и uid, тот же диск).
- ADR-0008: repo2 отсоединён, Object Lock нет, `ledger_archive` выключен, `.done.json` не пишется автоматически (R-19 как был).

## 2. Идентичность окружения: профиль `single`

**Решение:** третий каталог значений `infra/envs/single/values.toml` с `environment.name = "production"`. Это профиль развёртывания, а не новое окружение: процессы видят `METRILARK__ENV=production` и все production-правила (`DeployEnv`, crates/core/src/deploy.rs:16-23 — значения `single` в продукте нет и не будет: запрет `substitute`, STARTTLS, запрет `forward_only` держатся на `Production`).

Почему не «production + переключатель топологии»: infra-parity сравнивает рендеры staging и production целиком (infra_parity.py:120-130); переключатель сделал бы их разными — это ослабление. Профиль `single` оставляет пару staging↔production нетронутой и сравнивается с production отдельно.

**Compose генерируется, а не пишется руками.** `deploy/single.yml` в git нет. `infra/render.py` строит `single/compose.json` из `deploy/main.yml` по явной спецификации в `infra/single-allowlist.yml`: `rewired:` (сервис, путь поля, новое значение, причина одной строкой), `absent:` (сервис, причина), `added:` (сервис целиком, причина). Расхождение с main невозможно по построению: всё, что не перечислено, берётся из main.yml как есть. Спецификация п. 3 — это и есть содержимое `single-allowlist.yml`.

Изменения `infra/render.py` (только расширения):
- `PROFILES = {"staging": ("staging", ("main","secondary")), "production": ("production", ("main","secondary")), "single": ("production", ("single",))}`; `load_values` (:188-193) проверяет `environment.name == PROFILES[profile].environment`; argparse `choices` (:502) получает `single`.
- Узел `single`: compose — генерация выше; шаблоны `common/` + `main/` + `single/` (в `single/` только новые имена; дубль — ошибка, :311-312); плюс `standby/postgresql/journal-memory.conf` из `infra/templates/secondary/postgresql/journal-memory.conf.tmpl`; `METRILARK_SELF_*` = `nodes.main.*`, `METRILARK_PEER_*` = `nodes.secondary.*`; копии `main/*` из `COPIED`/`COPIED_TREES` идут под `single/*`, кроме observability и status-page; в `COPIED` добавляется `single/host/single-escrow.sh` ← `infra/hosts/single-escrow.sh`.
- `installimage.conf` для `single` — без `CRYPTPASSWORD` и `crypt`: `PART /boot ext4 1G`, `PART lvm vg0 all`, `LV vg0 journal /srv/journal xfs 40G`, `LV vg0 root / ext4 all`.
- **Имена образов:** `images.*` в single те же, что в production (`metrilark-app:unreleased` …); для профиля `single` рендер ставит перед каждым из `RELEASED_IMAGES` префикс `<single.registry_namespace>/`.
- **Подстановка настоящих имён (D4).** Закрытый список ключей: `domains.app`, `domains.ingest`, `app.mail_from`, `app.smtp_host`, `buckets.pg`, `buckets.ch`, `buckets.exports`, `buckets.evidence`, `single.registry_namespace`. Переменная — `METRILARK_OVERRIDE__<KEY>` (ключ через `variable_name`, например `METRILARK_OVERRIDE__DOMAINS_APP`). Правила: только профиль `single`; с `--release` каждая переменная списка обязательна (нет — ошибка с именем); без `--release` любая `METRILARK_OVERRIDE__*` — ошибка (проверки CI рендерят заглушки воспроизводимо); переменная вне списка — ошибка всегда. Заглушки в git — `*.invalid` и `registry-namespace-placeholder`.
- Выход: `build/infra/single/single/…`; `--release <sha>` и `--image` работают как для production.

Проверки (расширяются, ни одна не ослабляется):

| Проверка | Что добавляется |
|---|---|
| `scripts/ci/infra_parity.py` | Пара staging↔production без изменений. Новая пара production↔single: (1) каждый ключ production есть в single; (2) ключи только в single — лишь под `[single]` и перечислены в `single-allowlist.yml` (`single-only`); (3) различие общего ключа — только если ключ в `parity-allowlist.yml` или в `single-allowlist.yml` с категорией из закрытого списка `domains, addresses, bucket-names`; (4) спецификация генерации: каждый путь `rewired:` существует в main.yml, у каждой записи есть причина, `rewired:` не трогает `read_only`, `cap_drop`, `security_opt`, `ulimits`, `user`, `mem_limit`. |
| `scripts/ci/infra_compose_policy.py` и модули правил | Узел `single` проходит правила, не завязанные на два узла: `hardening`, `clickhouse-auth`, `journal-slots`, `pg-logging`, `pg-hba` (таблица п. 3), `app-*`, `caddy-hsts`, `caddy-ingest-log`, `caddy-edge` (никаких частных портов, кроме `127.0.0.1`), `journal-guards`, `pg-archive`, `backup-schedule`, `release-*-gate` (ops-порт на `127.0.0.1`). `data-ports` для single строже: публично только Caddy (80, 443, 443/udp), остальное — `127.0.0.1`, только 9101–9104. `standby-worker` (infra_app_rules.py:158-161) получает строку `single`: `JOURNAL_MAINT_DB__HOST=journal-pg`, `JOURNAL_MAINT_STANDBY_DB__HOST=journal-standby`. Правила `observability-*` и `tang` к single не применяются и перечислены в `single-allowlist.yml` `rules_not_applicable:` с причиной. |
| `scripts/ci/infra_disk_rules.py` | Для `single` остаётся проверка журнального тома: строка `LV vg0 journal /srv/journal xfs <host.journal_lv_size>` есть; требование LUKS к single не применяется. |
| `scripts/ci/steps.sh` | Пороги числа тестов (:81-112) только растут; WP2 и WP4 передают WP1 новые файлы тестов и их число. |
| `scripts/ci/infra_secrets.py`, `deploy/secrets/manifest.toml` | Не меняются: в git не появляется ни одного файла с секретом. |
| `scripts/ci/release_order.py` | Сверяет ещё и `scripts/deploy/host-deploy.sh --dry-run` (п. 6). |
| `scripts/ci/infra_policy.py` (планы OpenTofu) | Не меняется: single не создаёт ресурсов через tofu. |

## 3. Сервисы на хосте

Проект Compose `name: metrilark` (имена `metrilark-<service>-1` ждут infra/hosts/backup.sh:35-36). `/etc/metrilark/compose-profiles` содержит ровно `single`; `infra/hosts/compose.sh` (:22-27) принимает это значение: без `--profile` журнала и без экспорта `METRILARK_LOCAL_SLOTS`.

| Сервис (deploy/main.yml) | В single | Спецификация (`rewired:` / `absent:` / `added:`) |
|---|---|---|
| control-pg (:27) | да | порт `${WG}:5432` (:51) убран; hba — `control-hba-single.conf` |
| journal-pg-a (:59) | да, primary | `profiles` убран; порт (:79) убран; алиас `journal-pg` остаётся; hba — `journal-hba-single.conf` |
| journal-guard-a (:90) | да | `profiles` убран |
| journal-pg-b (:128) | да, **синхронный standby** | `profiles` убран; порт убран; алиас `journal-standby` вместо `journal-pg`; адрес `single.journal_standby_address`; память `memory.secondary.journal_pg` (1g) и `standby/postgresql/journal-memory.conf`; секрет `journal-replicator` (uid 2102); entrypoint — обёртка как у guard (main.yml:114-119): `umask 077`, `/tmp/pgpass` (tmpfs) из `/run/secrets/journal-replicator`, затем тот же `postgres -D … -c config_file=…` |
| journal-guard-b (:159) | да (пассивен на standby) | `profiles` убран |
| clickhouse (:197) | да | порт (:221) убран |
| api (:230) | да | порт → `127.0.0.1:9101:9101` |
| ingest (:307) | да | `TRUSTED_PROXIES` (:326) → `["${METRILARK_APP_CADDY_ADDRESS}"]`; порты (:354-355) → `127.0.0.1:9102:9102`, 8081 не публикуется |
| worker (:363) | да | `JOURNAL_MAINT__LOCAL_SLOTS` (:381) → `'both'` (crates/core/src/config/journal.rs:26-30); `JOURNAL_MAINT_STANDBY_DB__HOST/PORT` (:407-408) → `journal-standby`/`5432`; `LEDGER_ARCHIVE__ENABLED` (:446) → `'false'`; порт → `127.0.0.1:9103` |
| salt-rotator (:481) | да | порт → `127.0.0.1:9104` |
| web (:512) | да | без изменений |
| caddy (:529) | да | `METRILARK_INGEST_UPSTREAMS` (:544) → `"ingest:8081"`; порт 2020 (:580) убран |
| clickhouse-backup (:714) | да (profile `backup`) | без изменений |
| alloy, node-exporter, cadvisor, postgres-exporter-control, postgres-exporter-journal (:591-708) | **нет** (`absent:`) | метрики и логи некуда отдавать; textfile-метрики копий пишутся на диск как прежде |

**Журнал на одном узле.** Оба слота на хосте: A — primary, B — синхронный физический standby. Коммит-путь не меняется ни на одну настройку: `synchronous_commit = on` у `ingest_writer` (crates/ingestion/src/journal_pg/sql.rs:78), `synchronous_standby_names` ведёт guard (`''` ↔ `'journal_standby'`, startup.rs:40-47), барьер после любого COMMIT ждёт flush реплики (ADR-0001:643, :990). Один слот в постоянной деградации не годится: раунды жизненного цикла требуют standby-readback перед `complete` (crates/ingestion/src/journal_lifecycle/readback_step.rs:62-73), а `forward_only` в production запрещён (deploy.rs:63-68). `journal.conf` тот же; `journal.allow_degraded = on` (миграция 202611170003:25) не меняется; `replicator` — LOGIN по миграции 202612200001:61 (комментарий journal.conf.tmpl:24-25 о NOLOGIN устарел), пароль ставит `role-sql`.
- **Слот B (шаги WP2, шаблоны WP1).** На primary нет физического слота репликации `journal_standby`, а `archive_mode = off`: отставший standby без слота теряет WAL навсегда. Поэтому: (1) до basebackup идемпотентно создать слот через сокет primary (`SELECT count(*) FROM pg_replication_slots WHERE slot_name='journal_standby'`, иначе `pg_create_physical_replication_slot('journal_standby')`, как docker-compose.dev.yml:146-150); (2) `pg_basebackup -S journal_standby -X stream -R` (как :194) одноразовым контейнером образа journal-pg-b под uid 2102 в `/srv/journal/slot_b/pgdata`, вход `replicator` с паролем через `PGPASSFILE` в tmpfs; (3) из `postgresql.auto.conf` убрать любой `password=`, записать `primary_conninfo = 'host=journal-pg port=5432 user=replicator application_name=journal_standby passfile=/tmp/pgpass'`; (4) «standby готов» ⇔ в `pg_stat_replication` primary есть `application_name='journal_standby'` в `state='streaming'` — не «PGDATA не пуст»; (5) у слота `wal_status = 'lost'` → остановить journal-pg-b, очистить PGDATA слота B, повторить (2)–(4). `max_slot_wal_keep_size = 4GB` (journal.conf) ограничивает рост `pg_wal` при мёртвом standby.
- **hba.** Новый `infra/templates/single/postgresql/journal-hba-single.conf.tmpl`: строки common-шаблона, но `replication replicator` — только с `${METRILARK_SINGLE_JOURNAL_STANDBY_ADDRESS}/32`, `failover,journal_operator` — `reject` везде.
- **Шум и граница.** При первом запуске и после каждой перезагрузки guard пишет строку `degraded` и возвращается в `synchronous` после 60 с streaming и не раньше 5 мин после входа (mod.rs:11-17); в это окно ingest отвечает без ожидания реплики. Алертов нет — шум виден только в `journal.durability_log`. Две копии на одном диске защищают от сбоя процесса, не от потери диска.
- **Файловая система журнала (D6).** `/srv/journal` — отдельная локальная файловая система (XFS LV 40G на локальном NVMe, разметка из rescue-системы по runbook WP4); `apply.sh` уже отказывает без неё (`mountpoint -q`, apply.sh:87), bootstrap проверяет то же плюс тип `xfs` и размер ≥ `host.journal_lv_size`. Сетевой том Hetzner для журнала не используется: fsync обоих слотов ушёл бы в сеть.

**control-pg:** `infra/templates/single/postgresql/control-hba-single.conf.tmpl` — как common, но `cp_replicator`, `cp_failover`, `cp_restore` — `reject` везде; `cp_operator_cli` — `host metrilark cp_operator_cli 127.0.0.1/32 scram-sha-256` (одноразовый контейнер в сетевом пространстве `metrilark-control-pg-1`, приём migrate_clickhouse, scripts/release.sh:510-517).

**`ledger_archive`:** `ENABLED=false`. При `enabled = false` джоба не создаётся (crates/worker/src/ledger_archive.rs:32-35), валидация не выполняется (crates/core/src/config/ledger_archive.rs:61-62); `substitute` в production отклоняется (:74-78). Продукт работает; теряется ежедневный архив `ledger/`. `lifecycle_copy` (evidence-бакет) обязателен и требует версионирования бакета (`require_history`, crates/storage/src/backup_store.rs:240).

**Память (CCX33):** значения production без изменений: control-pg 4g, journal-pg-a 3g, journal-pg-b 1g, два guard по 128m, ClickHouse 14g, api 512m, ingest 256m, worker 1g, salt-rotator 128m, web 512m, caddy 256m — ≈ 24,9 GiB; ch-backup 256m на время копии; остаток ≈ 6 GiB — ОС, Docker, page cache.

**Пути хоста** (значения production `[data]`/`[journal]`; их уже читают backup.sh, apply.sh и правила): `/srv/control-pg`, `/srv/clickhouse`, `/srv/caddy`, `/srv/tracker`, `/srv/pgbackrest-spool`, `/srv/ch-backup-textfile`, `/srv/journal/slot_{a,b}`, `/var/lib/metrilark/{releases,state,backups,textfile}`, `/etc/metrilark/{secrets,store,pgbackrest,slot_a,slot_b}`, `/run/metrilark/actors`; `/opt/metrilark` (`host.deploy_dir`) — symlink на `/var/lib/metrilark/releases/<sha>/single`.

## 4. Образы

- **Имена:** `<dockerhub-namespace>/metrilark-{app,journal,web,caddy,control-pg,ch-backup}` — шесть публичных репозиториев; namespace приходит переменной (п. 2).
- **Теги:** app, journal, web, ch-backup — полный git sha (`render.py released()`, :227-240); caddy и control-pg — content-тег `content-<24 hex>` (`infra/render.py content-tag caddy|control-pg`); content-образ собирается и пушится, только если тега ещё нет в Docker Hub.
- **Сборка:** workflow вызывает ровно `deploy/images/build.sh rust <sha>`, `… web <sha>`, `… ch-backup <sha>`, `… caddy <content-tag>`, `… control-pg <content-tag>` (build.sh:1-17); локальные `metrilark-<set>:<tag>` проверяет `image_checks.py`; затем `docker tag` в `<ns>/…` и `docker push`. cargo-zigbuild 0.24.1 и zig 0.17.1 (versions.sh:75-76) ставит `scripts/deploy/install-build-tools.sh`; актёры — из `build/images/host-bin`; трекер — `pnpm run build` в `sdk/browser` (release.sh:340).
- **Закрепление:** `images.lock` — строки `images.<key> <ns>/metrilark-X:<tag>@sha256:<64 hex>` (из `RepoDigests` после push). Хост: `docker pull <ref>@sha256:…`, `docker tag` в `<ns>/metrilark-X:<tag>`, сверка ID. Compose видит `name:<sha>` — этого требует backup.sh (`release_sha`, 40 hex после последнего `:`).
- **Хранение на хосте:** 3 релиза (`KEEP_RELEASES=3`, release.sh:121); шаг `record` удаляет каталоги и образы остальных (`docker image rm` их тегов, `docker image prune -f` только висящих; тома — никогда). Docker Hub — день 2.

## 5. Секреты и настройки

**Правило:** пароли и ключи между нашими контейнерами генерируются на хосте и в GitHub не попадают; в GitHub Environment `production` — только выданное третьими сторонами, ключ SSH и несекретные адреса. Восстановимость — эскроу: файл сгенерированных значений шифруется age на открытый ключ владельца и кладётся в бакет pg (`escrow/generated-<UTC>.env.age`).

| Имя (manifest) | Вид | Хранение | Путь на хост | Потребитель |
|---|---|---|---|---|
| все `source = "generated"` узла `main` (control-pg-*, journal-*, clickhouse-*, auth-*, ingest-fingerprint `base64:`, pgbackrest-repo{1,2}-cipher) | случайное | `/etc/metrilark/store/generated.env` (root, 0600) + эскроу | `host_secrets.py generate` на первом запуске; потом дописывает только недостающие | `/etc/metrilark/secrets/<name>`, хеши ClickHouse, `pgbackrest-secrets.conf` |
| operator_only `generated` (control-pg-admin, journal-admin, clickhouse-metrilark, control-pg-cp-operator-cli, …) | случайное | там же (отклонение K-6) | там же; только stdin одноразовых контейнеров (release.sh:471-477) | initdb, migrate*, `org internal-create` |
| smtp-username, smtp-password | выдано | secrets `SMTP_USERNAME`, `SMTP_PASSWORD` | шлюз `issued` → `/etc/metrilark/store/issued.env` (0600) | api |
| s3-exports-*, s3-evidence-* | выдано | `S3_EXPORTS_ACCESS_KEY_ID`, `S3_EXPORTS_SECRET_KEY`, `S3_EVIDENCE_ACCESS_KEY_ID`, `S3_EVIDENCE_SECRET_KEY` | то же | api, worker |
| s3-backup-* | выдано | `S3_BACKUP_ACCESS_KEY_ID`, `S3_BACKUP_SECRET_KEY` | то же | pgBackRest, clickhouse-backup, эскроу |
| dns-acme-token | выдано | `HETZNER_DNS_TOKEN` | то же | caddy |
| clickhouse-backup-age-recipient | открытый ключ | variable `OWNER_RECOVERY_AGE_RECIPIENT` | то же | clickhouse-backup; он же — ключ эскроу |
| bounce-read-key | заглушка | — | host-deploy пишет `disabled` (`app.bounce_provider = "disabled"` ключ не читает) | api |
| s3-repo2-* | заглушка | — | `unused-repo2-detached`; repo2 отсоединён (п. 6) | pgBackRest |
| ключ SSH деплоя | выдано владельцем | secret `DEPLOY_SSH_KEY` | только раннер, файл 0600 в `$RUNNER_TEMP` | — |
| Docker Hub | выдано | variables `DOCKERHUB_NAMESPACE`, `DOCKERHUB_USERNAME`; secret `DOCKERHUB_TOKEN` (Read/Write) | на хост не попадает (pull анонимный) | workflow |
| адреса и имена | настройка | variables `DEPLOY_HOST`, `DEPLOY_PORT`, `DEPLOY_USER` (`metrilark-deploy`), `DEPLOY_KNOWN_HOSTS`, `DOMAIN_APP`, `DOMAIN_INGEST`, `MAIL_FROM`, `SMTP_HOST`, `BUCKET_PG`, `BUCKET_CH`, `BUCKET_EXPORTS`, `BUCKET_EVIDENCE` | на хост — только в отрендеренном бандле | рендер (п. 2), smoke |

Переменные имён workflow отдаёт рендеру как `METRILARK_OVERRIDE__*` (п. 2): `DOMAIN_APP` → `DOMAINS_APP`, `DOMAIN_INGEST` → `DOMAINS_INGEST`, `MAIL_FROM` → `APP_MAIL_FROM`, `SMTP_HOST` → `APP_SMTP_HOST`, `BUCKET_*` → `BUCKETS_*`, `DOCKERHUB_NAMESPACE` → `SINGLE_REGISTRY_NAMESPACE`. Endpoints и регионы Object Storage, порт SMTP — общие имена провайдера, остаются в values. Соответствие имени секрета GitHub → manifest: нижний регистр, `_` → `-`; исключения: `HETZNER_DNS_TOKEN` → `dns-acme-token`, `OWNER_RECOVERY_AGE_RECIPIENT` → `clickhouse-backup-age-recipient`.

Сборка файлов: `cat generated.env issued.env | python3 -I scripts/release_secrets.py tar --node single --render <releases/<sha>>` → `tar -x -C /etc/metrilark/secrets`. WP2 расширяет `--node single`: записи manifest узла `main`, compose `<render>/single/compose.json`; `--render` — родительский каталог `single/`. Отсутствующий выданный секрет (например, `dns-acme-token`) по-прежнему роняет `tar` (release_secrets.py:150-155); сообщение называет имя переменной GitHub, которую надо задать. Владельцев и 0400 ставит `apply.sh secrets()` по `host/secret-owners` — только для уже существующих файлов (apply.sh:134-150), поэтому секреты пишутся **до** `apply.sh` (п. 6). Открытый текст — только в pipe и в файлах 0600 root. `infra_secrets.py` и `manifest.toml` не меняются; operator_only-значения на хосте — записанное отклонение.

**Ключи шифрования копий:** закрытая часть age создаётся владельцем офлайн (`age-keygen`), хранится у него (менеджер паролей + бумажная копия); в GitHub — только открытая. Потеря закрытой части: ClickHouse-копии и эскроу нечитаемы; при живом хосте — новый ключ и новые копии сразу; при потере хоста — control-pg не восстановить (шифр repo1 только в эскроу), `auth-pepper` потерян, все пароли пользователей недействительны.

## 6. Контракт деплоя: `scripts/deploy/host-deploy.sh`

**Интерфейс:** `host-deploy.sh [--restart-control-plane] <sha>` | `host-deploy.sh --rollback <sha>` | `host-deploy.sh --dry-run [--rollback] <sha>`. Запускается от root только через шлюз (п. 7) из `/var/lib/metrilark/releases/<sha>/scripts/deploy/`. Окружение не читает, кроме `PATH`. Печатает `step <name>: <what>` перед каждым шагом, в конце `result: ok release=<sha>` или `result: failed step=<name> exit=<code>`; секретов не печатает. Коды: 0 — успех; 1 — неверный вызов; 2 — отказ preflight или guard (ничего не изменено); 3 — сбой до шага `worker` (схема могла расшириться, работающие приложения совместимы); 4 — сбой ворот после перезапуска приложений, автоматический откат на предыдущий релиз прошёл; 5 — автоматический откат не прошёл (нужен человек).

| № | Шаг | Первый запуск | Каждый следующий |
|---|---|---|---|
| 1 | preflight | root; нет `/etc/metrilark/node-environment`, `recovery.json`, `recovery-compare.json` (иначе 2, как apply.sh:31-41); `flock /run/metrilark-deploy.lock`; бандл целый (`release.json`); в рендере нет `PENDING`, `.invalid`, `registry-namespace-placeholder` (ключи repo2 проходят: в values production их нет среди заглушек); версия `sdk/browser/package.json` бандла = версия в `app.sdk_releases` = версия в `sdk_release.sql`; ≥ 10 GiB свободно; guards release.sh: `clickhouse_image_guard` (:284), `control_plane_guard` (:237 — пересоздание control-pg только с `--restart-control-plane` и отказ, пока идёт копия pgBackRest), `compose_hash_self_test` (:214) | то же |
| 2 | pull | `docker pull` по digest из `images.lock`, локальный тег, сверка ID | то же |
| 3 | secrets | `host_secrets.py generate` → `generated.env`; **эскроу** (`single-escrow.sh`), сбой эскроу → 2 (fail-closed: данных ещё нет); сборка `/etc/metrilark/secrets`; конфиги актёров — шаг 8 | только недостающие; эскроу при изменении `generated.env`, сбой → 2 |
| 4 | install | `/opt/metrilark` → `releases/<sha>/single`; актёры в `/usr/local/lib/metrilark/bin`; `host/apply.sh` (режим single; владельцы секретов) | то же |
| 5 | backup | пропуск | `host/backup.sh pg` до миграций; сбой → 3 |
| 6 | data | **initdb** (если нет `PG_VERSION`): одноразовый контейнер того же образа под uid сервиса (control-pg 999, journal-pg-a 2101), `initdb --pwfile=/dev/stdin` с `control-pg-admin` / `journal-admin`, остальные флаги как docker-compose.dev.yml:97; `up -d --wait --no-deps control-pg journal-pg-a clickhouse`; pgBackRest: `host/backup.sh repo-detach 2 "single host: repo2 not provisioned"` → `stanza-create` → `check` | `up --no-deps --wait` тех же + journal-pg-b; repo2 — по маркеру `/var/lib/metrilark/backups/pgbackrest-detached` (pgbackrest_repo.sh:228-247) |
| 7 | migrate | `metrilark migrate`, `migrate-journal` (только expand), `role-sql` обоих кластеров (release.sh:479-508); journal-init слота A (`METRILARK_JOURNAL_INIT_SLOT=/srv/journal/slot_a`, docker-compose.dev.yml:300-317); `ledger_cursor_bootstrap` по квитанции (staging-up.sh:283-303); `sdk_release.sql` | migrate, migrate-journal, role-sql, `sdk_release.sql` (повторяем) |
| 8 | migrate (продолжение, тот же шаг для release_order) | конфиги актёров `/etc/metrilark/slot_{a,b}/journal-readback.conf` и `seed-sink.conf` (uid слота, 0400; ключи `pgdata, node_slot, node_incarnation, receipts_dir, socket_dir, database` — crates/ingestion/src/journal_readback/config.rs:40-45; `node_incarnation` = incarnation квитанции bootstrap, run.rs:153-156); слот B: п. 3 (1)–(4); guards a и b `--wait` | конфиги переписываются только при изменении; слот B: проверка `wal_status`, при `lost` — п. 3 (5); guards |
| 9 | migrate-clickhouse | в сетевом пространстве ClickHouse (release.sh:510-517) | то же |
| 10 | worker | worker, salt-rotator; `127.0.0.1:9103/readyz` = 200 | то же |
| 11 | api | `127.0.0.1:9101/readyz` = 200, 45×2 с | то же |
| 12 | ingest | `127.0.0.1:9102/readyz` = 200, 45×2 с; HTTPS `POST /v1/events` через Caddy → 4xx (пропуск, пока Caddy не запущен) | то же |
| 13 | web | `docker exec metrilark-web-1 node -e fetch('http://127.0.0.1:3000/login')` < 500, 30×2 с | то же |
| 14 | caddy | `up --no-deps caddy`; сертификат до 300 попыток; HTTPS `POST /v1/events` → 4xx | 30 попыток |
| 15 | tracker-alias | `/srv/tracker/js/v<ver>/script.js` (иной существующий — отказ), затем алиас (release.sh:721-736) | то же |
| 16 | record | `/var/lib/metrilark/releases.log`; оставить 3 релиза | то же |

Открыто для WP2 (проверить, не решать заново): нужна ли слоту B копия квитанции в своём `receipts_dir`; отвечает ли `repo-ls archive/<stanza>` пустого repo1 до `stanza-create` (проба `repo-detach`, pgbackrest_repo.sh:244-246) — если нет, порядок шага 6 не меняется, а WP4 даёт `repo-detach` режим первого запуска без пробы.

**Идемпотентность** — по фактическому состоянию: initdb ⇔ `PG_VERSION`; журнал ⇔ строка `journal_meta` с `phase='active'`; курсор ⇔ строка в таблице курсора control plane (не текст ошибки); standby ⇔ `pg_stat_replication` (п. 3 (4)); stanza ⇔ `pgbackrest info`; repo2 ⇔ маркер `pgbackrest-detached`; конфиги актёров ⇔ содержимое. Повтор того же `<sha>` ничего не пересоздаёт.

**Откат** — `--rollback <sha>`, порядок release.sh:823-833: preflight (релиз сохранён) → restore (symlink на старый релиз, его host-bin, `apply.sh`; control-pg не пересоздаётся) → tracker-alias → caddy → web → ingest → api → worker → record; без data и migrate, схема не откатывается. Глубина — один релиз. Автоматический откат — один раз, только при сбое шагов 10–14.

**release_order:** имена шагов `migrate` … `tracker-alias` — ровно имена release.sh; абзац «Выкат:» (docs/operations/README.md:310) не меняется. `scripts/ci/release_order.py` дополнительно запускает `host-deploy.sh --dry-run <40×0>` и `--dry-run --rollback`: preflight…data до `migrate`, rollout-порядок из того же `ROLLOUT_ITEMS`, `record` последним, откат — как выше, без `migrate*`. WP2 добавляет в operations абзац «Один узел (этап 6)» вне «Выкат:».

**Приёмка на живом хосте:** первый деплой зелёный; хотя бы один раунд жизненного цикла журнала дошёл до `complete` (без конфигов актёров раунды не завершаются, а `privacy_deadline` закрывает приём — closure.rs:11-13).

## 7. Workflow и шлюз

**Файл** `.github/workflows/release.yml` (ci.yml не меняется). Триггеры: `workflow_run: {workflows: [ci], types: [completed], branches: [main]}` и `workflow_dispatch` (inputs `rollback_sha`, `restart_control_plane`). Условие jobs: `(github.event_name == 'workflow_run' && github.event.workflow_run.conclusion == 'success' && github.event.workflow_run.event == 'push' && github.event.workflow_run.head_repository.full_name == github.repository) || github.event_name == 'workflow_dispatch'`. Checkout — `ref: github.event.workflow_run.head_sha` (иначе возьмётся HEAD `main`, а не проверенный CI коммит); `workflow_dispatch` без `rollback_sha` деплоит HEAD `main`, только если прогон `ci` на этом sha зелёный (проверка через API Actions с read-only токеном прогона). Jobs: `images` → `deploy` → `smoke`, все с `environment: production`.
- **Ворота окружения:** Environment `production` — «Deployment branches: main only»; секреты окружения недоступны pull request'ам из форков; `pull_request_target` запрещён линтером; approval для запусков из форков внешних участников.
- **Concurrency:** `group: deploy-production`, `cancel-in-progress: false`.
- **SSH:** ключ из `DEPLOY_SSH_KEY` в файл 0600; `-o StrictHostKeyChecking=yes -o UserKnownHostsFile=<файл из DEPLOY_KNOWN_HOSTS>`. На хосте `metrilark-deploy` (shell `/bin/sh`, без пароля), `authorized_keys`: `restrict,command="sudo -n /usr/local/sbin/metrilark-deploy-gate"`; sudoers — ровно этот путь, `env_keep += SSH_ORIGINAL_COMMAND`. Шлюз `scripts/deploy/deploy-gate.sh` принимает только: `upload <sha>` (tar.zst бандла на stdin, лимит 2 GiB), `issued` (dotenv на stdin, только issued-имена manifest), `deploy <sha> [--restart-control-plane]`, `rollback <sha>`, `status`.
- **Бандл** (`scripts/deploy/bundle.sh`, WP3) сохраняет раскладку репозитория (release_secrets.py:42-45 ищет `parents[1]/deploy/secrets/manifest.toml`): `releases/<sha>/single/…` (рендер, включая `host/single-escrow.sh`), `scripts/release_secrets.py`, `scripts/deploy/{host-deploy.sh,deploy-gate.sh,host_secrets.py}`, `deploy/secrets/manifest.toml`, `deploy/local-staging/bootstrap/sdk_release.sql`, `sdk/browser/package.json`, `host-bin/*`, `tracker/v<ver>/script.js`, `tracker-version`, `images.lock`, `release.json`. Секретов нет.
- **Smoke** (job `smoke`, URL из переменных `DOMAIN_*`): `https://app.<domain>/login` → 200; `http://app.<domain>/` → 308 на https; `POST https://ingest.<domain>/v1/events` с пустым телом → 4xx и JSON с полем `code`; `GET https://ingest.<domain>/js/script.js` → 200; `Strict-Transport-Security: max-age=63072000` без `includeSubDomains`.
- **Реакция на коды:** 0 и красный smoke → один `deploy-gate rollback <предыдущий sha>`; 4 — хост уже откатился, второго отката нет, прогон красный; 5 — красный, никаких действий; 2/3 — красный, хост на старом релизе.
- **Правила `workflow_lint.py`** (:51-60): верхний уровень ровно `permissions: contents: read`, в jobs не шире; каждый `uses:` — полный SHA (брать из ci.yml); без self-hosted; без `pull_request_target`; ни одного `${{ … }}` внутри `run:` — значения, секреты, `github.event.*` только через `env:`. Docker Hub login — `docker login --password-stdin` из `env`, без сторонних actions.
- **CI перед деплоем:** зелёный `ci` на коммите `main` (набор по умолчанию: 26 шагов, scripts/ci/lib.sh:27). Docker нужен `clickhouse-schema`, `postgres-schema`, `journal-schema`, `alert-rules`, `tzdata` и проверке часов всех шагов вне `HOST_ONLY_STEPS` (lib.sh:32); на `ubuntu-24.04` он есть. Уложится ли в 60 мин — не установлено (ci.yml на Linux не запускался, кеша `target/` нет); время job `images` (zigbuild с нуля) — не установлено, `timeout-minutes: 60`.

## 8. Подготовка хоста

`infra/hosts/single-bootstrap.sh` (WP4) запускает оператор один раз от root. До него: rescue-система Hetzner и `installimage -a -c host/installimage.conf` (п. 2; образ Debian 13 из `ls /root/images` → `host.installimage_image`); runbook `single-host-bootstrap.md` описывает разметку. Затем `python3 infra/render.py single` с переменными п. 2 → `scp` каталога и `scripts/deploy/deploy-gate.sh` → `single-bootstrap.sh --deploy-key '<pub>' --operator-key '<pub>'`. Bootstrap отказывает, если `/srv/journal` не смонтирован, не `xfs` или меньше `host.journal_lv_size`. Повторный запуск безопасен.
- ОС Debian 13; Docker Engine/containerd/Compose по `[docker]` values (apply.sh `docker_engine`), `python3`, `age`, `zstd`, `curl`, `chrony`, `nftables`, `unattended-upgrades` (только security, `Automatic-Reboot "false"`).
- Пользователи: `metrilark-deploy` (п. 7), `metrilark-ops` (ключ владельца, sudo), аккаунты слотов 2101/2102 и группы — `apply.sh accounts`; затем `PermitRootLogin no`, `PasswordAuthentication no`.
- Firewall: Hetzner Cloud Firewall и nftables (`infra/templates/single/host/etc/nftables-single.conf.tmpl`): вход 22/tcp, 80/tcp, 443/tcp, 443/udp, ICMP; остальное drop.
- `/etc/metrilark/compose-profiles` = `single`; `daemon.json` — общий шаблон (`json-file`, 50m × 5). `apply.sh` в режиме single (по `compose-profiles`) пропускает `wireguard`, `node_step_key`, root-ключ `ssh_settings`; nftables — single-шаблон; таймеры копий из `main/host` ставятся, `status-page` и `tang-check` — нет.

## 9. TLS

Только DNS-01 через Hetzner DNS, как требуют дизайн и `infra_caddy_rules.py` (`dns hetzner {file./run/secrets/dns-acme-token}`, :29 и :122-125); правило не меняется. От владельца: зона `<domain>` в отдельном проекте Hetzner Cloud (только DNS), NS у регистратора на Hetzner, API-токен этого проекта, A/AAAA `app.`/`ingest.` на сервер, CAA `0 issue "letsencrypt.org"`. Риск дня: смена NS может распространяться часами; HTTP-01 сегодня не строим.

## 10. Почта

Регистрация требует подтверждения по почте (crates/api/src/passwords.rs:222-251), SMTP с STARTTLS обязателен вне dev (crates/core/src/config/auth.rs:120-134). Настройки: `app.smtp_host` (переменная), `app.smtp_port = 587`, `app.mail_from` (переменная, `robot@<domain>`); `METRILARK__AUTH__SMTP__STARTTLS: 'true'` (deploy/main.yml:272); логин/пароль — п. 5. У провайдера: верификация домена, SPF, DKIM, DMARC `p=none` на старте. Выключено сознательно: `app.bounce_provider = "disabled"` — отказы не читаются, suppression по bounce не пополняется.

## 11. Копии

| Что | Когда (UTC) | Куда | Шифрование | Хранение |
|---|---|---|---|---|
| control-pg, pgBackRest repo1 | WAL непрерывно; full вс 04:30, diff иначе | `<bucket-pg>` (backup-проект) | aes-256-cbc, `pgbackrest-repo1-cipher` | 14 дней (`repo1-retention-full`) |
| ClickHouse, sidecar | ежедневно 03:30 | `<bucket-ch>` | age → `OWNER_RECOVERY_AGE_RECIPIENT` | ротация `ch_rotate.py` |
| Эскроу сгенерированных секретов | первый запуск (до данных) и при изменении | `<bucket-pg>/escrow/` | age → тот же ключ | без удаления |
| Копия перед миграциями | каждый деплой (шаг 5) | repo1 | как выше | как выше |
| Журнал | не копируется (standby на хосте) | — | — | — |

Эскроу (`infra/hosts/single-escrow.sh <file>`): `age -r` → PUT `curl --aws-sigv4 …` с ключом S3 из конфиг-файла `-K` (root, 0600, удаляется после вызова) — ключ не появляется в списке процессов; сбой — ненулевой код. Бакеты pg, ch, evidence — с versioning, без Object Lock; exports — lifecycle Expiration 7 дней. Успех: код таймера `metrilark-backup-*.service`, textfile-метрики в `/var/lib/metrilark/textfile`, записи в `/var/lib/metrilark/backups/pending`; `.done.json` не пишется (нужен `scripts/backup_done.sh`, R-19) — restore-инструменты такие копии автоматически не берут. **В день 1 можно утверждать:** `pgbackrest info` показывает полную копию и архив WAL, `pgbackrest check` проходит; последний объект ClickHouse и файл эскроу скачаны на машину владельца и читаются офлайн-ключом (`age -d`). **Нельзя утверждать:** что восстановление проверено. Не сделано: restore-drill, PITR на чистом хосте, repo2, Object Lock, `.done.json`.

## 12. Первая организация

Новая организация получает trial: 100 тыс. событий / 30 дней, затем приём останавливается (ADR-0004:110-125). План `internal` назначает только CLI оператора: `metrilark org internal-create --owner <user-uuid>` (crates/cli/src/main.rs:103, crates/ops/src/probe_org.rs:48) — он создаёт одну служебную организацию «SLO probe» с фиксированным UUID, делает владельца её owner'ом и отказывает, если `internal` уже есть у другой организации. Собственные проекты владельца получают `internal`, только если живут в этой организации. Запуск — одноразовый контейнер образа app в сетевом пространстве control-pg с логином `cp_operator_cli` (п. 3). Это запись в production-БД: только по явному «да» владельца, не в host-deploy. По умолчанию — trial.

## 13. Пакеты работ

| WP | Владеет путями (буквально) | Интерфейсы | Зависит | Проверка без production-данных |
|---|---|---|---|---|
| WP1 профиль single | `infra/envs/single/values.toml`; `infra/single-allowlist.yml`; `infra/templates/single/**`; `infra/render.py` (включая генерацию compose и запись `COPIED` для `single-escrow.sh`); `infra/hosts/compose.sh`; `scripts/ci/infra_parity.py`; `scripts/ci/infra_compose_policy.py`; `scripts/ci/infra_app_rules.py`; `scripts/ci/infra_caddy_rules.py`; `scripts/ci/infra_guard_rules.py`; `scripts/ci/infra_backup_rules.py`; `scripts/ci/infra_host_rules.py`; `scripts/ci/infra_disk_rules.py`; `scripts/ci/steps.sh`; `scripts/ci/tests/infra_parity_test.py`; `scripts/ci/tests/infra_compose_policy_test.py`; `scripts/ci/tests/infra_caddy_test.py`; `scripts/ci/tests/infra_app_rules_test.py`; `scripts/ci/tests/infra_disk_test.py`; `scripts/ci/tests/release_identity_test.py`; `scripts/ci/tests/infra_single_test.py` (новый) | `render.py single [--release <sha>]` → `build/infra/single/single/`; `METRILARK_OVERRIDE__*` (п. 2); имена сервисов п. 3; ключи `[single]`: `journal_standby_address`, `registry_namespace` | — | render без ошибок; `infra-parity`, `infra-policy` (рендерные правила), `release-order`; красные тесты: `rewired:` на hardening-поле, ключ только в production, лишний опубликованный порт, override вне списка, `--release` без override |
| WP2 деплой на хосте | `scripts/deploy/host-deploy.sh`; `scripts/deploy/deploy-gate.sh`; `scripts/deploy/host_secrets.py`; `scripts/release_secrets.py`; `scripts/ci/release_order.py`; `scripts/ci/tests/release_order_test.py`; `scripts/ci/tests/release_secrets_test.py`; `scripts/ci/tests/host_deploy_test.py` (новый); `docs/operations/README.md`; `docs/operations/runbooks/single-host-deploy.md` (новый: команда деплоя, отката, smoke) | п. 6; глаголы шлюза и бандл п. 7; вызывает `host/apply.sh`, `host/backup.sh`, `host/single-escrow.sh <file>` | WP1 (имена), WP4 (apply single, escrow) — для живого прогона | `--dry-run` против release_order; `shellcheck`; тесты host_secrets (дописывает только недостающее, не печатает значений, `base64:` у fingerprint); шлюз отвергает чужие глаголы и sha; живой прогон — первый деплой на пустой сервер (данных ещё нет) |
| WP3 CI/CD | `.github/workflows/release.yml`; `scripts/deploy/bundle.sh`; `scripts/deploy/install-build-tools.sh`; `scripts/ci/workflow_lint.py` (только расширения); `docs/adr/0009-tech-stack-hosting.md`; `docs/adr/0001-durable-ingestion-log.md`; `docs/adr/0008-retention-backup-restore.md` (только «Поправка 6») | переменные и секреты п. 5; бандл п. 7; `ssh … <verb>` | WP2 (глаголы) | `workflow_lint.py` зелёный; `bundle.sh` без сети собирает бандл из рендера с заглушками |
| WP4 хост и копии | `infra/hosts/single-bootstrap.sh`; `infra/hosts/single-escrow.sh`; `infra/hosts/apply.sh`; `infra/hosts/backup.sh` (только при необходимости); `scripts/backup/pgbackrest_repo.sh` (только если проба первого запуска не проходит, п. 6); `scripts/ci/tests/host_check.sh`; `scripts/ci/tests/single_bootstrap_test.sh` (новый); `docs/operations/runbooks/single-host-bootstrap.md` (новый: разметка, ограничение `metrilark-host`) | `apply.sh` режим single по `compose-profiles`; `single-escrow.sh <file>`; `/usr/local/sbin/metrilark-deploy-gate`, `/etc/metrilark/store/` | WP1 (рендер таймеров и nftables) | `shellcheck`; `host_check.sh` с режимом single; bootstrap на свежем сервере дважды подряд — второй прогон ничего не меняет |

`docs/backlog/stage-6.md` сейчас никто не правит (позже, отдельным проходом по документации).

**WP5 — день запуска** (владелец — В, оператор — О, по порядку):
1. В: проект Hetzner Cloud, CCX33 в FSN1 с Debian 13 и своим SSH-ключом; Cloud Firewall 22/80/443; провайдерские backups выключены. 2. В: отдельный DNS-проект, зона, NS у регистратора, токен; A/AAAA `app.`, `ingest.`; CAA.
3. В: Object Storage — проект backup (`<bucket-pg>`, `<bucket-ch>`, versioning), проект apps (`<bucket-exports>` с Expiration 7, `<bucket-evidence>` с versioning); ключи S3. 4. В: SMTP-провайдер, SPF/DKIM/DMARC, логин/пароль.
5. В: Docker Hub — namespace, токен Read/Write. 6. В: `age-keygen` офлайн; открытый ключ — в variable.
7. В: после вердикта аудита публичного репозитория — сделать его публичным; Environment `production` (только `main`), все variables и secrets п. 5 (домены, бакеты, отправитель, SMTP host, namespace — только там, не в git); approval для форков.
8. О: rescue → `installimage` → перезагрузка → рендер с переменными → `single-bootstrap.sh`; отпечаток host key → `DEPLOY_KNOWN_HOSTS`.
9. О: `workflow_dispatch` release → первый деплой (initdb, слот B, сертификаты) → smoke зелёный.
10. В: скачать `escrow/generated-*.env.age` и расшифровать офлайн-ключом один раз; удалить расшифрованную копию.
11. В: регистрация своим адресом, письмо, организация, проект, сниппет на своём сайте, событие видно в кабинете.
12. О: дождаться, что один раунд жизненного цикла журнала дошёл до `complete` (приёмка п. 6).
13. О: `host/backup.sh pg` и `ch` вручную один раз; `pgbackrest info`; В: офлайн-расшифровка последней копии ClickHouse. 14. В: решение по `internal` (п. 12); О: запуск только после «да».

## 14. Вопросы владельцу (с умолчаниями)

| Вопрос | Умолчание, по которому идёт работа |
|---|---|
| Домен и можно ли сегодня перевести его NS в Hetzner DNS | да; без этого запуск ждёт (HTTP-01 сегодня не строим) |
| Репозитории Docker Hub публичные? | да, pull на хосте анонимный |
| SMTP-провайдер | Resend, порт 587, STARTTLS |
| `internal` для своих проектов | trial; `internal` через служебную организацию после «да» |
| Ручное одобрение деплоя в Environment | нет, автодеплой после зелёного CI |
| Object Lock на бакетах копий | нет |
| Автоперезагрузка после обновлений | нет, вручную |
| Локация | FSN1 (совпадает с endpoints values) |
| Сколько хранить на хосте | 3 релиза |

## 15. Дополнение (2026-12-23): контракт «как построено»

Текст п. 1–14 не менялся. Здесь — то, что код при реализации установил точнее или иначе; ссылки на код коммита `1b3757303`. Если п. 1–14 и этот пункт расходятся, прав этот пункт (и код).

1. **Запрос к шлюзу.** Шлюз запускается без аргументов; запрос — `SSH_ORIGINAL_COMMAND`, не длиннее 128 знаков, вида `^[a-z0-9-]+( [a-z0-9-]+){0,2}$`, sha — 40 hex (deploy-gate.sh:56, 67-68, 95-114). Глаголы: `status`, `issued`, `upload <sha>`, `deploy <sha>`, `deploy <sha> --restart-control-plane`, `rollback <sha>`. Коды: 1 — запрос вне грамматики (одна фиксированная строка на stderr); 2 — отвергнутое содержимое (`upload`, `issued`) или релиз не загружен; 0-5 у `deploy`/`rollback` — код host-deploy.sh; **75 — замок занят**, ничего не изменено, запрос не ставится в очередь (deploy-gate.sh:77-91, 380-386). `status` замок не берёт и печатает `current=<sha|none>` и по строке `kept=<sha>` (:290-300). Только на 75 workflow повторяет вызов — до 10 раз с паузой 60 с, перед каждым `deploy`/`rollback` снова читает `status`; любой другой код (2 тоже) — ответ шлюза, без повтора (release.yml:362-379, 436-481).
2. **Шаги host-deploy и коды выхода.** Деплой: preflight, pull, secrets, install, backup, data, migrate, migrate-clickhouse, worker, api, ingest, web, caddy, tracker-alias, record; откат: preflight, restore, tracker-alias, caddy, web, ingest, api, worker, record, без `data` и миграций (host-deploy.sh:218-241). Коды (host-deploy.sh:30-39, 99-111, 148-167): 2 — отказ, ничего не менялось (preflight, а также отказ в `pull` и `secrets`); 3 — сбой с шага `install` до перезапуска приложений; 4 — шаг приложений (worker…tracker-alias) упал, автооткат к предыдущему релизу прошёл; 5 — автооткат не удался или откатываться некуда, сбой `record`, сбой запрошенного отката: нужен человек. Реакция workflow (release.yml:498-509): 2 и 3 — красный без отката; 4 и 5 — красный, ничего дальше; 0 при красном smoke — один `rollback <прежний>` в job `rollback` (:583-590, 675). Потерянная сессия (255 или 124): прогон на хосте идёт отдельно от сессии (deploy-gate.sh:27-32, 367), результат — только из `status`: если `current=` стал целевым за 30 опросов по 30 с, успех, иначе красный «нужен человек»; если хост уже был на целевом sha, исход не определить и тоже красный (release.yml:482-495).
3. **Сканер заглушек.** Один `scripts/deploy/placeholder-scan.sh` вызывается при сборке бандла (bundle.sh:120-126) и в preflight хоста (host-deploy.d/preflight.sh:53-60); коды: 1 — заглушки, 2 — нечитаемо или не файл. Файлы, скопированные из репозитория байт в байт (список `COPIED_FILES`), и `host/installimage.conf` не сканируются; `compose.json` и остальные порождённые файлы — сканируются (placeholder-scan.sh:13-61). Тест держит список сканера равным списку копий рендера (scripts/ci/tests/placeholder_scan_render_test.py:64-67; нужен PyYAML).
4. **Лимиты загрузки** с обеих сторон: архив не больше 256 МиБ, распакованный не больше 1 ГиБ (bundle.sh:66-67, 194, 235-237; deploy-gate.sh:60-61, 235-237), до начала приёма на разделе `releases/` свободно не меньше 2 ГиБ — лимит распаковки плюс запас 1 ГиБ (:64, 222-229); `issued` — не больше 64 КиБ, значение до 4096 знаков (:65-66).
5. **Evidence-бакет обязателен**, не опционален: имя `BUCKET_EVIDENCE` и пара ключей `S3_EVIDENCE_*` проверяются на пустоту (release.yml:206-210, 400-410), шлюз принимает `issued` только со всеми десятью именами, включая `s3-evidence-*` (deploy-gate.sh:74-76, 141-143), и preflight хоста отказывает без них (preflight.sh:89-94).
6. **Ключ деплоя = root на хосте.** Его держатель загружает бандл, чьи скрипты шлюз исполняет от root (deploy-gate.sh:34-36). Порядок при утечке: docs/operations/runbooks/single-host-deploy.md, «Ключ деплоя = root на хосте», и single-host-bootstrap.md, абзац «Ключ деплоя эквивалентен root».
7. **Pull без логина.** `docker login` есть только в CI перед push (release.yml:244-253); на хосте `docker pull` идёт по digest без логина, шлюз запускает host-deploy под `env -i` (host-deploy.d/prepare.sh:15, 32; deploy-gate.sh:367). Репозитории Docker Hub должны быть публичными для чтения (п. 14).
8. **Эскроу.** `infra/hosts/single-escrow.sh` берёт получателя только из закреплённого при бутстрапе файла и принимает лишь `^age1[02-9ac-hj-np-z]{58}$` (:35, 140-164); любое предложенное иначе значение останавливает эскроу. Входной файл с любой age-идентичностью (`AGE-SECRET-KEY-` в т. ч. постквантовая, или `AGE-PLUGIN-`) отвергается, ошибка чтения тоже — отказ, код 2 (:123-130).
9. **GitHub Environment `production`.** Variables (15): `DEPLOY_HOST`, `DEPLOY_PORT`, `DEPLOY_USER`, `DEPLOY_KNOWN_HOSTS`, `DOCKERHUB_NAMESPACE`, `DOCKERHUB_USERNAME`, `DOMAIN_APP`, `DOMAIN_INGEST`, `MAIL_FROM`, `SMTP_HOST`, `BUCKET_PG`, `BUCKET_CH`, `BUCKET_EXPORTS`, `BUCKET_EVIDENCE`, `OWNER_RECOVERY_AGE_RECIPIENT`. Secrets (11): `DEPLOY_SSH_KEY`, `DOCKERHUB_TOKEN`, `SMTP_USERNAME`, `SMTP_PASSWORD`, `S3_EXPORTS_ACCESS_KEY_ID`, `S3_EXPORTS_SECRET_KEY`, `S3_EVIDENCE_ACCESS_KEY_ID`, `S3_EVIDENCE_SECRET_KEY`, `S3_BACKUP_ACCESS_KEY_ID`, `S3_BACKUP_SECRET_KEY`, `HETZNER_DNS_TOKEN`. Все секреты — уровня окружения: каждый job, читающий их, объявляет `environment: production` (release.yml:74, 522, 591).
10. **Не проверено на реальном хосте:** всё, что runbooks `single-host-deploy.md` и `single-host-bootstrap.md` помечают «не проверено на стенде»; этот пункт описывает код, а не поведение сервера.
