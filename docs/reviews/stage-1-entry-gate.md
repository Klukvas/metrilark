# Входной gate этапа 1

- **Тикет:** 0-35. **Дата:** 2026-11-12.
- **База:** `main`, `da8d8aa`; ветка `t/0-35-stage-1-entry-gate`.
- **Вердикт:** **FAIL — вход в этап 1 закрыт**. После сведения: **6 major, 3 minor**. Новых blocking в проверенной узкой области не обнаружено.

Предыдущий полный [gate 0-30](stage-0-gate-3.md) зафиксировал 0 blocking. Этот отчёт использует ту базовую оценку и результаты последующей волны исправлений; он **не подтверждает заново 0 blocking во всём корпусе**. По [правилу 1 стадийного gate](../process/workflow.md#стадийный-gate) шесть открытых major области этапа 1 уже достаточны для отказа во входе.

## Область и метод

Проверена область [карточки 0-35](../backlog/stage-0.md#0-35-входной-gate-этапа-1): требования 1-03…1-06, 1-08…1-10, 1-13, их ADR и контракты, включая создаваемые этапом 1 объекты будущих этапов. Входами стали все блоки «Для gate 0-35» в [передаче](stage-0-fix-handoff.md): после 0-32, после 0-31 и 1-12, после 0-34, после 0-33. Проверялось итоговое состояние документов, а не отдельно каждый исторический коммит.

Проведены ровно два прохода:

1. Три свежих независимых read-only ревьюера: архитектор control plane, security/privacy, QA. Сырые результаты: архитектор — 4 major и 2 minor, security — 4 major, QA — 2 major. Сырые числа содержат дубли и не складываются в итог.
2. Целевой консилиум тех же трёх ролей по девяти сведённым вопросам: критичность, этап, доказательства, разногласия. Это второй проход, без нового обхода корпуса. QA уточнил оценку G7 и отделил ошибочные метаданные M2 от major. Все трое голосовали за FAIL.

Третий проход и полный четвёртый gate этапа 0 не проводились. Итоговый diff отчёта (`fb955a9`) прошёл отдельное свежее QA: PASS, 0 findings. Это проверка точности отчёта, а не третий проход корпуса; вердикт о готовности контрактов остаётся FAIL. После собственной проверки координатор слил результат в `main` через `--no-ff`.

## Находки после консилиума

Ссылки ведут к исходным файлам; номера строк относятся к базе `da8d8aa`. «Этап» означает область, до открытия которой нужно устранить проблему; у будущей runtime-логики отдельно указан её исполнитель.

### G1 — major, этап 1: расходятся владельцы SQL и разрешённые файлы

**Доказательство:** [data-model.md](../architecture/data-model.md):991–992, 996 относит `lifecycle_cancel`, `lifecycle_cancel_failed`, `property_keys_delete_request` только к 4-06. [stage-1.md](../backlog/stage-1.md):108, 126 требует их логику уже в 1-05/1-06; 1-03 создаёт эти функции (:50, 74). При этом области записи 1-05 (:99) и 1-06 (:119) не включают миграции. Аналогично миграция `email_suppression` принадлежит 1-04 (модель:789; карточка:93), но его список файлов (:80) разрешает только крейты.

**Последствие:** исполнитель либо выходит за владение файлами, либо оставляет необходимые этапу 1 тела функций/DDL до этапа 4. Наличие имени функции в 1-03 это противоречие не устраняет.

**Исправление:** синхронизировать таблицу владельцев, сквозную таблицу и области записи: DDL/начальные функции — 1-03, тела операций этапа 1 — 1-05/1-06, миграция suppression — 1-04 с разрешёнными SQL-файлами. Runner и его операции оставить 4-06. Закрыть до 1-03…1-06. **Голоса: 3/3 major.**

### G2 — major, этап 1: массовые auth-команды требуют отключённую роль

**Доказательство:** [stage-1.md](../backlog/stage-1.md):90 требует `auth revoke`, `revoke-all`, `expire-tokens` в 1-04. [Модель](../architecture/data-model.md):532, 1008 относит массовые операции к `cp_failover` и restore 4-07/4-08; по карточке:55 и модели:517 эта роль остаётся NOLOGIN без грантов до 4-07. У `cp_operator_cli` (модель:533, 1020) определён отзыв сессий пользователя, но нет прав на `expire-tokens`.

**Последствие:** принять 1-04 по всем трём командам с текущей матрицей прав нельзя.

**Исправление:** до 1-04 согласовать контракт команд, роли, границы операции и её тесты. Архитектор и security рекомендуют явно перенести массовые restore-команды и их тесты в 4-07, оставив отзыв одного пользователя в 1-04; QA предпочитает ограниченную операцию этапа 1. Конкретное решение реализации здесь не принято: его должен зафиксировать отдельный scoped консилиум исправления. Досрочно включать `cp_failover` нельзя. **Голоса: 3/3 major; разногласие о способе исправления сохранено.**

### G3 — major, этап 1: общий SQL lint запрещает разрешённый поиск секретных хешей

**Доказательство:** [stage-1.md](../backlog/stage-1.md):65 и [модель](../architecture/data-model.md):488 формулируют запрет `RETURNING` чувствительной колонки и предикатов по ней без ограничения на роль/операцию. Но allowlist (:496, 499) прямо разрешает `cp_api` поиск сессии по `id_hash` и чтение `one_time_token.token_hash`; SQL погашения токена (:114) содержит `WHERE token_hash = $1`.

**Последствие:** буквальное выполнение обязательного lint ломает auth; ослабление без контракта может открыть чтение ключа экспорта.

**Исправление:** до 1-03 уточнить lint по роли и операции: сохранить запрет чтения/проверки `export.enc_identity` при обнулении, разрешить только именованные lookup-пути allowlist. Добавить положительный тест разрешённого auth lookup и отрицательный тест чтения/предиката ключа экспорта. **Голоса: 3/3 major.**

### G4 — major, контракт этапа 1; runtime 4-04: сброс флага подписки не имеет разрешённого перехода

**Доказательство:** [ADR-0007](../adr/0007-deletion-lifecycle.md):133 и [модель](../architecture/data-model.md):429 требуют сбрасывать `deletion_job.subscription_cancel_by_deletion` по webhook `resumed`, сохраняя его при эхо `cancel_scheduled`. У `cp_api` на `deletion_job` только SELECT (:527), именованной функции сброса в перечне переходов (:541–555) нет. [Карточка 1-05](../backlog/stage-1.md):109 переносит подключение провайдера и флага в 4-04, но объект и границы привилегий создаёт 1-03.

**Последствие:** будущий обязательный переход пока не реализуем по закрытому перечню прав; расширение прав в обход lifecycle-контракта небезопасно.

**Исправление:** до 1-03/1-05 определить именованный ограниченный переход, вызывающую роль, владельца и этап активации EXECUTE. Live/fake webhook-тесты `resumed` и `cancel_scheduled` остаются 4-04; будущие права не включаются досрочно. Обёртка этим тикетом не проектируется и не реализуется.

**Голоса: 2:1 за major контракта этапа 1.** Архитектор и security: правило 1 охватывает объекты будущих этапов, создаваемые 1-03. **Особое мнение QA:** считать только этапом 4, поскольку карточка 1-05 явно откладывает флаг и провайдера. Большинство оставляет G4 препятствием входу этапа 1.

### G5 — major, этап 1: janitor не может отменить письма истёкшей регистрации

**Доказательство:** [модель](../architecture/data-model.md):123–124, [ADR-0003](../adr/0003-dashboard-auth-sessions.md):246, 250 требуют при истечении заявки обнулить её адрес, отменить ожидающие строки outbox и сразу обнулить `recipient`. Но `cp_janitor` (модель:528) имеет для outbox только SELECT `id`, `state`, `created_at`, `sent_at`, `deletion_job_id` и DELETE: нет чтения `registration_request_id`, UPDATE `state`/`recipient` или соответствующей функции.

**Последствие:** после истечения заявки остаются письмо на отправку и копия адреса, хотя нормативный срок хранения закончился.

**Исправление:** определить в 1-03 атомарную ограниченную операцию отмены по истёкшей заявке, без чтения адреса janitor; логику вызова и тест «истёкшая заявка + pending/deferred outbox» — в 1-04. Закрыть контракт до этих тикетов. **Голоса: 3/3 major.**

### G6 — major, этап 1: нечем отмерить 48 часов после failed/cancelled

**Доказательство:** [ADR-0003](../adr/0003-dashboard-auth-sessions.md):247, [ADR-0008](../adr/0008-retention-backup-restore.md):80 и [модель](../architecture/data-model.md):151 требуют 48 ч после терминального состояния outbox. В колонках модели (:139–142) есть только `created_at` и `sent_at`; последний уже занят временем отправки для бюджета приглашений (:141). Терминального времени для `failed`/`cancelled` нет, и janitor (:528) его не читает.

**Последствие:** чистка по `created_at` может удалить строку раньше 48 ч после позднего отказа/отмены; по `sent_at` такие строки не очистятся либо изменится смысл бюджета.

**Исправление:** до 1-03/1-04 определить `terminal_at` или эквивалент с единой семантикой, грант janitor и тесты на управляемых часах для поздних `failed`/`cancelled` и успешного `sent`. **Голоса: 3/3 major.**

### G7 — minor, этап 1, до 1-10: карточка выходного gate слабее общего правила

**Доказательство:** [stage-1.md](../backlog/stage-1.md):168 требует только отсутствие блокирующих находок. [Workflow](../process/workflow.md):69, правило 4, требует 0 открытых major области и тест/CI на каждую закрытую major.

**Исправление:** явно повторить обязательное правило в критерии 1-10; при приёмке оно уже обязательно независимо от этой правки. **Голоса: 2:1 за minor** (security и QA: приоритет общего правила не позволяет принять gate с major). **Особое мнение архитектора:** major, поскольку слабый локальный критерий может привести к ошибочной приёмке.

### M1 — minor, этап 1: устаревшая сводка прав deletion_job

**Доказательство:** [contracts/README.md](../contracts/README.md):152–153 пишет `cp_api SIU deletion_job`, тогда как [модель](../architecture/data-model.md):527, 539 разрешает SELECT и переходы только через функции. Это риск копирования неверных грантов из сводки; генератор 1-03 обязан опираться на модель.

**Исправление:** привести обе строки сводки к SELECT + именованным функциям. **Голоса: 3/3 minor.**

### M2 — minor, этап 1: неверны указатели владельцев в сквозной таблице контрактов

**Доказательство:** [contracts/README.md](../contracts/README.md):216 относит CHECK диагностики/outcome к 1-03, хотя эти таблицы и функции создаёт 3-06 ([модель](../architecture/data-model.md):795). Строка :218 указывает только 3-05, пропуская контракт `primary_goal_id: null` и отказ на непустой patch в 1-06 ([stage-1.md](../backlog/stage-1.md):125, OpenAPI:1612–1619, 4675). Строка :219 относит колонку `agg_floor_date` к 3-01, хотя миграция проекта — 1-03 (модель:241, 254, 788), а 3-01 ведёт retention.

**Исправление:** исправить ссылки на DDL, API и владельца runtime отдельно. Основные карточки и модель уже задают нужные этапы. **Голоса: 3/3 minor**; QA во втором раунде отделил эти метаданные от major.

## Закрытие прежних major области этапа 1

«Покрыто текстом» означает устранение прежнего пробела в документах, а не готовый код или пройденный runtime-тест. Все ID из карточки 0-35 учтены; частичное закрытие не засчитано как полное.

| Major 0-30 | Итог в области этапа 1 и основание |
| --- | --- |
| N3-01 | **Частично:** именованные DEFINER-переходы и закрытый EXECUTE определены (модель:539–557, stage-1:50–64); конфликт владельцев остаётся G1. |
| N3-02 | **Покрыто текстом:** аудит, outbox и переходы одной транзакцией внутри функций; модель:539, 549–550, 536; DDL 1-03, runner 4-06. |
| N3-03 | **Частично:** раздельная нотация S/I/U/D и allowlist устраняют чтение секретов janitor/runner (модель:484–504, 528, 536); буквальный SQL lint остаётся G3. |
| N3-04 | **Покрыто текстом:** SELECT `ledger_cursor` у failover (:532), `maintenance_pause` у runner (:536). Активация будущих ролей остаётся 4-07/4-06. |
| N3-05 | **Покрыто в части этапа 1:** будущие роли без прав до владельцев, функции создаются без доступного EXECUTE (stage-1:55–56; модель:534, 510–521). `ledger_archive_load` — 3-03/4-07, не новая реализация этапа 1. |
| N3-09 | **Покрыто текстом и зависимостью:** формы полей, чужие target, SecretString и canary определены в [privacy.md](../contracts/privacy.md):272–309; 1-13 — зависимость 1-04 и 1-10 (stage-1:79, 185–199). Код 1-13 ещё не написан. |
| N3-10 | **Покрыто текстом:** бессрочные backend keys без name/created_by после purge, модель:293–297, 536; [lifecycle.md](../contracts/lifecycle.md), «Что остаётся». Обезличивание — будущий 4-06. |
| N3-11 | **Покрыто текстом:** `registry_hold`, `Member.user_deleted`, nullable email, коды приглашений и hold без deletion_job — OpenAPI:51–62, 4245–4257, 4563–4586; stage-1:111, 126. |
| N3-12 | **Покрыто текстом:** property_keys остаются бессрочно, внутреннее cancelled скрыто; модель:430–433, OpenAPI:4970 и далее, stage-1:126–127. |
| N3-13 | **Частично:** флаг, условия resume и эхо определены (ADR-0007:133, модель:429); разрешённый сброс отсутствует — G4. |
| N3-14 | **Покрыто текстом:** snapshot получателей на fence, outbox по notify_user_ids, очистка target_name janitor — модель:133–135, 429, 528. Реализация писем deleted — 4-06. |
| N3-15 | **Покрыто для этапа 1:** синхронные SMTP-коды и отсутствие нового CSRF-исключения — ADR-0003:242–245; stage-1:93–94. Опрос провайдера — 4-08, доступность API остаётся O-3. |
| N3-20 | **Покрыто текстом:** queued/running → failed/account_deleted, функция удаления аккаунта и reapply — модель:441–443; stage-1:110; OpenAPI:5728–5729. Код 1-05/4-06 ещё впереди. |
| N3-21 | **Покрыто текстом:** CHECK ready с ключом, при обнулении ready → expired — модель:443, 528. Реальная чистка экспортов — 4-06. |
| N3-22 | **Покрыто контрактом:** таблица и триггер deleted в 1-03, upsert/идемпотентность в 1-06, collector в 3-02; stage-1:50, 126; модель:527, 535, 548, 788. Конфликт владельца тела функции учтён в G1. |

## Сквозная проверка области этапа 1

Сопоставлены [таблица 0-31](../architecture/data-model.md#сквозная-проверка-0-31-работа-из-adr--роль--грант-или-функция--тикет), [таблица 0-33](../contracts/README.md#сквозная-проверка-0-33) и [карточки этапа 1](../backlog/stage-1.md). Ниже — контрольные цепочки по каждому виду работы в этой области. Будущие операции учтены как контракты, без выдачи прав раньше срока.

| Работа из ADR/контракта | Роль → грант/функция | Тикет и результат |
| --- | --- | --- |
| Auth, токены, worker писем (ADR-0003 пп. 5, 9) | cp_api → SIUD auth_session/one_time_token/outbox; sensitive allowlist | DDL 1-03, логика 1-04; G3. |
| Ночные чистки адресов/писем (ADR-0003 п. 9, ADR-0008 п. 1) | cp_janitor → ограниченные S/U/D, S maintenance_pause | 1-03/1-04; G5, G6. |
| Auth CLI (ADR-0003 п. 13) | cp_operator_cli → отзыв пользователя; cp_failover → массовый restore | 1-04 против 4-07/4-08; G2. |
| Организации, членство, аудит, owner assign (ADR-0003 пп. 5, 6, 14) | cp_api → membership, audit; cp_operator_cli → membership, authz_version, письмо по user_id | 1-03/1-05; модель:533, 1019. |
| Удаление аккаунта (ADR-0003 п. 16) | cp_api → account_delete_request; cp_failover → account_delete_reapply позднее | 1-03/1-05; reapply 4-07. |
| Запрос/отмена удаления, сбой PUT (ADR-0007 пп. 2, 11) | cp_api → lifecycle_schedule/cancel/cancel_failed | 1-03/1-05/1-06; G1; будущая подписка G4. |
| Property keys, монотонный deleted (ADR-0007 п. 9) | cp_api → property_keys_delete_request, триггер cp_owner | DDL 1-03, логика 1-06, collector 3-02; G1. |
| Проекты, среды, ключи, timezone (ADR-0003 п. 10, ADR-0005 п. 3) | cp_api → разрешённые колонки project/key; cp_ingest → backend_key_touch позже | 1-03/1-06; права ingestion 2-02. |
| Hold, Member, primary_goal_id, agg_floor_date | cp_api → S registry_hold/project/user с API-фильтрами | DDL 1-03, tenancy 1-05, API 1-06; primary_goal_id-колонка 3-05; M2. |
| Объекты будущих deletion/restore/diagnostics | роли будущих этапов → NOLOGIN, без грантов и EXECUTE | 1-03 создаёт CP-объекты; активация по владельцам 2-02/3-01/3-03/4-06/4-07; diagnostics DDL 3-06. |
| Frontend, кеш, step-up, CSP (ADR-0003 пп. 2, 6, 11, ADR-0010 п. 7) | UI без DB-роли → API с проверкой сессии/CSRF/членства; SSR только GET | 1-08 DTO/CSP, 1-09 настоящий API, 1-10 IDOR/контекст; G7. |
| Redaction по форме полей (privacy «Логи и трассировка») | слой telemetry → allowlist, формы и canary, без DB-гранта | 1-13 до 1-04, контроль в 1-10; ещё не реализовано. |

## Решения по всем передачам «Для gate 0-35»

| Вход | Диспозиция |
| --- | --- |
| 0-32: последний a7fc2a2, согласованность передач | Проверено текущее состояние ADR/auth/privacy и связей 1-13/1-04, флага и получателей. Прежние пробелы разделены в матрице выше; G4 остаётся. Отдельное per-commit ревью a7fc2a2 не заявляется. |
| 0-32: особое мнение по bounce-webhook, O-3 | Выбран опрос без нового входящего маршрута; N3-15 покрыт в части этапа 1. Особое мнение архитектора о подписанном webhook сохранено в ADR-0003. Если у выбранного провайдера нет API отказов, решение пересматривается; консилиум не закрывает O-3. |
| 0-31/1-12: f6c7c40, 647cbe5, c991103, роли против ADR, таблица против backlog | Проверены итоговые роли, переходы и таблицы после 0-32/0-33/0-34, без отдельного ревью каждого коммита. Выявлены G1–G6 и M1/M2. |
| 0-31/1-12: DDL, grants, триггер и функции; Linux | Живой PostgreSQL ещё не проверяет эти объекты: миграций 1-03 нет. Нельзя считать CI-проверки грантов выполненными. Linux runner остаётся O-8/6-01. |
| 0-34: d6601ce, c5711a7, метки этапов | Итоговые метки карточки 0-35 подтверждены для ограниченной области: N3-07/24 — этап 2; N3-05/17/18/19/23/24 — этап 3 в указанных частях; N3-05/06/07/08/15/16/25 — этап 4. Это не проверка будущего runtime. Новые G1–G6 отнесены к этапу 1 самим gate, G4 большинством. |
| 0-34: 1-13, property_key_registry, сквозная таблица | 1-13 входит в область и является зависимостью 1-04/1-10. Таблица и триггер property_key_registry действительно перенесены в 1-03, collector не активируется там; конфликт тела функции остаётся G1. |
| 0-34: ротатор и 504; 6-03 «недостаточно данных» | Итог 0-33 — отдельный ротатор без чтения maintenance_pause, явная остановка/старт в restore. Контракт Rust 8 с < Caddy 10 с и любой 504 плохой принят, live-проверки — 2-02/4-08. «Недостаточно данных» в 6-03 не расширяет область этапа 1 и здесь не переутверждается. |
| 0-33: 9ec588c, 006a174; N3-18 | Сверено текущее состояние контрактов и backlog. Особое мнение security об исключении серверных целей из итога сохранено; решение 422/no_visitor_identity относится к 3-05 и gate 3-12, не новое решение 0-35. |
| 0-33: новые hold/Member, history_not_retained/agg_floor_date, reports pause, 429 createProject, primary_goal_id | В API/модели/карточках есть необходимые определения и границы этапов (модель:254, 465; OpenAPI:1612–1619, 4563–4586, 4675; stage-1:111, 125–130). Ошибочные указатели сводки выделены M2. |
| 0-33: сквозная таблица | Сверена с моделью и backlog, без изменения контрактов; M1/M2 и G4 не скрыты за наличием строки таблицы. |
| 0-33: непроверенные runtime-допущения | Rust/Caddy 8/10 с и возможный 502 при недочитанном теле — 2-02; статус метрики после handle_errors и запасное переписывание 504 — 2-02/4-08, не проверены live. Production pgBackRest io-timeout — 4-07; ранее проверенное 10 с не доказывает 60 с. Новые предупреждения redocly заново не проверялись. O-3 открыт. |

## Передача исправлений и условия открытия

Решение консилиума после второго прохода — **исправить**, не принимать шесть major с остаточным риском. Новые номера тикетов этим отчётом не выдумываются и новые задачи не запускаются. Координатору передаются два согласованных пакета для назначения владельцев и ID:

- **A — контракты и права:** G2–G6, с сохранением этапов активации ролей, ограниченных операций и отдельной future-runtime проверки G4 в 4-04.
- **B — миграции, владение файлами и критерии приёмки:** G1, G7, M1, M2; синхронизация модели, сводок и backlog без досрочной реализации будущих этапов.

Открыть этап 1 можно только после доказанного устранения всех шести major в его области по стадийному правилу; этот отчёт разрешения не даёт. G7 не ослабляет обязательный выходной критерий 1-10: 0 major, закрытие каждой — тестом или CI.

## Механические проверки и ограничения

В worktree 0-35 выполнено:

- `python3 -I docs/contracts/fixtures/verify.py` — exit 0: `25 vectors, 37 ids, 23 golden, 435 privacy, 44 dto, 22 csv`; `91 broken fixtures rejected, 6 skipped without schemas`. Сообщение: `jsonschema/pyyaml not installed: schema checks skipped`, итог `WITHOUT schema checks`. Зависимости не устанавливались; schema-проверка не заявляется.
- `python3 -I -` (inline Python: `git ls-files '*.md'` плюс новый отчёт; относительные Markdown-ссылки, существование целей и якоря заголовков) — exit 0: `Markdown files=46; inline links=1477; local links=1459; missing files=0; unmatched approximate anchors=0`. Проверка якорей приближает GitHub slug; это не браузерная проверка рендеринга Markdown.
- `git diff --check` — exit 0, без вывода. Новый файл дополнительно включён в `git diff --cached --check` перед коммитом.

Исходный код, миграции, ADR, OpenAPI, карточки и workflow не менялись. CI/build/runtime не запускались для отчётного diff. Живые grants, функция/триггер, будущие API и owner-gated проверки не подменены текстовым ревью.

Отчёт, статус 0-35 и append-only передача — весь diff; main не менялся, следующий тикет не начат, merge/push/deploy/установка и внешние записи не выполнялись. Worktree и ветка оставлены для независимого QA и решения координатора.

## Закрытие находок тикетом 0-36

Приложение от 2026-11-12 к историческому FAIL 0-35. Это исправление ровно G1–G7/M1/M2 по [карточке 0-36](../backlog/stage-0.md#0-36-исправления-контрактов-входного-gate-этапа-1), без третьего обхода или нового полного gate. Исходные находки, голоса и особые мнения выше сохранены. Статус 0-36 — review: матрица фиксирует контрактные изменения, не доказывает уже выполненный runtime и сама не открывает этап 1.

### Решения консилиума 0-36

Два раунда: архитектор, security, QA. По содержательным решениям G1–G4, семантике G5, G6/G7/M1/M2 — 3/3. Для G5 принята точная сигнатура `registration_request_expire(request_id uuid) → void` большинством 2:1 (архитектор + security); **особое мнение QA только о return type**: предпочитал boolean как метаданные изменения, но согласен с серверным expiry guard, lock order, атомарностью, повтором и правами. Boolean не добавлен; адрес не читается ради идемпотентности. Это новое решение об исправлении, оно не переписывает прежние dissent 0-35 о G4/G7.

### Матрица девяти цепочек

«Исправлено» ниже относится к тексту контракта; тесты названы как обязательство тикета-реализатора. Функций/миграций 1-03 ещё нет, live PostgreSQL/SMTP/provider-проверки не заявляются.

| Finding | ADR/контракт → роль → грант/функция | Владелец, проверка и граница закрытия |
| --- | --- | --- |
| G1 | [ADR-0007 п. 2](../adr/0007-deletion-lifecycle.md#2-состояния-и-толкование-плана), [ADR-0003 п. 16](../adr/0003-dashboard-auth-sessions.md#16-удаление-аккаунта) → cp_api → lifecycle_schedule/cancel/cancel_failed, account_delete_request/shared core; property_keys_delete_request. [Владельцы миграций](../architecture/data-model.md#владельцы-миграций-по-тикетам), heading deletion_job и [trace 0-31](../architecture/data-model.md#сквозная-проверка-0-31-работа-из-adr--роль--грант-или-функция--тикет) синхронизированы | [1-03](../backlog/stage-1.md#1-03-миграции-control-plane): DDL/сигнатуры, cp_owner, safe path, initial ACL/grants CI; незаконченные тела ошибкой без side effects. [1-04](../backlog/stage-1.md#1-04-auth-регистрация-вход-recovery-сессии): новая suppression-миграция/гранты. [1-05](../backlog/stage-1.md#1-05-tenancy-организации-роли-аудит-удаление-аккаунта-и-организации): новые миграции готовых трёх lifecycle тел и account-delete/core; [1-06](../backlog/stage-1.md#1-06-проекты-среды-ключи): новое готовое property_keys тело, использует trio 1-05. Собственные migration paths и .sqlx разрешены; applied 1-03 не редактируется, ACL/session_user сохраняются. Runner/fence/copy остаются 4-06. Проверки grants/signatures/stub ACL/safe path/session_user/error-without-side-effects/no column accesses — 1-03; exact inventory read/shred references расширяется только готовыми телами новой миграции 1-05/1-06/4-06/4-07, а запрет неразрешённых ссылок действует с первой миграции. API/transition tests — 1-05/1-06, не выполнены в 0-36 |
| G2 | [ADR-0003 п. 13](../adr/0003-dashboard-auth-sessions.md#13-logout-и-список-сессий) → cp_operator_cli → `auth revoke --user <id>`; cp_failover → bulk auth на любом restore; [роли](../architecture/data-model.md#роли-control-plane) и trace согласованы | 1-04 тестирует обязательный ID, атомарный отзыв сессий A + рост authz_version A, B untouched; это CLI-контракт, не row-limit прямых DB grants. Реализация и тесты bulk bilateral **перенесены из 1-04 в [4-07](../backlog/stage-4.md#4-07-retention-backup-restore)**: все token kinds, NULL обеих new_email колонок, старые closed invitation addresses, повтор/аудит. [4-08](../backlog/stage-4.md#4-08-наблюдаемость-и-runbooks) использует проверенные команды на PITR и promote. cp_failover NOLOGIN/без прав до 4-07 |
| G3 | [allowlist модели](../architecture/data-model.md#роли-control-plane) → cp_api auth lookup/check/consume и прочие разрешённые direct reads, в том числе password hash; только export_open читает export.enc_identity | 1-03 SQL lint: роль × операция × колонка × вид доступа, predicate не расширяет hash projection/RETURNING. Positive named parameterized session/token lookup и approved NULL-write; negative export predicate/SET/read/RETURNING* и foreign role; actual column grants. Запрет касается и shredder DEFINER, кроме export_open. Exact read/shred inventory сверяет реализованные на текущем этапе тела: 1-03 заглушки не обращаются к колонкам, не обязаны читать будущие секреты; 1-05 account-delete/shared core, 1-06 property-keys, 4-06 export_open read, 4-07 shred/reapply добавляются миграциями владельцев с явно учтёнными helpers/обёртками. Неразрешённые ссылки запрещены всегда. Тесты ещё не выполнены |
| G4 | [ADR-0007 п. 6](../adr/0007-deletion-lifecycle.md#6-usage-квота-и-подписка) → cp_api → `lifecycle_subscription_resumed(organization_id uuid, deletion_job_id uuid) → boolean`, cp_owner DEFINER/safe path/REVOKE PUBLIC/session_user cp_api; cp_api deletion_job остаётся S | 1-03 сигнатура + fail-closed body, ZERO EXECUTE всем, включая cp_api; **[4-04](../backlog/stage-4.md#4-04-billing-backend-на-fake-адаптере)** готовое тело + EXECUTE только cp_api. Общие lifecycle advisory/job row locks, supplied job принадлежит org, kind organization, current cycle и scheduled; только flag true→false, true changed/false repeat/no-op. Genuine deduped ordered resumed и серверную subscription→org→job связь гарантирует API, вместе с inbox/subscription apply; DB не проверяет тип/подпись/org из bare inbox key/time/hash. Эхо cancel_scheduled не вызывает функцию. Будущие fake tests: repeat, stale prior cycle, wrong org, terminal job, fence/cancel race, foreign roles; 1-05 пока plan stub, реальный провайдер не подключается |
| G5 | [ADR-0003 п. 9](../adr/0003-dashboard-auth-sessions.md#9-токены-регистрация-и-подтверждение-email) → cp_janitor → `registration_request_expire(request_id uuid) → void` [в модели](../architecture/data-model.md#роли-control-plane); cp_owner DEFINER/safe path/REVOKE PUBLIC/session_user cp_janitor, только EXECUTE janitor; direct U email* removed, S(id,expires_at)/D retention сохраняются | Готовое тело **1-03**, guard expires_at<=now() DB; request-row → linked outbox stable-id locks; atomic NULL двух адресов заявки + cancel pending/deferred/sending со снятием recipient; terminal untouched; без адресов в result и production now arg. Calls/races **1-04**: claim/source/expiry/preSMTP/retry с тем же lock order; expiry winner не выпускает токен/SMTP; crashed sending отменяется без worker, late completion CAS WHERE sending не воскрешает state/address/time. Token expiry ≤ request expiry, deferred registration defensive. Уже in-flight SMTP может закончиться после последней проверки, physical recall не обещан. Guard/foreign-role tests 1-03, оба победителя/crash/repeat/late result 1-04 |
| G6 | [ADR-0003 п. 9](../adr/0003-dashboard-auth-sessions.md#9-токены-регистрация-и-подтверждение-email), [ADR-0008 retention](../adr/0008-retention-backup-restore.md#1-сроки-хранения) → cp_owner trigger → DB-owned terminal_at/recipient NULL; janitor S(terminal_at)/D | Готовый BEFORE INSERT/UPDATE trigger **1-03**: первый terminal timestamp DB clock, INSERT already terminal тоже; на любом INSERT/UPDATE terminal recipient IS NULL, включая попытку cp_api вернуть адрес при тех же state/timestamp; триггер обнуляет или отклоняет. Absorbing terminal, same-state repeat preserves time, caller cannot forge/clear, no direct I/U terminal_at ни одному writer. Sent_at остаётся success/budget only. Tests 1-03 invariants; **1-04** initially cancelled/failed, late sent/failed/cancelled, 47:59:59 vs 48h, repeat/NULL recipient/pause/budgets, next permitted run, не created_at. DB-clock hooks только test feature; **4-07** restore cancel/repeat tests тем же trigger без новых terminal_at grants |
| G7 | [Правило 4 workflow](../process/workflow.md#стадийный-gate) → независимые QA/security → [критерий 1-10](../backlog/stage-1.md#1-10-gate-этапа-1-независимый-qa-изоляции-и-контекста) | Явно 0 blocking во всём корпусе + 0 open major области, каждая закрытая major имеет finding → command/test CI → фактический result; prose closure недостаточно. Это будущий выходной gate, его evidence сейчас не выдумывается |
| M1 | [Сводка 0-28](../contracts/README.md#сквозная-проверка-0-28) → cp_api → только S deletion_job + named lifecycle_schedule/cancel/cancel_failed/property_keys_delete_request | Обе stale SIU строки исправлены, фактические grants проверяет 1-03, runtime 1-05/1-06/4-06. Это исправление сводки, прямых I/U deletion_job не добавлено |
| M2 | [Сводка 0-33](../contracts/README.md#сквозная-проверка-0-33) → соответствующие API/collector/restore роли → правильные DDL/API/runtime владельцы | Diagnostic CHECK DDL **3-06**; primary_goal API null/отказ непустому patch до 3-05 **1-06**, колонка/FK **3-05**; agg_floor DDL **1-03**, retention **3-01**, read **3-04**, restore **4-07**. Карточки и таблица владельцев не подменяют будущие DB/runtime tests |

### Проверки и инструкции 0-36

Механические результаты этой реализации приведены после проверки ниже; live DDL/grants/functions/trigger, Rust/Caddy, pgBackRest и owner-gated O-3/O-8 этим исправлением не закрываются. Проверка actual diff и самостоятельная сверка затронутых нормативных разделов — часть developer pass, независимая QA и ревью приёмка следует отдельно. Этап 1 остаётся закрыт до evidence-based решения координатора.

Process-файлы не правились. Scope — только 0-36; следующий тикет не запускался, main/merge/push/deploy/установка/внешние записи не затронуты.

Фактическая механическая проверка developer 0-36:

- `python3 -I docs/contracts/fixtures/verify.py` — exit 0: `25 vectors, 37 ids, 23 golden, 435 privacy, 44 dto, 22 csv`; `91 broken fixtures rejected, 6 skipped without schemas`; `jsonschema/pyyaml not installed: schema checks skipped`, итог **WITHOUT schema checks**. Зависимости не устанавливались.
- `python3 -I -` (inline: `git ls-files '*.md'`, относительные inline-ссылки, существование целей, GitHub-подобные Unicode slugs с нумерацией duplicate headings и раскрытием ссылок в заголовках) — exit 0: `Markdown files=46; inline links=1506; local links=1488; missing files=0; unmatched approximate anchors=0`. Первый вариант checker ошибочно захватывал закрывающую скобку; regex исправлен, новый неверный retention anchor исправлен; финальный результат относится к исправленному checker. Это приближение Markdown renderer, не browser-test.
- `python3 -I -` (сравнение начала двух отчётов с `git show 017de78:<file>`) — exit 0, оба append-only prefixes сохранены. Тот же inline pass: **7 targeted current-contract contradiction checks passed**, исторические findings оставлены.
- `git diff --check` — exit 0, без вывода; фактический diff самостоятельно просмотрен по затронутым документам. Live CI/build/DB/SMTP/provider-тесты не запускались для contract-only diff; их будущие команды и результаты нельзя считать выполненными сейчас.

### Исправления после независимого review 0-36

Первый committed diff 6e29bcf: свежий QA — PASS, 0 findings; независимый ревьюер — CHANGES_REQUESTED, 3 findings. Координатор принял все три, developer исправил их в том же тикете без нового gate/обхода корпуса:

1. Major G1/G3 — поэтапный exact inventory готовых SECURITY DEFINER тел вместо требования всех будущих secret references уже в 1-03. Stub ACL/safe path/session_user/fail-closed/no-access проверяются в 1-03; body-owner миграции 1-05/1-06/4-06/4-07 расширяют inventory. Запрет неразрешённых ссылок и чтения enc_identity вне export_open действует всегда.
2. Minor G6 — все найденные действующие grant-summary в модели и contracts README исключают terminal_at из I/U notification_outbox, quota mail использует I(− terminal_at); полные права других объектов сохранены.
3. Major G6 — recipient IS NULL на любой записи терминальной строки, включая same-state/same-time UPDATE. Триггер обнуляет или отклоняет попытку вернуть адрес; первый timestamp остаётся неизменным. Отрицательный direct cp_api UPDATE и terminal→other/reopen — обязательные тесты 1-03; текущая работа SQL и runtime-тесты не создаёт.

Повторная механическая проверка developer приведена ниже; это проверка contract diff, не будущих DB/runtime-инвариантов и не самостоятельная независимая приёмка. Исторический префикс 0-35 и исходный FAIL сохранены.

- `python3 -I -` (тот же inline link/anchor checker) — exit 0: 46 Markdown files, 1506 inline / 1488 local links, 0 missing files, 0 unmatched approximate anchors.
- `python3 -I -` (проверка исходных prefixes + девять targeted assertions по трём review findings) — exit 0: `Historical report prefixes: 2 preserved`; `Review-fix targeted checks: 9 passed across all 3 findings`.
- `git diff --check` — exit 0, без вывода; actual review-fix diff просмотрен. Fixture suite не повторялся: fixtures и схемы не менялись; предыдущий WITHOUT schema checks результат остаётся ограниченным именно тем прогоном. Реальный PostgreSQL/trigger/ACL CI не запускался; новые тестовые требования принадлежат будущим 1-03 и body-owner миграциям.

Финальная целевая сверка cad882f: QA — PASS 0; ревьюер подтвердил три исправления и нашёл ещё один minor G6 в сводке SDK notices. Единственная формулировка «INSERT в notification_outbox» заменена на I(− terminal_at); остальные SELECT/DELETE и роли сохранены. Узкий поиск аналогичных действующих outbox INSERT-сводок в затронутых нормативных документах других неограниченных записей не выявил; это не новый проход gate. Target-line assertion и проверка двух исторических prefixes — PASS; git diff --check — PASS. Новых ссылок и fixture-изменений нет, runtime не проверялся.

## Приёмка 0-36 координатором

2026-11-12: итоговый `a4e62b1` принят после свежих независимых QA и security (оба PASS, 0 findings), собственной сверки реального diff и локального слияния `e0fb843` через `--no-ff`. Координатор повторно выполнил fixture verifier: exit 0, прежние счётчики, WITHOUT schema checks; проверил 556 файловых ссылок в 11 изменённых документах (0 отсутствующих целей) и `git diff --check` (exit 0). Проверка якорей — из developer/QA evidence выше.

Все шесть major и три minor 0-35 закрыты на уровне контрактов; остаточные замечания независимого ревью 0-36 также устранены. На этой основе логика этапа 1 открыта. Это приёмка целевых исправлений после двух проходов и консилиума, а не третий полный gate. Исходный FAIL, его область, оговорка о неповторённой глобальной оценке blocking и особые мнения сохраняются. Реализация, живые гранты и будущие runtime-тесты остаются обязанностью своих тикетов; найденные параллельными spikes предпосылки этапов 2–3 должны быть разрешены до соответствующей реализации.
