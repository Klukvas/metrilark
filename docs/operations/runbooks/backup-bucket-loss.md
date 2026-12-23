# Потеря бакета копий

Проект Hetzner `backup` в FSN1 держит два бакета: `pg` (`repo1` pgBackRest, основной PITR) и `ch` (копии ClickHouse) — [ADR-0008](../../adr/0008-retention-backup-restore.md) п. 7. Потеря одного из них живые данные не трогает: по матрице п. 11 нужно сразу снять новые полные копии. Потерян весь аккаунт — runbook `hetzner-account-loss`.

## Признаки

- `pgbackrest_repo_archive_gap_unknown{repo="1"} == 1` поднимает `wal_archive_failing_alert`: скрипт `scripts/backup/pg_archive_gap.py` не читает `repo1`.
- `pitr_gap_repo1` (пейджинг): в `repo1` нет сегментов WAL.
- Копия ClickHouse падает на PUT. Если копия не завершилась 25 ч, срабатывает `clickhouse_backup_stale` (пейджинг).
- Ошибки S3 `NoSuchBucket`, `AccessDenied`, `InvalidAccessKeyId` в выводе `scripts/backup/pg_backup.sh` или `scripts/backup/ch_backup_run.sh`. Письмо Hetzner о проекте.

## Проверить

1. Что потеряно: бакет, ключ или весь проект. Консоль Hetzner, проект `backup`. Живы ли проекты `exports` и бакет доказательств?
2. pgBackRest, по каждому репозиторию. `PG_EXEC` — префикс, как в `scripts/backup/pg_backup.sh`: пусто на узле, `docker exec -u postgres <контейнер>` на стенде, `docker exec -u 999 metrilark-control-pg-1` на main в staging и production (образ `metrilark-control-pg`, `archive_mode = on`, 4-09 S15b).
   ```sh
   $PG_EXEC pgbackrest --stanza=metrilark --repo=1 info
   $PG_EXEC pgbackrest --stanza=metrilark --repo=2 info
   ```
   Пока `repo2` жив, PITR есть только в нём.
3. Копии ClickHouse: в бакете доказательств лежат `manifests/ch/<id>.done.json`, но объектов, на которые они ссылаются, больше нет — эти точки restore не годятся.
4. Удаляли ли бакет намеренно: delete markers, удаления не от ротации, подозрение на ключ узла. Тогда это ещё и `backup-rotation-failure` и ротация ключа S3.

## Действия

1. Приём, кабинет и worker не останавливать. Риск сейчас — нет точки восстановления, а не потеря данных.
2. Бакет. Описание — `infra/envs/<env>/buckets.tf` и модуль `infra/modules/object_storage` (бакеты `pg` и `ch`, lock 14 и 8 дн; имя — `metrilark-<env>-pg` и `-ch`). Проверить план:
   ```sh
   infra/tofu.sh production plan
   ```
   Применение — TBD (O-9): `infra/tofu.sh` разрешает только `version`, `init`, `validate`, `plan`, `show`, `providers`, `fmt`. Если прежнее имя не освободилось — новое имя и в модуле, и в `[buckets]` `infra/envs/<env>/values.toml`, затем рендер `python3 infra/render.py <env>` и выкат — TBD (4-09 S14).
3. Ключ S3: если ключ мог утечь, выпустить новый в проекте `backup` и заменить `s3-backup-access-key-id` и `s3-backup-secret-key` в SOPS (порядок — `pepper-secret-rotation`).
4. pgBackRest на пустом `repo1`: создать stanza (команда идемпотентна для `repo2`, где stanza уже есть), затем полную копию в оба репозитория с манифестами:
   ```sh
   $PG_EXEC pgbackrest --stanza=metrilark stanza-create
   METRILARK_GIT_SHA=<sha выкаченного релиза> PG_EXEC="$PG_EXEC" \
     scripts/backup/pg_backup.sh full <YYYYMMDD-HHMM>
   ```
   `full` идёт в `repo1`, затем в `repo2`; `.done.json` пишется только после обоих. CLI `metrilark` нужны `METRILARK__BACKUP_EVIDENCE__*`, `METRILARK__BACKUP_SOURCE__*`, `METRILARK__RESTORE_DB__*` и `METRILARK__JOURNAL_FAILOVER_DB__*` (`metrilark --help`).
5. ClickHouse: внеочередная копия.
   ```sh
   SIDECAR="<команда запуска ch_backup.sh в контейнере бэкапа>" METRILARK_GIT_SHA=<sha> \
     scripts/backup/ch_backup_run.sh <YYYYMMDD-HHMM>
   ```
   На стенде `SIDECAR` — `docker compose … run --rm --no-deps clickhouse-backup`. На main в staging и production — `systemctl start metrilark-backup-ch.service` (`host/backup.sh ch`, сайдкар `clickhouse-backup` из `deploy/main.yml`); `.done.json` после него пишет оператор — `backup-done-pending`.
6. Проверить: `pg_archive_gap.py` даёт `repo="1"` 0, новые `.done.json` есть для `pg` и `ch`.
7. Записать в журнал инцидента: какие точки restore потеряны, с какого момента PITR снова есть в `repo1`.

## Когда эскалировать

- Новый бакет, проект или имя — это трата и инфраструктура: владелец (O-1, O-9).
- Признаки умышленного удаления или чужой ключ — сразу владельцу. Параллельно `backup-rotation-failure` и ротация ключей.
- `repo2` тоже недоступен — PITR нет нигде: владельцу, runbook `wal-archiving-failing`.
