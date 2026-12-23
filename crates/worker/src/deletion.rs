//! The deletion runner in the worker (4-06 S21, ADR-0007 п. 13): the runner
//! and the mutation queue under the processing leader session the day
//! builder and processing share, `cp_deletion_runner` for the control plane,
//! `journal_maint` for the journal, `maint` for ClickHouse, and the
//! `lifecycle/` copy. The builder loop records every finished cycle on
//! ClickHouse's clock, which verifying waits for (S18).
use metrilark_core::{config::Settings, health::Probe};
use metrilark_processing::deletion::ch::queue::MutationQueue;
use metrilark_processing::deletion::ch::step::ClickHousePurge;
use metrilark_processing::deletion::ch::zombie::ZOMBIE_WAIT;
use metrilark_processing::deletion::ch::{MaintClient, MaintError};
use metrilark_processing::deletion::cycle::{CycleParts, CycleReport, DeletionCycle};
use metrilark_processing::deletion::journal::JournalPurge;
use metrilark_processing::deletion::purge::{ControlPlanePurge, ExportsPurge};
use metrilark_processing::deletion::runner::{Runner, TICK};
use metrilark_processing::deletion::steps::Step;
use metrilark_processing::deletion::verify::journal::JournalMaint;
use metrilark_processing::deletion::verify::{BuilderCycles, Verification};
use metrilark_processing::{
    BuilderCounts, BuilderError, CH_TIMEOUT, DayBuilder, LeaderSession, ScheduledDayBuilder,
    worker_now,
};
use metrilark_server::service;
use metrilark_storage::deletion_runner::RunnerDbError;
use metrilark_storage::deletion_runner::observe::{self, Ages, HoldAges, Snapshot};
use metrilark_storage::export_store::ExportObjects;
use metrilark_storage::lifecycle_copy::S3Copy;
use metrilark_storage::{
    clickhouse,
    postgres::{self, PostgresProbe},
};
use std::future::Future;
use std::sync::Arc;
use tokio::time::MissedTickBehavior;

/// The runner's only control-plane login (ADR-0007; 4-06 S3 grants).
const RUNNER_ROLE: &str = "cp_deletion_runner";

/// What the worker takes from the deletion wiring.
pub struct Deletion {
    pub job: service::Job,
    pub probe: Arc<dyn Probe>,
    pub builder: BuilderClock,
}

/// The services the runner needs besides the worker's shared ones.
pub struct Shared {
    pub leader: LeaderSession,
    pub builder: DayBuilder,
    pub exports: Arc<dyn ExportObjects>,
}

pub fn build(settings: &Settings, shared: Shared) -> Result<Deletion, &'static str> {
    if settings.deletion_runner_db.user != RUNNER_ROLE {
        return Err("deletion_runner_db_user");
    }
    let cp = postgres::lazy_pool(&settings.deletion_runner_db, "deletion_runner_db")
        .map_err(|_| "deletion_runner_db")?;
    // Its own pool: a purge batch must not wait behind the maintenance's.
    let journal = postgres::lazy_pool(&settings.journal_maint_db, "journal_maint_db")
        .map_err(|_| "journal_maint_db")?;
    let maint = MaintClient::new(
        clickhouse::client_with_timeouts_named(
            &settings.clickhouse_maint,
            "clickhouse_maint",
            Some(CH_TIMEOUT),
        )
        .map_err(|_| "clickhouse_maint")?,
    );
    let copy = S3Copy::from_config(&settings.lifecycle_copy, settings.env)?;
    let queue = Arc::new(MutationQueue::new(maint.clone(), ZOMBIE_WAIT));
    let cycles = Arc::new(BuilderCycles::default());
    // Purge order of ADR-0007 п. 13.
    let steps: Vec<Box<dyn Step>> = vec![
        Box::new(JournalPurge::new(cp.clone(), journal.clone())),
        Box::new(ExportsPurge::new(cp.clone(), shared.exports.clone())),
        Box::new(ClickHousePurge::new(queue.clone())),
        Box::new(ControlPlanePurge::new(cp.clone())),
    ];
    let verifier = Verification::new(
        cp.clone(),
        maint.clone(),
        Box::new(JournalMaint::new(journal)),
        shared.exports,
        cycles.clone(),
    );
    let runner = Runner::new(
        cp.clone(),
        Arc::new(copy),
        maint.clone(),
        steps,
        Box::new(verifier),
    );
    let cycle = DeletionCycle::new(CycleParts {
        runner,
        queue,
        leader: shared.leader,
        builder: shared.builder,
        cp: cp.clone(),
    });
    Ok(Deletion {
        job: job(cycle, maint.clone(), cp.clone()),
        probe: Arc::new(PostgresProbe::new("deletion_runner_db", cp)),
        builder: BuilderClock {
            clock: maint,
            cycles,
        },
    })
}

