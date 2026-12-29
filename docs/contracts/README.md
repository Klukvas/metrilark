# Контракты

Статус: Принят, нормативен; поддерживается тикетами, которые меняют контракты (последняя правка — 0-28). Машиночитаемые файлы — источник истины. Rust API, SDK и frontend fixtures должны проходить проверку по ним в CI: `@redocly/cli lint` для OpenAPI, jsonschema для fixtures и ответов интеграционных тестов, schemathesis против живого API ([ADR-0009](../adr/0009-tech-stack-hosting.md)).

| Файл | Что описывает | Раздел плана |
| --- | --- | --- |
| [event.schema.json](event.schema.json) | Клиентский payload одного события и пакета | «Контракты до параллельной разработки» → Событие |
| [api.openapi.yaml](api.openapi.yaml) | Ingestion, auth, control и query API: 99 операций, роли (`x-required-role`), step-up, ошибки, формы отчётов | → Приём, Права, Запросы, Ответ отчёта |
| [metrics.md](metrics.md) | Определения метрик, порядок событий, сравнение периодов, эталонный набор | → Аналитика |
| [fixtures/](fixtures/README.md) | Эталонные случаи, векторы отпечатка и visitor, `verify.py` | → Аналитика, Событие |
| [privacy.md](privacy.md) | Правила очистки URL, referrer, PII, лимиты свойств, что не сохраняется | → Приватность |
| [referrer-sources.json](referrer-sources.json) | Таблица «host → источник» для имени источника referrer, своя версия | → Приватность |
| [metering.md](metering.md) | Стадии события received → billable, счётчик квоты, usage ledger, сверка | → Потребление |
| [lifecycle.md](lifecycle.md) | Удаление проекта, организации и ключа свойства: состояния, сроки, что остаётся, API, тексты для пользователя | → Жизненный цикл |

## Ещё не описаны

| Контракт | Где будет | Зависит от |
| --- | --- | --- |
| Тела webhooks и checkout провайдера | `api.openapi.yaml`, операции с `x-status: provider-pending-4-04` | O-4, тикет 4-04 |
| Цены и валюта тарифов | `listPlans`, `x-status: prices-pending-O-5` | O-5 |

## Дизайн API

Решения принял консилиум из трёх рецензентов (архитектор API, security, frontend-потребитель) в тикете 0-12 за два раунда. В первом совпали: отдельный хост ingestion, вложенные пути `/orgs/{org_id}/projects/{project_id}`, среда query-параметром в отчётах, коллекции без пагинации с жёстким `maxItems` (курсор — только у экспорта и аудита), отказ от общего конверта, GET-отчёты отдельными эндпоинтами, отказ от `Idempotency-Key` для обычных мутаций, 202 + задание для экспорта. Разошлись по восьми пунктам; во втором раунде каждый видел позиции двух других.

| Пункт | Решение | Голоса |
| --- | --- | --- |
| Версия auth | `/api/session`, `/api/auth/*`, `/api/me/*` без версии, как названо в ADR-0003; остальное `/api/v1` | Единогласно |
| Идентификаторы | TypeID: `org_`, `prj_`, `usr_`, `key_`, `rtk_` (токен чтения, [ADR-0013](../adr/0013-read-api-tokens.md)), `inv_`, `goal_`, `fnl_`, `exp_`, `pdl_` (было `job_`, заменено в 0-14), `ses_`, `chk_`, `aud_` + UUIDv7 в base32 | Единогласно |
| Чужая организация | Не член, несуществующая или удалённая — одинаковый 403 `not_member`; нехватка роли — 403 `insufficient_role` с `details.required_role`; внутри организации — 404; организация в `deleting.*` для члена — 409 `organization_deleting` (уточнено в 0-14, см. ниже) | 403 единогласно; имя кода роли — большинство (security, frontend) |
| Синтаксис фильтра | `filter=<dimension>:<op>:<value>`; операторы `is`, `is_not`, `contains`, `not_contains`; несколько значений одного `dimension:op` — OR для `is`/`contains` и AND (NOT IN) для отрицаний; разные — AND; значение ≤ 512 байт; URL ≤ 8 КиБ | Порядок — большинство (security, frontend); `not_contains` — большинство (архитектор, frontend); 512 байт — большинство (security, frontend) |
| Воронки | Сохранённый ресурс `funnels/{funnel_id}` и отчёт по нему; запрет «вероятного идентификатора» проверяется при сохранении и на каждом запросе | Единогласно |
| Конкурентные правки настроек | `If-Match` с `config_version` на `PATCH settings`: нет — 428, устарел — 412 `version_conflict` | Большинство (архитектор, frontend) |
| Валидация | 400 `invalid_payload` — только неразбираемый JSON; 422 `validation_failed` с `details.fields[{path, code}]` без значений | Единогласно |
| Удаление данных ключа задним числом | Под step-up и с аудитом; срочная мера без step-up — `deny` ключа | Большинство (архитектор, security) |

**Особые мнения**

| Кто | Пункт | Позиция | Почему не принято |
| --- | --- | --- | --- |
| Архитектор | Синтаксис фильтра | `<op>:<dimension>:<value>`: первый токен всегда из enum | Разбор и так однозначен — ключ свойства без двоеточия; порядок «измерение, оператор» читается как условие |
| Архитектор | Длина значения фильтра | 2048 байт, чтобы клик по любой строке разбивки давал фильтр | Хранимый путь ≤ 512 байт (privacy.md), длиннее в хранилище ничего нет; длинный URL раздувает логи |
| Security | Оператор `not_contains` | Без него v1 проще | Симметричен `is_not` и стоит одну ветку запроса; regex по-прежнему нет |
| Security | Конкурентные правки | `config_version` в теле, 409 | Тот же оптимистичный контроль; `If-Match` — стандартный механизм HTTP, а версия уже отдаётся как `ETag` |
| Frontend | Удаление данных ключа | Без step-up: перечень ADR-0003 п. 11 закрыт, действие защитное | Необратимое уничтожение данных ближе к удалению проекта, чем к отзыву; без step-up украденная cookie позволяет уничтожать данные. Расширение перечня ADR-0003 п. 11 — на подтверждение gate 0-13 |
| Архитектор | Код нехватки роли | 403 `forbidden` с `details.required_role` | `forbidden` зарезервирован за ingestion (ключ без нужной операции); отдельный `insufficient_role` клиент не спутает с отзывом доступа. Уточнено в 0-28: сейчас 403 в ingestion бывает только с кодом `wrong_key_type` (канал по префиксу, консилиум 0-26), `forbidden` в v1 не отдаётся — у ключа одна операция `ingest:write` |

