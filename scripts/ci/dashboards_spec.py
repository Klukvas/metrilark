"""Grafana dashboards of Metrilark, as data (4-08 S11).

scripts/ci/dashboards.py renders these into
ops/observability/grafana/dashboards/*.json and checks that every query uses
only series the alert-metrics step knows and that every runbook link points
at an existing file and heading. Edit this file, then run
`dashboards.py` to rewrite the JSON; never edit the JSON by hand.

No series exists yet for the journal budget fill, the replay depth and the
age of the last ClickHouse backup (README «SLO», «Запас журнала»;
journal_replay_depth_*, clickhouse_backup_stale): their panels come with
those series.
"""

from __future__ import annotations

from dataclasses import dataclass

README = "docs/operations/README.md"
RATE = "$__rate_interval"


@dataclass(frozen=True)
class Link:
    """A runbook: a repository file, optionally a heading anchor in it."""

    title: str
    path: str
    anchor: str | None = None

    @property
    def url(self) -> str:
        return f"{self.path}#{self.anchor}" if self.anchor else self.path


@dataclass(frozen=True)
class Query:
    expr: str
    legend: str = ""


@dataclass(frozen=True)
class Panel:
    title: str
    runbook: Link
    queries: tuple[Query, ...]
    unit: str = "short"
    kind: str = "timeseries"  # or "stat"
    width: int = 12
    description: str = ""
    # (value, color) steps; the first value is None (the base step).
    thresholds: tuple[tuple[float | None, str], ...] = ((None, "green"),)


@dataclass(frozen=True)
class Dashboard:
    uid: str
    title: str
    description: str
    panels: tuple[Panel, ...]


def q(expr: str, legend: str = "") -> Query:
    return Query(" ".join(expr.split()), legend)


def red_above(value: float) -> tuple[tuple[float | None, str], ...]:
    return ((None, "green"), (value, "red"))


SLO = Link("SLO", README, "slo")
AVAILABILITY = Link("Методика доступности ingestion", README, "методика-доступности-ingestion")
COMPLIANCE = Link("Соответствие SLO за период", README, "соответствие-slo-за-период")
INGEST_ALERTS = Link("Алерты «Журнал и приём»", README, "журнал-и-приём-adr-0001-adr-0002-adr-0004")
INGEST_METRICS = Link("Наблюдаемость приёма и control plane", README, "наблюдаемость-приёма-и-control-plane")
INGEST_SETTINGS = Link("Настройки ingest", README, "настройки-ingest")
JOURNAL_0_37 = Link("Журнал после пересмотра 0-37", README, "журнал-после-пересмотра-0-37")
PROCESSING_ALERTS = Link("Алерты «Обработка и учёт»", README, "обработка-и-учёт-adr-0006-metering")
BACKUP_ALERTS = Link("Алерты «Копии, удаление, auth»", README, "копии-удаление-auth")
RUNBOOKS = Link("Runbooks", README, "runbooks-написать-до-этапа-5")


def latency_quantiles(bucket: str, by: str = "") -> tuple[Query, ...]:
    group = f"le{', ' + by if by else ''}"
    suffix = f" {{{{{by}}}}}" if by else ""
    return tuple(
        q(f"histogram_quantile({quantile}, sum by ({group}) (rate({bucket}[{RATE}])))", f"p{int(quantile * 100)}{suffix}")
        for quantile in (0.5, 0.95, 0.99)
    )


