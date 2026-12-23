# Обзор архитектуры

Статус: Принят. Сводка принятых ADR-0001…0010; нормативны сами ADR и контракты. Решения тикета 0-27 (роли перечнем, hold реестра на restore, исход приёма для диагностики) — в [модели данных](data-model.md) и ADR-0004, ADR-0008. Приведён к ним тикетом 0-15 (gate 0-13, находка G-36). Отражает раздел «Архитектура» [плана](../../production-saas-plan.md#архитектура).

## Контекст системы (C4, уровень 1)

```mermaid
flowchart LR
  visitor([Посетитель сайта клиента])
  clientBackend([Backend клиента])
  user([Пользователь кабинета:<br/>owner / admin / viewer])
  metrilark[[Metrilark]]
  payments([Платёжный провайдер<br/>выбирает владелец, O-4])
  email([Email-провайдер, SMTP<br/>выбирает владелец, O-3])

  visitor -- "браузерный трекер,<br/>публичный ID" --> metrilark
  clientBackend -- "серверный SDK,<br/>backend key" --> metrilark
  user -- "кабинет, HTTPS" --> metrilark
  metrilark -- "checkout, подписки" --> payments
  payments -- "подписанные webhooks" --> metrilark
  metrilark -- "приглашения, recovery,<br/>уведомления о квотах" --> email
```

## Контейнеры (C4, уровень 2)

```mermaid
flowchart TB
  subgraph edge[Один origin]
    web[Next.js кабинет<br/>SSR / BFF, без собственных прав]
    api[Rust control + query API<br/>/api/*]
  end
  ingest[Rust ingestion API<br/>+ budget_sampler]
  log[(journal-pg: журнал и ключи dedup<br/>отдельный кластер PostgreSQL<br/>синхронная реплика, ADR-0001)]
  worker[Rust worker-лидер<br/>цикл записи, сборщик дня,<br/>задача ledger, обслуживание]
  pg[(PostgreSQL control plane<br/>tenancy, ключи, ledger,<br/>реестр удалений, аудит)]
  ch[(ClickHouse<br/>raw, визиты, агрегаты)]
  s3[(Объектное хранилище<br/>копии, экспорты,<br/>бакет доказательств)]

  web --> api
  api --> pg
  api --> ch
  api -- "экспорты" --> s3
  ingest -- "ключи, план, соль visitor<br/>только primary (ADR-0001 §13)" --> pg
  ingest -- "ключи + запись одной транзакцией,<br/>ACK после flush на реплике" --> log
  ingest -- "зеркало квоты quota_state_upsert" --> pg
  log --> worker
  worker --> ch
  worker -- "usage ledger, ledger_cursor" --> pg
  worker -- "ledger_position" --> log
```

| Контейнер | Ответственность | Масштабирование | Модуль workspace |
| --- | --- | --- | --- |
| Next.js | UI и SSR. Запросы `/api` в Rust направляет Caddy, а не Next | Один экземпляр (конверт) | `frontend/` |
| Control + query API | Auth, tenancy, проекты, ключи, отчёты, экспорт, экран потребления, outbox писем | Два экземпляра; бюджет запросов отдельно от ingestion | `identity`, `control`, `query` |
| Ingestion API | Приём, валидация, очистка, admission и квоты, ACK; `budget_sampler` — учёт бюджетов и квоты, зеркало в control plane | Два экземпляра, по одному на узел; Caddy `round_robin` | `ingestion` |
| Worker | **Один лидер** (сессионный advisory lock в `journal-pg`) и standby на втором узле. Задачи лидера: цикл чтения журнала и записи в ClickHouse с карантином ([ADR-0006](../adr/0006-clickhouse-dedup-aggregates.md) п. 3, п. 9); сборщик дня (п. 6, пользователь ClickHouse `builder`); задача ledger ([metering.md](../contracts/metering.md)); задания обслуживания ClickHouse под общим lock — удаления проектов и trial-retention CH (`DELETE IN PARTITION`, пользователь `maint`, тикет 4-06), сверка агрегатов ([ADR-0007](../adr/0007-deletion-lifecycle.md) п. 8, 13; консилиум 3-15 / S3-01). CP-часть trial-retention (floors → D − 91, `frozen_day_digest`, `data_gaps`) — ночные задания 3-01 / `cp_collector`, не CH-DELETE. Партиций потребителей нет | Не масштабируется горизонтально; пропускная способность ≥ 2000 EPS на разбор отставания | `processing`, `metering`, `ops` |
| PostgreSQL 18 (control plane) | Источник истины для control plane и денег: tenancy, сессии, ключи, план, ledger, реестр удалений, `quota_state` | Primary на основном узле, асинхронная физическая реплика на втором; PITR через pgBackRest | — |
| PostgreSQL 18 (`journal-pg`) | Журнал приёма, ключи дедупликации, `quota_usage`, курсоры ([ADR-0001](../adr/0001-durable-ingestion-log.md)). Отдельный кластер: без PITR и бэкапов, своя ФС 40 ГиБ на каждом узле | Primary на основном узле, синхронная реплика на втором; при её недоступности `journal-guard` переводит приём в деградированный режим; promote вручную с fencing | — |
| ClickHouse LTS 26.8 | Аналитика: raw `ReplacingMergeTree` с чтением через `FINAL`, визиты и агрегаты пересобираются по дням | Один узел, без репликации и Keeper | — |

**Бюджет памяти worker — 512 МиБ** ([capacity.md](capacity.md) §2): два пакета в полёте по ≤ 32 МиБ; сборщик дня и задания обслуживания работают SQL-запросами внутри ClickHouse и в памяти worker почти ничего не держат; задача ledger читает журнал пакетами. Бюджет проверяется в 5-02 со всеми задачами лидера одновременно.

Стек и версии — [ADR-0009](../adr/0009-tech-stack-hosting.md). Крейты workspace: `core`, `identity`, `control`, `ingestion`, `processing`, `query`, `metering`, `ops`, а также `storage` (клиенты PostgreSQL и ClickHouse до 1.0), `server` (HTTP-слой на axum) и `testkit` (помощники тестов) — сделано в 1-01 (находка gate m3-12); бинарники `api`, `ingest`, `worker`, сервис `salt-rotator` того же бинарника, что worker и подкоманды `metrilark migrate`, `metrilark failover`, `metrilark restore`, `metrilark registry reconcile`. Точные пути фиксирует тикет 1-01.

### Размещение

| Узел | Состав |
| --- | --- |
| Основной (dedicated AX42, Хельсинки) | Caddy (кабинет, `/api`, `ingest.`), ingestion №1, активный worker-лидер, API × 2, Next.js, PostgreSQL control plane (primary), ClickHouse, `journal-pg` (primary), `journal-guard` |
| Второй (Cloud CX43, Хельсинки) | Caddy (`ingest.`), ingestion №2, standby worker, реплика control plane, синхронная реплика `journal-pg`, `journal-guard` (активен только после promote), Tang, Prometheus, Loki, Grafana |
| Hetzner Object Storage, FSN1 | Проект `backup`: бакеты `pg` (pgBackRest `repo1`) и `ch` (полные копии ClickHouse, `age`), с Object Lock. Проект `exports`: экспорты, 7 дней ([ADR-0008](../adr/0008-retention-backup-restore.md) п. 7) |
| Второй EU-провайдер (O-13) | Бакет доказательств: копия реестра удалений, манифесты, архив `ledger/`, SOPS-бандл; pgBackRest `repo2` |

Узлы связаны WireGuard. Всё запускается Docker Compose.

## Ключевые потоки

### Приём события

```mermaid
sequenceDiagram
  participant SDK
  participant I as Ingestion API
  participant CP as Control plane (кеш)
  participant L as journal-pg
  participant W as Worker-лидер
  participant CH as ClickHouse
  participant PG as Control plane

  SDK->>I: POST /v1/events (event_id, payload)
  I->>CP: ключ или публичный ID из кеша (TTL 60 с)
  I->>I: шаг 0a: 401 / 403 / 410, 415, 413, лимит префикса IP
  I->>I: шаг 0b: лимиты EPS, доля ключей, квота public_browser, объём staging public_browser
  I->>I: шаги 1–2: схема, очистка, фильтр hostname, отпечатки
  I->>L: advisory lock и поиск ключей (ADR-0001 §5)
  I->>I: шаги 5–6: проверки времени, квота и объём staging trusted_server, бюджеты журнала
  alt Квота, лимит или журнал полон
    I-->>SDK: 429 / 503 + Retry-After
  else
    I->>L: ключи + запись одной транзакцией, accepted_at
    L-->>I: COMMIT после flush на синхронной реплике
    I-->>SDK: 202 (или исходный результат повтора после барьера LSN / 409)
    W->>L: чтение по горизонту xmin, курсор (txid, seq)
    W->>W: барьер LSN: запись есть на реплике
    W->>CH: вставка raw (схлопывание при чтении, ADR-0006), битая запись — в карантин
    W->>L: CAS journal_cursor + processed_until
    W->>PG: задача ledger: учёт (ledger_cursor, journal_cursor]
  end
```

Порядок проверок — [ADR-0002](../adr/0002-event-time-and-dedup.md) §9.

### Отчёт

API проверяет сессию и членство ([ADR-0003](../adr/0003-dashboard-auth-sessions.md)), ставит запрос в очередь организации (3 выполняемых, 16 в очереди, [ADR-0004](../adr/0004-quota-admission-control.md) п. 12) и выбирает источник по дню: готовые дни — из агрегатов, сегодня и «грязные» дни — из `events_raw FINAL`, замороженные дни старше raw — из агрегатов с их `metrics_v`, периоды из `data_gaps` — «данные недоступны» ([ADR-0006](../adr/0006-clickhouse-dedup-aggregates.md) п. 6, п. 7). Свежесть — `processed_until` из `ingest_checkpoint`.

### Удаление проекта или организации

Запрос → `deleting.scheduled`: чтение и экспорт закрыты сразу, ключи приостановлены, ingestion отвечает 410; 7 суток окна отмены → fence (реестр удалений, копия у второго провайдера) → `fence_ack` (worker и сборщик видят fence) → `journal_purge`, мутации ClickHouse в окнах обслуживания, очистка экспортов и control plane → проверка `count() = 0` → `deleted`. Копии истекают не позже 35 дней после очистки живых данных ([ADR-0007](../adr/0007-deletion-lifecycle.md)).

### Восстановление

Одна команда `metrilark restore` ([ADR-0008](../adr/0008-retention-backup-restore.md) п. 14): всё закрыто → control plane (promote или PITR) → reconcile реестра → auth (revoke-all, expire-tokens) → уничтожение ключей экспортов удалённых сущностей → отмена старых писем и карантин вызовов провайдера → журнал (promote или новая эпоха с засевом квот) → ledger (архив, журнал или `quota_usage`) → сверка с провайдером → открыть ingestion и ротатор соли → открыть кабинет без отчётов и экспортов (RTO control plane) → ClickHouse из полной копии, реестр, курсор, replay, пересборка, `raw_floor_date`, `data_gaps` → `restore verify` → открыть отчёты и экспорты. Проверка соли идёт сразу после promote или PITR control plane (находки gate N3-06, N3-08). Promote при потере основного узла — [ADR-0001](../adr/0001-durable-ingestion-log.md) §4.

### Подтверждение оплаты

Checkout у провайдера → возврат пользователя ведёт в pending → подписанный webhook → идемпотентный inbox → сверка с API провайдера → состояние подписки в control plane → план в кеше ingestion (≤ 60 с) меняет точку остановки квоты. Возврат из checkout сам по себе тариф не активирует. Детали — тикет 4-04, провайдер — O-4.

## Сквозные требования

- **Изоляция:** организация определяется сервером. Каждый запрос, фоновая задача и ключ кеша включает `organization_id`, `project_id`, `environment_id`.
- **Память:** byte budgets очередей, ограниченные каналы и пулы. Нет постоянных буферов на каждый проект и нет состояния кардинальности в ingestion.
- **Совместимость:** схемы и контракты меняются по схеме expand/contract. Старые SDK работают в опубликованном диапазоне версий (тикет 0-20).
- **Наблюдаемость:** JSON-логи tracing без IP, секретов и payload событий; метрики Prometheus (очередь, свежесть, RSS, ошибки, карантин, ответы приёма `ingest_responses_total{status, reason}` для SLO — [ADR-0001](../adr/0001-durable-ingestion-log.md) §11); Loki и Grafana на втором узле; внешний heartbeat (O-12).
