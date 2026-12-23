//! Background janitor, CP night retention under `cp_collector`, registry jobs
//! (3-02 S6), the day builder under the processing leader lock (3-02 S7), the
//! journal maintenance (cleanup, then the partition lifecycle; ADR-0001 §9),
//! the processing cycle (3-02 S5), the deletion runner (4-06 S21), and the
//! salt rotator when started as `salt-rotator`. Auth master keys, peppers
//! and SMTP are API-only.
mod deletion;
mod exports;
mod ledger_archive;

use metrilark_core::{
    config::{JournalMaintSettings, LocalSlots, RoundsMode, RoundsRefused, Settings},
    health::Probe,
};
use metrilark_ingestion::journal_lifecycle::{
    JournalActiveSlot, LifecyclePools, LifecycleTimings, NodeAwareActor, PeerWorker, ReadbackActor,
    SocketActor,
};
use metrilark_ingestion::journal_readback::NodeSlot;
use metrilark_ingestion::journal_runtime::{self, Maintenance, Rounds};
use metrilark_ingestion::salt::{CycleError, CycleOutcome, Rotator};
use metrilark_metering::{LedgerJob, ReconcileJob};
use metrilark_processing::job::{STOP_REPORT_HOLD, report_startup_refusal};
use metrilark_processing::write::AnalyticsWriter;
use metrilark_processing::{
    BatchProfile, CH_TIMEOUT, CycleAlive, CycleAliveProbe, DayBuilder, LeaderSession,
    NightlyRetention, ProcessingJob, RegistryCache, RegistryJobs, RetentionJob,
    ScheduledDayBuilder, ScheduledRegistryJobs, check_or_plan_rollback,
};
use metrilark_server::service::{self, Components, Spec};
use metrilark_storage::{
    clickhouse::{self, ClickHouseProbe},
    janitor::PgJanitor,
    postgres::{self, PostgresProbe},
};
use std::{process::ExitCode, sync::Arc, time::Duration};
use tokio::time::MissedTickBehavior;

/// A refused processing start reports `system_invariant` and waits the report
/// hold before the process ends. Nothing is open yet: the pools are lazy and
/// the leader session is taken by the first cycle. A shutdown ends the wait.
async fn refuse_start<S>(hold: Duration, mut shutdown: S)
where
    S: std::future::Future<Output = ()> + Unpin,
{
    report_startup_refusal(hold, &mut shutdown).await;
}

fn main() -> ExitCode {
    service::run(if started_as_salt_rotator() {
        Spec {
            name: "salt-rotator",
            version: env!("CARGO_PKG_VERSION"),
            build: salt_build,
            ops_addr: |s| s.salt_rotator.ops_listen_addr,
        }
    } else {
        Spec {
            name: "worker",
            version: env!("CARGO_PKG_VERSION"),
            build,
            ops_addr: |s| s.worker.ops_listen_addr,
        }
    })
}

/// The salt rotator is this binary under another name: a service of its own,
/// so that the pause and the restore steps that stop the worker do not stop
/// it (ADR-0005 §3).
fn started_as_salt_rotator() -> bool {
    std::env::args().next().is_some_and(|path| {
        std::path::Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            == Some("salt-rotator")
    })
}

/// A failed cycle can leave salt in the table past its day, so it is never
/// silent. The counters are kept by the cycle itself.
fn report(outcome: Result<CycleOutcome, CycleError>) {
    if let Err(error) = outcome {
        tracing::warn!(
            target: "metrilark_worker::salt",
            code = "salt_rotator_cycle_failed",
            reason = error.reason.code(),
            sqlstate = error.sqlstate.as_deref(),
            "salt rotator cycle failed"
        );
    }
}

fn salt_build(settings: &Settings) -> Result<Components, &'static str> {
    let pool = postgres::lazy_pool(&settings.control_db, "control_db").map_err(|_| "control_db")?;
    let probes: Vec<Arc<dyn Probe>> =
        vec![Arc::new(PostgresProbe::new("control_db", pool.clone()))];
    let job: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            let mut rotator = Rotator::new(pool);
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                tokio::select! {
                    biased;
                    () = shutdown.clone().requested() => return Ok(()),
                    _ = interval.tick() => report(rotator.cycle().await),
                }
            }
        })
    });
    Ok(Components {
        probes,
        public: None,
        routes: Vec::new(),
        jobs: vec![job],
        post_drain_jobs: Vec::new(),
    })
}