**Отступление от общего правила проекта** «одна форма ответа с флагом успеха»: флаг успеха — HTTP-статус, payload — голый объект или `{items, next_cursor?}`, ошибка — `Error`, мета пагинации — `next_cursor`. Конверт `{success, data, error}` дублировал бы статус, делал бы `data` nullable во всех сгенерированных типах и усложнял бы Rust DTO и schemathesis. Отчёты сохраняют доменную обёртку `ReportEnvelope`.

**Закрытые ответные схемы.** Ответы описаны с `additionalProperties: false`, чтобы schemathesis и контрактные тесты ловили лишние поля сервера (утечки по allowlist DTO). С 0-28 закрыт и ответ приёма `IngestResult` вместе с элементами `results` (находка gate m-05): исключений нет. Fixtures сравнивают ответ целиком, включая `details.fields` — коды правил в порядке таблицы privacy.md, без значений. Клиенты обязаны игнорировать неизвестные поля: добавление поля в ответ — expand-изменение, а не новая версия.

**Платёжные мутации** (`checkout`, `change`) — исключение из «без Idempotency-Key»: оба участника, голосовавших против ключа, оговорили его для оплаты.

**Известные предупреждения `redocly lint`:** одно `operation-4xx-response` у `preflightEvents` — preflight отвечает Caddy статически, 4xx у него не бывает. Ошибок lint нет (`@redocly/cli` 2.77.0 — версия закреплена в `scripts/ci/versions.sh` и [ADR-0009](../adr/0009-tech-stack-hosting.md), конфигурация по умолчанию; находка gate m3-21). Восемь `no-required-schema-properties-undefined` в `ReportMetric` и `StepMatch` из 0-12 эта конфигурация не выдаёт; если вернутся — это ложные срабатывания: `required` внутри `if/then` ссылается на свойства родительской схемы.

**Для gate 0-13:**
- ADR-0003 п. 2 называет `GET /api/session`; путь сохранён. Расширение перечня step-up (п. 11) удалением данных ключа свойства.
- `ReportEnvelope.scope` в fixtures 0-11 содержит внутренние UUID, а API отдаёт TypeID. В 0-14 схема `scope` закрыта и ссылается на `OrganizationId`/`ProjectId`/`EnvironmentName`; fixtures приведены к TypeID в 0-19.
- `ReportMetric` (0-11): в `FunnelResult.steps[].visitors` описание с запятой внутри flow-маппинга молча создавало лишний ключ схемы; исправлено кавычками.

## Решения 0-14: доступ, удаление, диагностика

Консилиум из трёх рецензентов (архитектор API, security, frontend-потребитель) в тикете 0-14. Вопрос 1 решён в первом раунде, вопросы 2 и 3 — во втором.

| Пункт | Решение | Голоса |
| --- | --- | --- |
| Посторонние и удалённые | Не член, несуществующая организация, организация в любом состоянии для не члена, все после `deleted` организации — 403 `not_member`. Нехватка роли — 403 `insufficient_role`. Участнику при организации или проекте в `deleting.*` — 409 `organization_deleting` / `project_deleting`, кроме `GET`, `POST` (повтор, со step-up, возвращает текущий ресурс) и `DELETE …/deletion` во всех `deleting.*`. Чужой, несуществующий или `deleted` проект в своей организации — 404 `not_found`. Порядок: сессия → CSRF → членство → состояние организации → роль → объект → состояние проекта → step-up. Кеш организации клиент очищает только на 401, 403 `not_member` и смену `authz_version` | Единогласно |
| Формат диагностического токена | `mlk_(prod\|stg)_dt_` + 16 байт CSPRNG в Crockford base32 + CRC32, упаковка как у `PublicId`; в базе SHA-256; привязка к проекту, среде и `source_class`; TTL 15 мин | Формат единогласно; TTL — большинство (архитектор, security) |
| Как токен попадает к трекеру | Кнопка кабинета открывает `https://<домен>/#mlk_diag=<токен>`; трекер читает фрагмент, стирает его через `history.replaceState` и шлёт одно событие. Токена нет в сниппете | Единогласно |
| Транспорт токена | Браузер — query `dt` рядом с `pid` (простой запрос без preflight, ADR-0010 п. 2); сервер — заголовок `X-Metrilark-Diagnostic` вместе с backend key. Каналы не смешиваются, ровно одно событие на запрос | Браузер — большинство (архитектор, frontend); сервер — единогласно |
| Лимиты токена | Один активный токен на (проект, среда, `source_class`), новый гасит прежний; до 10 событий с разными `event_id` (повтор не тратит попытку); выдача до 20 в час на проект; bucket диагностики 1 событие/с и 200 в час | Один активный — архитектор, security; 10 событий — архитектор, frontend; счёт по `event_id` — security, frontend; 20 в час — security, frontend |
| Отказ по токену | Любая проблема — 400 `diagnostic_token_invalid` на весь запрос, без записи и тарификации; SDK не повторяет и обычную отправку не останавливает; точная причина — в `Diagnostics.reason_code` | Единогласно |
| Перебор токенов (уточнено 0-27, находки gate N-01, m-23) | Неудачный поиск — неверный формат или CRC, неизвестный, чужой, не той среды или `source_class` — списывается с лимитов [ADR-0004](../adr/0004-quota-admission-control.md) п. 5: на префикс IP 20 в час (ёмкость 5), сверх — 429 `rate_limited`, `scope: ip_prefix`, до поиска; общий на сервис 10 в секунду (ёмкость 100), сверх — 503 запросу с токеном без поиска. Неизвестный хеш — в негативный кеш на 60 с. Неудачи чужих и неизвестных токенов в счётчики проекта не входят. Порядок проверок — `ingestEvents`: формат и CRC → `diagnostic_token_lookup` → лимиты → hostname → схема → `diagnostic_token_reserve` → журнал → `diagnostic_token_outcome` | Решение 0-27 |
| Статусы диагностики (G-33) | Первое сработавшее: `check_unavailable` (чтение > 2 с или исход приёма не сбрасывался 180 с: `max(ingest_outcome_flush.flushed_at) < now − 180 с` — с 0-27/0-28 вместо зеркала квот старше 120 с) → `rejected` (последняя проверка отклонена; без проверки — за 1 ч только отказы) → `processing_delayed` (lag > 120 с при ждущих событиях) → `accepted` (проверка или событие за 24 ч; уточнено в 0-23: принятая проверка держит `accepted` 24 ч, после этого без трафика статус — `no_traffic`) → `not_detected` → `no_traffic` (24 ч) → `not_checked`. Без гистерезиса; счётчики со стороны приёма, не из ClickHouse. `Diagnostics.active_checks` — до двух активных проверок | Порядок — большинство (архитектор, frontend); пороги `check_unavailable` и отказ от гистерезиса — единогласно во втором раунде; 120 с для `processing_delayed` — архитектор, security; порог 180 с у `check_unavailable` по исходу приёма — решение 0-27, внесено 0-28 |

