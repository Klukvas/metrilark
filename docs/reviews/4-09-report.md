# 4-09 — инфраструктура как код для staging и production: отчёт

- **Тикет:** [4-09](../backlog/stage-4.md#4-09-infrastructure-as-code-для-staging-и-production). План срезов — [4-09-slicing.md](../plans/stage-4/4-09-slicing.md), решения — [decisions.md](../plans/stage-4/decisions.md).
- **Граница тикета:** ни одного вызова API провайдера, ни `tofu apply`, ни настоящих токенов, ключей и доменов. `apply` — 6-01 (O-9).
- **Состояние на S17:** влиты S1–S8, S10–S15 (S13 — двумя частями a/b, S15 — тремя a/b/c). S9\* и S16\* ждут владельца (пакет R-14). Полный CI на срезах не запускался (правило владельца 2026-12-16): его прогон — перед production.

## Dry-run одной командой

```sh
scripts/ci/infra_dryrun.sh
```

Шаги: отрисовка обеих сред → `infra/check.sh` (init по lock-файлам, `validate`, `plan -refresh=false` staging, production и пробы с заглушками за мёртвым прокси, отрицательный контроль) → `infra-policy` (правила плана и 29 правил отрисованных узлов), `infra-parity`, `infra-secrets` → `release-order` (`scripts/release.sh --dry-run` обеих сред и отката с заглушками всех внешних инструментов) → наборы тестов 4-09 из `scripts/ci/steps.sh` с теми же нижними границами, что в CI. В каждом правиле есть отрицательный пример, и он должен по-прежнему краснеть. Сеть нужна только реестру провайдеров при первом `init` и PyPI для venv CI.

Прогон 2026-12-18 на чистом клоне ветки S17: зелёный.

| Шаг | Результат |
| --- | --- |
| Отрисовка | staging и production → `build/infra/<env>` |
| `tofu` 1.13.11 | `validate` и `plan -refresh=false` staging, production, probe; probe — 6 ресурсов, бэкапы провайдера выключены; чтение API за мёртвым прокси падает (отрицательный контроль) |
| `infra-policy` | 16 правил плана (staging, production, Robot firewall, манифест) и 29 правил отрисованных узлов (4 узла) |
| `infra-parity` | staging и production различаются только в allowlist |
| `infra-secrets` | 101 файл без открытых секретов, 56 секретов манифеста, каждая LOGIN-роль покрыта |
| `release-order` | порядок выката по operations; откат — обратный, без миграций; ни один внешний инструмент не запускался |
| Отрицательные примеры | 16 наборов `scripts/ci/tests` с нижними границами CI |

## Проба S1: `plan` без API

`tofu plan -refresh=false -out` с `HCLOUD_TOKEN` из 64 нулей и фиктивными ключами S3 проходит при закрытой сети к API. Запасной путь карточки (B2-20: `infra-policy` только по `validate`, `plan` — в 6-01) не понадобился. `infra/tofu.sh` — единственный вход: отказывает в `apply`, `import`, `refresh`, командах state и backend, подменяет учётные данные заглушками и закрывает сеть мёртвым прокси. Отрицательный контроль (data source, обязанный читать API) падает на этом прокси.

## Что описано

| Срез | Что | Правила |
| --- | --- | --- |
| S1 | OpenTofu 1.13.11 по sha256, `hcloud` 1.71.0 и `aws` 6.75.0 по lock-файлам двух платформ, корни staging и production | `infra_tofu_test` |
| S2 | Манифест секретов сред, шаг `infra-secrets` | `infra-secrets` |
| S3 | Cloud-узлы, Firewall, cloud-init, ВМ учений; AX42 — входные переменные, правила Robot — данные | `infra-policy` (план) |
| S4 | Бакеты `pg`, `ch`, `exports`, доказательств, `repo2` с lock, версиями и lifecycle ADR-0008 п. 7 | `infra-policy` (план) |
| S5 | DNS в Hetzner (D-4), токен одной зоны, CAA | `infra-policy` (план) |
| S6 | `infra/render.py`, шаг `infra-parity` | `infra-parity` |
| S7 | Образы `app`, `journal`, `web` | `image_checks` |
| S8 | Базы, журнал, ClickHouse на узлах | правила отрисованных узлов |
| S10 | Приложения на узлах, секреты только `*_FILE` | то же |
| S11 | Caddy со своей сборкой и DNS-модулем | то же |
| S12 | Наблюдаемость на узлах | то же |
| S13a/b | Хост: учётки, nftables, WireGuard, юниты актёров; диски, LUKS, Tang, dropbear | `host-*`, `no-snapshots` |
| S14 | `scripts/release.sh`, `release_secrets.py`, закреплённые Docker и Compose | `release-order`, `docker-pins` |
| S15a | State OpenTofu только зашифрованный, `sops/` бакета доказательств | `release_evidence_test` |
| S15b | Образ `control-pg` с pgBackRest 2.60.0, `archive_mode = on` в оба репозитория | `pg-archive` |
| S15c | Таймеры копий на main, `.done.json` пишет оператор, сайдкар `clickhouse-backup` | `backup-schedule` |

## Отступления и принятые риски

| Что | Решение | Где пересмотреть |
| --- | --- | --- |
| Отрисовка подставляет переменные Compose сама (PyYAML), а не через `docker compose config` | локальный Compose 2.21 ≠ закреплённому 5.7.0, шаг не должен требовать Docker (S6) | — |
| Образы не собирались целиком | сборка — в полном прогоне перед production (S7); `control-pg` собран и проверен локально (S15b), `ch-backup` — тот же сайдкар стенда под uid 101 | полный CI |
| Tang 15 из Debian 13 вместо v16 | протокол тот же (S13b) | когда в trixie появится 16 |
| Файлы секретов принадлежат uid читателя, 0400, а не root (D-6) | bind-монтирование root 0400 контейнер не прочтёт (S13a) | — |
| Alloy и cAdvisor с сокетом Docker; CLI копий — root только с `DAC_READ_SEARCH` | S12, S15c | ревью безопасности 4-10 |
| Память control-pg и приложений без цифр ADR | S8, S10 | ревью мощности 4-10 |
| `.done.json` пишет оператор (вариант 3) | роли только на чтение — пакет владельца R-19 (S15c) | после R-19 — 4-07 |
| Копии с primary | до реплики S9\* (запасной путь ADR-0008 п. 4) | после R-14 |
| Офлайн-наборы `ingest_schemathesis`, `schemathesis_hooks`, `ingest_schemas` падают локально (нет зависимостей), так же на main | не 4-09 | полный CI |

## Что ждёт владельца (R-14 и другие пакеты)

- **S9\*** (W-1): journal `replicator` и `monitor` с LOGIN, роль репликации control plane, `pg_hba` production. До этого реплики описаны без входа, копии идут с primary.
- **S16\*** (W-2, W-3): пары age K-1 в `.sops.yaml`, `staging.enc.env` и `production.enc.env` со значениями секретов.
- **R-19:** роли только на чтение для `manifest done` на узле.
- Аккаунты и траты W-5…W-11, офлайн-ключи W-12, `apply` W-15 — 6-01.

## Передано в 6-01

| Что | Откуда |
| --- | --- |
| `tofu.sh` разрешает `apply` (решение владельца), первый `infra/state.sh <env> apply --initial` с K-1 в `age.recipients` | S1, S15a |
| `apply` бакетов с Object Lock провайдером `aws` 6.75.0 на Hetzner (Р-2); настоящий lock `sops/` и `ledger/` | S4, S15a |
| Лимит правил Robot firewall и их применение к AX42 оператором (Р-1) | S3 |
| Путь образа rescue, `initramfs_ip` и режим загрузки AX42, ключ dropbear, thumbprint Tang, перезагрузка с Tang и без | S13b |
| `host.docker_gid` на узле; файл профилей `/etc/metrilark/compose-profiles`; пароли суперпользователей PG при initdb | S13a, S14 |
| Первый настоящий `release.sh`; `stanza-create` и `check` pgBackRest на настоящих бакетах | S14, S15c |
| Совместимость `caddy-dns/hetzner` с API Cloud DNS на настоящей зоне | S11 |
| Live-тест `release_evidence_test` на настоящем бакете (написан, на Garage не запускался) | S15a |
| Замер загрузки записи control plane на ingestion №2 и `linkat` на настоящем томе | 4-12 Q-24 |
