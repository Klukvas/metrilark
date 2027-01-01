# Контракт учёта потребления (metering)

Статус: Принят (консилиум рецензентов), 2026-11-11, тикет 0-07. Поправки ADR-0007 и ADR-0008 и решения о карантине и экране потребления внесены тикетом 0-15 (gate 0-13, находки G-05, G-21, G-28). Граница очистки журнала, срок `quota_usage`, `ledger_expire`, лимиты по `limits_effective_at` и хранение зеркала — тикет 0-22 (К-4, К-10, К-12, К-13, К-38 [модели данных](../architecture/data-model.md#решения-тикета-0-22)). Учёт событий в окне кеша после COMMIT удаления — консилиум 0-28 («Что billable»). Решения и обоснования — в [ADR-0004](../adr/0004-quota-admission-control.md). Этот документ нормативен для тикетов 2-03 (счётчик квоты), 3-03 (usage ledger), 4-04 и 4-05 (billing и экран потребления).

Финансовый учёт сервиса отделён от аналитики покупок его клиентов: события `purchase` клиента — это данные отчётов, а не строки ledger.

По [решению 2-14](../backlog/stage-2.md#решение-консилиума-2-14) O-7 задаёт цель нагрузочного теста **500 EPS** (владелец 2026-11-14; раньше предварительная **1000 EPS**). Квоты и abuse автоматически не снижаются: admission-потолок **600 EPS**, проект **100/300 EPS**, организация **200 EPS**, допуск квоты **20 000** и trial **4 000**, резерв **64 МиБ** остаются прежними (ADR-0004, ADR-0001 §9). Порог ежедневной сверки **0,1 % / 1 000 событий**, правила учёта и догон ledger после outage вслед за worker **≥2000 EPS** также сохраняются.

## Стадии события

| Стадия | Определение | Где фиксируется | Влияет на |
| --- | --- | --- | --- |
| received | Событие пришло в HTTP-запросе | Метрики ingestion | Rate limits (считают все присланные события) |
| rejected | Запрос или событие отклонены: 4xx, 429, per-event `rejected` (`invalid_payload`, `payload_too_large`, `invalid_occurred_at`, `event_too_old`, `hostname_not_allowed`, `event_name_blocked`), 503 | Ответ и метрики ingestion. Записи журнала нет — кроме 503 по дедлайну или обрыву ожидания реплики (ADR-0001 §7): там запись могла сохраниться, и тогда событие accepted | Ничего |
| duplicate, conflict | Ключ дедупликации найден ([ADR-0002](../adr/0002-event-time-and-dedup.md) §7–8) | Ответ; новой записи журнала нет | Ничего |
| accepted | Первая долговечная запись в журнал; `accepted_at` неизменяем | Строка `journal.event` с `env_kind` и `bill_class` | Счётчик квоты, usage ledger |
| processed | Worker записал событие в ClickHouse; повторные записи схлопываются по идентичности принятого события | ClickHouse, `journal_cursor` | Отчёты |
| quarantined | Принято, но worker не смог построить строку raw после 3 попыток (детерминированная ошибка записи, [ADR-0006](../adr/0006-clickhouse-dedup-aggregates.md) п. 9). Временные ошибки в карантин не ведут никогда | Карантин; курсор журнала её проходит | Отчёты (события нет до переобработки); учёт не меняется |
| billable | accepted, `env_kind = production`, `bill_class = billable` | Usage ledger | Тариф |

**Учёт идёт по факту приёма, а не обработки.** Тариф фиксированный, поэтому событие, принятое и попавшее в карантин, клиенту ничего не стоит дополнительно. Зато счётчик квоты, ledger и засев совпадают точно, а поздняя обработка из карантина не трогает запечатанные часы.

`bill_class` ставит ingestion при приёме: `billable`, `bot`, `diagnostic` (событие с диагностическим токеном, который выдал кабинет, или отчёт браузера о времени на странице — [ADR-0011](../adr/0011-time-on-page.md)). Staging определяется по `env_kind`: staging-событие может иметь `bill_class = billable`, но не тарифицируется.

Отчёт о времени на странице — единственный случай, когда ответ `accepted` не означает записи в журнал: при заполнении побочного пула он не сохраняется ([ADR-0011](../adr/0011-time-on-page.md), решение, п. 10). На учёт это не влияет: отчёт не тарифицируется.

## Что billable

| Событие | Billable |
| --- | --- |
| pageview и custom, `public_browser`, production | Да, одна единица |
| Событие без visitor (IP не определён) | Да |
| `trusted_server`, production | Да |
| Сохранено без ACK, повтор получил `duplicate` | Да, один раз |
| Принято и попало в карантин | Да |
| Принято в пределах 100–120% Q или технического допуска | Да, учитывается, но дополнительно не оплачивается |
| Бот (`bill_class = bot`) | Нет |
| Диагностика (`bill_class = diagnostic`) | Нет |
| Отчёт о времени на странице (`bill_class = diagnostic`) | Нет |
| Staging | Нет |
| `duplicate`, `business_key_duplicate`, `conflict`, любой `rejected` | Нет (записи журнала нет) |
| Replay, rebuild, повторная запись пакета | Нет (ledger идемпотентен по своему курсору) |
| Принятые после COMMIT приостановки или удаления проекта в окне кеша (≤ 60 с от COMMIT; при недоступном control plane браузерные — до 6 мин, опубликованная деградация) | Да, по обычным правилам. Ingestion не знает о COMMIT, ledger не сравнивает `accepted_at` с моментом COMMIT (часы разных машин; COMMIT может откатиться при promote), учтённое не отзывается. Если такое окно довело организацию до точки остановки, оператор возвращает квоту кредитом `plan_window_credit` |

**Окно до 6 мин** касается только браузерного приёма по публичному идентификатору: при недоступном control plane запись кеша публичного идентификатора действует ещё до 5 мин после TTL 60 с (stale-if-error), а backend keys из устаревшего кеша не обслуживаются никогда — `trusted_server` получает 503 сразу после TTL ([ADR-0001](../adr/0001-durable-ingestion-log.md) §13, [lifecycle.md](lifecycle.md#сроки)).

**Решение консилиума 0-28** (архитектор, security и privacy, QA) по предложению security не тарифицировать события с `received_at` позже COMMIT + 60 с: отклонено 2:1 — security сняла предложение, архитектор против. **Особое мнение QA:** задача ledger после отзыва или удаления пишет `usage_adjustment kind = correction` с отрицательными единицами за billable-события с `accepted_at` > COMMIT + 60 с; граница включительна — событие ровно в COMMIT + 60 с остаётся billable. Почему не принято: момент COMMIT ненадёжен как граница учёта — его ставят часы control plane, а не журнала, и при promote он может откатиться вместе с хвостом реплики.

## Окно квоты и расчётный период

- Платный тариф — календарный месяц по UTC `accepted_at`, полуоткрытый интервал `[start, end)`. `occurred_at` и аналитический день на окно не влияют.
- Внутренний план `internal` служебной организации оператора (зонд SLO): окно — календарный месяц, квоты и точки остановки нет, ledger пишется как у всех; подписки у организации нет ([ADR-0004](../adr/0004-quota-admission-control.md) п. 2а, решение 0-20).
- Trial — `[час старта, +30 сут)`.
- **Окна нет** (решение 0-27, находка gate N-22): у организации без права на приём и без плана — trial истёк, не положен или не начат, подписки нет или она неактивна — квота окна не действует, admission отвечает 429 `quota_exceeded` по метке `ingest_stops_at` ([ADR-0004](../adr/0004-quota-admission-control.md) п. 2а). Экран потребления тогда отдаёт `window = null` и `plan = null` и состояние оплаты из `organization_billing_state`. Счётчики — из строк зеркала последнего окна организации (`organization_plan_view.last_window_start`: старт trial у истёкшего trial, начало месяца у закончившейся подписки), если это окно пересекается с текущим календарным месяцем UTC (подписка кончилась в середине месяца — принятое до этого видно), иначе нули (находка gate m3-04): новых строк sampler не пишет, потому что шаг 0b отклоняет весь запрос, включая staging и диагностику ([ADR-0004](../adr/0004-quota-admission-control.md) п. 4). У организации без проектов — нули. Схема `Usage` в OpenAPI (nullable `window` и `plan`) — внесено 0-28.
- Переход trial → paid: платное окно — текущий календарный месяц с полным Q; события trial этого месяца входят в него (окно — сумма своих часов).
- Счётчики хранятся по часам UTC, окно — сумма своих часов.
- `tariff_rules_version` — версия записи плана организации с `effective_from`, выровненным на час UTC. Admission ставит в событие версию, действующую на его `accepted_at`, и записывает в журнал. Каждый час ledger относится к одной версии.
- Лимиты admission (Q, точка остановки, допуск) берутся по второму моменту версии — `limits_effective_at`, точному: апгрейд снимает остановку сразу, а версия тарифа событий меняется с начала первого часа, до которого осталось не меньше 60 с (TTL кеша плана; [ADR-0004](../adr/0004-quota-admission-control.md) п. 10, решение 0-22). Первая версия организации без версий (платный план без trial) начинается с текущего часа: события этого часа до неё все отклонены (дополнение ADR-0004 п. 10 от 2026-12-21).

## Счётчик квоты (оперативный)

- Таблица `quota_usage(organization_id, project_id, env_kind, source_class, bill_class, hour_utc, count)` в `journal-pg`. Единственный писатель — `budget_sampler`; счётчик и курсор sampler `(epoch, txid, seq)` обновляются одной транзакцией.
- Ingestion сравнивает снимок (раз в 2 с) плюс свою локальную дельту с точкой остановки из кеша плана — ADR-0004 п. 3.
- Засев — **только при новой эпохе журнала** (только законная activation по ADR0001 §4а; all-witness loss не разрешает recreate `journal-pg`): `quota_seed` возвращает одним снимком «учтено за окно» (ledger плюс `late` и `correction`, без `credit`) в разрезе проекта, `env_kind`, `source_class`, `bill_class` и `ledger_cursor`; проект выводится из `environment_id` строк ledger, в том числе для удалённых проектов (tombstone среды, [ADR-0007](../adr/0007-deletion-lifecycle.md) п. 10). Sampler записывает это строками засева с настоящим `project_id` в час начала окна и прибавляет строки журнала после курсора. Строк «без проекта» нет ([ADR-0004](../adr/0004-quota-admission-control.md) п. 3, п. 10). До засева снимок не публикуется. Restore control plane при живом журнале засева не требует: `quota_usage` цел.
- `quota_usage` хранится **текущее и предыдущее окно квоты, не меньше 62 суток** ([ADR-0008](../adr/0008-retention-backup-restore.md) п. 1): это источник ledger после PITR control plane, когда журнал жив (ниже). Чистит sampler, удаляя часы старше `min(начало предыдущего окна организации, now − 62 сут)`: в начале месяца предыдущее окно короче 62 суток, и без второго условия срок нарушался бы (решение 0-22). Детектор аномалий молчит, пока у проекта нет 7 суток почасовой истории (после засева её нет).
- Перед сравнением sampler доказывает полноту часа по ADR-0001 §8: сохраняет `(T_k, X_k)` фактического снимка после границы часа с каноническим запасом 31 с, затем ждёт подтверждённого COMMIT полного прохода при `h ≥ X_k` без усечения по лимитам. `horizon_lag_ms = 0` и одни настенные часы доказательством не служат. Ожидающий час сохраняется при отставании; ошибки отдельных ключей CP не останавливают обход здоровых проектов и последующих доказанных часов; часы, вышедшие за принимаемые `quota_anomaly_report` восемь суток, явно пропускаются со счётчиком, чтобы не блокировать поддерживаемую историю. Происхождение и обратный скачок часов сбрасывают доказательство; перезапущенный процесс без сохранённого курсора заново доказывает полноту и идемпотентно просматривает последние 24 закрытых часа. Это ограниченный суточный запас для рестарта и недоступности CP; простой дольше суток может оставить более старые часы непроверенными. Независимый предел приёма CP — восемь суток.
- Для аномалий используются только настоящие закрытые production-часы: один UTC-час на восьми датах (текущий и семь предыдущих дней), p95 nearest-rank, строгие сравнения ADR-0004 п. 9. Отсутствующая строка не считается доказанным нулём. Засев окна не создаёт почасовую историю; sampler исключает час с любой строкой `quota_usage.seeded = true` и ждёт семь настоящих предшествующих суточных точек. Происхождение сохраняется в журнале, поэтому рестарт не сбрасывает историю.
- Детектор обходит организации keyset-страницами по 64 через существующий organization-leading PK: каждый следующий UUID ищется отдельным `organization_id > previous ORDER BY organization_id LIMIT 1`, без DISTINCT-сканирования исторических строк; для проектов этих организаций читает восемь точных одноимённых UTC-часов без глобального сканирования истории по часу. На засеянном журнале raw-свидетельство до самой ранней из восьми точек проверяется отдельным `EXISTS ... LIMIT 1` по организации и проекту, в том числе вне этих восьми суток; отсутствие точки не превращается в ноль. Seeded-группы целиком исключаются до SUM; numeric-сумма каждой группы проверяется на BIGINT-диапазон в Rust, переполнение логируется и пропускает только эту группу. Рассчитанная страница сохраняется без повторного расчёта, а неподтверждённые ключи `(project, hour, kind)` с исходным payload стоят в отдельной вращающейся очереди до 16 384 записей: попытка ключа ограничена 1 с, весь CP-проход — 2 с. Успешный ключ удаляется из очереди без повторной отправки; ошибка или неизвестный исход сохраняет его для идемпотентного повтора, не останавливая другие страницы и часы. При заполнении очереди необработанный суффикс страницы ждёт места. Очередь очищается при смене происхождения или обратном скачке часов; истёкшие восемь суток ключи удаляются со счётчиком. Кумулятивные подтверждения хранятся максимум для 193 часов и отражаются в `QuotaAnomalyChecked.reported` при завершении обхода часа и позднем успехе; предел страницы задан организациями, а число проектов и отчётов зависит от их проектов. Полная страница не завершает час: только исчерпание организаций. Счётчики и доля ботов передаются целыми числителем/знаменателем, CP делит их как `numeric` без объявленного масштаба и без промежуточного `float`.
- Зеркало в control plane — раз в 30 с через `quota_state_upsert`: `quota_state` (флаги остановки) и `quota_state_project` (счётчики окна по проекту); по нему работают уведомления, шкала и экран потребления (ADR-0004 п. 11).

Окна зеркала — конкретные границы из успешно закоммиченной публикации журнала; каждый проход заново читает её снимок и текущие лимиты CP, не переименовывая окно по обновлённому кешу. Изменившееся или отсутствующее окно откладывает только свою организацию и считается пропуском; старые лимиты, неподтверждённые payload и закрытые окна не сохраняются для повторной доставки. Единственная память доставки — ограниченный `HashMap<(organization_id, window_start), u64>` хешей полного состояния и всех проектов после известного COMMIT с нулём пропусков; предел 16 384 фиксированных записей (порядка 1–2 МиБ, независимо от числа проектов), переполнение сбрасывает весь кеш. Перед каждым await отправки подтверждения участвующих организаций удаляются: отказ, timeout и неизвестный исход COMMIT не оставляют ложного подтверждения; другие известные COMMIT сохраняются. Захват и потеря лидерства и новая эпоха сбрасывают кеш полностью. Общий бюджет CP-прохода — 2 с; позиция первой организации вращается по полному отсортированному снимку до чтения планов и фильтрации подтверждённых организаций. Её версии планов читаются и отправляются первыми; остальные планы читаются порциями до 128 организаций вперемежку с отправкой пакетов до 1 250 состояний и 2 500 проектов без разделения организации (с 2027-01-01, миграция `202701010001_quota_mirror_batch_half`; предел сервиса никогда не больше предела функции). Организации сверх пакета уходят следующим вызовом того же цикла, а не дошедшие за 2 с — в следующем цикле. Полнота проверяется после выявления неизвестных окон в этом же цикле; отсутствующее или истёкшее окно пропускает только свою организацию, здоровые продолжают отправку. Это даёт здоровой организации отдельную попытку даже при неизменно медленном ошибочном большом пакете. SQLSTATE `22023` или неидентифицированные пропуски пакета запускают отдельные транзакции организаций в оставшемся бюджете; отклонённая организация не подтверждается, метрика считает отказы, лог ограничен одним сообщением за 30 с. Возвращённые CP пропуски считаются сразу после каждого известного COMMIT с `reason=cp_window`: повторная попытка учитывается отдельно, завершение прохода не пересчитывает метрику. Пустой heartbeat разрешён только при доступных окнах и полном снимке, когда каждая его организация уже подтверждена; отложенные, слишком большие и неотправленные изображения его запрещают. Успешный непустой вызов SQL тоже обновляет `flushed_at` (в том числе при пропусках), если допускает лимит 16 активных экземпляров за 7 суток, поэтому свежий heartbeat сам по себе не доказывает доставку всех организаций.

Принята потеря одного интервала ≤30 с при пропуске финального flush на самой границе окна без повторной доставки закрытого окна; поскольку попытки не выровнены по окнам, единственный отказ последнего планового flush до границы может оставить пробел от последнего успеха почти 60 с, а длительные отказы — больше; допуск CP текущего и предыдущего окна нужен только уже начатому flush, финансовая истина и правило «два окна выше 100 %» берутся из ledger.

Счётчик квоты — оперативная оценка. Финансовая истина — ledger.


## Usage ledger (финансовый)

Живёт в PostgreSQL control plane. Пишет только задача ledger в worker-лидере, роль `ledger_writer`.

| Таблица | Назначение | Права |
| --- | --- | --- |
| `ledger_cursor(epoch, txid, seq, sealed_until)` | Последняя учтённая позиция журнала и граница запечатанных часов, одна строка | SELECT и column UPDATE(`txid`, `seq`, `sealed_until`) у `ledger_writer`, только в accounting transaction; direct UPDATE(`dataset_id`, `activation_id`, `epoch`) запрещён, provenance меняет только typed ledger_set_epoch; при verified restore/promote rebase (all-witness loss не разрешает recreate) — у CLI `metrilark failover` / `restore` через SECURITY DEFINER функцию `ledger_set_epoch` с аудитом |
| `usage_open(organization_id, environment_id, env_kind, source_class, bill_class, tariff_rules_version, hour_utc, units)` | Накопитель незапечатанного часа | INSERT, UPDATE, DELETE у `ledger_writer` |
| `usage_ledger(…те же ключи…, units, sealed_at)` | Запечатанный час, PK по ключам | Только INSERT; UPDATE не выдаётся никому; DELETE — только функция `ledger_expire` по сроку 10 лет |
| `usage_adjustment(id, organization_id, environment_id, env_kind, source_class, bill_class, tariff_rules_version, hour_utc, window_start, units, kind, reason, actor, created_at, ref)` | Корректировки, `units` со знаком. `late` — строка журнала для уже запечатанного часа (задача ledger); `correction` — исправление учтённого объёма (оператор; `reason = restore_gap` — восстановление по `quota_usage`, ниже); `credit` — только сдвиг точки остановки, учтённый объём не меняет (оператор) | Только INSERT (DELETE по сроку — только `ledger_expire`). `credit` и `correction` — через CLI оператора с аудитом |
| `ledger_gap(id, organization_id, from_hour, to_hour, reason, epoch_before, epoch_after, actor, created_at)` | Часы, учтённые не полностью и закрыть которые нечем (`reason`: `journal_lost`, `account_lost`). `organization_id = NULL` — разрыв у всех организаций. Единиц не содержит: разрыв не выдумывается | Только INSERT, через CLI оператора с аудитом (DELETE по сроку — только `ledger_expire`) |

**Измерения корректировок.** У `late` все измерения берутся из строки журнала. У `correction` с `reason = restore_gap` (строится по `quota_usage`, где есть `project_id` и `env_kind`, но нет среды и версии тарифа): `environment_id` выводится из пары `(project_id, env_kind)` — у проекта ровно одна среда каждого вида; `tariff_rules_version` берётся по истории плана на этот час ([ADR-0008](../adr/0008-retention-backup-restore.md) п. 13). Поэтому `NULL` в измерениях нет. `hour_utc` заполнен у `late` и `restore_gap`, у `credit` — `NULL` (кредит относится к окну). У `correction`, введённой оператором вручную, измерения задаёт оператор.

**Учтено за окно** = сумма `units` в `usage_ledger`, `usage_open` и корректировках `late` и `correction` окна; billable — та же сумма при `env_kind = production` и `bill_class = billable`. **Кредиты** окна (`credit`) учтённый объём не меняют: они только сдвигают точку остановки через план и показываются отдельно. Так кредит не применяется дважды.

### Цикл записи

Порядок хранилищ: ClickHouse → `journal_cursor` (ADR-0001 §8, без изменений) → ledger. Ledger идёт позади worker и может отставать.

Один цикл задачи ledger:
1. Прочитать в `journal-pg` текущие `journal_cursor` J и соответствующий ему `processed_until` P.
2. В control plane: `BEGIN`; `SELECT … FROM ledger_cursor FOR UPDATE` → C.
3. Если C в эпохе, отличной от эпохи журнала, — стоп и алерт: курсор выставляет только runbook (ниже).
4. Прочитать из `journal-pg` типизированные колонки: Cbottom omits lower+time predicates, Jbottom даёт zero rows, иначе строки с `C < (txid, seq) ≤ J` (`ORDER BY txid, seq LIMIT n`). Эти строки уже прошли горизонт и барьер LSN worker'а, поэтому новых строк ниже J не появится.
5. Сгруппировать по ключам накопителя и прибавить к `usage_open`. Строку, чей час ≤ `sealed_until`, записать в `usage_adjustment` с `kind = late`, её измерениями (`env_kind`, `source_class`, `bill_class`) и `ref = (epoch, txid, seq)` и поднять алерт (редкий коммит после дедлайна, ADR-0002 §4). Час ≤ `sealed_until` считается запечатанным, даже если строк по данному ключу в нём нет.
6. Сдвинуть `ledger_cursor` на последнюю прочитанную строку.
7. Если C дошёл до J (origin/epoch/txid/seq NULL-safe IS NOT DISTINCT FROM, включая bottom=bottom): запечатать часы, у которых конец ≤ P, — перенести их строки из `usage_open` в `usage_ledger`, удалить из `usage_open` и сдвинуть `sealed_until`. Часы разрыва `restore_gap` (от validated ordinary lower UTC bound до часа h₀ первой строки журнала) строк в `usage_open` не имеют: их счёт — корректировки `ledger_restore_gap`, записанные до старта задачи. `sealed_until` проходит эти часы обычным сдвигом, когда P переходит их конец, и с этого момента они запечатаны вместе с корректировками (находка ревью 0-31).
8. `COMMIT`.
9. После COMMIT зеркалить позицию в `journal-pg` — строку `ledger_position(epoch, txid, seq, at)` и запись в `ledger_position_history(epoch, txid, seq, at)` (хранится 1 ч; запись — роль задачи ledger). По `ledger_position` очистка журнала проверяет, что партиция учтена; `journal_purge` берёт самую позднюю позицию из истории с `at ≤ now − 15 мин` (правило «прошла строку не меньше 15 мин назад»).

**Почему без пропусков и двойного счёта.** Каждая строка журнала учитывается в той же транзакции, что и сдвиг курсора за неё. Повтор цикла после сбоя начинает с последнего закоммиченного C и учитывает только строки после него, как бы ни были нарезаны пакеты. Одна идентичность принятого события — ровно одна строка журнала (ADR-0002 §7), поэтому replay, повторная запись пакета в ClickHouse и перезапуск worker ledger не меняют. Хранить `event_id` в ledger не нужно.

**Удаление журнала.** `journal_maint` не удаляет партицию, пока её не прошла позиция `ledger_position` ([ADR-0001](../adr/0001-durable-ingestion-log.md) §9). То же правило действует для пакетного удаления строк проекта шагом `journal_purge` ([ADR-0007](../adr/0007-deletion-lifecycle.md) п. 7): строка удаляется, только если `(txid, seq) ≤ min(journal_cursor, позиция ledger, курсор budget_sampler, monotone H)`, где позиция ledger — самая поздняя запись `ledger_position_history` с `at ≤ now − 15 мин`. Та же граница действует и для сброса партиций ([ADR-0001](../adr/0001-durable-ingestion-log.md) §9, решение 0-22). Currentcursor/history/sampler — в текущей эпохе; H current либо verified ancestor с immutable receipt. Unknown/sibling/неполная provenance, bottom или отсутствие любой границы cleanup не разрешают. Если ledger молчал дольше часа, первая новая запись вытесняет всю историю, и очистка ждёт 15 мин — это безопасная сторона. Promote и restore очищают историю. Это правило главнее вытеснения обработанных партиций при 8 ГиБ: если ledger держит партиции сверх предела — алерт, затем бюджет журнала по ADR-0001. Отставание ledger дольше 15 мин — алерт; дольше 24 ч — пейджинг. Если зеркало `ledger_position` отстаёт от `ledger_cursor`, очистка просто ждёт: это безопасная сторона.

**Недоступный control plane** останавливает только задачу ledger; приём (по ADR-0001) и worker продолжают работу, ledger догоняет после возврата.

### Эпохи журнала

**R7 finding2 — PARENT ADJUDICATION, reuse H (source-only council).** CP late/violation
absence после PITR не safety proof. Нормальный accepted_at<ordinary B невозможен при
C=J/h_later≥X_anchor/BEGIN2/txn8/chrony SLO ADR-0001 §5 (прежний запас 1с); occurred_at не участвует, SyncRep delay удерживает
horizon и сам не нарушает proof. Outside clock/protocol/fork continuity — UNKNOWN, financial
late branch остаётся. Durable source — existing journal.processing_highwater/commit_processing,
не новый sparse log/mirrorhelper/role/service/authority. Полный state/closed exposure JSON и
O(1) columns ADR0001§4а: sticky known_clear/poisoned/unknown, exact source origin/covered_cut,
PREVIOUS max qualified_floor_p/continuity receipt. Only trusted new dataset2-01 init clear;
missing/stale/scope mismatch unknown, CP PITR/archive/seed/new child health не clears.

3-02 actual advancing positional interval ALL accepted hours unpruned, bounded MIN/count/
cut в existing worker snapshot. Compare min с **OLD** qualified floor; THEN same existing
commit_processing txn writes proof/H/cursor/new qualified P. Ни min по time-pruned batch,
ни retroactive comparison с NEW P. Already-covered same-branch prefix не new exposure; empty
at covered cut может обычным horizon qualify P. Missed time-filter row→bounded unpruned
retry/full smaller prefix, incomplete→UNKNOWN/no H advance через gap; committed accounting
сохраняется, no certificate вместо подмены evidence. Sticky H commits BEFORE CP accounting,
а cleanup WAL требует H: row expiry после CP snapshot не стирает surviving branch exposure.
CP commit/mirror crash не требует нового journal mirror helper/ACL, marker уже в H.

**CP mint binding3-03:** читать journal cursor J и H proof **одним readonly journal snapshot**
под existing ledger_journal. Только normal J=H.exposure covered_cut, same dataset/activation/
epoch, state known_clear, full continuity и candidate ordinary B≤H.qualified_floor_p. Snapshot
получен после H commit; normal CP accounting может commit независимо, но certificate mint
при missing/poisoned/unknown/stale mismatch returns no_certificate. Не квалифицировать новый
P из restore_floor/unchecked replay. Сохраняемый ordinary certificate расширяется readonly
binding fields journal_exposure_state text CHECK known_clear, journal_exposure_cycle_id uuid,
journal_exposure_floor_p timestamptz,
journal_exposure_continuity_id uuid, journal_exposure_sha256 bytea32; source origin/cut уже
exact certificate J fields. exposure cycle ID = journal_cursor.last_cycle_id из exact committed
J/H snapshot; digest покрывает H state/origin/cut/floor/continuity + этот cycle, не unrelated
old H processing-origin receipt. Closed normal evidence содержит эти actual H values/state, typed
producer acquisition как h/closed_h, не CLI is_safe bool. CP SQL checks shape/source C=J/B≤
protected floor copy; SQL не читает другую DB/файлы и не аутентифицирует external facts по
параметрам. Authority acquisition — existing normal worker, недоступный CLI ledger_writer.

**Recovery reader4-07 before9, reuse4-08:** current journal H sticky state/origin/cut/floor/
continuity, весь retained post-covered suffix **ALL accepted hours**, exact count/min/cut,
не [ordinary B,h₀]. Полученный bounded source record добавляется к existing immutable
seed_source/pre9 proof receipt; failover читает существующие H и event(txid,seq,accepted_at),
никаких новых broad grants/H writes. Known_clear current branch+complete suffix+same-origin
candidate B≤protected floor обязательны перед correction/seed/admission; poisoned/unknown/
min below previous floor/coverage hole CLOSED. CP violation table может corroborate, но его
absence не clears current H. Restoregap proof включает exposure_source_id/hash, current H
origin/covered_cut/floor/continuity and recovery suffix cut/count/min; exact retry binds same
source/scope. SQL checks ordinary/source shape/receipt match; actual H/full-scan validation
trusted reader/CLI, не magical cross-DB SQL proof.
Unsupported rewind/jump/fork/degraded lost tail⇒UNKNOWN/CLOSED, unless **EACH** edge has
exhaustive exact no-loss/exposure proof; lost row AND marker могут быть потеряны, retained row
не обещается. ≥3fork chain defaultnegative при unproved edge. Existing identity replay/range
proof не доказывает exposure continuity. Already-covered replay не проверяет старые rows
новым floor; иначе conservative UNKNOWN. Непонятная financial correctness/time proof→CLOSED.
FIRST HEALTHY LIVE CP40h/J30h, real normal producer, unchanged journal/no fork/unknown history,
full source/hourly/h₀ coverage — отдельный positive до16. SLO/resources не снижены и не подняты:
это explicit negative availability boundary, O(1) H metadata/stream buffers в old8GiB/RAM/WAL.

**Ordinary lower-hour certificate / R6, acquired до первого restore.** В CP2-03 создаются
LOGGED ledger_ordinary_seal и protected ledger_cursor.ordinary_certificate_id uuid NULL,
ordinary_rebase_operation_id uuid NULL; owner cp_owner, SELECT ledger_writer first3-03 only (owners implicit), no raw DML у ledger_writer/cp_restore/
cp_failover. ledger_ordinary_seal: certificate_id uuid PK, dataset_id/activation_id uuid NOT NULL,
epoch integer1…8388607, cursor_txid/cursor_seq bigint≥1, journal_cycle_id uuid,
anchor_t_k timestamptz, anchor_x_k/observed_h xid8, processed_until timestamptz, ordinary_until timestamptz
(UTC hour boundary), proof_version integer=1, input_sha256 bytea32, created_at timestamptz; journal_exposure_state text CHECK known_clear, journal_exposure_cycle_id uuid,
journal_exposure_floor_p timestamptz, journal_exposure_continuity_id uuid, journal_exposure_sha256 bytea32.
Запись immutable и происходит **только штатным producer3-03**, same CP transaction учёт/
C=J seal, через SD cp_owner `ledger_record_ordinary_seal(evidence jsonb) RETURNS uuid`.
Initial signature/table/deny ACL2-03, ready body+EXECUTE only ledger_writer3-03; session_user
ledger_writer, fixed pg_catalog,public,pg_temp/PUBLIC/TEMP rules. Evidence closed v1 ordinary_seal branch, typed
fields ровно как row (без certificate_id/hash/created_at: генерирует функция), ≤4096bytes.
Функция locks ledger_cursor, проверяет actual current CP C=source J/provenance, nonbottom,
observed_h≥X_k, processed_until=T_k−31s, ordinary_until=floor_UTC_hour(processed_until),
ordinary_until≤actual sealed_until+interval1hour и new bound monotone. Legacy sealed_until — **inclusive last sealed hour key**; ordinary_until — **exclusive next-hour
UTC boundary**. P=12:34 либо ровно12:00, last sealed key11:00 ⇒ ordinary_until12:00 valid;
13:00 при том же lastkey11:00 rejected as certificate bound (not a financial-seal change).
Known unavailable/missing/unsupported proof (bootstrap, stale observing receipt, no horizon/
clock/deadline proof) ⇒ helper RETURNS NULL=`no_certificate`, no mint/pointer update; normal
usage/cursor/sealed transaction **commits**, не откатывается ради необязательного certificate.
Well-formed unsupported bound также no_certificate; malformed JSON/type/unknown branch или
conflicting cycle identity остаётся programmer error, не silent valid proof. Same bound/source exact retry returns
existing certificate, conflict rejects. В CP сохраняются исходный journal_cycle_id/anchor_t_k/anchor_x_k/observed_h (математические T_k/X_k/h),
не аргумент `is_safe=true`. T_k/X_k — сохранённая **anchor** пара, породившая published P;
observed_h/J/journal_cycle_id — более поздний completed observing cycle, поэтому проверяется
h_later≥X_anchor, а не h_current≥X_current под нагрузкой. Source facts normal ledger producer получает из completed worker-cycle receipt
ADR0001§8 (не restore_floor): 3-02 передаёт J/P/journal_cycle_id/T_k/X_k/observed_h через
fixed typed in-process worker-leader channel своей ledger task3-03; никаких CLI bool/нового
service. Producer сверяет J/P с journal cursor перед C=J seal и сохраняет receipt в CP той
же accounting transaction. После restart без receipt cert не mint до нового normal cycle;
Сам ordinary CP metadata путь не добавляет journal таблиц/grants; R7 source adjudication
использует существующий H и дополнительный typed exposure argument existing helper2-01. SQL CP проверяет shape/CAS/inequalities, не делает
cross-DB claim: authenticity snapshot/clock/deadline evidence — trust boundary normal worker
producer с role ledger_writer на worker host, недоступной CLI/public ingress.

Почему это lower bound **не timestamp C**: обычный completed horizon h≥X_k означает, что
всё ниже h обработано; ещё неучтённые xid выданы после T_k. При existing BEGIN2/txn8 и chrony SLO ADR-0001 §5 (прежний консервативный запас 1с)
accepted_at≥T_k−10s > T_k−31s≥ordinary_until. Следовательно, first missing hour не раньше
ordinary_until даже если row C уже cleaned. Source cert создаётся до первой аварии, попадает
в обычную CP backup/PITR; fixture first CP40h/journal30h должна получить его реальным normal
producer cycle и затем CP snapshot, не подставленным fixture hour. Каждая ordinary hour advance
создаёт не более одной row, existing ledger retention/resource envelope; latest referenced cert
не удаляется ledger_expire. Bootstrap/unknown horizon/deadline/clock proof не создаёт cert.
Existing late accounting сохраняется. R7 surviving H sticky source обязателен независимо от
restored CP history. CP late ниже действующего ordinary_until либо недоказанные assumptions
также invalidates lower-bound use: normal producer фиксирует LOGGED
ledger_ordinary_seal_violation(certificate_id, adjustment_id uuid UNIQUE, at timestamptz)
через тот же SD helper, который проверяет фактическую late row/ref/час после её INSERT в той
же accounting transaction. Evidence branch late_violation принимает только adjustment_id,
не bool; no direct DML. Helper после violation не выпускает новый certificate этой activation;
unknown/unproved late state CLOSED, anomaly не превращается в новый safe bound.

ledger_archive_load может поднять sealed_until, **никогда** не создаёт/повышает ordinary
certificate, pointer/provenance сохраняет; archive-only seal недостаточен. Before archive9
readonly CP consumer получает actual certificate/violations/cursor и держит operation-bound
source receipt. Typed ledger_set_epoch сохраняет certificate origin+ordinary_until и ставит
protected ordinary_rebase_operation_id на свой immutable expected→target receipt; не выдаёт
archive seal за ordinary. SQL guard прослеживает exact same-dataset rebase operation chain
от immutable certificate origin к current cursor (source/target activation+epoch/position,
nonmissing unique edges, source coverage/CLI ancestry receipts), source cert cursor≤accounted
source; unknown/sibling/missing/violation CLOSED. CLI аутентифицирует journal ancestry, SQL не
читает files. ledger_restore_gap под cp_owner читает **реально stored** certificate+chain,
requires requested hour≥ordinary_until, ≤now и within held source interval; старое «hour(C)»
без accepted_at удалено. Unproved bootstrap/late/archive-only/unknown certificate→CLOSED;
separate proven-empty/retained cases не подменяются COUNT0/угаданным временем. Correction
max/subtraction financial formula не меняется, lower bound может быть консервативнее.


**Readonly hourly evidence / R5 (window-fold сохраняется).** Consumer3-03 использует
`HourlyEvidenceRequest{operation_id uuid, dataset_id uuid, activation_id uuid, epoch integer,
from_hour timestamptz, to_hour timestamptz, organization_scope All|One(uuid),
target_txid xid8?, target_seq bigint?}`: UTC aligned
[from,to), ≤62сут, paired bottom только с trusted origin. Result — tagged
`Covered{request, source_cut(dataset/activation/epoch/paired tuple), source_snapshot_id,
rows(organization_id,project_id,env_kind,source_class,hour_utc,billable,diagnostic),
coverage_receipt(body hash/count/bytes/scope/source_kind)}` либо
`Unavailable{request, reason}`. Closed reasons: folded_only, missing_body, outside_coverage,
unknown_origin, unknown_source_hour, pending_overlap, cut_mismatch, insufficient_evidence.
organization_scope — отдельное metadata поле, не nullable data organization_id header.
SQL optional organization_id NULL maps exactly All, UUID maps One(UUID), без нового input type.
Request/header/Unavailable/CP result/actor envelope/body digest/retry equality обязаны включать
тот же All|One; One rows только указанной org, All rows по всему aggregation domain. Wrong
row org/CP scope/change scope on retry rejects. Global restore verify требует **All**, One(B)
empty не доказывает All при nonemptyA; daily One scopes допустимы при exact CP match.
Не []=0: Covered может иметь ноль rows только с полным доказанным scope/header; Unavailable
вообще не содержит fabricated counts. Exact origin/cut/scope/dimensions и source accepted counts≥0 / CP net signed
валидируются до сравнения, target ledger должен уже покрыть source_cut. Unknown/partialNULL/
foreign/sibling/cut disagreement→Unavailable, никаких guessed timestamps/distribution.

**SQL provider3-03 на ready function2-01.** `journal.quota_usage_hourly` сохраняет свои входные
аргументы/SD journal_owner/EXECUTE ledger_journal+failover. Его readonly output projection
расширяется header/row/unavailable tags по модели. Один statement snapshot читает meta,
sampler_cursor,budget_snapshot и quota_usage. Covered SQL path только proven initial e1 active
bootstrap без prior seed (seed_op_id/seed_phase и все seed metadata NULL), exact same dataset/
activation sampler cursor, UTC scope в гарантированно retained quota interval (from_hour≥now−62d).
Это unfurled true-hourly source, не COUNT0 authority. Header несёт snapshot identity+exact
sampler cursor/scope; затем grouped rows. Если seed когда-либо был/metadata неизвестна,
SQL provider возвращает **unavailable(folded_only/insufficient_evidence)** без rows: простой
GROUP BY live folded quota_usage больше не объявляет почасовую правду. Helper SQL не читает
files. 2-01 initial DDL/ready body/ACL tests,3-03 consumer wrapper+SQL provider use/typed tests;
никакой обратной зависимости3-03→4-07. До готового restore adapter unavailable честен.

**Actual restore evidence adapter4-07, reuse4-08.** Existing budget_sampler producer и
trusted local sink ниже выдают Covered только из verified original true-hourly source body,
exact dimensions/interval+source cut/h₀ projection и operation/resume receipts. Для часов,
затронутых прежним seed, live folded rows исключены. Нужные increments после source cut
до requested cut должны быть **полностью** retained/enumerated under budget_sampler SELECT
или сохранены как exact per-hour typed body с происхождением/cursor bounds. Каждая row
относится ровно к одному полуоткрытому position interval, origin ancestry verified before
comparison; interval overlap/gap/retention hole/missing body→Unavailable. Window total/CP-derived
seed base не восстанавливает распределение по часам и не считается независимым source.
Caps/immutable body+manifest/hash/copy-before-ELIGIBLE/readback-before-promote такие же, как
у seed source, source coverage никогда не расширяется TTL/guessing; после утраты bodies
coverage становится unavailable. Producer/consumer не читают OS rootfiles; actor читает свои
files и передаёт scoped typed stream, без нового daemon/SQL file-read/широких grants.

**WindowConsistency R6:** VerifiedSeed{operation_id,target dataset/activation/epoch,
seed/input/marker receipts,CP snapshot hash,cut,organization_scope} либо
NotApplicable{restore_operation_id, independently verified same active dataset/activation/epoch,
source+current identity readbacks, no_new_seed_operation receipt,organization_scope}.
NotApplicable только live unchanged journal в этом restore; seed_op_id может отсутствовать
изначально e1, fake empty marker/reseed запрещены. Existing prior seed при unchanged activation
не становится новой operation. Eligible/new generation требует VerifiedSeed; partial pending
seed/unknown/changed activation никогда не NA. Exact resume сохраняет outcome/identity/scope,
повтор readback проверяет тот же current activation и отсутствие новой seed operation; mismatch
CLOSED. Hourly Covered по-прежнему обязательно и может блокировать16 при NA. Positive live e1
PITR/no seed/all hours match→16; changed epoch missing marker и NA+hourly unavailable negatives.

**Verify15/daily.** Restore15 требует Covered для всех requested восстановленных часов и
сравнивает actual per-hour source с CP hour counts (ledger/open/late/correction, прежние
exclusions). Independently acquired original hourly body/increments — источник одной стороны,
CP state — другой; CP-derived seed/window counts не сравниваются сами с собой как hourly proof.
До открытия11 фиксируются source/h₀ receipts, **seed** CP snapshot после9, typed seed image
и post-COMMIT SQL marker readback под budget_sampler. Это не преждевременный hourly CP PASS: retained
journal tail ещё может ждать ledger replay. На15 consumer3-03 под existing ledger_writer в
одной READ ONLY CP transaction читает exact ledger_cursor+per-hour ledger/open/late/correction
counts; на этом cursor задача уже учла rows. Typed CP verification result binds operation/
origin/cut/snapshot/scope. Actor4-07 запрашивает Covered journal source ровно для этого cut:
original hourly body плюс exact retained incremental intervals до него, без gap/overlap.
Если cut старее source body и нет exact subrange proof, либо ledger ещё не догнал нужный
restore cut, unavailable/INCOMPLETE; MAX не позволяет вычесть/добавить неизвестные rows.
После11 новые rows входят только в новый явно покрытый cut, старый source receipt не
переписывается. Existing actor invocation может запустить fixed readonly consumer3-03 под
существующим worker service UID/ledger_writer pool **на worker host**, credentials не выдаются
operator host; kernel PID/UID peer pinned по kind
seed_gap_actuals и seed_verification; seed_source имеет fixed CP-header(worker UID) и
quota-rows(ingestion UID) sections с отдельными pinned peers; остальные producer kinds ingestion UID. Новых DB/OS прав,
daemon/SQL file-read нет; adapter actual4-07, интерфейс3-03 работает без него/без dependency.
Отдельно требует typed WindowConsistency с organization_scope и operation-bound status receipt: legal live unchanged получает NotApplicable;
для новой generation проверяет VerifiedSeed **window seed consistency**, не hourly PASS: final seed image window totals =
final quota_seed CP snapshot counts + exact included post-CP suffix по existing seed algorithm,
atomic marker/op/input hash/seed cut подтверждают, что применена именно эта image. Если
сравнивать live table после11, сначала нужен полный exact increment body от seed cut до
нового cut и соответствующий CP receipt; без них нельзя объявить текущий hourly/window PASS.
Один seed_verification artifact содержит fixed CP и journal-source sections одного op/cut,
полученные actor от двух pinned role streams; это один bounded create-once body, не два
конкурирующих overwrite одного kind. Exact retry использует уже durable body/receipt без
нового source/CP fetch; при отсутствующем body повторный capture обязан сохранить expected
cut, иначе Unavailable/INCOMPLETE. Readback marker выполняет budget_sampler SQL SELECT/typed IPC, failover нового SELECT не получает.
Covered mismatch — прежний quota mismatch; Unavailable — operational verification coverage
alert/insufficient_evidence, не финансовое расхождение/не нулевой счёт. Restore остаётся
INCOMPLETE, step16/unpause/full-RTO success запрещены при missing coverage. Daily consumer
3-03 пишет coverage status и operational alert, сохраняет существующий anomaly cooldown
(до7сут настоящей hourly history detector молчит); пороги/цены/credits не меняются.
Positive true-hourly CP40h/journal30h restore обязан пройти15→16. Negative equal window total
2k+2k vs4k+0 даёт hourly mismatch при Covered; folded-only даёт Unavailable, никогда PASS.
≥2seeds/missing-body/retained increment gap/A-Bswap/resumed exactcut vectors receiving2-08
MODEL,2-03producer,3-03consumer,4-07adapter/4-08reuse/5-03drills; всё NOT_TESTED в0-37.


**R4 final seed after ledger restore, без нового billing алгоритма.** На eligible restore
step8 может publish allocator, но **не seed/admit**. OLD per-hour quota_usage держится без
изменения до конца9: sampler/retention paused, source используется existing ledger_restore_gap
с тем же `h0` subtraction/covered-hour rules ниже. CP40h PITR / journal30h retention positive:
OLD hourly source покрывает missing10h; сначала correction этих10h и h0 subtraction retained
journal rows, затем final quota_seed. Нельзя заменить hourly rows window-start aggregates до9.
Gap/overlap/retained rows сверяются существующими формулами, не новым способом тарификации;
неполная/coherent coverage не доказана→CLOSED.

Actual runner — **budget_sampler** seed-only producer2-03, leader advisory lock, existing
SELECT/INSERT/UPDATE/DELETE quota_usage и S/I/U sampler_cursor/budget_snapshot. CP read
quota_seed() — existing cp_ingest EXEC; failover4-07 только orchestrates/readbacks/имеющийся
quota_usage_hourly READ, без новых raw quota/budget DML grants. Перед9 producer получает
restore operation ID/target dataset+activation+epoch и делает только **hold_old_source**:
читает исходные hourly rows и выдаёт bounded typed stream **existing trusted local actor
sink**; сам producer не пишет/не читает root/PGDATA-owner proof directory. Actor создаёт
immutable operation-derived file+manifest/scope/hour bounds/count/bytes/SHA256+origin,
fsync/rename/dirfsync; raw quota rows не меняются. Контракт границы ниже. Existing proof safety caps256MiB/file/1GiB store/8MiB buffer/free-space limits,
partial capture/cap/no-space→CLOSED. Manifest различает true_hourly и folded_seed rows,
привязывая prior verified seed operation/input body и точные window-start seed row keys.
Folded row, включая последующие инкременты того же ключа, **не** evidence отдельного часа.
Для каждого missing hour/overlap ledger_restore_gap нужно точное true-hourly coverage из
held bodies с verified origin/hour bounds либо retained journal по прежним правилам;
folded total по часам не распределяется. Prior seed body с window totals недостаточен.
Unknown/legacy source provenance также не считается true_hourly. ≥2 seed/promote +
CP40h/journal30h с folded aggregate без точного hourly source→CLOSED до correction/full
restore success; первый raw-hourly source путь остаётся positive. Existing bodies могут
доказать coverage, но нового reconstruction algorithm/service/resource budget нет.
DB state хранится **в existing budget_snapshot**: seed_op_id
uuid, seed_phase text (held_old_source/final_staged/verified), seed_target_dataset_id uuid, seed_target_activation_id uuid,
seed_target_epoch integer, seed_old_source_sha256 bytea32, seed_input_sha256 bytea32,
seed_cut_dataset_id uuid, seed_cut_activation_id uuid, seed_cut_epoch integer,
seed_cut_txid xid8 NULL, seed_cut_seq bigint NULL (paired bootstrap bottom only),
ledger_final_receipt_id uuid. All seed fields NULL together before first operation; held phase
requires op/target/old-source hash, final_staged/verified additionally input hash+exact cut+final
receipt, target epoch1…8388607 and digests length32; cut origin verified, not COUNT0 bootstrap.
Пишет только existing budget_sampler; 2-01 initial journal DDL/ready seed fields+constraints/isolated fixtures; 2-03 producer logic/testing на существующих grants, без новой journal migration path и новых ролей/прав, кроме журнальной миграции знаковых строк засева, решение владельца 2026-11-30 (2-03).
Before verified phase новый seeded_epoch не разрешает admission; metadata phase updates
не означают готовый seed и не превращают stale budget в допустимый.

**One-shot trusted sink, OS boundary (producer2-03 / actual adapter4-07, reuse4-08).**
Existing trusted CLI/local actor invocation через свой root-owned fixed service launcher
запускает allowlisted producer executable в seed-only mode под **существующим UID ingestion
service**, отдельно от PGDATA-owning actor UID. Root-owned service mapping задаёт allowlisted
executable/UID per artifact kind/slot namespace; caller их не выбирает, producer не получает setuid capability.
В режиме прямого запуска (fixture 4-07) actor получает expected producer/readonly-consumer PID от trusted launcher и принимает только этот PID/UID
через local Unix socket, kernel peer
credentials (SO_PEERCRED), exact operation challenge+expected dataset/activation и закрывает
socket по окончании bounded invocation. Другой PID того же UID/посторонний peer отвергается;
дополнительный daemon/common UID/producer filesystem permission не вводятся. В fixture
4-07 проверяются реальные distinct process credentials/permissions, не CLI boolean.
На узлах staging/production (4-08 S19a, решение 2026-12-17) launcher — socket unit слота
(Accept=yes, `/run/metrilark/actors/seed-sink-<a|b>.sock`, 0660 группе worker): producer живёт в
контейнере worker, его PID не PID хоста, поэтому привязка по PID снята. Actor принимает
the expected UID from the trusted launcher (`producer_uid` конфига слота), the socket mounted only into
the worker (infra-policy `actor-sockets`), и exact `Hello` (operation/dataset/activation), с которым
сверяется каждая привязка сессии.
Input envelope version1: artifact_kind только seed_source/seed_input/seed_overlap/seed_gap_actuals/seed_verification,
operation_id uuid, dataset_id/activation_id uuid, epoch integer1…8388607, exact paired cursor
+known origin/bottom tag, scope UTC hour bounds+organization_scope All|One(uuid), row_count/byte_count, content SHA256.
Actor binds envelope к заранее открытому operation/slot/expected kind+scope, validates closed
shape/types/keys/content count/order/digest и caps256MiB/file/1GiB store/8MiB streaming buffer;
partial/corrupt/space-limit→CLOSED. Только actor выбирает fixed seed-artifacts/<dataset>/<op>/<kind>
namespace: никаких path/filename/command arguments, symlink traversal или authority-proof keys.
Seed metadata namespace отделён от allocator/eligible/cut authority records. Create-once:
exact retry kind/op/content/scope returns same durable receipt без overwrite; любое отличие,
other-op/authority replacement/delete запрещены. Actor alone writes temporary sibling→fsync→
atomic no-replace publication→dirfsync, reads back bytes/hash/count и выдаёт typed receipt.
CLI/actor reads own files; producer получает receipt/typed replay stream по тому же scoped
channel, не права directory traversal. До ELIGIBLE copy/перед promote actor сохраняет и
валидирует необходимые referenced source/input/overlap bodies/ancestry по прежним caps,
hash-only/missing body CLOSED. Runtime function SQL не читает filesystem. Producer использует
только existing DB role pools/column SELECT; readback marker — SQL под budget_sampler.
Tests2-03 typed producer/actual DB roles;4-07 actual sink peer/path/kind/other-op/no-write
permission negatives и exact retry;4-08 reuse. Всё NOT_TESTED до named consumers.

**No legacy overload (R7).** У `ledger_restore_gap` только сигнатура с семью аргументами,
`proof jsonb` обязателен. Прежняя сигнатура с шестью аргументами и совместимая обёртка не
создаются; EXECUTE у PUBLIC, `cp_restore` и других runtime-ролей для них закрыт. Проверки
обязательного proof и отказа шестью аргументами на изолированных fixtures тела — 3-03,
без продуктовых fixture-грантов; actual LOGIN/EXECUTE и restore-dispatch проверяет 4-07.
Остальные функции и гранты 3-03 не меняются.

**Restore gap proof/retry API R6.** Existing six dimension/hour/units arguments функции
ledger_restore_gap дополняются одним `proof jsonb` (closed v1 ≤4096bytes): operation_id uuid,
ordinary_certificate_id uuid, held CP cursor dataset/activation/epoch/paired txid/seq,
actuals_receipt_id uuid+actuals_sha256 bytea32 hex, source_receipt_id uuid+source_sha256, exposure_source_id uuid+exposure_sha256,
current H origin/covered_cut/qualified_floor_p/continuity and full recovery suffix cut/count/min,
organization_scope All|One(uuid), from_hour/to_hour UTC, expected_cp_units bigint signed full INT64,
source_units bigint≥0, retained_overlap_units bigint≥0. CLI supplies trusted body-derived
actuals/source counts; SQL не читает files/не доказывает их подлинность из hash. SD cp_owner,
session_user cp_restore/fixed path. DDL функции и LOGGED `ledger_restore_gap_operation`
создаёт 2-03: fail-closed заглушка выбрасывает ошибку без side effects, EXECUTE у приложений
закрыт, `cp_restore` NOLOGIN. 2-06 проверяет наличие таблицы и исходные запреты по свидетельству
2-03. Готовое тело и проверки тела — 3-03, actual LOGIN/EXECUTE `cp_restore` и positive/negative
restore-dispatch — 4-07. Готовая функция блокирует ledger_cursor и fixed operation key, проверяет ordinary cert/chain/no violation и
hour≥ordinary_until, held source→current rebase correspondence, exact scope/row membership.
CP owner читает реальный per-hour usage_ledger/open/late/correction с tombstone mapping,
без credits, и требует actual=expected_cp_units **до** новой correction; missing mapping
rejects. units должен совпасть с existing max/h₀ subtraction result:
max(0,source_units−expected_cp_units−retained_overlap_units), overlap0 вне h₀. Все SUM/net/
subtraction/max вычисляются checked wide integer (SQL numeric с integer scale/checked i128),
затем net wire и positive resulting units проверяются на INT64/BIGINT, overflow rejects до
записи. CP net не clamp к0; source/retained accepted counts остаются nonnegative. Source3,
CPnet−1,overlap0 ⇒ correction4, exact retry returns same adjustment; overflow never wrap.
No new money/credit formula.
LOGGED ledger_restore_gap_operation(operation_id,organization_id,project_id,env_kind,
source_class,hour_utc) PK, input_sha256 bytea32, ordinary_certificate_id uuid,
actuals/source receipt IDs+digests, units bigint, adjustment_id uuid — immutable ownercp_owner,
no raw runtime DML. DDL таблицы и initial deny — 2-03; 3-03 использует её для готового тела без
повторного создания. Если нужны изменения схемы, их вводит отдельная миграция 3-03 с явной
записью в карточке и [таблице владельцев](../architecture/data-model.md#владельцы-миграций-по-тикетам);
до 4-07 исходные запреты сохраняются. Existing exact op/key+all inputs retry returns adjustment_id
**до current-count check**, no second INSERT/audit; same op different proof/units/scope rejects.
Another op colliding with existing restore_gap adjustment key does not double-correct: reject/
explicit audited conflict. adjustment.ref сохраняет quota_usage source плюс op/key/receipt
hashes; CLI existing SELECT usage_adjustment проверяет outcome. Before archive обычный source
certificate held отдельно, архивный sealed_until lower bound не заменяет. 2-03/3-03 model/
function contracts and receiving4-07/08 test actual SQL-role guards, all NOT_TESTED here.

**Signed CP actuals / R7:** CP reader/header/row/proof/body/hash/resume допускают signed
per-dimension net ledger+open+late+correction **без credits**, включая отрицательные manual
corrections. net в signed INT64, aggregate/intermediate checked-wide до range validation;
отрицательный net не hash tampering/Unavailable. Source hourly/increment/retained overlap
accepted counts≥0. Typed seed_input CP window section также signed как existing quota_seed;
его source/increment sections не получают отрицательных accepted counts. Existing window
seed result arithmetic сохраняется, отрицательный CP input не зажимается к0. CP reader/mapping,
SQL expected-count guard и independent source comparison не теряют знак/не используют UInt.

**Pre9 CP actuals / R6.** До любых correction9 тот же fixed readonly consumer3-03 на worker
host/ledger_writer pool (credentials остаются там) читает одним CP RR READ ONLY snapshot:
held ledger_cursor+actual ordinary certificate/violations **до archive**, затем после optional
archive отдельный stable actuals snapshot при paused ledger/other correction writers:
usage_ledger+usage_open+late+correction (без credit), environment tombstone→project mapping,
exact UTC interval/organization_scope/dimensions/counts. Archive result receipt связан с
prearchive ordinary certificate; altered cursor/unknown chain rejects. До archive ordinary CP
header (cert/source cursor/snapshot/scope) включается в immutable **seed_source** body вместе
с PG hourly source; actor собирает fixed role-tagged streams CP-header(worker UID) и quota
rows(ingestion UID), checks both pinned peers, publishes/fsync body **до archive**. Resume
использует этот held body+SQL cert readback, не выдаёт postarchive fetch за prearchive snapshot.
Artifact **seed_gap_actuals**
имеет отдельный fixed kind от verify15 seed_verification, operation/source CP origin/cursor/
snapshot id/ordinary certificate id+hash/archive receipt/scope/hour bounds/per-dimension actuals.
Existing actor peer-pins readonly worker PID/UID, streams/stores bounded create-once body;
cp_restore использует проверенный typed result, не получает SELECT usage_open/environment.
Missing permission/partial/unavailable не нули. Source CP cursor/ordinary bound exact-match
held source receipt и source/or target of completed rebase, unknown disagreement CLOSED.
На время correction batch ledger/ordinary seal/archive/другие correction writers stopped;
этот зафиксированный pre9 snapshot не перечитывается под тем же artifact ID. Retry читает
immutable body, проверяет уже созданные adjustment outcomes без двойной correction; изменение
input/scope/cursor/ordinary/actuals digest под тем же op rejects. Positive unsealed hour already
counted1 обязан вычесть1; A/Bswap по actual dimensions меняет correction, не общий total.

**h₀ retained overlap до шага9.** failover column SELECT(txid,seq,accepted_at) и frozen
positional S не содержат dimensions, поэтому subtraction ими не выводится. Fixed producer
под actual budget_sampler использует свой существующий column SELECT: organization_id,
project_id,env_kind,source_class,bill_class,accepted_at,txid,seq. При stopped sampler/ingestion/
cleanup/ledger writers один RR READ ONLY journal snapshot читает exact sampler_cursor,
old quota_usage rows и retained event projection для запрошенного verified UTC lower hour
через h₀ inclusive, half-open UTC bounds, ≤62сут. Projection использует exact bound source
cursor+provenance/frozen postimage cut и counts по organization/project/env_kind/source_class/
bill_class/hour; не одно SUM без dimensions. Source coverage receipt должен доказать, какие
included rows уже входят в old quota_usage: exact enumeration нужного retained набора R
(после verified CP cursor, в correction hour range, до frozen cut), каждый r в R обязан
иметь proven position≤sampler_cursor и true-hourly source coverage его dimension/hour.
Для каждого key/hour projected retained_count≤held true_hourly_count; negative difference
rejects. Любая row R за sampler_cursor означает неподдерживаемый pending overlap: **CLOSED
до correction**, а не subtraction непокрытого счёта. MAX positions не заменяет enumeration/
coverage. Normal incremental seed reader позднее обрабатывает свой post-CP suffix по прежним
правилам; он не задним числом доказывает hourly source шага9. Никакой новой финансовой
формулы/catch-up mutation удержанного old source нет.
UTC lower hour before first restore берётся из validated durable ordinary certificate выше,
прочитанного из restored CP **до archive**; это conservative bound, не timestamp C. Retained
exact source row/previous immutable coverage может дать отдельный доказанный source, но
не требуется выдуманный preexisting operation body. Archive-only/unknown/violation→CLOSED;
cleaned row/seq/arbitrary watermark времени не доказывают. Positive first fixture получает
normal-producer certificate из CP backup/PITR. Typed seed_overlap stream/receipt binds op/snapshot/source cursor/
source-hour evidence+requested bounds+cut+dimensions/counts, actor stores it create-once.
cp_restore использует verified projection и CP per-hour counts по existing ledger_restore_gap
h₀ subtraction, financial formula/права failover не меняются. Actual role test A=1/B=1, CP0,
одна retained billable row: swap A↔B при identical txid/seq/time меняет opposite correction;
unknown/partial/mismatched projection rejects до correction. Producer2-03, actual restore
adapter4-07,4-08 reuse, MODEL2-08 и physical5-03 receiving; no runtime PASS в0-37.

После9(/10) CLI подтверждает ledger-final receipt/readbacks, ledger/sampler/ingestion writers
всё ещё quiescent. Producer вызывает quota_seed() **одним CP snapshot final ledger counts+
точного cursor**, проверяет его provenance против final receipt и снимает fixed journal cut
(новых ingress rows ещё нет). Результат existing seed algorithm — window-start rows final
ledger counts + exact journal suffix **строго после этого cursor** до cut, с прежними h0/
restore_gap overlap правилами. Полная typed seed image/manifest/count/hash передаётся тем же
bounded stream local sink; actor fsync immutable operation file и возвращает typed receipt,
producer фиксирует seed_input_sha256/cut/receipt как final_staged;
никаких нового запроса quota_seed на retry или смены cut в том же operation. Staged sampler cut
равен exact verified final CP cursor, если suffix пуст; иначе — последней реально включённой
row строго после CP cursor. Не MAX retained ниже cursor и не bottom при known cursor.
CP bottom: pairedNULL lower predicate omitted, scan all eligible journal; empty suffix keeps
verified bottom. Full typed dataset/activation/epoch/paired tuple+receipt binds staged input
and resume, null-safe equality; unknown origin/partialNULL rejects, timestamp не выдумывается.

Применение: **одна journal transaction** от budget_sampler под leaderlock заменяет target
quota seed rows существующим алгоритмом, ставит sampler_cursor на staged cut и атомарно
пишет budget_snapshot seeded_epoch/seed_target provenance/seed_op_id/input hash/phase=verified.
До transaction staged input и old-source image полны/readback verified; crash до COMMIT
оставляет прежние hourly rows и старый marker, rollback не публикует частичный seed. Crash
после COMMIT обнаруживает verified exact op/target/input/cut marker и возвращает
`already_verified` **без повторного DML/seed fetch**, даже если дальнейший sampler уже
учёл новые rows. Новый operation для уже seeded той же target activation/epoch отвергается,
metadata mismatch/stale final ledger receipt→CLOSED; silent reseed нет. Изменять staged source
при retry запрещено. Current sampler updates сохраняют seed operation fields.

Перед11 producer выполняет SQL SELECT budget_snapshot **под budget_sampler**, возвращает
CLI operation-bound typed marker/target/cut/input hashes/readback result; failover сам не
получает SELECT budget_snapshot или raw quota DML. 4-07 сверяет result с trusted sink receipts
и CP-final receipt, лишь затем opens admission;
CP и journal не одна distributed transaction. Original source image и input body сохраняются
как минимум до verified/readback+resumed operation outcome (first-release autoGC не добавляем),
повтор9 использует тот же original source/уже записанные correction readbacks, не seeded
window aggregate как новый hourly evidence. Old source не исчезает на границе marker crash.
Existing live unchanged journal PITR не требует epoch seed; числовые цели прежние.
Owner tests2-03/4-07/4-08/5-03 и MODEL2-08: CP40h/journal30h+covered10h, exact h0/boundary,
crash before/after atomic marker, resumed already_verified, stale cut/partial body rejection,
retained journal overlap не считается дважды. Всё NOT_TESTED в0-37.


R3 journal cleanup всегда≤min(currentcursor,agedledgerhistory,sampler,monotoneH), включая
purge/break-glass. Restorefloor110 при H90 не разрешает cleanup110, даже после historyage/
unpause при stalledworker;2fork capture обязан сохранить110. Hbottom запрещает event cleanup.
Общая ⊥ семантика ADR0001§8: verified paired NULL less than any realtuple; lowerbottom SQL
опускает lower/time, knownreal/missingtimestamp опускает только time; upperbottom J no rows,
empty C=J и CAS NULL-safe IS NOT DISTINCT FROM по tuple+origin. Hbottom capture scansall,
min/rebase bottom branches explicit.2-03 sampler/3-02 worker/3-03 ledger first101 tests.
Eligible restore step7 только source hold/read/pause; step8 actual promote→postH/S/catalog→
reserve→CP typed CAS/readback→mirrors/history/readback→publish, then ledger9(/10)→final seed+readback before admissionstep11.
Live unchanged journal may do same-activation CP rebase at step7. CP ledger_writer only
SELECT+column U(txid,seq,sealed_until), no dataset/activation/epoch DML;3-03 real LOGIN
negative each provenance column+positive usage/cursor transaction tests.


CP API: `ledger_set_epoch(operation_id uuid, expected_dataset uuid, expected_activation uuid, expected_epoch integer, expected_txid bigint, expected_seq bigint, target_dataset uuid, target_activation uuid, target_epoch integer, target_txid bigint, target_seq bigint, receipt_id uuid, receipt_sha256 bytea) RETURNS void`. Exact expected source включает
UUID provenance+epoch/tuple, target UUID+epoch/tuple; bottom NULL/NULL, остальные bigint≥1,
SHA256 bytea32, все UUID/epochs NOT NULL. Legal initial known cursor имеет NULL/NULL bottom от trusted2-03 init с live journal provenance, не unknown origin; Target dataset тот же; CLI проверяет authorized
pending/active descendant (или live PITR same activation), SQL не читает journal DB.
SD cp_owner/session_user cp_failover/fixed safe path/PUBLIC closed; ready body+LOGGED
ledger_rebase_operation3-03, grant EXECUTE+SELECT operation readback4-07; никаких direct
CPfailover cursor UPDATE. Singleton row lock→existing operation exact allargs retry before source CAS/no writes, конфликт error; new op source CAS;
atomic target dataset/activation/epoch/position + audit, sealed_until/usage без изменения.
После COMMIT CP readback, отдельное journal mirror/readback и publish; two-DB atomicity нет.


- **Promote** ([ADR-0001 §4а](../adr/0001-durable-ingestion-log.md#4а-диапазоны-seq-и-полномочие-на-следующую-генерацию)) — только от доказанного eligible survivor, с одноразовым assignment и enforced `R(e)`, не `setval(B+10⁹)`. CLI завершает reserve→CP ledger/mirrors/readback→publish, затем ledger restore9(/10) и final seed перед ingestion11. Это отдельные транзакции двух БД; повтор operation идемпотентен, pending не даёт admission. `ledger_set_epoch` не выбирает allocator generation: получает доказанную pending/active generation от доверенного CLI.
- **Origin до нормализации:** CP ledger_cursor и journal mirrors/history несут `dataset_id uuid`, `activation_id uuid` NOT NULL в той же transaction, что exact epoch/txid/seq; initial DDL CP2-03/journal2-01, logic3-03. Verified trusted bootstrap/activation ancestor обязателен до clamp; unbound/foreign/sibling identical numeric tuples — CLOSED. Source origin/position сохраняется в operation receipt, normalized descendant provenance пишется с cursor; event_id ledger не вводится.
- **Нормализация позиции:** до нового ingestion зафиксирован immutable fork surviving prefix `(txid,seq)` либо explicit bottom. Certified prefix требует replayed monotone H=C + complete POST-promotion suffix S coverage (parent-inventory positive fallback отключён) и unresolved-xid checks ADR-0001 §4а; MAX/first-new/absence не membership. Old100-inprogress/survivor110 не certifies prefix110; при monotone H90 + complete S допустим отдельный membership floor, без них INCOMPLETE/CLOSED, usage/raw сохранены. Без нужных frozen inventories/WAL/snapshots положительного пути и full-RTO success для ambiguous case нет. Собственный `ledger_cursor` проходит каждую доказанную parent→child activation и piecewise rebase по C/S на каждом fork; затем меняется epoch. Unknown/sibling lineage — CLOSED. Потерянный хвост xid150 не должен отрезать новые xid120. Отсутствие строки само не различает retention/lost tail: valid known позиция без `accepted_at` даёт первый цикл без time pruning; непокрытый retention — существующая gap/restore процедура, не выдуманный timestamp.
- До admission нужны immutable authenticated fork/provenance freeze и собственная ledger normalization; CH restore/его pure normalization не требуются до ingestion. Worker позже отдельно берёт 10-минутный overlap CH checkpoint, независимо нормализует его и ledger checkpoint, и только после этого выбирает `min` под leader lock. **Ledger не откатывается до CH**: сохраняет собственную нормализованную transactional позицию и учтённый usage; `ledger_position` зеркалит её, история очищается. Остаточный риск повторного учёта потерянного degraded tail остаётся (ADR-0001 §11); event_id в ledger не требуется.
- **Потеря journal-pg:** существующий namespace без доказанного allocator witness остаётся CLOSED. Обнуление PGDATA, произвольное большое e, max CP/CH, UUID или timeline не разрешают новую эпоху. Bootstrap e1 — только proven new empty dataset, не восстановление утраченного namespace. Учтённое прежними эпохами не пересчитывается; существующий `ledger_gap(reason = journal_lost)` описывает потерянные часы, но не разрешает resume. Будущая политика resume после потери всех witnesses потребовала бы отдельной независимой nonrollback authority; 0-37 её не вводит.
- **PITR control plane при живом журнале** ([ADR-0008](../adr/0008-retention-backup-restore.md) п. 13, 14). Живой journal allocator и его authority не откатываются вместе с CP; эпоха не меняется, засева нет. Восстановленная позиция независимо нормализуется по доказанной ancestry; unknown/sibling lineage — CLOSED. После restore `ledger_position := ` восстановленный `ledger_cursor`, `journal_maint` на паузе до конца restore. Дальше цепочка от точного к грубому:
  1. восстановленный `ledger_cursor` не старше самой старой строки журнала — задача ledger просто перечитывает журнал от курсора: прежние часы, без потерь;
  2. курсор старше журнала — разрыв до первой строки журнала закрывается по `quota_usage` (`restore_gap`): для каждого часа h от validated ordinary lower UTC hour до часа h₀ первой строки журнала по каждому `(организация, проект, env_kind, source_class)` `correction(h) = max(0, quota_usage_billable(h) − signed ledger_billable(h) − retained_overlap(h))`; overlap0 вне h₀, для h₀ это billable-строки журнала, которые ledger учтёт сам. Checked-wide arithmetic и BIGINT fit по R7, знак CP net сохраняется. Строки пишет функция `ledger_restore_gap(organization_id, project_id, env_kind, source_class, hour_utc, units, proof jsonb)` — `usage_adjustment kind = correction, reason = restore_gap, ref = quota_usage, bill_class = billable` с измерениями по правилу выше; `environment_id` и `tariff_rules_version` функция выводит сама (находка gate N3-05);
  3. `quota_usage` тоже не покрывает разрыв (старше 62 суток) или утрачен вместе с журналом — архив `ledger/` (ниже), если он новее восстановленного ledger; остаток — `ledger_gap`. Архив загружается первым подшагом шага 9 restore функцией `ledger_archive_load` роли `cp_restore` (ADR-0008 п. 13, консилиум 0-31).
  Всё восстановленное пишется через CLI с аудитом; запечатанные часы не меняются.

Piecewise rebase на каждом fork: verified p≤C сохраняется (включая p<C обоих consumers),
при p>C и complete S `max(C,greatest S tuple≤p)`. Ledger сохраняет собственный floor/usage,
CH свой floor; лишь потом worker min. Это не новый closed prefix/не MAX вместо membership.
C90/S110: ledger150lost→110, CH105→90, child120 обрабатывается; old clampC повторно учёл
бы survivor110 в ledger, forced advance p<C доC пропустил бы replay. Missing accepted_at
при p≤C — no time pruning первого цикла, uncovered retention explicit gap. Raw≤C может
быть cleaned, не lost. Replayed **processed** CAS C (txid<h, closed_h сохранён) и §9 WAL
cleanup bound дают prefix; manually restore_floor не certificate без исходного processed
origin/ancestry receipts. Frozen suffix bodies+manifests/digests/size/count хранятся CLI вне
PGDATA, копируются/валидируются fresh candidate до ELIGIBLE и readback до promote,
retention их не удаляет; hash-only/missing body→CLOSED. Parent-inventory positive fallback отключён.

**Архив `ledger/`.** Задача ledger раз в сутки выгружает запечатанные часы и корректировки за прошедшие сутки (только UUID и счётчики) в бакет доказательств у второго провайдера с Compliance-lock ([ADR-0008](../adr/0008-retention-backup-restore.md) п. 7). RPO архива — 24 ч; используется только при потере аккаунта Hetzner, когда копии control plane старше суток. **ClickHouse источником ledger не бывает никогда.**

### Закрытые периоды

Запечатанные строки не меняются. Ошибки и кредиты — только строки `usage_adjustment` со ссылкой и причиной.

## Сверка

| Что | Когда | Порог алерта |
| --- | --- | --- |
| `usage_ledger` против Covered true-hourly evidence по запечатанным часам | Ежедневно, readonly provider3-03; folded-only/неполное coverage→Unavailable operational alert, не mismatch/PASS | При Covered расхождение > 0,1% или > 1 000 событий; anomaly cooldown прежний |
| billable в `usage_ledger` против billable в ClickHouse плюс карантин | Ежедневно | То же |
| Состояние подписки против тарифа у провайдера | Ежедневно и по webhook; служебная организация с планом `internal` исключена — подписки у неё нет | Любое расхождение |
| Heartbeat зеркала `quota_state` | Постоянно | Старше 5 мин |
| Отставание `ledger_cursor` от `journal_cursor` | Постоянно | > 15 мин — алерт, > 24 ч — пейджинг |

Из обеих сверок ledger исключаются: организации и проекты, покрытые реестром удалений (ledger их учёл, worker отбросил — [ADR-0007](../adr/0007-deletion-lifecycle.md) п. 6); часы из `data_gaps` (ClickHouse их не восстановил) и `ledger_gap`. Строки `restore_gap` входят в сверку с `quota_usage` по построению и исключаются из сверки с ClickHouse. SQL true-hourly provider задача ledger читает через `journal.quota_usage_hourly(from_hour,to_hour,organization_id DEFAULT NULL)` только с Covered header, Unavailable не counts; actual restore evidence adapter4-07 использует typed source bodies по «Эпохи журнала». Функция остаётся SECURITY DEFINER и выдаёт только hourly projection, EXECUTE роли `ledger_journal` ( [ADR-0001](../adr/0001-durable-ingestion-log.md) §12).

Usage провайдеру в v1 не отправляется: overage нет, тариф фиксированный.

## Хранение

| Что | Срок | Источник |
| --- | --- | --- |
| `usage_ledger`, `usage_adjustment`, `ledger_gap`, `plan_window_credit` | 10 лет в живой базе (точку отсчёта и срок по юрисдикции уточняет O-4). Удаляет только функция `ledger_expire`: задача ledger вызывает её раз в месяц, функция сама отклоняет срок меньше 10 лет и пишет аудит; вместе со строками обнуляются ссылки на провайдера у организаций в `deleted` | [ADR-0008](../adr/0008-retention-backup-restore.md) п. 1; решение 0-22 |
| Архив `ledger/` | 400 дн с ежегодным продлением lock до срока ledger | ADR-0008 п. 7 |
| `quota_usage` | Текущее и предыдущее окно и всегда ≥ 62 сут; не копируется. Организации без текущего окна (trial закончился, подписка отменена, организация удалена) — 62 сут от `written_at` публикации, только после успешного чтения окон CP, при `seed_phase IS NULL OR verified` и активной meta (2-35). Их чистит отдельный тик отчётности sampler при получении лидерства и раз в час: порции по 1 000 строк в автокоммите вне транзакции цикла с курсором, обход организаций по префиксу первичного ключа, без индекса по `hour_utc` | ADR-0008 п. 1 |
| `quota_window_close` | 13 мес; снимок закрытого платного окна для письма «два окна подряд выше 100 %»; удаляется при `deleted` организации. Индекса по `window_end` у ночной чистки нет осознанно: таблица мала (строка на платное окно), работа ночная | Решение 0-27 |
| `quota_mirror_flush` | 7 сут; heartbeat зеркала по экземплярам | Решение 0-27 |
| `quota_anomaly` | 13 мес по `hour_utc`, ночное задание `cp_janitor` (2-35). Индекса по `hour_utc` нет осознанно: таблица мала (строка на аномалию проекта за час), работа ночная | Находки gate N3-24, m3-09 |
| `quota_state`, `quota_state_project`, `quota_notice` | 62 сут по возрасту окна: ночное задание `cp_janitor` (2-35) удаляет окна с началом 62 сут назад и раньше — предыдущее календарное окно всегда моложе, trial длится 30 сут, а последнее окно давно неактивной организации тоже уходит через 62 сут; удаление проекта не трогает `quota_state`, строки проекта в `quota_state_project` остаются до конца окна; всё удаляется при `deleted` организации, и `quota_state_upsert` не зеркалит организации после fence | [ADR-0007](../adr/0007-deletion-lifecycle.md) п. 6; решение 0-22 |

Данных посетителей в ledger нет.

## Экран потребления

Решение — [ADR-0004](../adr/0004-quota-admission-control.md) п. 11 и «Решения тикета 0-15». У API нет доступа к `journal-pg`, ledger отстаёт вместе с worker, поэтому оперативные числа идут из зеркала, а финансовый итог — из ledger.

| Поле | Определение | Источник | Свежесть |
| --- | --- | --- | --- |
| `accepted` | Production, `bill_class` ∈ {`billable`, `bot`} | Сумма `quota_state_project.prod_accepted` | ≤ ≈ 35 с |
| `billable` | Production, `bill_class = billable` | Сумма `prod_billable` | То же |
| `trusted_billable` | `billable` при `source_class = trusted_server` | Сумма `trusted_billable` | То же |
| `bot` | Production, `bill_class = bot` (= `accepted − billable`) | Сумма `bot` | То же |
| `staging` | Все строки staging-сред | Сумма `staging` | То же |
| `diagnostic` | Production, `bill_class = diagnostic` | Сумма `diagnostic` | То же |
| `by_project` | Те же поля по проекту; удалённый проект — без имени | Строки `quota_state_project` | То же |
| `updated_at` | Момент записи зеркала | `quota_state.mirrored_at`; строки окна нет — `max(quota_mirror_flush.flushed_at)` (решение 0-27, N-23) | — |
| `stale` | Зеркало устарело | `max(quota_mirror_flush.flushed_at) < now − 5 мин` — зеркало пишет только экземпляр-лидер | — |
| `sealed` | Billable закрытых часов окна | Ledger (`usage_ledger` + корректировки) | Отставание ledger |

Инварианты (консилиум 3-15 / S3-03): `trusted_billable ⊆ billable ⊆ accepted` держится на **знаковых суммах зеркала до зажима** — admission, точка остановки и письма считают по ним. В ответе `getUsage` после поштучного `max(0, x)` по каждому полю это **не** обещается. В ответе org-итог = сумма зажатых строк `by_project` (в том числе после засева; засев идёт с разбивкой по проекту). Тест 3-11 проверяет оба уровня. Heartbeat зеркала хранится в `quota_mirror_flush` по экземплярам: `quota_state_upsert` обновляет его при каждом вызове, даже без изменившихся строк; правило `stale` — в таблице выше. Также показываются: тариф и окно; включённый объём, точка остановки, допуск и кредиты окна. Дата следующего платежа, цена и валюта — от провайдера и только в `getSubscription` (роль owner), а не в `getUsage`, который доступен viewer: экран потребления показывает их только owner, у admin и viewer блока нет и запрос не отправляется (решение координатора 2026-12-10 (4-12), находка Q-8; тикеты 4-04, 4-05). Политика превышения показывается до подписки — из каталога тарифов `plan` (точка остановки, допуск, правило объёма staging у каждой ступени; решение 0-27, находка gate N-25).

**Письмо «два закрытых окна подряд выше 100 %»** (решение 0-27, находка gate N-26). Зеркало хранит только текущее и предыдущее окно, поэтому источник — ledger: после запечатывания последнего часа платного окна задача ledger пишет снимок `quota_window_close` (`billable` по ledger и корректировкам без кредитов, Q версии плана на конец окна, `over_100`), `INSERT … ON CONFLICT DO NOTHING` — поздние `late` снимок не меняют. Задача API шлёт одно письмо на пару окон (строка `quota_notice` с `window_start` второго окна и порогом `upgrade_suggest`), когда две последние строки подряд (`prev.window_end = next.window_start`) выше 100 %, план между ними не менялся и организация не в `deleting.*`. Trial и `internal` не участвуют. Окно закрыто больше 48 ч, а строки нет — алерт.
