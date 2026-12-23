# Автоудаление отложено

Таймер подписки работает в каждом процессе `api` раз в 5 мин, за раз проходит один экземпляр. Организацию без активной подписки 90 дней он переводит в `deleting.scheduled`, дальше — обычное окно отмены 7 суток ([ADR-0007](../../adr/0007-deletion-lifecycle.md) п. 15, [ADR-0004](../../adr/0004-quota-admission-control.md) п. 2а). За один проход — не больше 20 организаций (`AUTO_DELETIONS_PER_PASS`, `crates/billing/src/timers.rs`), остальные ждут следующего, и их число показывает `metrilark_autodelete_deferred`.

## Признаки

- `autodelete_deferred` (алерт): `metrilark_autodelete_deferred > 0` три прохода подряд (12 мин). Один-два прохода — тихо.
- В логах `api`: `{service="api"} |= "autodelete_deferred"` с полем `deferred`.

## Проверить

Главный вопрос — настоящая ли это неоплата или сбой провайдера: устаревшее «не оплачено» не должно запустить удаление платящей организации (ADR-0008 п. 13).

1. Ежедневная сверка с провайдером проходит? В логах `api` — `billing_reconcile_pass_failed` или `billing_reconcile_provider_unavailable`.
2. Сколько организаций и откуда волна (Grafana, Prometheus): `max(metrilark_autodelete_deferred)` по времени. Резкий скачок после сбоя провайдера или потери webhook — подозрительно. Ровный поток после окончания trial-волны — нормально.
3. Сверить подписки с провайдером. Команда пишет состояние провайдера (провайдер — истина по деньгам), печатает одну строку JSON:
   ```sh
   docker compose -f /opt/metrilark/compose.json run --rm --no-deps api \
     /usr/local/bin/api billing-reconcile --since <RFC 3339, например 2026-12-01T00:00:00Z>
   ```
   Код выхода: 0 — сверено, 75 — провайдер не ответил (ничего не записано), 1 — сбой БД или конфигурации, 64 — неверные аргументы. Счётчики `changed`, `missing`, `raced` — см. `ledger-provider-mismatch`.
4. Какие организации уже запланированы (psql под `cp_operator_cli`, у него есть SELECT на `deletion_job` и `organization`):
   ```sql
   SELECT j.id, j.organization_id, j.requested_at, j.purge_after, o.unpaid_since, o.data_kept_at
   FROM deletion_job j JOIN organization o ON o.id = j.organization_id
   WHERE j.kind = 'organization' AND j.state = 'deleting.scheduled'
   ORDER BY j.requested_at;
   ```
   Автоудаление узнаётся по `max(unpaid_since, data_kept_at)` старше 90 дней (ADR-0004 п. 2а).

## Действия

### Неоплата настоящая

Ничего не делать: проходы разберут очередь по 20 за 5 мин. Поднять предел — только решением владельца (это константа в коде и релиз).

### Сбой провайдера или потерянные webhook

1. Повторить `api billing-reconcile --since <начало сбоя минус сутки>` до кода 0. Сверка переводит оплатившие организации в активную подписку, и таймер их больше не тронет.
2. Организации, которые уже ушли в `deleting.scheduled` по ошибке, отменить в окне 7 суток — по одной, с причиной:
   ```sh
   metrilark lifecycle cancel --job <deletion_job.id> --reason "provider outage, reconciled"
   ```
   Нужны `METRILARK__OPERATOR_DB__*`, `METRILARK__LIFECYCLE_COPY__*` и `METRILARK__ENV`. Запись `cancelled` уходит в копию реестра до COMMIT.
3. Остановить только таймеры подписки, пока провайдер лежит, — TBD (4-07 S22): `metrilark maintenance pause` принимает только `all|deletion_runner`, строку `billing_timers` поставить нечем. `pause all` закрывает и отчёты (503) — только решением владельца.

## Когда эскалировать

- Провайдер не отвечает (код 75) дольше суток, а организации уходят в `deleting.scheduled` — владельцу: деньги и клиенты.
- Нужно поднять предел 20 за проход или массово отменить удаления — владельцу.
