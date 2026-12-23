# Удаление просрочено; ручное удаление аккаунта и проверка личности; owner после reconcile

Задание удаления (`deletion_job`) ведёт runner в процессе `worker` под лидерским lock, цикл раз в минуту. Шаги в `deleting.purging`: `journal_purge` → `exports_purge` → мутации ClickHouse (окна 01:00–03:00 и 10:00–12:00 UTC) → `control_plane_purge`, затем `deleting.verifying` ([ADR-0007](../../adr/0007-deletion-lifecycle.md) п. 13). Внутренняя цель — `deleted` не позже 24 ч после `fence_ack`; публичное обещание — 48 ч после fence.

## Признаки

- Пейджинг: `deletion_not_done_24h`, `deletion_window_missed_twice`, `deletion_verify_rows_found` — раздел [«Проверка нашла строки»](#проверка-нашла-строки).
- Алерты: `deletion_fence_overdue`, `deletion_fence_ack_missing`, `deletion_not_done_20h`, `deletion_mutation_stuck`, `deletion_maintenance_window_long`, `deletion_backup_lock_wait`.
- Живого правила нет только у `deletion_backup_lock_wait`: этот id в разделе [«Не покрыто правилами до получателя»](../README.md#не-покрыто-правилами-до-получателя), алерт по нему не сработает, механизма «бэкап ждал lock» пока нет. У остальных id этого списка и у `deletion_verify_rows_found` правила есть. Runner уже пишет каждый свой алерт в лог с кодом и считает его в `deletion_runner_alerts_total{code}`.
- Обращение клиента: удаление не закончилось; или «потерял пароль и почту, удалите аккаунт».

## Проверить

1. Логи runner (Loki): `{service="worker"} |= "deletion runner alert"` и `|= "deletion cycle part failed"`. Коды: `deletion_job_attempts_exhausted` (5 неудачных попыток), `deletion_verify_found_rows`, `deletion_verify_found_rows_again`, `deletion_ch_not_acked`, `deletion_runner_journal`, `deletion_rebuild_failed`. Ежедневная попытка задания с исчерпанными попытками — отдельная строка `|= "deletion job out of attempts retried"`, код `deletion_job_exhausted_retry`.
2. Runner вообще ведёт: `time() - max(deletion_runner_last_success_timestamp_seconds)` — метка ставится только за цикл, где runner был лидером, не стоял на паузе и ни одна часть не упала.
3. Задания и их шаг — psql под `cp_operator_cli`:
   ```sql
   SELECT id, kind, state, purge_after, fenced_at, fence_acked_at, purged_at, attempts, last_error
   FROM deletion_job
   WHERE state NOT IN ('deleted', 'cancelled')
   ORDER BY requested_at;
   SELECT job, paused_at, reason, actor FROM maintenance_pause;
   SELECT registry_seq, kind, held_at FROM registry_hold WHERE confirmed_at IS NULL AND voided_at IS NULL;
   ```

## Действия

### Удаление стоит

1. **Пауза.** Строка `maintenance_pause` `all` или `deletion_runner` ставится на restore. Пока restore не закончен, снимать её нельзя. Если restore закончен, а строка осталась:
   ```sh
   metrilark maintenance resume deletion_runner
   ```
   Нужны `METRILARK__FAILOVER_DB__*` (пользователь — всегда `cp_failover`).
2. **Hold.** Задание под hold реестра runner пропускает — runbook `registry-hold` (4-07).
3. **Попытки исчерпаны** (`attempts >= 5`, алерт `deletion_job_attempts_exhausted` в каждом цикле). Причина — в `last_error`, обычно `deletion_runner_database` или код шага ClickHouse/журнала. Исправить её (ClickHouse или журнал недоступны — runbook `clickhouse-unavailable`; ошибка в коде — выпуск). Сбрасывать счётчик не нужно: такое задание runner пробует раз в 24 ч от `deletion_job.last_failed_at` — момента последней неудачи, который хранится в control plane (миграция `202612200003`). Перезапуск `worker` попытку не добавляет и не ускоряет. Удачный шаг сам обнуляет `attempts`, `last_error` и `last_failed_at`. Если неудача была до этой миграции (`last_failed_at` пуст), задание пробуется в первом цикле, и попытка ставит время.
   - Каждая ежедневная попытка — одна строка `{service="worker"} |= "deletion job out of attempts retried"`, код `deletion_job_exhausted_retry`, поля `deletion_job_id` (id задания), `deletion_kind` (`organization`, `project` или `property_keys`) и `deletion_attempts` (число неудачных попыток). Пока шаг попытки ждёт (мутация ClickHouse), задание проходит каждый цикл, но строка не повторяется; после перезапуска `worker` ждущая попытка может дать её ещё раз. Строка алерта `deletion runner alert` несёт тот же id в `deletion_job_id`. Если причина не устранена, `deletion_attempts` растёт на 1 в сутки (6, 7, …), `last_error` прежний, алерт продолжается.
   - Времени в строке нет: момент последней неудачи хранится в `deletion_job.last_failed_at`, следующая попытка — не раньше `last_failed_at + 24 h`. Посмотреть — psql под `cp_readonly` (у `cp_operator_cli` этой колонки нет), `<uuid>` — `deletion_job_id` из строки:
     ```sql
     SELECT id, kind, attempts, last_error, last_failed_at,
            last_failed_at + interval '24 hours' AS next_try_after
     FROM deletion_job
     WHERE id = '<uuid>';
     ```
     Без `WHERE id` с условием `attempts >= 5` — все такие задания. Проверить исправление раньше срока можно только в следующей попытке; ручной правки строки не делать.
   - `last_error = deletion_runner_database` у удаления организации с приглашениями до выпуска 2026-12-20: шаг `control_plane_purge` упирался в письма и токены приглашений (SQLSTATE 23001, `notification_outbox_invitation_id_fkey`). После выпуска с миграцией `202612200002` их удаляет сам шаг; задание доходит до `deleted` в следующей ежедневной попытке.
   - Принятый переходный сбой: `last_error = deletion_runner_database` с SQLSTATE 23503 на `quota_state_project` во время `control_plane_purge`. Зеркало квот вставило строку проекта между двумя удалениями в транзакции очистки, и транзакция откатилась целиком. Вреда нет: ничего не удалено наполовину, следующая попытка удаляет и эту строку. Попытка засчитывается, следующий цикл после ожидания проходит (наблюдалось на стенде этапа 4). Действий не нужно, если ошибка не повторяется подряд.
4. **Мутация висит или окно пропущено.** Мутации идут только в окнах; к 03:00 новые пачки не выдаются, бэкап ждёт lock не дольше 30 мин, затем снимает мутации `KILL MUTATION`. После исправления ждать ближайшего окна — это нормально. Запустить мутации вне окна нечем.
5. `metrilark deletion run --now --skip-grace` — break-glass **только** по письменной просьбе owner сразу поставить fence. Чинить им просрочку нельзя.

### Проверка нашла строки

Проверка после очистки нашла строки удалённой сущности. Runner вернул задание в `deleting.purging` и повторит очистку.

1. `deletion_verify_found_rows` — первая находка. Посмотреть `verification` задания: в каком хранилище и сколько строк. Дождаться повтора в ближайшем окне.
2. `deletion_verify_found_rows_again` — очистка не держится: это ошибка. Записать задание и хранилище, искать причину (поздняя вставка после `fence_ack`, сбойная мутация, реплика).
3. Если обещание 48 ч после fence нарушено — инцидент приватности: время, сущность (только id), что осталось.

### Метаданные ключей при удалении проекта или организации

Для новых отчётов версии 3 проверьте `deletion_job.verification.control_plane`. В списке `checked` должен быть `backend_key`, в том числе у организации без проектов. Если отметки нет, подтверждение неполное. Проверьте применение миграции `202612190005` и состояние задания.

Если `backend_key` есть в `with_rows`, хотя бы у одного ключа осталось имя или ссылка на создателя. Дождитесь повторной очистки и проверьте, не восстановила ли запись другая операция. Сам факт наличия отозванного ключа допустим. Не выдавайте службе удаления доступ к значениям полей и не меняйте отчёт вручную.

### Остатки экспортов при удалении свойств

В `deletion_job.verification` проверьте число оставшихся ключей, объектов и фильтров. Срез фиксируется по `fenced_at`. Пустое значение фильтра после редактирования могло относиться к любому из нескольких удалений, поэтому проверка включает и такие экспорты. Повторная очистка удаляет поздние загрузки только по идентификаторам из среза. Не очищайте весь префикс проекта. Чужой или неизвестный объект требует разбора. Если у затронутого экспорта сохранился ключ, проверьте транзакцию удаления и восстановление БД. Не повышайте права роли и не отмечайте задание завершённым вручную.

### Ручное удаление аккаунта и проверка личности

Только для того, кто потерял и пароль, и доступ к почте ([ADR-0003](../../adr/0003-dashboard-auth-sessions.md) п. 16). Остальные удаляют аккаунт сами в кабинете (step-up). Команды «задать пароль» нет и не будет.

1. Проверка личности — предложение, его утверждает владелец: запрос в письменном виде; подтверждение от другого owner или admin организации пользователя; при платной организации — совпадение платёжных данных в панели провайдера. Без двух независимых подтверждений — отказ.
2. Выполнить удаление — TBD: команды оператора для удаления аккаунта без сессии пользователя нет (функция `account_delete_request` вызывается только из API, `account_delete_reapply` — только на restore). Нужен новый срез с одобрением владельца.

### Назначение owner после reconcile

После restore организация может остаться без owner: передача owner откатилась ([ADR-0003](../../adr/0003-dashboard-auth-sessions.md) п. 5, шаг 6).

При подтверждённом удалении последнего владельца шаг 5 сохраняет `restore.run` с `details.alert = restore_owner_missing` в той же транзакции. При повторном запуске он выводит все незакрытые предупреждения, в том числе из более раннего восстановления. Сверьте список с текущими участниками. Событие `owner.assign` закрывает конкретные идентификаторы в `details.resolved_alerts`. Порядок часов на узлах для этого не важен.

1. Найти такие организации (psql под `cp_operator_cli`):
   ```sql
   SELECT o.id FROM organization o
   WHERE o.lifecycle_state IN ('active', 'deleting.scheduled')
     AND NOT EXISTS (SELECT 1 FROM membership m WHERE m.organization_id = o.id AND m.role = 'owner');
   ```
2. Для `deleting.scheduled` при открытом предупреждении можно повысить только действующего участника. Состояние удаления сохраняется. Если участников нет, передайте случай владельцу сервиса. Для активной организации действуют обычные ограничения.
3. Кого назначить: по письменному запросу участника — после проверки личности, как выше; без запроса — самого давнего admin (`role = 'admin'`, наименьший `joined_at`).
4. Назначить:
   ```sh
   metrilark owner assign --organization <uuid> --user <uuid>
   ```
   Команда пишет `operator.owner_assigned` в аудит организации и `owner.assign` в журнал оператора, ставит письмо всем участникам. Отказы: `owner_exists`, `user_held`, `user_not_active`, `organization_not_active`, `membership_limit`.

## Когда эскалировать

- Нарушено публичное обещание (48 ч после fence) или находка повторилась — владельцу как инцидент приватности.
- Попытки исчерпаны и ежедневный повтор после исправления снова падает с тем же `last_error` — владельцу.
- Нужно ручное удаление аккаунта — владельцу (новая команда требует одобрения).
- Спорное назначение owner (несколько претендентов, конфликт в организации) — владельцу.