SLO_DASHBOARD = Dashboard(
    "metrilark-slo",
    "Metrilark · SLO",
    "SLO первого релиза по docs/operations/README.md «SLO»: доступность по методике, задержка приёма, свежесть, отчёты, память, ошибки.",
    (
        Panel("Доступность ingestion, 28 дней", AVAILABILITY,
              (q("1 - slo:ingest_minute_bad:ratio28d", "доступность"),),
              unit="percentunit", kind="stat", width=6,
              description="1 − доля плохих минут за скользящие 28 дней. Публичная цель 99,5 %, внутренний ориентир 99,9 %.",
              thresholds=((None, "red"), (0.995, "yellow"), (0.999, "green"))),
        Panel("Расход бюджета 99,9 %", AVAILABILITY,
              (q("slo:ingest_minute_bad:ratio1h / 0.001", "1 ч"), q("slo:ingest_minute_bad:ratio6h / 0.001", "6 ч")),
              width=6, description="Доля плохих минут в долях бюджета 0,1 %. Пейджинг: 14,4× за 1 ч или 6× за 6 ч.",
              thresholds=((None, "green"), (6, "orange"), (14.4, "red"))),
        Panel("Плохие минуты: сервер, зонд, итог", AVAILABILITY,
              (q("slo:ingest_minute:server_bad", "сервер"), q("slo:ingest_minute:probe_bad", "зонд"),
               q("slo:ingest_minute:bad", "итог"))),
        Panel("Ответы ingest за минуту по классам", AVAILABILITY,
              (q("slo:ingest_responses:good1m", "хорошие"), q("slo:ingest_responses:bad1m", "плохие"),
               q("slo:ingest_responses:excluded1m", "вне учёта"))),
        Panel("503 ingest по группам причин", AVAILABILITY,
              (q("sum by (reason_group) (slo:ingest_unavailable_responses:increase1m)", "{{reason_group}}"),),
              description="Группа unlisted — причина, которой нет в recording rules: её надо разнести."),
        Panel("Задержка ACK: доля ≤ 200 мс в окне 5 мин", COMPLIANCE,
              (q("slo:ingest_ack_fast:increase5m / slo:ingest_ack_good:increase5m", "доля ≤ 200 мс"),
               q("slo:ingest_ack_window:bad", "плохое окно")),
              unit="percentunit", thresholds=((None, "red"), (0.95, "green"))),
        Panel("Задержка ACK, квантили (ориентир)", COMPLIANCE, latency_quantiles("ingest_ack_duration_seconds_bucket"),
              unit="s", description="SLO судит по бакету le=0.2, а не по квантилю.", thresholds=red_above(0.2)),
        Panel("Свежесть отчётов: отставание processed_until", COMPLIANCE,
              (q("time() - max(processing_processed_until_timestamp_seconds)", "отставание"),),
              unit="s", thresholds=red_above(60)),
        Panel("Окна свежести", COMPLIANCE,
              (q("slo:processing_freshness_window:bad", "плохое окно"),
               q("slo:processing_freshness_window:all_over_5m", "все замеры > 5 мин"))),
        Panel("Отчёты: доля в цели по классу, 1 ч", COMPLIANCE,
              (q("slo:report_requests_within_target:increase1h / slo:report_requests:increase1h", "{{report_class}}"),
               q("slo:report_queue_rejected:ratio1h", "429 очереди")),
              unit="percentunit"),
        Panel("Память процессов (RSS)", SLO,
              (q("process_resident_memory_bytes", "{{job}} {{instance}}"),),
              unit="bytes", description="Цели: ingestion 256 МиБ, worker 512 МиБ, API 384 МиБ."),
        Panel("Память контейнеров к лимиту", SLO,
              (q('container_memory_working_set_bytes{name!=""} / (container_spec_memory_limit_bytes{name!=""} > 0)',
                 "{{name}}"),),
              unit="percentunit", thresholds=red_above(0.8)),
    ),
)