**Особые мнения**

| Кто | Пункт | Позиция | Почему не принято |
| --- | --- | --- | --- |
| Security | Транспорт в браузере | Поле `diagnostic_token` в конверте пакета: тело не попадает в access-логи и span'ы, query попадает | Поле требует правки `event.schema.json` и смешивает контекст запроса с данными события. Утечку закрывает redaction `dt` и шаблона `mlk_(prod\|stg)_dt_` в логах Caddy и Rust; access-лог `ingest.` выключен |
| Frontend | Активные токены | До трёх на пару (проект, среда), старый вытесняется молча: повторное «Проверить» не ломает первую вкладку | Один токен на тройку проще и даёт однозначный статус; пользователь отзывает утёкший токен новой выдачей. Первая вкладка видит итог по `active_checks` и статусу |
| Frontend | TTL | Серверный токен 60 мин — выкладка backend дольше | Выдача повторяется одной кнопкой; короткий срок ограничивает утечку |
| Security | Порог токена | 20 событий на токен | 10 хватает для повторов SDK и двух вкладок, при 20 в час это 200 в час — граница bucket |
| Security | Порядок статусов | `processing_delayed` раньше `rejected`, `not_detected` раньше `accepted` | Отказ известен сразу при приёме и исправляется пользователем, а задержка без ждущих событий к проекту не относится; реальный трафик доказывает установку без проверки |
| Frontend | Порог задержки | 180 с | 120 с — 2× цель p95; обычный лаг 33–45 с до порога не доходит |

**Правки других файлов по решениям 0-14** внесены тикетом 0-23: коды 403/404 и очистка кеша — в ADR-0003 п. 6 и ADR-0007; `is_test` заменён диагностическим токеном в ADR-0003 и threat model; redaction `mlk_diag`, `dt`, `X-Metrilark-Diagnostic` — в privacy.md; ADR-0010 — токен не учётные данные, `connect-src` кабинета не меняется; окно отзыва ключа «≤ 60 с от COMMIT» (К-40) — в lifecycle.md, ADR-0003, ADR-0007; статус `deleted` навсегда заблокированного ключа свойства — в ADR-0007 п. 4. Правка ADR-0004 п. 7 и metering.md («формат токена — 3-06», «серверный токен») — у тикета 0-24, владельца этих файлов.

## Решения 0-28: OpenAPI после gate 0-21

Тикет 0-28 перенёс в OpenAPI решения 0-26 и 0-27 и консилиума 0-28 по N-03. Там, где решение нужно было принять в самом контракте, принято так:

| Пункт | Решение |
| --- | --- |
| Период и срок агрегатов (m3-35, 0-33) | `from > to`, длиннее 762 дней, `from` в будущем — 422 `validation_failed` (`from_after_to`, `period_too_long`, `period_in_future`); раньше `project.agg_floor_date` — 422 `history_not_retained` с `allowed_period`, проверяется раньше пределов raw; портфель — по наибольшей `agg_floor_date` проектов. Дату ведут ночные задания 3-01, пересчитывает restore на шаге 13, отчёт — 3-04 ([metrics.md](metrics.md), «Периоды и timezone») |
| Период старше raw (m-33) | Отчёт, чей путь по ADR-0006 п. 7 читает raw, при `from` раньше `raw_floor_date` проекта — 422 `raw_not_retained` с `details.allowed_period` (самый длинный период до `to`, не раньше `raw_floor_date` и в бюджете строк); если весь период раньше `raw_floor_date`, `allowed_period` не отдаётся. Только прошлый период — блок `comparison` в `errors[]`. `raw_not_retained` проверяется раньше `range_too_large`: бюджет строк оценивается для периода, обрезанного по `raw_floor_date`. `getRangeEstimate` отдаёт тот же предел в `limit_reason`. Ноль, неотличимый от «событий не было», не отдаётся |
| Воронка и «целиком в разрыве» (N-03, консилиум 0-28) | Фактический интервал периода — до min(конец, `now`), у прошлого — до min(конец, `until`); пустой интервал разрывом не считается; разрывы своей среды, полуоткрытые, смежные сливаются. У воронки `reason: data_unavailable`, `steps` и `conversion_rate` null, без `numerator`/`denominator`/`low_sample`. Приоритет причин: `data_unavailable` → `timezone_differs_from_project` → `no_denominator`. Нормативно — [metrics.md](metrics.md), «Разрывы данных» |
| Отмена смены email (N-14) | `DELETE /api/me/email` (`cancelEmailChange`): защитное действие, без step-up и вне бюджетов, идемпотентно 204 |
| Ссылка на пользователя (m-22) | Везде `ActorRef`: `invited_by`, `created_by`, `updated_by`, `requested_by`, аудит. Формы «`UserId` или null» больше нет |
| Timezone (решение 0-27) | Схема `TimezoneName` — allow-list ADR-0006 «Проверка»; вне его — 422 `validation_failed` с кодом поля `timezone_unsupported`, значение в ответ не повторяется |
| Основная цель (N-07) | `primary_goal_id` в `Project` и `ProjectPatch`; чужая или несуществующая цель — 422 с кодом поля `not_found` |
| `freshness.is_complete` (m-06) | `processed_until` ≥ конца последнего дня периода; при «сегодня» всегда false, но не наоборот |
| `ExportJob.error_code` (N-27) | Закрытый перечень `timeout`, `property_deleted`, `internal_error` |
| 499 (консилиум 0-26) | Ответ `ingestEvents` без тела от Caddy; SDK повторяет его как 408 |

## Состав архива экспорта

Статус: предложение среза 4-06 S1 (находка Q-13); принимается консилиумом до кода экспорта (4-06 S10). Правила ячеек нормативны уже сейчас — [ADR-0008](../adr/0008-retention-backup-restore.md) п. 7, описание `downloadExport` и эталон [fixtures/csv/cells.json](fixtures/csv/cells.json) (`verify.py`, мутанты кодировщика). Полноту проверяет тест `export_matches_reports_golden` по эталонным CSV `fixtures/csv/golden/` (S10).