/// The only login of the journal maintenance (ADR-0001 §12).
const JOURNAL_MAINT_ROLE: &str = "journal_maint";
/// Journal consumer (ADR-0001 §8, §12). Never the writer's `journal_db`.
const JOURNAL_WORKER_ROLE: &str = "worker_reader";
/// Ledger journal reader (ADR-0001 §12). Never the writer's `journal_db`.
const JOURNAL_LEDGER_ROLE: &str = "ledger_journal";
/// Control-plane usage ledger writer (metering.md).
const LEDGER_WRITER_ROLE: &str = "ledger_writer";

/// Cleanup and the partition lifecycle of the journal. A worker without them
/// looks healthy while the leaves ahead run out in 72 hours, so a mode that
/// cannot be served stops the whole worker at start.
fn journal_maint_job(settings: &Settings) -> Result<service::Job, &'static str> {
    let mode = journal_mode(settings)?;
    let primary = postgres::connect_options(&settings.journal_maint_db, "journal_maint_db")
        .map_err(|_| "journal_maint_db")?;
    let standby = postgres::connect_options(
        &settings.journal_maint_standby_db,
        "journal_maint_standby_db",
    )
    .map_err(|_| "journal_maint_standby_db")?;
    let on_primary = || {
        journal_runtime::dedicated_pool(
            primary.clone(),
            settings.journal_maint_db.acquire_timeout(),
        )
    };
    let lifecycle_primary = on_primary();
    let rounds = match mode {
        RoundsMode::ForwardOnly => Rounds::ForwardOnly,
        RoundsMode::Enabled => node_aware_rounds(settings, lifecycle_primary.clone())?,
    };
    let parts = Maintenance {
        cleanup: on_primary(),
        lifecycle: LifecyclePools {
            primary: lifecycle_primary,
            detach: on_primary(),
            standby: journal_runtime::dedicated_pool(
                standby,
                settings.journal_maint_standby_db.acquire_timeout(),
            ),
        },
        rounds,
        timings: LifecycleTimings::from_environment()?,
    };
    Ok(Box::new(move |shutdown| {
        Box::pin(journal_runtime::maintenance(parts, async move {
            shutdown.requested().await;
            "shutdown"
        }))
    }))
}

/// The journal mode, its start-up warning and the maintenance logins.
fn journal_mode(settings: &Settings) -> Result<RoundsMode, &'static str> {
    let mode = settings
        .journal_maint
        .rounds(settings.env)
        .map_err(RoundsRefused::code)?;
    if JournalMaintSettings::forward_only_is_temporary(mode, settings.env) {
        // staging-local only (4-14 S4): the stand's services run on the host,
        // where no actor reaches a slot container (4-07 S19b). staging-smoke
        // requires this line; it goes away with the stand's container worker.
        tracing::warn!(
            target: "metrilark_worker::journal",
            code = "journal_maint_forward_only_temporary",
            "journal maintenance runs forward_only in staging-local: a temporary allowance until the stand runs its worker in the slot containers (4-14)"
        );
    }
    // Every grant of the maintenance belongs to one role; another name could
    // only fail on its first statement, after the worker reported a start.
    if settings.journal_maint_db.user != JOURNAL_MAINT_ROLE {
        return Err("journal_maint_db_user");
    }
    if settings.journal_maint_standby_db.user != JOURNAL_MAINT_ROLE {
        return Err("journal_maint_standby_db_user");
    }
    Ok(mode)
}

/// `enabled` (4-07 S19b): the fixed local actor for the slots this host
/// carries; a phase of the other slot is left to that host's own worker.
/// Which role a slot plays is the journal's `active_slot`, read per call.
fn node_aware_rounds(settings: &Settings, primary: sqlx::PgPool) -> Result<Rounds, &'static str> {
    let local_slots = match settings.journal_maint.local_slots {
        Some(LocalSlots::SlotA) => vec![NodeSlot::A],
        Some(LocalSlots::SlotB) => vec![NodeSlot::B],
        Some(LocalSlots::Both) => vec![NodeSlot::A, NodeSlot::B],
        None => return Err("journal_maint_local_slots_missing"),
    };
    let actor: Arc<dyn ReadbackActor> = Arc::new(NodeAwareActor::new(
        local_slots,
        Arc::new(JournalActiveSlot(primary)),
        Arc::new(SocketActor::default()),
        Arc::new(PeerWorker),
    ));
    Ok(Rounds::Enabled {
        primary: actor.clone(),
        standby: actor,
    })
}

