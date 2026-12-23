# Сбой ротации копий

Версия объекта копии живёт не дольше ≈ 25 дн: ротация ≤ 21 дн, затем delete marker, затем `NoncurrentVersionExpiration` 1 дн. Предел — 35 дн после очистки данных (ADR-0007). Ротацию делают pgBackRest `expire` (бакет `pg`) и `scripts/backup/ch_rotate.py` (бакет `ch`). Страховка `ch` — `Expiration` 22 дн; у `pg` её нет: без `archive.info` и `backup.info` репозиторий не читается ([ADR-0008](../../adr/0008-retention-backup-restore.md) пп. 4, 6, 7).

## Признаки

- `backup_object_age_alert` (> 30 дн), `backup_object_age_page` (> 33 дн), `backup_object_over_35d`.
- `backup_delete_markers` (пейджинг): delete markers или удаления, которых не делала ротация.
- `clickhouse_backup_stale` (пейджинг): последней успешной копии ClickHouse больше 25 ч.
- `postgres_backup_stale` (алерт): последней успешной копии PostgreSQL больше 30 ч. Таймер `metrilark-backup-pg` идёт раз в сутки в 04:30 UTC (вс full, иначе diff), метку `metrilark_backup_last_success_timestamp_seconds{store="pg"}` ставит конец прогона, а воскресная полная копия длиннее diff; порог 30 ч — 24 ч + предел времени одного запуска (`TimeoutStartSec=6h` в `metrilark-backup-pg.service`). На новом узле метки нет до конца первой копии, и алерт ожидаемо горит с 10-й минуты после установки, пока первая копия PostgreSQL не завершится.
- `clickhouse_backup_shadow_nonempty` (пейджинг): `shadow/` не пуст дольше 6 ч — раздел [«Остатки FREEZE»](#остатки-freeze).
- `clickhouse_backup_metrics_stale` (алерт): файл `clickhouse_backup.prom` не переписывался больше 26 ч — раздел [«Файл метрик clickhouse_backup.prom устарел»](#файл-метрик-clickhouse_backupprom-устарел).

Живого правила у `backup_object_age_alert`, `backup_object_age_page`, `backup_object_over_35d` и `backup_delete_markers` нет: эти id в разделе [«Не покрыто правилами до получателя»](../README.md#не-покрыто-правилами-до-получателя), алерт по ним не сработает. TBD (ежедневные проверки ADR-0008 п. 15): метрики возраста версий, delete markers и возраста копий ещё никто не публикует. До них возраст версий смотрят в консоли Hetzner.

## Проверить

1. Какой бакет: `pg` или `ch`.
2. Идут ли копии вообще. Без бэкапа pgBackRest не запускает и `expire`, и копии стареют.
   ```sh
   $PG_EXEC pgbackrest --stanza=metrilark --repo=1 info
   ```
   `PG_EXEC` — префикс, как в `scripts/backup/pg_backup.sh` (пусто на узле; на main в staging и production — `docker exec -u 999 metrilark-control-pg-1`).
3. Что удалит ротация ClickHouse (переменные `METRILARK__BACKUP_SOURCE__*`, как у `metrilark backup manifest`):
   ```sh
   python3 -I scripts/backup/ch_rotate.py --dry-run
   ```
   Ответ: `ch_rotate: would delete N copies: …`. Хранятся 7 ежедневных и 2 воскресные копии; ключи не вида `ch/<YYYYMMDD>[-suffix].tar.age` скрипт не трогает.
4. Для delete markers — журнал операций обёртки и аудит ключей S3 в консоли Hetzner: кто и когда удалял.

## Действия

### Копии стареют

0. Для `postgres_backup_stale` сначала выяснить, почему не прошёл прогон: `journalctl -u metrilark-backup-pg.service`. Метка `store="pg"` появляется только после успешного `pg_backup.sh` (`systemctl list-timers metrilark-backup-pg.timer` покажет, когда был последний запуск).
1. Восстановить сами копии: `pg_backup.sh` и `ch_backup_run.sh` (команды — в `backup-bucket-loss`, шаги 4–5). В staging и production это таймеры main `metrilark-backup-pg` (04:30 UTC, вс full, иначе diff) и `metrilark-backup-ch` (03:30 UTC); внеочередной запуск — `systemctl start metrilark-backup-pg.service`, затем `.done.json` — `backup-done-pending`.
2. PostgreSQL — принудительный `expire`:
   ```sh
   $PG_EXEC pgbackrest --stanza=metrilark --repo=1 expire
   $PG_EXEC pgbackrest --stanza=metrilark --repo=2 expire
   ```
3. ClickHouse — ротация без `--dry-run`: `python3 -I scripts/backup/ch_rotate.py`. Копия под lock (8 дн) не удаляется, пока lock не истёк: повторите после него.
4. Через 2–3 сут убедиться, что некущие версии ушли.

### Delete markers и чужие удаления

Это признак атаки ключом узла: заблокированные версии он не удалит, но точки restore тают по мере истечения lock.

1. Посчитать оставшиеся точки: `pgbackrest … info` по обоим репозиториям, `manifests/ch/*.done.json` с живыми объектами.
2. Ротировать ключи `s3-backup-*` (и `s3-repo2-*`, если тронут `repo2`) — `pepper-secret-rotation`. Проверить узел на компрометацию.
3. Сразу после ротации снять новые полные копии (`backup-bucket-loss`, шаги 4–5).

### Объект старше 35 дней

Нарушено обещание удаления ADR-0007: удалённые данные клиента живут в копии. Это инцидент приватности: записать объект, бакет, возраст. Удалить версию, если lock истёк, затем разобраться, почему не сработали ротация и `NoncurrentVersionExpiration`.

### Остатки FREEZE

`clickhouse_backup_shadow_bytes` (textfile-коллектор `node_exporter`, файл `clickhouse_backup.prom`) — размер файлов замороженных частей в подкаталогах `shadow/` тома ClickHouse (сам каталог и `shadow/increment.txt` — счётчик FREEZE самого ClickHouse — не считаются). В `shadow/` лежат hardlink на части таблиц: пока остаток жив, на диске остаются и данные уже удалённых проектов, и место.

Обёртка `scripts/backup/ch_backup.sh` в начале каждого прогона сначала публикует найденный остаток, затем чистит `shadow/` и `backup/`; после `delete local` чистит снова и публикует 0. Прогон, убитый после FREEZE (OOM, SIGKILL, перезагрузка), пока не виден: метрику пишет только обёртка, и она не работает. Следующий прогон публикует остаток в начале и убирает его в том же прогоне, так что значение `> 0` держится недолго. Поэтому `clickhouse_backup_shadow_nonempty` (`> 0` дольше 6 ч) на деле ловит одно: `clear_local` не может удалить остаток. Тогда обёртка пишет в stderr `ch_backup: could not remove the leftovers of …/shadow` (журнал прогона), а бэкап не падает. Проверить права и владельца каталогов в `shadow/` тома ClickHouse (обёртка работает от uid clickhouse).

1. Посмотреть вывод последнего прогона `ch_backup_run.sh`: на каком шаге он упал. Частая причина отказа до FREEZE — `only N KiB free on the data volume` (нужно не меньше 1 ГиБ свободного места).
2. Запустить внеочередную копию (`backup-bucket-loss`, шаг 5). Она сама очистит остатки и опубликует 0.
3. Руками `shadow/` не чистить, пока возможен прогон бэкапа или окно удалений: копия и мутации удаления делят lock обслуживания. Ручная очистка вне обёртки — TBD (4-07 S8, если обёртка не справится).

### Файл метрик clickhouse_backup.prom устарел

Единственный источник `clickhouse_backup_shadow_bytes` — файл `clickhouse_backup.prom`. Sidecar переписывает его в начале и в конце каждой копии (раз в сутки, 03:30 UTC); `node_exporter` отдаёт то, что лежит, поэтому после остановки записи `clickhouse_backup_shadow_nonempty` читает застывшее значение, чаще всего 0. Правило смотрит на `node_textfile_mtime_seconds` файла: старше 26 ч — сутки плюс 2 ч на долгий прогон. Если файла нет совсем (новый узел до первой копии), ряда нет и правило молчит.

`infra/hosts/backup.sh` переносит файл в каталог узла каждые 5 мин, сохраняя время изменения исходного файла (`touch -r`): опубликованная копия несёт время последней записи sidecar, поэтому остановившийся sidecar стареет.

1. Проверить время файла в каталоге textfile узла (`[data] textfile_dir` в `infra/envs/<env>/values.toml`) и в каталоге sidecar (`[data] ch_backup_textfile_dir`): `ls -l --time-style=full-iso <каталог>/clickhouse_backup.prom`. Свежий файл sidecar при старом файле узла — сломан перенос (`publish_sidecar_textfile`), старый в обоих — копия не идёт.
2. Если копия не идёт: `systemctl status metrilark-backup-ch.service`, журнал `journalctl -u metrilark-backup-ch.service`; раздел «Копии стареют» выше, затем внеочередной запуск `systemctl start metrilark-backup-ch.service`. Прогон сам перепишет файл.
3. До восстановления записи содержимое файла не верить: остатки `shadow/` проверить на томе ClickHouse руками (`du -sh <том>/shadow`), раздел «Остатки FREEZE».

## Когда эскалировать

- Delete markers или удаления не от ротации — сразу владельцу (возможная компрометация узла).
- Объект старше 35 дн — владельцу как инцидент приватности.
- Копий ClickHouse нет больше 30 ч: глубина replay журнала — критически 30 ч, после неё потеря ClickHouse становится разрывом данных (`data_gaps`).
