# Копия без `.done.json`

Restore берёт только копии с `.done.json` ([ADR-0008](../../adr/0008-retention-backup-restore.md) «Манифест»). Таймеры main (`metrilark-backup-pg` в 04:30 UTC, `metrilark-backup-ch` в 03:30 UTC; `infra/hosts/backup.sh`) пишут копию и `manifest start`. Сам `.done.json` пишет оператор: `manifest done` читает курсоры логинами `cp_restore` и journal `failover`, а они только у оператора. Так будет, пока владелец не утвердит роли только на чтение (R-19, решение 4-09 S15b). После копии таймер оставляет на main запись `/var/lib/metrilark/backups/pending/<store>-<id>.json`.

Курсоры читаются в момент `done`, а не в момент копии. Restore берёт курсоры из восстановленных данных (ADR-0008 «Манифест»), а курсоры манифеста нужны только для выбора совместимых копий. Поэтому `done` пишут в тот же день.

## Признаки

- `metrilark_backup_done_pending_oldest_age_seconds{store}` больше 26 ч (алерт `backup_done_pending_stale`). Ряд пишет таймер `metrilark-backup-metrics` раз в 5 мин в `backup_copies.prom` textfile-коллектора; там же `metrilark_backup_done_pending{store}` — сколько записей ждёт.
- `metrilark_backup_last_success_timestamp_seconds{store}` не растёт: таймер не дошёл до конца копии. Это не эта процедура — смотрите журнал юнита (шаг 2).

## Проверить

1. Что ждёт, без изменений:
   ```sh
   scripts/backup_done.sh production --dry-run
   ```
   Ответ: `would write .done.json of <store> <id> (<prefix>)` на каждую запись, старые первыми.
2. Копии дошли до конца: `ssh root@<main> journalctl -u metrilark-backup-pg -u metrilark-backup-ch --since -2d`. Запись появляется только после успешной копии в оба репозитория (pg) или в бакет `ch`.

## Действия

1. На хосте оператора поднять SSH-туннель к PostgreSQL control plane и журнала на main.
2. Задать переменные `metrilark backup manifest`: `METRILARK__ENV`, `METRILARK__BACKUP_EVIDENCE__*`, `METRILARK__BACKUP_SOURCE__{ENDPOINT,REGION,ACCESS_KEY_ID__FILE,SECRET_ACCESS_KEY__FILE}` (бакет скрипт берёт из values по store), `METRILARK__RESTORE_DB__*` и `METRILARK__JOURNAL_FAILOVER_DB__*` через туннель (`metrilark --help`).
3. Записать `.done.json`:
   ```sh
   scripts/backup_done.sh production
   ```
   По каждой записи: `metrilark backup manifest done --store --id --objects-prefix --details`, потом запись удаляется на main. При первой ошибке скрипт останавливается, запись остаётся — повторный запуск продолжит с неё.

   Ошибка входа или запроса приходит кодом `<логин>_<причина>`: `restore_db_*` — логин `cp_restore` (`METRILARK__RESTORE_DB__*`), `journal_failover_db_*` — логин `failover` журнала (`METRILARK__JOURNAL_FAILOVER_DB__*`). Хост, DSN, пароль и SQL в вывод не попадают.

   | Причина | Что проверить |
   |---|---|
   | `unreachable` | Сервер не ответил кодом SQLSTATE. Это сеть (туннель, порт, DNS, таймаут), TLS или клиентская часть входа (пустой или нечитаемый файл пароля, ошибка протокола SCRAM). Сюда же относится сервер, который ещё запускается (57P03). |
   | `password_rejected` | Пароль не принят (28P01): файл пароля не совпадает с паролем роли. |
   | `login_rejected` | Сервер отказал во входе (28000): pg_hba не допускает адрес оператора или у роли нет `LOGIN`. |
   | `connect_refused` | Другой отказ при подключении: нет базы, предел соединений (53300). |
   | `permission_denied` | Вход прошёл, но не хватает прав на чтение курсоров (GRANT роли). |
   | `timeout` | Запрос прервал `statement_timeout` роли или сервер не ответил вовремя. |
   | `query_failed` | Другая ошибка запроса после входа: проверьте журнал PostgreSQL на main. |
4. Через 5 мин `metrilark_backup_done_pending{store}` равен 0.

## Когда эскалировать

- `done` отказывает дважды с одной ошибкой: эскалация владельцу с выводом команды. Копия без `.done.json` в restore не участвует.
- Записи копятся каждый день: ускорить R-19 (роли только на чтение), чтобы `done` писал сам таймер.