/// Control-plane night retention (3-01) and deletion-registry reads (3-02 S5).
/// One pool (Q5); registry snapshot uses a short statement_timeout inside the query.
const COLLECTOR_ROLE: &str = "cp_collector";

type CollectorParts = (
    NightlyRetention,
    RegistryCache,
    ScheduledRegistryJobs,
    ScheduledDayBuilder,
    Arc<dyn Probe>,
);

fn collector_components(
    settings: &Settings,
    ch: clickhouse::AnalyticsHttp,
    builder_ch: clickhouse::AnalyticsHttp,
    leader: LeaderSession,
) -> Result<CollectorParts, &'static str> {
    if settings.collector_db.user != COLLECTOR_ROLE {
        return Err("collector_db_user");
    }
    let pool =
        postgres::lazy_pool(&settings.collector_db, "collector_db").map_err(|_| "collector_db")?;
    let probe = Arc::new(PostgresProbe::new("collector_db", pool.clone())) as Arc<dyn Probe>;
    let retention = NightlyRetention::new(RetentionJob::new(pool.clone()));
    let registry = RegistryCache::new(pool.clone());
    let registry_jobs = ScheduledRegistryJobs::new(RegistryJobs::new(pool.clone(), ch));
    let day_builder = ScheduledDayBuilder::new(DayBuilder::new(
        builder_ch,
        pool,
        leader,
        settings.processing.stream.clone(),
    ));
    Ok((retention, registry, registry_jobs, day_builder, probe))
}