fn job(cycle: DeletionCycle, maint: MaintClient, cp: sqlx::PgPool) -> service::Job {
    Box::new(move |shutdown| {
        Box::pin(async move {
            // Zero until the first good cycle: a runner that never succeeds
            // shows as an old stamp, not as a missing series (4-08 D-6).
            metrics::gauge!("deletion_runner_last_success_timestamp_seconds").set(0.0);
            zero_alert_gauges();
            // A wrong login stops the worker; an unreachable ClickHouse only
            // delays the start, so ops stay up while dependencies are down.
            loop {
                tokio::select! {
                    biased;
                    () = shutdown.clone().requested() => return Ok(()),
                    checked = maint.ensure_maint() => match checked {
                        Ok(()) => break,
                        Err(MaintError::WrongUser) => {
                            tracing::error!(
                                target: "metrilark_worker::deletion",
                                code = "deletion_runner_refused",
                                "deletion runner refused: clickhouse_maint is not the maint login"
                            );
                            return Err(());
                        }
                        Err(error) => {
                            tracing::warn!(
                                target: "metrilark_worker::deletion",
                                code = error.code(),
                                "deletion runner waiting for clickhouse"
                            );
                        }
                    },
                }
                tokio::select! {
                    biased;
                    () = shutdown.clone().requested() => return Ok(()),
                    () = tokio::time::sleep(TICK) => {}
                }
            }
            let mut interval = tokio::time::interval(TICK);
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    () = shutdown.clone().requested() => return Ok(()),
                    _ = interval.tick() => {
                        let now = worker_now();
                        log(&observed_cycle(observe_control_plane(&cp, now), cycle.tick(now)).await);
                    }
                }
            }
        })
    })
}

/// The alert gauges exist from the start, so a rule that reads 0 as quiet
/// never sees a missing series (4-08 D1).
fn zero_alert_gauges() {
    // Counted from 0, so the first failure is an increase.
    metrics::counter!("deletion_observe_failures_total").increment(0);
    metrics::gauge!("registry_copy_outbox_oldest_seconds").set(0.0);
    metrics::gauge!("deletion_fence_overdue_seconds").set(0.0);
    metrics::gauge!("deletion_fence_ack_missing_seconds").set(0.0);
    metrics::gauge!("deletion_acked_unfinished_seconds").set(0.0);
    metrics::gauge!("maintenance_pause_oldest_seconds").set(0.0);
    metrics::gauge!("deletion_mutations_unfinished").set(0.0);
    metrics::gauge!("deletion_windows_missed_consecutive").set(0.0);
    for scope in ["project_org", "user_key"] {
        metrics::gauge!("registry_holds_unconfirmed", "scope" => scope).set(0.0);
        metrics::gauge!("registry_hold_oldest_seconds", "scope" => scope).set(0.0);
    }
}

/// The observation goes first, then the cycle: the pause and the leadership
/// are checked inside the cycle, and a gauge read after them would freeze
/// for as long as a pause stands, which is when `maintenance_pause_stuck`
/// must keep seeing it.
async fn observed_cycle(
    observe: impl Future<Output = ()>,
    cycle: impl Future<Output = CycleReport>,
) -> CycleReport {
    observe.await;
    cycle.await
}

async fn observe_control_plane(cp: &sqlx::PgPool, now: chrono::DateTime<chrono::Utc>) {
    record_observation(observe::read(cp).await, now);
}

/// The `dependency` of the failed-observation line; with the read's own
/// `code` it says which part failed and why. Only keys of `redact::ALLOWED`
/// reach the log intact.
const OBSERVE_DEPENDENCY: &str = "deletion_observe_read";