INGEST_DASHBOARD = Dashboard(
    "metrilark-ingest",
    "Metrilark · Приём",
    "Ответы, поток, задержка и вспомогательные метрики ingestion (README «Наблюдаемость приёма и control plane»).",
    (
        Panel("Ответы по статусу", INGEST_ALERTS,
              (q(f"sum by (status) (rate(ingest_responses_total[{RATE}]))", "{{status}}"),), unit="reqps"),
        Panel("Входной поток и исходы событий", INGEST_SETTINGS,
              (q("slo:ingest_input_events:rate1m", "входной EPS"),
               q(f"sum by (result) (rate(ingest_events_total[{RATE}]))", "{{result}}")),
              unit="short", description="Рабочий потолок 600 EPS; входной EPS — ingest_input_events_total.",
              thresholds=red_above(600)),
        Panel("Задержка ACK", INGEST_ALERTS, latency_quantiles("ingest_ack_duration_seconds_bucket"), unit="s",
              thresholds=red_above(0.2)),
        Panel("Чтение тела (без SLO)", INGEST_SETTINGS, latency_quantiles("ingest_body_read_duration_seconds_bucket"),
              unit="s"),
        Panel("Lookup control plane по результату", INGEST_METRICS,
              (q(f"sum by (channel, result) (rate(ingest_cp_lookup_total[{RATE}]))", "{{channel}} {{result}}"),),
              unit="ops"),
        Panel("Ошибки чтения control plane", INGEST_METRICS,
              (q(f"sum by (source) (increase(ingest_cp_read_failures_total[{RATE}]))", "{{source}}"),),
              thresholds=red_above(1)),
        Panel("Отказы поиска по лимиту", INGEST_METRICS,
              (q(f"sum by (kind, scope) (increase(ingest_failed_lookup_refusals_total[{RATE}]))", "{{kind}} {{scope}}"),)),
        Panel("Отказы событий по коду", INGEST_METRICS,
              (q(f"sum by (code) (increase(ingest_event_rejections_total[{RATE}]))", "{{code}}"),)),
        Panel("Потерянный диагностический учёт", INGEST_METRICS,
              (q(f"sum by (reason) (increase(ingest_outcome_dropped_total[{RATE}]))", "{{reason}}"),),
              thresholds=red_above(1)),
        Panel("Возраст flush отчёта приёма и sdk_seen", INGEST_ALERTS,
              (q("time() - ingest_report_last_success_timestamp", "отчёт приёма {{instance}}"),
               q("time() - sdk_seen_last_success_timestamp", "sdk_seen {{instance}}")),
              unit="s", thresholds=red_above(180)),
        Panel("Доля ключей организации", INGEST_ALERTS,
              (q("max(ingest_organizations_key_share_warning)", "организаций выше порога"),
               q("max(ingest_key_share_snapshot_valid_until_timestamp_seconds) - time()", "снимок действителен, с")),
              thresholds=red_above(1)),
        Panel("Соль посетителей", INGEST_ALERTS,
              (q("max(visitor_salt_overdue_seconds)", "просрочка уничтожения"),
               q("max(salt_rotator_next_salt_ready_timestamp_seconds) - time()", "следующая соль готова через")),
              unit="s"),
    ),
)