fn build(settings: &Settings) -> Result<Components, &'static str> {
    // 3-02 S1: the consumer section must name worker_reader before anything binds.
    if settings.journal_worker_db.user != JOURNAL_WORKER_ROLE {
        return Err("journal_worker_db_user");
    }
    if settings.journal_ledger_db.user != JOURNAL_LEDGER_ROLE {
        return Err("journal_ledger_db_user");
    }
    if settings.ledger_db.user != LEDGER_WRITER_ROLE {
        return Err("ledger_db_user");
    }
    let profile = BatchProfile::from(&settings.processing)
        .validated()
        .map_err(|_| "processing")?;
    let journal_worker = postgres::lazy_pool(&settings.journal_worker_db, "journal_worker_db")
        .map_err(|_| "journal_worker_db")?;
    let journal_ledger = postgres::lazy_pool(&settings.journal_ledger_db, "journal_ledger_db")
        .map_err(|_| "journal_ledger_db")?;
    let ledger_control =
        postgres::lazy_pool(&settings.ledger_db, "ledger_db").map_err(|_| "ledger_db")?;
    let journal_worker_probe = Arc::new(PostgresProbe::new(
        "journal_worker_db",
        journal_worker.clone(),
    )) as Arc<dyn Probe>;
    let journal_ledger_probe = Arc::new(PostgresProbe::new(
        "journal_ledger_db",
        journal_ledger.clone(),
    )) as Arc<dyn Probe>;
    let ledger_probe =
        Arc::new(PostgresProbe::new("ledger_db", ledger_control.clone())) as Arc<dyn Probe>;

    // #10: ch_timeout_ms → Client receive_timeout / send_timeout.
    let ch_client =
        clickhouse::client_with_timeouts(&settings.clickhouse, Some(profile.ch_timeout))
            .map_err(|_| "clickhouse")?;
    // Startup: mapping_v + unclean (blocking the process at build is sync;
    // refuse via a one-shot runtime check inside the job before the first cycle).
    let startup_client = ch_client.clone();
    let startup_stream = settings.processing.stream.clone();

    let journal_maint = journal_maint_job(settings)?;
    let export_store = Arc::new(exports::bucket(settings)?);
    let janitor = PgJanitor::new(&settings.control_db)
        .map_err(|_| "janitor_primary")?
        .with_exports(export_store.clone());
    if settings.clickhouse_builder.user != "builder" {
        return Err("clickhouse_builder_user");
    }
    let builder_ch = clickhouse::client_with_timeouts_named(
        &settings.clickhouse_builder,
        "clickhouse_builder",
        Some(profile.ch_timeout),
    )
    .map_err(|_| "clickhouse_builder")?;
    // One leader session for processing and the day builder (review 3-07 M3).
    let leader = LeaderSession::new(journal_worker.clone());
    let (retention, registry, registry_jobs, day_builder, collector_probe) =
        collector_components(settings, ch_client.clone(), builder_ch, leader.clone())?;
    let deletion = deletion::build(
        settings,
        deletion::Shared {
            leader: leader.clone(),
            builder: day_builder.job().clone(),
            exports: export_store,
        },
    )?;
    let builder_clock = deletion.builder;

    let cycle_alive = Arc::new(CycleAlive::new());
    // Q7: readiness depends on "cycle alive" together with journal_worker_db.
    let cycle_probe = Arc::new(CycleAliveProbe::new(
        cycle_alive.clone(),
        Duration::from_secs(120),
    )) as Arc<dyn Probe>;

    let writer = AnalyticsWriter::new(ch_client.clone());
    let reconcile_ch = ch_client.clone();
    let processing = ProcessingJob {
        leader,
        writer,
        registry,
        profile,
        stream: settings.processing.stream.clone(),
        alive: cycle_alive,
        cycle_interval: Duration::from_secs(2),
    };

    let probes: Vec<Arc<dyn Probe>> = vec![
        Arc::new(PostgresProbe::new(
            "journal_maint_db",
            postgres::lazy_pool(&settings.journal_maint_db, "journal_maint_db")
                .map_err(|_| "journal_maint_db")?,
        )),
        journal_worker_probe,
        journal_ledger_probe,
        ledger_probe,
        Arc::new(janitor.probe()),
        collector_probe,
        deletion.probe,
        Arc::new(ClickHouseProbe::new(ch_client)),
        cycle_probe,
    ];
    let janitor_job: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            let mut gauges = exports::Gauges::default();
            loop {
                tokio::select! {
                    biased;
                    ()=shutdown.clone().requested()=>return Ok(()),
                    _=interval.tick()=>{
                        if janitor.run_due().await.is_err(){tracing::warn!(target: "metrilark_worker::auth", code="auth_janitor_failed","auth janitor failed");}
                        gauges.refresh(&janitor).await;
                    },
                }
            }
        })
    });
    let retention_loop: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                tokio::select! {
                    biased;
                    ()=shutdown.clone().requested()=>return Ok(()),
                    _=interval.tick()=>{
                        if retention.run_due().await.is_err() {
                            tracing::warn!(
                                target: "metrilark_worker::retention",
                                code = "retention_job_failed",
                                "retention job failed"
                            );
                        }
                    },
                }
            }
        })
    });
    let registry_loop: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            // Inside the job, so the recorder is installed. The first pass runs
            // at once (the interval ticks immediately), so the 0 is rarely
            // scraped before the first drop: the alert keeps a born branch.
            metrilark_processing::zero_unknown_project_series();
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                tokio::select! {
                    biased;
                    () = shutdown.clone().requested() => return Ok(()),
                    _ = interval.tick() => {
                        if registry_jobs.run_due().await.is_err() {
                            tracing::warn!(
                                target: "metrilark_worker::registry_jobs",
                                code = "registry_jobs_failed",
                                "registry jobs failed"
                            );
                        }
                    },
                }
            }
        })
    });
    let builder_loop: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            // No catch-up burst: a second pass in the same minute is skipped
            // by the schedule and must not count as a cycle for verifying.
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    () = shutdown.clone().requested() => return Ok(()),
                    _ = interval.tick() => {
                        if builder_clock.run(&day_builder).await.is_err() {
                            tracing::warn!(
                                target: "metrilark_worker::builder",
                                code = "builder_job_failed",
                                "builder job failed"
                            );
                        }
                    },
                }
            }
        })
    });
    let ledger_archive = ledger_archive::job(settings, ledger_control.clone())?;
    let ledger_job = LedgerJob::new(
        journal_ledger.clone(),
        ledger_control.clone(),
        Duration::from_secs(2),
    );
    let ledger_loop: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            let shutdown = shutdown.clone();
            ledger_job
                .run(async move {
                    shutdown.requested().await;
                })
                .await
                .map_err(|error| {
                    tracing::error!(
                        target: "metrilark_worker::ledger",
                        code = "ledger_job_stopped",
                        ?error,
                        "ledger job stopped"
                    );
                })
        })
    });
    // Daily reconcile + window-close backfill (in-process daily leadership).
    let reconcile_job = ReconcileJob::new(journal_ledger, ledger_control, Duration::from_secs(60));
    let reconcile_loop: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            let shutdown = shutdown.clone();
            // Production env set is loaded once per reconcile pass inside ReconcileJob.
            let fetch_ch = |organization_id, from_hour, to_hour, envs: &[_]| {
                let ch = reconcile_ch.clone();
                let envs = envs.to_vec();
                async move {
                    metrilark_storage::reconcile_ch::fetch_billable_hourly(
                        &ch,
                        organization_id,
                        from_hour,
                        to_hour,
                        &envs,
                    )
                    .await
                }
            };
            reconcile_job
                .run_loop(
                    async move {
                        shutdown.requested().await;
                    },
                    fetch_ch,
                )
                .await
                .map_err(|error| {
                    tracing::error!(
                        target: "metrilark_worker::ledger",
                        code = "ledger_reconcile_stopped",
                        ?error,
                        "ledger reconcile job stopped"
                    );
                })
        })
    });
    let processing_loop: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            // Mapping_v / unclean refuse once ClickHouse answers. Unreachable CH
            // retries so ops stay up while dependencies are down (process tests).
            loop {
                tokio::select! {
                    biased;
                    () = shutdown.clone().requested() => return Ok(()),
                    result = check_or_plan_rollback(&startup_client, &startup_stream) => {
                        match result {
                            Ok(_) => break,
                            Err(metrilark_processing::StartupError::Unclean { .. }) => {
                                // ADR-0006 §2/§10 step 4 requires rolling journal_cursor
                                // back under the processing leader lock. worker_reader has
                                // no rewind helper (commit_processing refuses regress;
                                // direct UPDATE is failover-only, ticket 4-07). Refuse
                                // rather than invent a mechanism — see fix report options.
                                tracing::error!(
                                    target: "metrilark_worker::processing",
                                    code = "processing_startup_refused",
                                    reason = "unclean_rollback_helper_unavailable",
                                    "processing startup refused"
                                );
                                refuse_start(STOP_REPORT_HOLD, Box::pin(shutdown.clone().requested())).await;
                                return Err(());
                            }
                            Err(
                                metrilark_processing::StartupError::MappingTooNew { .. }
                                | metrilark_processing::StartupError::Checkpoint(_),
                            ) => {
                                tracing::error!(
                                    target: "metrilark_worker::processing",
                                    code = "processing_startup_refused",
                                    "processing startup refused"
                                );
                                refuse_start(STOP_REPORT_HOLD, Box::pin(shutdown.clone().requested())).await;
                                return Err(());
                            }
                            Err(_) => {
                                tracing::warn!(
                                    target: "metrilark_worker::processing",
                                    code = "processing_startup_waiting",
                                    "processing startup waiting for clickhouse"
                                );
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                        }
                    }
                }
            }
            debug_assert_eq!(profile.ch_timeout, CH_TIMEOUT);
            let shutdown = shutdown.clone();
            processing
                .run(async move {
                    shutdown.requested().await;
                })
                .await
                .map_err(|_error| {
                    tracing::error!(
                        target: "metrilark_worker::processing",
                        code = "processing_job_stopped",
                        "processing job stopped"
                    );
                })
        })
    });
    let mut jobs = vec![
        janitor_job,
        retention_loop,
        registry_loop,
        builder_loop,
        journal_maint,
        ledger_loop,
        reconcile_loop,
        processing_loop,
        deletion.job,
    ];
    jobs.extend(ledger_archive);
    Ok(Components {
        probes,
        public: None,
        routes: Vec::new(),
        jobs,
        post_drain_jobs: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refused_start_does_not_wait_when_shutdown_is_requested() {
        let started = std::time::Instant::now();
        refuse_start(Duration::from_secs(60), std::future::ready(())).await;
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn refused_start_with_zero_hold_returns_at_once() {
        let started = std::time::Instant::now();
        refuse_start(Duration::ZERO, std::future::pending::<()>()).await;
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