/// A failed read keeps the last gauge values, so it is counted:
/// `deletion_observe_failing` fires when it fails cycle after cycle and the
/// control-plane gauges can no longer be trusted. The line reuses the
/// catalog's «deletion cycle part failed»; the counter, not the log, is what
/// the alert reads, and the cycle's own failures stay untouched.
fn record_observation(read: Result<Snapshot, RunnerDbError>, now: chrono::DateTime<chrono::Utc>) {
    match read {
        Ok(snapshot) => publish_ages(&snapshot.ages(now)),
        Err(error) => {
            metrics::counter!("deletion_observe_failures_total").increment(1);
            tracing::warn!(
                target: "metrilark_worker::deletion",
                code = error.code(),
                dependency = OBSERVE_DEPENDENCY,
                "deletion cycle part failed"
            );
        }
    }
}

fn publish_ages(ages: &Ages) {
    metrics::gauge!("registry_copy_outbox_oldest_seconds").set(ages.outbox_oldest_seconds);
    metrics::gauge!("deletion_fence_overdue_seconds").set(ages.fence_overdue_seconds);
    metrics::gauge!("deletion_fence_ack_missing_seconds").set(ages.fence_ack_missing_seconds);
    metrics::gauge!("deletion_acked_unfinished_seconds").set(ages.acked_unfinished_seconds);
    metrics::gauge!("maintenance_pause_oldest_seconds").set(ages.pause_oldest_seconds);
    publish_holds("project_org", &ages.project_org);
    publish_holds("user_key", &ages.user_key);
}

fn publish_holds(scope: &'static str, holds: &HoldAges) {
    metrics::gauge!("registry_holds_unconfirmed", "scope" => scope).set(holds.unconfirmed as f64);
    metrics::gauge!("registry_hold_oldest_seconds", "scope" => scope).set(holds.oldest_seconds);
}

/// K-5 (4-08): every alert and failure is a line with its code, and an alert
/// is also counted by code in `deletion_runner_alerts_total`. A cycle in
/// which the runner led and no part failed stamps the success gauge.
fn log(report: &CycleReport) {
    record(report);
    for (code, job) in report.alerts() {
        // A string, not `display`: the safe layer blanks every formatted field.
        let job = job.map(|job| job.to_string());
        tracing::warn!(
            target: "metrilark_worker::deletion",
            code = *code,
            deletion_job_id = job.as_deref(),
            "deletion runner alert"
        );
    }
    for code in &report.failures {
        tracing::warn!(
            target: "metrilark_worker::deletion",
            code = *code,
            "deletion cycle part failed"
        );
    }
    log_exhausted_retries(report);
}

/// Stable code of the daily try of a job out of attempts (stage 5, P2).
const EXHAUSTED_RETRY: &str = "deletion_job_exhausted_retry";

/// The daily try of a job out of attempts, so the retry is visible on a
/// stand (stage-4 gate). Job id, kind and count only: the stored failure
/// time is in `deletion_job.last_failed_at`, not in the log.
fn log_exhausted_retries(report: &CycleReport) {
    let Some(runner) = report.runner.as_ref() else {
        return;
    };
    for retry in &runner.exhausted_retries {
        tracing::warn!(
            target: "metrilark_worker::deletion",
            code = EXHAUSTED_RETRY,
            deletion_job_id = retry.job.to_string().as_str(),
            deletion_kind = retry.kind.as_str(),
            deletion_attempts = retry.attempts,
            "deletion job out of attempts retried"
        );
    }
}

fn record(report: &CycleReport) {
    for (code, _) in report.alerts() {
        metrics::counter!("deletion_runner_alerts_total", "code" => *code).increment(1);
    }
    record_queue(report);
    let led = report
        .runner
        .as_ref()
        .is_some_and(|runner| !runner.paused && !runner.contended);
    if led && report.failures.is_empty() {
        metrics::gauge!("deletion_runner_last_success_timestamp_seconds")
            .set(chrono::Utc::now().timestamp() as f64);
    }
}