JOURNAL_DASHBOARD = Dashboard(
    "metrilark-journal",
    "Metrilark · Журнал",
    "Guard, задачи обслуживания и бюджет журнала приёма. Заполнения бюджета и глубины replay как рядов пока нет.",
    (
        Panel("Возраст heartbeat guard", INGEST_ALERTS,
              (q("time() - max(journal_guard_heartbeat_timestamp_seconds)", "heartbeat"),),
              unit="s", thresholds=red_above(30)),
        Panel("Деградация и пустой synchronous_standby_names", INGEST_ALERTS,
              (q("max(journal_guard_degraded)", "деградация"),
               q("max(journal_guard_sync_standby_empty_seconds)", "standby пуст, с")),
              thresholds=red_above(1)),
        Panel("Лидер задач журнала", JOURNAL_0_37,
              (q("max by (task) (journal_task_leader)", "{{task}}"),)),
        Panel("Возраст последнего успеха задачи", JOURNAL_0_37,
              (q("time() - max by (task) (journal_task_last_success_timestamp_seconds)", "{{task}}"),),
              unit="s", thresholds=red_above(900)),
        Panel("События задач: warn и error", RUNBOOKS,
              (q(f'sum by (task, event) (increase(journal_task_events_total{{level=~"warn|error"}}[{RATE}]))',
                 "{{task}} {{event}}"),)),
        Panel("Возраст паузы очистки", RUNBOOKS,
              (q("max(journal_maint_pause_age_seconds)", "пауза"),),
              unit="s", description="Только лидер обновляет; бывший лидер хранит последнее значение.",
              thresholds=((None, "green"), (21600, "orange"), (86400, "red"))),
        Panel("503 бюджета, записи и горизонта журнала", INGEST_ALERTS,
              (q('sum by (reason) (slo:ingest_unavailable_responses:increase1m{reason_group=~"journal_budget|journal_write|horizon"})',
                 "{{reason}}"),)),
        Panel("Sampler: отказ сессии и сбои", INGEST_ALERTS,
              (q("max(budget_sampler_session_refused)", "сессия отклонена"),
               q(f"sum(increase(budget_sampler_quota_mirror_failures_total[{RATE}]))", "сбои зеркала квот"),
               q(f"sum(increase(budget_sampler_quota_window_refresh_failures_total[{RATE}]))", "сбои окна квот")),
              thresholds=red_above(1)),
        Panel("RAID узлов", INGEST_ALERTS,
              (q('node_md_disks{state="failed"}', "сбойные {{instance}} {{device}}"),
               q('node_md_disks_required - ignoring (state) node_md_disks{state="active"}', "не хватает {{instance}} {{device}}")),
              thresholds=red_above(1)),
        Panel("Часы узлов", INGEST_ALERTS,
              (q("abs(node_timex_offset_seconds)", "смещение {{instance}}"),),
              unit="s", thresholds=red_above(0.1)),
    ),
)

PROCESSING_DASHBOARD = Dashboard(
    "metrilark-processing",
    "Metrilark · Обработка",
    "Worker, сверка агрегатов, отчёты и HTTP API.",
    (
        Panel("Отставание processed_until по экземпляру", PROCESSING_ALERTS,
              (q("time() - processing_processed_until_timestamp_seconds", "{{instance}}"),),
              unit="s", thresholds=red_above(60)),
        Panel("Продвижение watermark за минуту", PROCESSING_ALERTS,
              (q("max(processing_processed_until_timestamp_seconds) - max(processing_processed_until_timestamp_seconds offset 1m)",
                 "сдвиг"),),
              unit="s", description="0 дольше минуты — алерт worker_transient_errors."),
        Panel("Расхождения сверки agg_day", PROCESSING_ALERTS,
              (q("increase(agg_day_verify_mismatch_total[1h])", "за 1 ч"),), thresholds=red_above(1)),
        Panel("Отчёты: p95 по классу", COMPLIANCE,
              (q(f"histogram_quantile(0.95, sum by (le, report_class) (rate(report_request_duration_seconds_bucket[{RATE}])))",
                 "{{report_class}}"),),
              unit="s"),
        Panel("Очередь отчётов: ожидание и отказы", COMPLIANCE,
              (q(f"histogram_quantile(0.95, sum by (le) (rate(report_queue_wait_seconds_bucket[{RATE}])))", "ожидание p95, с"),
               q(f"sum(increase(report_queue_rejected_total[{RATE}]))", "отказы 429"))),
        Panel("HTTP API: 5xx по маршруту", SLO,
              (q(f'sum by (route) (rate(http_server_request_duration_seconds_count{{status_class="5xx"}}[{RATE}]))', "{{route}}"),),
              unit="reqps"),
        Panel("HTTP API: p95 по маршруту", SLO,
              (q(f"histogram_quantile(0.95, sum by (le, route) (rate(http_server_request_duration_seconds_bucket[{RATE}])))",
                 "{{route}}"),),
              unit="s"),
        Panel("Письма о квотах: возраст прохода", PROCESSING_ALERTS,
              (q("time() - quota_notice_pass_last_success_timestamp_seconds", "{{instance}}"),),
              unit="s", thresholds=red_above(900)),
        Panel("Ротатор соли: циклы и сбои", PROCESSING_ALERTS,
              (q(f"sum(increase(salt_rotator_cycles_total[{RATE}]))", "циклы"),
               q(f"sum by (reason) (increase(salt_rotator_failures_total[{RATE}]))", "сбой {{reason}}"))),
        Panel("Память worker (RSS)", SLO,
              (q('process_resident_memory_bytes{job="worker"}', "{{instance}}"),),
              unit="bytes", thresholds=red_above(512 * 1024 * 1024 * 0.8)),
    ),
)