**Архив.** `metrilark-export-{export_id}.zip`; файлы в корне, без каталогов, имена — ASCII `[a-z0-9_]+.csv`. Порядок в zip: `meta.csv`, `data_gaps.csv`, затем файлы наборов в порядке `overview`, `timeseries_day`, `breakdowns`, `goals`; файла невыбранного набора (`ExportRequest.datasets`) нет. Расшифрованный zip — не больше 1 ГиБ, иначе задание `failed` с `too_large`.

**Файл.** UTF-8 с BOM (`EF BB BF`) в начале каждого файла; разделитель полей — `,`, записей — CRLF, в том числе после последней записи; первая запись — заголовок, имена колонок пишутся как текстовые ячейки. Текстовая ячейка — всегда в двойных кавычках по правилам `cells.json` (префикс `'` перед `= + - @`, TAB, CR, LF и `＝ ＋ － ＠` после ведущих пробелов, CR и LF → пробел, `"` удваивается). Числовая ячейка — число без кавычек и без префикса, как в JSON-ответе API (точка, без разделителя тысяч; отрицательное число остаётся числом). Логическая — `true` / `false` без кавычек. null — пустое поле без кавычек; пустая строка текста — `""`, так null и пустая строка различимы. Дата — `YYYY-MM-DD` в timezone экспорта; момент — RFC 3339 в UTC с `Z`; оба без кавычек, как число (их символы не бывают триггерами), а в `meta.csv`, где колонка `value` текстовая, — в кавычках.

**Источник чисел.** Каждый файл набора собирают те же функции `crates/query`, что отвечают операции из таблицы (решение D-14 нарезки 4-06, без HTTP), с параметрами задания из `export.request`: `environment`, `from`, `to`, `timezone` (каноническое имя; без него — timezone проекта на момент старта задания, оно же пишется в `meta.csv`) и все `filters`; без `compare`, `goal_id` и `search`. Поэтому числа файла совпадают с ответом операции за тот же период, среду, timezone и фильтры, а `null` с причиной остаётся пустой ячейкой с этой причиной, а не нулём.

**Метрики — длинный формат.** Одна запись — одна метрика; общие колонки метрики по порядку: `metric` (текст, `MetricKey`), `unit` (текст, `ReportMetric.unit` / `TimeseriesResult.unit`), `value` (число или пусто), `numerator`, `denominator` (числа; только у долей и средних, иначе пусто), `estimate` (логическое), `reason` (текст или пусто: `data_unavailable`, `timezone_differs_from_project`, `no_denominator`, `no_visitor_identity`, `not_available_for_other`). Почему не широкая таблица: у долей нужны точные числитель и знаменатель, а у пустого значения — причина; в столбце «метрика» их некуда положить.

| Файл | Набор | Источник | Колонки по порядку | Записи и порядок |
| --- | --- | --- | --- | --- |
| `meta.csv` | всегда | задание и конверт `getOverviewReport` | `key`, `value` — оба текст | `export_id`, `project_id` (TypeID), `environment`, `from`, `to`, `timezone`, по записи `filter` на каждый фильтр задания (как `FilterExpression`), по записи `dataset` на каждый выбранный набор, `generated_at`, `processed_until`, `is_complete`, `metrics_v` — значения конверта первого вызова (`overview`); для закрытого периода (`is_complete = true`) числа от сдвига watermark между вызовами не зависят |
| `data_gaps.csv` | всегда | `data_gaps` конверта `getOverviewReport` | `from` (момент), `to` (момент, исключительно), `reason` (текст) | по `from`; без разрывов — только заголовок |
| `overview.csv` | `overview` | `getOverviewReport`, `data.metrics` | метрика | 8 записей в порядке словаря: `visitors`, `visits`, `pageviews`, `events`, `server_events`, `views_per_visit`, `bounce_rate`, `visit_duration` |
| `timeseries_day.csv` | `timeseries_day` | `getTimeseriesReport`, `interval=day`, по вызову на каждую из 8 метрик `overview.csv` | `date` (дата начала точки в timezone экспорта), `incomplete` (логическое), затем метрика | по `date`, внутри дня — в порядке словаря; точки покрывают период без пропусков, не больше 1000 на метрику (13 мес ≈ 396) |
| `breakdown_{dimension}.csv` | `breakdowns` | `getBreakdownReport`, `limit=1000`, по вызову на каждое встроенное измерение (`path`, `name`, `referrer_host`, `referrer_source`, `utm_source`, `utm_medium`, `utm_campaign`, `utm_term`, `utm_content`, `entry_path`, `exit_path`, `browser`, `os`, `device_type`) | `dimension_value` (текст или пусто — значения нет), `is_other` (логическое), затем метрика | строки ответа в его порядке (события по убыванию, затем значение побайтно UTF-8, null после значений), у каждой — метрики `BreakdownRow` по порядку (`visitors`, `visits`, `pageviews`, `events`, `bounce_rate`; в `breakdown_path.csv` — ещё `time_on_page`); последними — записи `(other)`: `is_other = true`, `dimension_value` пусто, метрики `BreakdownResult.other`; нет хвоста — нет и этих записей |
| `breakdown_prop_{key}.csv` | `breakdowns` | `getBreakdownReport` с `prop:{key}` | как у встроенного измерения | ключи со статусом `allowed` без метки «вероятный идентификатор» на момент старта задания, файлы по ключу побайтно; удаление ключа во время задания — `failed` с `property_deleted` |
| `goals.csv` | `goals` | `getGoalsReport`, `data.goals.rows` | `goal_id` (текст, TypeID), `goal_name` (текст), `source_class` (текст), затем метрика | цели в порядке ответа, у каждой — её метрики в порядке ответа (`goal_events`, `conversion_rate`; у серверной цели `conversion_rate` пусто с `no_visitor_identity`) |

**Top-1000 + `(other)`.** У разбивки не больше 1000 именованных строк; хвост целиком в записях `is_other = true`. Без `search` счётчики событий (`pageviews`, `events`) строк и `(other)` в сумме равны `overview.csv` с теми же фильтрами; у измерения события визитные метрики `(other)` пусты с `not_available_for_other` (ADR-0006 п. 8), их итог — в `overview.csv`. Эту сумму проверяет `checks/csv_golden.py` (S10).