/// The queue's three series. Another process leading, or a pause, means this
/// one issues nothing: both gauges read 0. A queue part that failed leaves
/// them as they were, so an intermittent ClickHouse failure cannot hide an
/// unfinished mutation or a missed window kept in memory.
fn record_queue(report: &CycleReport) {
    let stood_down = report
        .runner
        .as_ref()
        .is_some_and(|runner| runner.paused || runner.contended);
    let queue = match (&report.queue, stood_down) {
        (Some(queue), _) => Some(queue),
        (None, true) => None,
        (None, false) => return,
    };
    let killed = queue.map_or(0, |queue| queue.killed.len());
    if killed > 0 {
        metrics::counter!("deletion_mutations_killed_total").increment(killed as u64);
    }
    metrics::gauge!("deletion_mutations_unfinished")
        .set(queue.map_or(0, |queue| queue.unfinished) as f64);
    metrics::gauge!("deletion_windows_missed_consecutive")
        .set(queue.map_or(0, |queue| queue.windows_missed) as f64);
}

/// The builder loop's half of S18: a pass that ran (not paused, not
/// contended) is a finished cycle started at ClickHouse's time before it.
#[derive(Debug, Clone)]
pub struct BuilderClock {
    clock: MaintClient,
    cycles: Arc<BuilderCycles>,
}