BACKUPS_DASHBOARD = Dashboard(
    "metrilark-backups-deletion",
    "Metrilark · Копии и удаление",
    "Архив WAL, копии ClickHouse, ledger, экспорты, удаление, почта и auth. Возраста копии ClickHouse как ряда пока нет.",
    (
        Panel("Архив WAL: ошибки и возраст", BACKUP_ALERTS,
              (q("increase(pg_stat_archiver_failed_count[5m])", "ошибки за 5 мин"),
               q("pg_stat_archiver_last_archive_age", "возраст последнего архива, с")),
              thresholds=red_above(300)),
        Panel("Разрыв архива pgBackRest", BACKUP_ALERTS,
              (q("pgbackrest_repo_archive_gap", "repo{{repo}}"),
               q("pgbackrest_repo_archive_gap_unknown", "не прочитан")),
              thresholds=red_above(1)),
        Panel("shadow/ ClickHouse после FREEZE", BACKUP_ALERTS,
              (q("clickhouse_backup_shadow_bytes", "{{instance}}"),), unit="bytes", thresholds=red_above(1)),
        Panel("Ledger archive: минимальный lock", BACKUP_ALERTS,
              (q("ledger_archive_min_lock_seconds", "lock"),),
              unit="s", thresholds=((None, "red"), (30 * 86400, "green"))),
        Panel("Экспорты: объём бакета", BACKUP_ALERTS,
              (q("max(exports_stored_bytes)", "объём"),), unit="bytes", thresholds=red_above(15e9)),
        Panel("Экспорты: старейший объект без ключа", BACKUP_ALERTS,
              (q("max(exports_keyless_object_oldest_seconds)", "возраст"),), unit="s", thresholds=red_above(172800)),
        Panel("Удаление: алерты runner по коду", BACKUP_ALERTS,
              (q("sum by (code) (increase(deletion_runner_alerts_total[1h]))", "{{code}}"),), thresholds=red_above(1)),
        Panel("Удаление: возраст успеха и отложенное автоудаление", BACKUP_ALERTS,
              (q("time() - max(deletion_runner_last_success_timestamp_seconds)", "с последнего успеха, с"),
               q("max(metrilark_autodelete_deferred)", "отложено"))),
        Panel("Почта: SMTP и suppression", RUNBOOKS,
              (q("sum by (kind) (increase(email_smtp_failures_total[1h]))", "SMTP {{kind}}"),
               q("sum(increase(email_suppression_fuse_tripped_total[1h]))", "предохранитель suppression"),
               q("sum(increase(email_suppression_sync_writes_total[1h]))", "записи suppression"))),
        Panel("Auth: сбои записи", BACKUP_ALERTS,
              (q("sum(increase(auth_login_failure_write_failures_total[1h]))", "неудачные входы"),
               q("sum by (code) (increase(auth_recovery_write_failures_total[1h]))", "восстановление {{code}}"),
               q("sum by (code) (increase(auth_registration_write_failures_total[1h]))", "регистрация {{code}}")),
              thresholds=red_above(1)),
    ),
)

DASHBOARDS = (SLO_DASHBOARD, INGEST_DASHBOARD, JOURNAL_DASHBOARD, PROCESSING_DASHBOARD, BACKUPS_DASHBOARD)