## Версионирование

- Control и query API — мажорная версия в пути (`/api/v1`); auth и сессия — без версии, клиент у них один и выкатывается вместе с API. Событие содержит `schema_version`.
- Изменения только по схеме expand/contract. Удаление поля — отдельный шаг после окончания периода совместимости. Enum кодов ошибок расширяется без новой версии.
- **Версии SDK** (решение консилиума 0-20, подробности и особые мнения — [operations](../operations/README.md#версии-sdk)):
  - SDK сообщает версию query-параметром `sdk=<browser|node>/<semver>` на всех запросах `POST /v1/events` (`^(browser|node)/[0-9]+\.[0-9]+\.[0-9]+$`, ≤ 32 байт). Отсутствующий или неверный параметр учитывается как `unknown` и никогда не даёт отказа. В событие, отпечаток повтора, журнал и raw версия не попадает;
  - поддерживаются все minor и patch текущего мажора и предыдущий мажор ещё 12 мес после выхода нового. Опубликованные `/js/vX.Y.Z/script.js` не удаляются никогда, алиас `/js/script.js` указывает на последнюю версию текущего мажора;
  - устаревание объявляется не позже чем за 6 мес до конца поддержки: changelog, баннер на экране диагностики, письмо owner и admin проектов, которые слали эту версию за 30 дней, повторные письма за 90, 30 и 7 дней;
  - `schema_version` снимается не раньше чем через 12 мес после конца поддержки последнего мажора SDK, который её шлёт, и при доле меньше 1 % запросов 30 дней подряд. После снятия — 400 `invalid_payload` с `details.fields[{path: "/schema_version", code: "unsupported"}]`. Жёсткой отсечки по версии SDK нет.

## Сквозная проверка 0-28

Каждое поле OpenAPI, которое тикет 0-28 добавил или изменил (`git diff main -- api.openapi.yaml`), сверено с [моделью данных](../architecture/data-model.md): колонка, функция или представление, грант роли из «Роли control plane», тикет из «Владельцев миграций по тикетам» и [backlog](../backlog/README.md). Поля без хранения указывают, из чего вычисляются. Шесть пробелов, найденных проверкой, закрыты в модели и backlog: перечень `export.error_code`, `trusted_stop_pct` у trial, SELECT `query_ro`, `raw_not_retained` и `limit_reason` (3-04, 3-05, 3-10), разрывы в воронке (3-05), allow-list зон у экспорта (4-06, 1-12). S, I, U, D — SELECT, INSERT, UPDATE, DELETE.

| Схема / операция | Поле API | Колонка, функция или представление модели | Роль с грантом | Тикет-владелец (миграция / логика) |
| --- | --- | --- | --- | --- |
| `ingestEvents` | ответ 499 без тела | нет хранения: ответ Caddy (ADR-0010 п. 7) | не нужна: без обращения к БД | 1-12 (контрактный тест) / 2-02 |
| `ingestEvents` | 400 `event_name_blocked` | `project_settings.blocked_event_names` через `ingest_project` | `cp_ingest` S `ingest_project` | 1-03 / 2-02 |
| `ingestEvents`, `IngestRetryable`, `Error.scope` | 429 `rate_limited`, `scope: ip_prefix`, `Retry-After` до 180 — неудачные поиски токена | `diagnostic_token_lookup`; лимиты неудачных поисков в памяти (ADR-0004 п. 5) | `cp_ingest` EXECUTE `diagnostic_token_lookup` | 3-06 / 3-06 (лимитеры — 2-03) |
| `ingestEvents`, `IngestRetryable` | 503 запросу с токеном: общий лимит поисков, control plane недоступен на `lookup` или `reserve` | `diagnostic_token_lookup`, `diagnostic_token_reserve` | `cp_ingest` EXECUTE обеих | 3-06 / 3-06 |
| `ingestEvents`, `IngestRetryable` | 503 по публичному идентификатору после TTL 60 с + stale-if-error 5 мин (до 6 мин от COMMIT) | `public_identifier` (`suspended_at`, `revoked_at`) в кеше ingestion | `cp_ingest` S `public_identifier` | 1-03 / 2-02 |
| `IngestResult.results[].original_event_id` | `business_key_duplicate` после истечения ключа `event_id`; может совпадать с `event_id` | `journal.dedup_business_key.original_event_id` (`journal-pg`) | `ingest_writer` S, I | 2-01 / 2-02 |
| `IngestResult` | схема закрыта, `results` ≤ 100 | нет хранения: ответ строится из пакета запроса (≤ 100 событий, [event.schema.json](event.schema.json)) | не нужна: без обращения к БД | 2-02 / 2-02 |
| `IngestUnauthorized` | 401 `unauthorized` при префиксе среды, не совпадающем с записью | `backend_key.prefix`, `public_identifier.value` | `cp_ingest` S `backend_key`, `public_identifier` | 1-03 / 2-02 |
| `IngestForbidden`, `Error.code` | 403 `wrong_key_type` | нет хранения: литеральный префикс заголовка или `pid`, до кеша и PostgreSQL | не нужна: без обращения к БД | 2-02 / 2-02 |
| `requestEmailChange`, `RateLimited`, `Error.scope` | 429 `rate_limited`, `scope: user`, `Retry-After` ≤ 86 400 | `notification_outbox` (`user_id`, `kind = email_change.confirm`, `created_at`), индекс `(user_id, kind, created_at)` | `cp_api` S D I(− `terminal_at`) U(− `terminal_at`) `notification_outbox` | 1-03 / 1-04 |
| `requestEmailChange` | тот же 202 сверх бюджета адреса или на занятый адрес | `notification_outbox` (`recipient_limit_hmac`, `kind = email_change.taken`, `recipient`) | `cp_api` S D I(− `terminal_at`) U(− `terminal_at`) `notification_outbox` | 1-03 / 1-04 |
| `cancelEmailChange` (новая) | `DELETE /api/me/email`, 204 | `one_time_token` (`kind = email_change`, `user_id`); `notification_outbox.state = cancelled` | `cp_api` S I U D `one_time_token`; `notification_outbox`: S D I(− `terminal_at`) U(− `terminal_at`) | 1-03 / 1-04 |
| `RateLimited` | `Retry-After` ≤ 86 400 у суточных бюджетов писем и создания организаций | `notification_outbox.created_at`; `organization` (`created_by`, `created_at`) | `cp_api` S D I(− `terminal_at`) U(− `terminal_at`) `notification_outbox`, SIU `organization` | 1-03 / 1-04, 1-05 |
| `deleteMe` | поведение: ключи экспортов уничтожаются в транзакции удаления | `account_delete_request` → `export.enc_identity` | `cp_api` EXECUTE `account_delete_request` | 1-03 / 1-05 |
| `requestOrganizationDeletion`, `requestProjectDeletion` | поведение: приём по `pid` до 6 мин от COMMIT, затем 503 | `public_identifier.suspended_at` | `cp_api` SIU `public_identifier`; `cp_ingest` S | 1-03 / 1-05, 1-06, 2-02 |
| `createProject` | 409 `limit_exceeded`: 100 неудалённых; 429 `rate_limited` `scope: organization`: 100 созданий за 31 сут (m3-43) | `project` (`lifecycle_state`, `created_at`), индекс `(organization_id, created_at)`, `FOR UPDATE` строки `organization` | `cp_api` SIU `project`, `organization` | 1-03 / 1-06 |
| `Project`, `ProjectPatch`, `updateProject` | `primary_goal_id` (новое, nullable) | `project.primary_goal_id` → `goal` `ON DELETE SET NULL` | `cp_api` SIU `project`, SIUD `goal` | 3-05 / 3-05 |
| `ErrorDetails.fields[].code` | `not_found` для `/primary_goal_id` | `goal` (`id`, `project_id`) в транзакции `updateProject` | `cp_api` SIUD `goal` | 3-05 / 3-05 |
| `Project` | `timezone`, `timezone_change` — источник | `project.timezone`, `timezone_next`, `timezone_switch_at` | `cp_api` SIU `project` | 1-03 / 1-06 |
| `TimezoneName` (новая), `ProjectCreate.timezone`, `ProjectPatch.timezone` | allow-list, каноническое имя | allow-list зон — файл 1-12, не таблица; хранится `project.timezone`, `timezone_next` | `cp_api` SIU `project`; файлу грант не нужен | 1-12 (allow-list) / 1-06 |
| `ErrorDetails.fields[].code` | `timezone_unsupported` | allow-list зон (файл 1-12) | не нужна: проверка по файлу | 1-12 / 1-06, 3-04 |
| `TimezoneQuery` (отчёты) | `timezone` — `TimezoneName`, 422 вне allow-list | allow-list зон; `project.timezone` для сравнения | `cp_api` SIU `project` | 1-12 / 3-04 |
| `ExportRequest.timezone` | `TimezoneName` | allow-list зон; хранится в `export.request` | `cp_api` SIU `export` | 1-12 / 4-06 |
| `BackendKey.created_by` | `ActorRef` вместо `UserId` или null | `backend_key.created_by`; имя и `user_deleted` — `user` (`name`, `state`) | `cp_api` SIU `backend_key`, `user` | 1-03 / 1-06 |
| `BackendKey.last_used_at` | источник | `backend_key.last_used_at`, пишет `backend_key_touch` | `cp_ingest` EXECUTE `backend_key_touch`; `cp_api` SIU `backend_key` | 1-03 / 2-02 |
| `BackendKey.browser_use_seen_at` | новое, nullable, точность до часа | `backend_key.browser_use_seen_at`, пишет `backend_key_touch(id, from_browser)` | `cp_ingest` EXECUTE `backend_key_touch`; `cp_api` SIU `backend_key` | 1-03 / 2-02 (запись), 1-06 (флаг) |
| `ProjectSettings.updated_by` | `ActorRef` или null | `project_settings.updated_by`; `user` | `cp_api` SIUD `project_settings`, SIU `user` | 1-03 / 1-06 |
| `Invitation.invited_by` | `ActorRef` вместо `UserId` или null | `invitation.invited_by` (tombstone `user`) | `cp_api` SIUD `invitation`, SIU `user` | 1-03 / 1-05 |
| `AuditEvent` (`key.created`) | `details.expires_at` | `audit_event.details` | `cp_api` SI `audit_event` | 1-03 / 1-05, 1-06 |
| `Deletion` | `live_purge_deadline` = fence + 48 ч | `deletion_job.fenced_at`, вычисляется | `cp_api` S `deletion_job` + `lifecycle_schedule`, `lifecycle_cancel`, `lifecycle_cancel_failed`, `property_keys_delete_request` по модели | 1-03 / 1-05, 1-06 (ресурс), 4-06 (fence) |
| `Deletion`, `PropertyDeletion` | `backups_expire_by` = `purged_at` + 35 сут | `deletion_job.purged_at`, вычисляется | `cp_api` S `deletion_job` + `lifecycle_schedule`, `lifecycle_cancel`, `lifecycle_cancel_failed`, `property_keys_delete_request` по модели | 1-03 / 1-05, 1-06 (ресурс), 4-06 (`purged_at`) |
| `ReportEnvelope.freshness` | `is_complete`: `processed_until` ≥ конца последнего дня | `ingest_checkpoint.processed_until` (ClickHouse), вычисляется | `query_ro` S | 3-01 / 3-04 |
| `ReportEnvelope.data_gaps`, `DataGap` | своя среда, фактический интервал, слияние смежных; `in_comparison` | `data_gaps` (`project_id`, `environment_id`, `from_ts`, `to_ts`, `reason`) | `cp_api` S `data_gaps` | 1-03 / 3-04 (пишет 4-07) |
| `ReportMetric` | `reason`, `previous_reason` = `data_unavailable` по фактическому интервалу, приоритет причин | `data_gaps`, вычисляется | `cp_api` S `data_gaps` | 1-03 / 3-04 |
| `FunnelResult` | `reason: data_unavailable`, `steps: null`, без `numerator`/`denominator` | `data_gaps`, вычисляется | `cp_api` S `data_gaps` | 1-03 / 3-05 |
| `ReportError`, `Error.code` | 422 `raw_not_retained`, `details.allowed_period`; `comparison` в `errors[]` | `project.raw_floor_date` | `cp_api` SIU `project` | 1-03 (колонка), 3-01 (сдвиг) / 3-04, 3-05 |
| `getRangeEstimate`, `RangeEstimate` | `limit_reason` (новое) | `agg_day` (ClickHouse), `project.raw_floor_date` | `cp_api` SIU `project`; `query_ro` S | 1-03, 3-01 / 3-10 |
| `PortfolioProject.collection` | `status: check_unavailable` первым правилом | `ingest_outcome_flush.flushed_at`, вычисляется | `cp_api` S `ingest_outcome_flush` | 3-06 / 3-10 |
| `PortfolioProject.collection` | `last_accepted_at` | `ingest_last.last_accepted_at`, максимум по `source_class` | `cp_api` S `ingest_last` | 3-06 / 3-10 (подсчёт — 2-02) |
| `PortfolioProject.collection` | `processed_until` | `ingest_checkpoint.processed_until` (ClickHouse) | `query_ro` S | 3-01 / 3-10 |
| `PortfolioProject` | `primary_goal_id` — источник | `project.primary_goal_id` | `cp_api` SIU `project` | 3-05 / 3-10 |
| `PortfolioReport.freshness` | `is_complete` по timezone каждого проекта | `ingest_checkpoint.processed_until`, `project.timezone`, вычисляется | `cp_api` SIU `project`; `query_ro` S | 3-01 / 3-10 |
| `Diagnostics` | `status: check_unavailable` по сбросу исхода приёма | `ingest_outcome_flush.flushed_at`, вычисляется | `cp_api` S `ingest_outcome_flush` | 3-06 / 3-06 |
| `Diagnostics` | `checked_at` | `diagnostic_token.created_at` | `cp_api` SIU `diagnostic_token` | 3-06 / 3-06 |
| `Diagnostics` | `last_accepted_at` | `ingest_last.last_accepted_at`, максимум по `source_class` | `cp_api` S `ingest_last` | 3-06 / 3-06 (подсчёт — 2-02) |
| `Diagnostics` | `processed_until` | `ingest_checkpoint.processed_until` (ClickHouse) | `query_ro` S | 3-01 / 3-06 |
| `Diagnostics` | `reason_code` | `diagnostic_token.last_outcome` (пишет `diagnostic_token_outcome`), `ingest_outcome_hourly` | `cp_api` SIU `diagnostic_token`, S `ingest_outcome_hourly`; `cp_ingest` EXECUTE `diagnostic_token_outcome` | 3-06 / 3-06 |
| `Diagnostics` | `active_checks` | `diagnostic_token` (`replaced_at`, `expires_at`, `source_class`) | `cp_api` SIU `diagnostic_token` | 3-06 / 3-06 |
| `Diagnostics.counters` | `rejected_by_code` со стороны приёма | `ingest_outcome_hourly` (`outcome` ≠ `accepted`, `events`) | `cp_api` S `ingest_outcome_hourly` | 3-06 / 3-06 (подсчёт — 2-02) |
| `createExport` | поведение: удаление ключа свойства гасит затронутые экспорты | `export` (`enc_identity`, `state`, `error_code`, `request`), шаг `exports_purge` | `cp_api` SIU `export` (транзакция запроса 1-06); `cp_deletion_runner` SU `export` | 1-03 / 4-06 |
| `listExports` | строка 30 сут после `finished_at`; зависшие — `failed`, `timeout` | `export` (`finished_at`, `state`, `error_code`) | `cp_janitor` SU `export` (`state`, `error_code`), SD | 1-03 / 4-06 |
| `downloadExport` | заголовок `Content-Length` (новый) | `export.plaintext_size` | `cp_api` SIU `export` | 1-03 / 4-06 |
| `ExportJob` | `finished_at`, `expires_at` — источник | `export.finished_at`, `expires_at` | `cp_api` SIU `export` | 1-03 / 4-06 |
| `ExportJob` | `size_bytes` — размер расшифрованного zip | `export.plaintext_size` (не `export.size_bytes`) | `cp_api` SIU `export` | 1-03 / 4-06 |
| `ExportJob` | `request` без фильтра по удалённому ключу | `export.request`, значение фильтра → null | `cp_api` SIU `export`; `cp_deletion_runner` SU `export` (`request`) | 1-03 / 4-06 |
| `ExportJob` | `error_code`: `timeout`, `property_deleted`, `internal_error` | `export.error_code`, `CHECK` закрытого перечня | `cp_api` SIU `export`; `cp_janitor` SU `export` (`error_code`) | 1-03 / 4-06 |
| `getUsage`, `Usage` | `window` nullable | `organization_billing_state` (право на приём), `organization.trial_started_at`, `plan_version` | `cp_api` S `organization_billing_state`, SIU `organization`, SI `plan_version` | 2-03 / 3-11 |
| `Usage.plan` | nullable; `id`, `name` | `plan_version.plan_id` по `limits_effective_at`, `plan.name` | `cp_api` SI `plan_version`, S `plan` | 2-03 / 3-11 |
| `Usage.plan` | `included_events`, `stop_point_events`, `tolerance_events`, `staging_limit_events` — null у `internal` | `plan_version` (`included_events`, `stop_point_pct`, `tolerance`, `staging_limit`) | `cp_api` SI `plan_version` | 2-03 / 3-11 |
| `Usage.plan` | `trusted_stop_point_events` — null у trial и `internal` | `plan_version.trusted_stop_pct` (NULL у trial; у `internal` NULL Q) | `cp_api` SI `plan_version` | 2-03 / 3-11 |
| `Usage` | `credits`, 0 при `window` null | `plan_window_credit` (`window_start`, `units`) | `cp_api` S `plan_window_credit` | 2-03 / 3-11 |
| `Usage.by_project[]` | строки зеркала; `name` | `quota_state_project`; `project.name` | `cp_api` S `quota_state_project`, SIU `project` | 2-03 / 3-11 |
| `Usage` | `stop_state` | `quota_state.stop_state` | `cp_api` S `quota_state` | 2-03 / 3-11 |
| `Usage` | `updated_at` nullable | `quota_state.mirrored_at`, без строки окна — `max(quota_mirror_flush.flushed_at)` | `cp_api` S `quota_state`, `quota_mirror_flush` | 2-03 / 3-11 |
| `Usage` | `stale` | `max(quota_mirror_flush.flushed_at) < now − 5 мин`, вычисляется | `cp_api` S `quota_mirror_flush` | 2-03 / 3-11 |
| `Usage.subscription` | `state`, `ingest_allowed`, `ingest_stops_at` | `organization_billing_state` (`billing_state`, `ingest_allowed_from`, `ingest_stops_at`) | `cp_api` S `organization_billing_state` | 2-03 / 3-11, 4-04 |
| `Usage.subscription` | `past_due_since`, `auto_deletion_at` | `subscription.past_due_since`; `organization` (`unpaid_since`, `data_kept_at`) + 90 сут | `cp_api` SIU `subscription`, `organization` | 2-03, 1-03 / 3-11, 4-04 |
| `Usage.sealed` | `until`, `billable` | `ledger_cursor.sealed_until`; `usage_ledger` + `usage_adjustment` (`late`, `correction`) | `cp_api` S `ledger_cursor` (`sealed_until`), `usage_ledger`, `usage_adjustment` | 2-03 / 3-03, 3-11 |
| `listPlans`, `Plan` | `stop_point_events`, `tolerance_events`, `staging_limit_events`, `overage` (новые, обязательные) | `plan` (`included_events`, `stop_point_pct`, `tolerance`, `staging_limit`) | `cp_api` S `plan` | 2-03 / 4-04 |
| `Plan` | `trusted_stop_point_events` — null у trial | `plan.trusted_stop_pct` (NULL у trial) | `cp_api` S `plan` | 2-03 / 4-04 |
| `listPlans` | план `internal` не отдаётся | `plan.id` (строка `internal` — сид 2-03) | `cp_api` S `plan` | 2-03 / 4-04 |
| `SubscriptionState` | значение `internal` | `organization_billing_state.billing_state` | `cp_api` S `organization_billing_state` | 2-03 / 3-11, 4-04 |
| `Subscription` | `trial_started_at`, `trial_ends_at` (вычисляется, + 30 сут) | `organization.trial_started_at` | `cp_api` SIU `organization` | 1-03 / 1-06 (старт trial), 4-04 |
| `Subscription` | `trial_available` | `organization_billing_state.trial_available` (`trial_eligible`, `trial_started_at`, `created_at`) | `cp_api` S `organization_billing_state` | 2-03 / 4-04 |
| `Subscription` | `cancel_at_period_end` — по периоду провайдера | `subscription` (`cancel_at_period_end`, `current_period_end`) | `cp_api` SIU `subscription` | 2-03 / 4-04 |
| `Subscription` | `scheduled_plan_id` — отражение расписания провайдера | `subscription.scheduled_plan_id` | `cp_api` SIU `subscription` | 4-04 / 4-04 |
| `Subscription` | `ingest_allowed`, `ingest_stops_at` | `organization_billing_state` (`ingest_allowed_from`, `ingest_stops_at`) | `cp_api` S `organization_billing_state` | 2-03 / 4-04 |
| `previewPlanChange`, `PlanChangePreview` | `effective_at`: upgrade, downgrade, cancel | `plan_version` (`limits_effective_at`, `effective_from`); `subscription.current_period_end` | `cp_api` SI `plan_version`, SIU `subscription` | 2-03 / 4-04 |

## Сквозная проверка 0-33

Поля и коды OpenAPI, которые добавил или изменил тикет 0-33, сверены с [моделью данных](../architecture/data-model.md): колонка или функция, роль с грантом, тикет-владелец (замечание ревью 0-33).

| Схема / операция | Поле API | Колонка, функция или представление модели | Роль с грантом | Тикет-владелец (миграция / логика) |
| --- | --- | --- | --- | --- |
| `Project`, `Organization`, `OrganizationSummary` | `registry_hold` (`RegistryHoldInfo.held_at`) | `registry_hold.held_at` по `project_id` или `organization_id`, `voided_at` и `confirmed_at` NULL | `cp_api` S `registry_hold` | 1-03 / 4-07 (reconcile), 1-05, 1-06 (ответы API) |
| `Member` | `email`, `name` nullable, `user_deleted` | `registry_hold` вида `user`; `user.email`, `user.name` не отдаются | `cp_api` S `registry_hold`, S `user` | 1-03 / 1-05 |
| `createInvitation`, `lookupInvitation`, `acceptInvitation` | адрес под hold: 201 `queued`, 422 `token_invalid` | `registry_hold` вида `user` по `email_canonical` | `cp_api` S `registry_hold` | 1-03 / 1-05 |
| `cancelOrganizationDeletion`, `Subscription.cancel_at_period_end` | resume только по флагу | `deletion_job.subscription_cancel_by_deletion` | функции «Переходов lifecycle» | 1-03 / 4-04 |
| `confirmEmailChange` | 409 `already_exists` | `user.email_change_seq`, `one_time_token.email_change_seq` | `cp_api` SIU `user`, `one_time_token` | 1-03 / 1-04 |
| `createExport`, `RateLimited` | 429 `scope: organization` (2 одновременных, 20 за 24 ч) | `export` (`organization_id`, `state`, `created_at`), `FOR UPDATE` строки `organization` | `cp_api` SIU `export` | 1-03 / 4-06 |
| `ExportJob.error_code` | `account_deleted`, `entity_deleted` | `export.error_code`, `CHECK` | `cp_api`, `cp_janitor`, `cp_deletion_runner` U `export.error_code`; функции `account_delete_*`, `export_keys_shred` | 1-03 / 4-06 |
| отчёты, realtime, диагностика, экспорты, смена timezone | 503 `reports_restoring` | строка `maintenance_pause.job = reports` (шаг 1 — шаг 16 ADR-0008 п. 14) | `cp_failover` SIUD, `cp_api` S `maintenance_pause` | 1-03 / 4-07 (строка), 1-06 (timezone), 3-04 (отчёты), 3-06 (диагностика), 3-10 (realtime), 4-06 (экспорты) |
| `Diagnostics.reason_code`, `counters.rejected_by_code` | закрытые перечни | `diagnostic_token.last_outcome`, `ingest_outcome_hourly.outcome`, `CHECK` | `cp_api` через функции диагностики | DDL и CHECK 3-06 / runtime 3-06 |
| `createProject` | 429 после 100 созданий за 31 сут | `project` (`organization_id`, `created_at`) | `cp_api` SIU `project` | 1-03 / 1-06 |
| `updateProject` | 422 `no_visitor_identity` на серверную основную цель; `primary_goal_id` до 3-05 | `goal.definition` (`source_class`), `project.primary_goal_id` | `cp_api` S `goal`, U `project` | 1-06: API primary_goal_id null и отказ на непустой patch до 3-05; 3-05: колонка/FK и серверная основная цель |
| отчёты, `getRangeEstimate` | 422 `history_not_retained`, правила периода | `project.agg_floor_date` | `cp_api` S `project`; `cp_collector`, `cp_restore` U(`agg_floor_date`) | DDL 1-03; retention 3-01; read 3-04; restore 4-07 |
| `getRealtimeReport`, `RealtimeReport` | окно, ось, top-10 | ClickHouse raw и `visits` за сегодня, checkpoint `processed_until` | пользователь ClickHouse query API | 3-01 / 3-10 |