impl BuilderClock {
    pub async fn run(&self, builder: &ScheduledDayBuilder) -> Result<BuilderCounts, BuilderError> {
        let started = self.clock.now().await;
        let counts = builder.run_due().await?;
        if counts.paused || counts.leader_contended {
            return Ok(counts);
        }
        match started {
            Ok(started) => self.cycles.finished(started),
            // Verifying waits for a later cycle; nothing else depends on it.
            Err(error) => tracing::warn!(
                target: "metrilark_worker::builder",
                code = error.code(),
                "builder cycle not recorded: clickhouse clock unavailable"
            ),
        }
        Ok(counts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_processing::deletion::ch::mutation::{MaintTable, Mutation};
    use metrilark_processing::deletion::ch::queue::QueueReport;
    use metrilark_processing::deletion::runner::{ExhaustedRetry, TickReport};
    use metrilark_storage::deletion_runner::jobs::JobKind;
    use metrilark_storage::deletion_runner::observe::Snapshot;
    use metrilark_testkit::recorder::Recorded;
    use std::sync::Mutex;

    const STAMP: &str = "deletion_runner_last_success_timestamp_seconds";

    fn led(alerts: Vec<(&'static str, Option<uuid::Uuid>)>) -> CycleReport {
        CycleReport {
            runner: Some(TickReport {
                alerts,
                ..TickReport::default()
            }),
            ..CycleReport::default()
        }
    }

    #[test]
    fn each_alert_is_counted_by_its_code() {
        let recorded = Recorded::default();
        metrics::with_local_recorder(&recorded, || {
            log(&led(vec![
                ("fence_copy_missing", None),
                ("fence_copy_missing", Some(uuid::Uuid::nil())),
                ("deletion_job_attempts_exhausted", None),
            ]));
        });
        let series = |code: &str| format!("deletion_runner_alerts_total{{code=\"{code}\"}}");
        assert_eq!(recorded.counter(&series("fence_copy_missing")), 2);
        assert_eq!(
            recorded.counter(&series("deletion_job_attempts_exhausted")),
            1
        );
    }

    #[test]
    fn the_success_stamp_moves_only_on_a_clean_led_cycle() {
        let recorded = Recorded::default();
        metrics::with_local_recorder(&recorded, || {
            let mut paused = led(Vec::new());
            paused.runner.as_mut().expect("runner").paused = true;
            log(&paused);
            let mut contended = led(Vec::new());
            contended.runner.as_mut().expect("runner").contended = true;
            log(&contended);
            let mut failed = led(Vec::new());
            failed.failures.push("deletion_queue_failed");
            log(&failed);
            log(&CycleReport::default());
        });
        assert_eq!(recorded.gauge(STAMP), None);
        metrics::with_local_recorder(&recorded, || log(&led(Vec::new())));
        assert!(recorded.gauge(STAMP).is_some_and(|stamp| stamp > 1.0e9));
    }

    fn queue(killed: usize, unfinished: usize, windows_missed: u32) -> CycleReport {
        let mutation = |n: usize| Mutation {
            table: MaintTable::Visits,
            id: format!("mutation_{n}"),
        };
        CycleReport {
            queue: Some(QueueReport {
                killed: (0..killed).map(mutation).collect(),
                unfinished,
                windows_missed,
                ..QueueReport::default()
            }),
            ..CycleReport::default()
        }
    }

    #[test]
    fn killed_mutations_are_counted_and_none_leaves_no_series() {
        let recorded = Recorded::default();
        metrics::with_local_recorder(&recorded, || {
            record(&queue(0, 0, 0));
        });
        assert_eq!(recorded.counter("deletion_mutations_killed_total"), 0);
        metrics::with_local_recorder(&recorded, || {
            record(&queue(2, 3, 0));
            record(&queue(1, 1, 0));
        });
        assert_eq!(recorded.counter("deletion_mutations_killed_total"), 3);
    }

    fn stood_down(paused: bool, contended: bool) -> CycleReport {
        CycleReport {
            runner: Some(TickReport {
                paused,
                contended,
                ..TickReport::default()
            }),
            ..CycleReport::default()
        }
    }

    fn queue_gauges(recorded: &Recorded) -> (Option<f64>, Option<f64>) {
        (
            recorded.gauge("deletion_mutations_unfinished"),
            recorded.gauge("deletion_windows_missed_consecutive"),
        )
    }

    #[test]
    fn queue_gauges_follow_the_queue_and_read_zero_when_paused_or_not_leading() {
        let recorded = Recorded::default();
        metrics::with_local_recorder(&recorded, || record(&queue(0, 4, 2)));
        assert_eq!(queue_gauges(&recorded), (Some(4.0), Some(2.0)));
        metrics::with_local_recorder(&recorded, || record(&stood_down(true, false)));
        assert_eq!(queue_gauges(&recorded), (Some(0.0), Some(0.0)));
        metrics::with_local_recorder(&recorded, || record(&queue(0, 3, 1)));
        metrics::with_local_recorder(&recorded, || record(&stood_down(false, true)));
        assert_eq!(queue_gauges(&recorded), (Some(0.0), Some(0.0)));
    }

    #[test]
    fn a_failed_queue_part_keeps_the_last_queue_gauges() {
        let recorded = Recorded::default();
        metrics::with_local_recorder(&recorded, || record(&queue(0, 4, 2)));
        // The queue errored: the runner led, no queue report.
        let mut failed = led(Vec::new());
        failed.failures.push("deletion_queue_failed");
        metrics::with_local_recorder(&recorded, || record(&failed));
        assert_eq!(queue_gauges(&recorded), (Some(4.0), Some(2.0)));
        // The leader turn itself failed: no runner report either.
        let mut no_turn = CycleReport::default();
        no_turn.failures.push("deletion_runner_journal");
        metrics::with_local_recorder(&recorded, || record(&no_turn));
        assert_eq!(queue_gauges(&recorded), (Some(4.0), Some(2.0)));
    }

    #[test]
    fn the_failed_observation_line_survives_redaction() {
        let line = serde_json::json!({
            "code": RunnerDbError::UnknownValue.code(),
            "dependency": OBSERVE_DEPENDENCY,
            "message": "deletion cycle part failed",
        })
        .to_string();
        let kept: serde_json::Value =
            serde_json::from_str(&metrilark_core::telemetry::redact::redact_json_line(&line))
                .expect("json");
        assert_eq!(kept["code"], "deletion_runner_unknown_value");
        assert_eq!(kept["dependency"], OBSERVE_DEPENDENCY);
    }

    /// What the production subscriber prints, redaction included.
    #[derive(Clone, Default)]
    struct Printed(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Printed {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("buffer").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn printed_lines(emit: impl FnOnce()) -> Vec<serde_json::Value> {
        use metrilark_core::telemetry::{LogFormat, subscriber};
        let sink = Printed::default();
        let writer = sink.clone();
        let subscriber =
            subscriber(LogFormat::Json, Some("trace"), move || writer.clone()).expect("subscriber");
        tracing::subscriber::with_default(subscriber, emit);
        let text = String::from_utf8(sink.0.lock().expect("buffer").clone()).expect("utf8");
        text.lines()
            .map(|line| serde_json::from_str(line).expect("json line"))
            .collect()
    }

    #[test]
    fn the_exhausted_retry_line_keeps_its_code_message_and_job_fields() {
        let job = uuid::Uuid::new_v4();
        let report = CycleReport {
            runner: Some(TickReport {
                exhausted_retries: vec![ExhaustedRetry {
                    job,
                    kind: JobKind::Project,
                    attempts: 6,
                    last_failed_at: Some(chrono::Utc::now()),
                }],
                ..TickReport::default()
            }),
            ..CycleReport::default()
        };
        let lines = printed_lines(|| log_exhausted_retries(&report));
        assert_eq!(lines.len(), 1, "{lines:?}");
        let line = &lines[0];
        assert_eq!(line["code"], EXHAUSTED_RETRY, "{line}");
        assert_eq!(line["message"], "deletion job out of attempts retried");
        assert_eq!(line["deletion_job_id"], job.to_string(), "{line}");
        assert_eq!(line["deletion_kind"], "project", "{line}");
        assert_eq!(line["deletion_attempts"], 6, "{line}");
        assert!(line.get("last_failed_at").is_none(), "{line}");
    }

    #[test]
    fn the_alert_line_keeps_its_job_id() {
        let job = uuid::Uuid::new_v4();
        let report = led(vec![("deletion_job_attempts_exhausted", Some(job))]);
        let lines = printed_lines(|| log(&report));
        let alert = lines
            .iter()
            .find(|line| line["message"] == "deletion runner alert")
            .expect("alert line");
        assert_eq!(alert["deletion_job_id"], job.to_string(), "{alert}");
    }

    #[test]
    fn a_failed_observation_is_counted_and_keeps_the_gauges() {
        let recorded = Recorded::default();
        let now = chrono::Utc::now();
        metrics::with_local_recorder(&recorded, || {
            zero_alert_gauges();
            publish_ages(&Ages {
                outbox_oldest_seconds: 90.0,
                ..Snapshot::default().ages(now)
            });
            record_observation(Err(RunnerDbError::UnknownValue), now);
            record_observation(Err(RunnerDbError::UnknownValue), now);
        });
        assert_eq!(recorded.counter("deletion_observe_failures_total"), 2);
        assert_eq!(
            recorded.gauge("registry_copy_outbox_oldest_seconds"),
            Some(90.0)
        );
        metrics::with_local_recorder(&recorded, || {
            record_observation(Ok(Snapshot::default()), now);
        });
        assert_eq!(recorded.counter("deletion_observe_failures_total"), 2);
        assert_eq!(
            recorded.gauge("registry_copy_outbox_oldest_seconds"),
            Some(0.0)
        );
    }

    #[tokio::test]
    async fn the_observation_runs_before_the_cycle_that_checks_pause_and_leadership() {
        let order = Mutex::new(Vec::new());
        let report = observed_cycle(async { order.lock().unwrap().push("observe") }, async {
            order.lock().unwrap().push("cycle");
            CycleReport::default()
        })
        .await;
        assert!(report.runner.is_none());
        assert_eq!(*order.lock().unwrap(), ["observe", "cycle"]);
    }

    #[test]
    fn ages_become_labelled_gauges() {
        let recorded = Recorded::default();
        let ages = Snapshot::default().ages(chrono::Utc::now());
        metrics::with_local_recorder(&recorded, || {
            zero_alert_gauges();
            publish_ages(&Ages {
                outbox_oldest_seconds: 301.0,
                user_key: HoldAges {
                    unconfirmed: 1,
                    oldest_seconds: 90_000.0,
                },
                ..ages
            });
        });
        assert_eq!(
            recorded.gauge("registry_copy_outbox_oldest_seconds"),
            Some(301.0)
        );
        assert_eq!(
            recorded.gauge("registry_hold_oldest_seconds{scope=\"user_key\"}"),
            Some(90_000.0)
        );
        assert_eq!(
            recorded.gauge("registry_holds_unconfirmed{scope=\"project_org\"}"),
            Some(0.0)
        );
    }
}
