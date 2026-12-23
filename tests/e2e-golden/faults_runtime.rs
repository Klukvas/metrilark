//! ADR-0006 «Проверка» (3-07 S5): the injections that need the ClickHouse
//! runtime, on the product paths that exist. What needs a runtime of 4-06 or
//! 4-07 is a named NOT_TESTED row with its reason and owner ([`NOT_TESTED`]).
//!
//! - п. 3, restart: in [`RESTART_CASE`] the first catch-up writes its packet
//!   to ClickHouse again and again (`durable_ch_before_cas`, no CAS); after
//!   the first packet is written the server is restarted with
//!   `docker restart -t 0`. The write must fail as a
//!   temporary error (packet retry, no quarantine), the journal cursor must
//!   not move, the startup gate must find ClickHouse clean afterwards, and the
//!   case's golden reports, usage and raw membership judge the rest;
//! - п. 3, power loss, and п. 6, a copy whose checkpoint is ahead of raw:
//!   after every comparison of [`POWER_LOSS_CASE`], every raw part written
//!   after the overlap checkpoint (newest `written_at` − 10 min) is torn on
//!   disk and the server restarted. ClickHouse detaches them as
//!   broken, the product startup gate refuses to start with a rollback plan
//!   equal to that overlap checkpoint, and the journal read from the plan's
//!   position returns every lost row;
//! - п. 9: `compat.rs`; п. 10: `faults_runtime_scope.rs`; п. 12:
//!   `faults_runtime_version.rs`.
use super::chain::{CaseRun, STREAM};
use super::faults;
use super::faults_runtime_scope::Twin;
use super::faults_runtime_version::VERSION_CASES;
use super::replay::{self, Member};
use super::report::{Identity, Outcome, Verdict};
use super::warehouse;
use chrono::DateTime;
use metrilark_processing::write::{AnalyticsWriter, WriteStopAfter};
use metrilark_processing::{
    CURRENT_MAPPING_V, CursorPosition, CycleDeps, CycleError, InFlightGate, LoadedEvent, MAX_ROWS,
    PositionKind, RawTarget, RestartTracker, SourceClass, StartupError, TimestampState,
    UncleanRollbackPlan, check_or_plan_rollback, clickhouse_is_unclean, close_snapshot,
    durable_ch_before_cas, fetch_events, map_journal_event, open_snapshot,
};
use serde::Deserialize;
use std::collections::BTreeSet;

/// The case whose first catch-up races a ClickHouse restart.
pub const RESTART_CASE: &str = "16-populations";
/// The case that ends in a power loss: its last report catch-up writes raw
/// days after the one before, into days (partitions) of their own.
pub const POWER_LOSS_CASE: &str = "24-dst-comparison";
/// The stand's ClickHouse container (`run.py`).
const CONTAINER: &str = "METRILARK_E2E_CLICKHOUSE_CONTAINER";
/// Pre-CAS writes before a restart that never interrupts one is a failure.
const RESTART_WRITES: usize = 5000;
/// The overlap of restore step 4 (ADR-0006 §10), in microseconds.
const OVERLAP_MICROS: i64 = 10 * 60 * 1_000_000;
/// Journal rows read back from the rollback plan.
const REPLAY_LIMIT: i64 = 100_000;
const CHECKPOINTS: &str = include_str!("sql/checkpoints.ch.sql");
const TORN_PARTS: &str = include_str!("sql/torn_parts.ch.sql");
const TORN_PARTS_STAGING: &str = include_str!("sql/torn_parts_staging.ch.sql");

/// ADR-0006 «Проверка» items that need a runtime that does not exist yet:
/// (item, what, reason, owner).
pub const NOT_TESTED: [(&str, &str, &str, &str); 7] = [
    (
        "п. 6",
        "`clickhouse-backup create` at a random moment with the worker and builder running, DROP, `metrilark ch restore`",
        "`metrilark ch restore` answers «Not implemented (4-07)»; the stand has no backup runtime",
        "4-07",
    ),
    (
        "п. 6",
        "a restored copy whose checkpoint is ahead of raw replays from the overlap checkpoint",
        "the gate's plan and the journal read from it are checked (power loss); applying the plan to the journal cursor is the restore runtime",
        "4-07",
    ),
    (
        "п. 8",
        "a project deleted during replay and during a day rebuild; an explicit day rebuild queried in its middle",
        "the deletion runner and the explicit rebuild command (`metrilark deletion`, `lifecycle`) do not exist",
        "4-06",
    ),
    (
        "п. 8",
        "a key deleted, replay, restore of a copy taken before the deletion: no row or canary value in raw, aggregates, quarantine, diag_daily or cache",
        "needs the deletion runner (4-06) and `metrilark ch restore` (4-07)",
        "4-06",
    ),
    (
        "п. 9",
        "a worker binary of release N−1 writes, worker N replays (binary archive of the compat step)",
        "no release tag exists yet (operations «N−1 до первого релиза»); the frozen N−1 records and RowBinary rows are checked instead (compat.rs)",
        "5-03",
    ),
    (
        "п. 11",
        "restore after promote with an open degradation window: rows of the old timeline removed, a client retry not counted twice",
        "failover, promote and restore are not implemented (`metrilark failover`, `restore`)",
        "4-07",
    ),
    (
        "п. 12",
        "a real metrics_v 2: the maintenance rebuild of every day within raw after the version change",
        "only metrics_v 1 exists; the harness ages the day markers instead (faults_runtime_version.rs), the rebuild of days without dirty_days rows needs the explicit rebuild command",
        "4-06",
    ),
];

/// The NOT_TESTED rows as outcomes of the run.
pub fn not_tested() -> Vec<Outcome> {
    NOT_TESTED
        .iter()
        .map(|(item, what, reason, owner)| {
            Outcome::new(
                "ADR-0006 «Проверка»",
                format!("{item}: {what}"),
                Verdict::NotTested(reason, owner),
            )
        })
        .collect()
}

/// Which runtime injection a case run carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeFault {
    None,
    /// [`RESTART_CASE`]: a restart races the first catch-up.
    Restart,
    /// [`POWER_LOSS_CASE`]: power loss once the case is compared.
    PowerLoss,
}

impl RuntimeFault {
    pub fn of(name: &str) -> Self {
        match name {
            RESTART_CASE => Self::Restart,
            POWER_LOSS_CASE => Self::PowerLoss,
            _ => Self::None,
        }
    }
}

/// The runtime injections of one case run and what they found.
pub struct Runtime {
    pub fault: RuntimeFault,
    restarts: usize,
    power_losses: usize,
    /// п. 12: reports asked again with aged markers.
    pub versions: usize,
    /// п. 12: of those, answers that listed `legacy_metrics_v_days`.
    pub legacy_answers: usize,
    pub outcomes: Vec<Outcome>,
    /// п. 10: the twin project with the same ids (`faults_runtime_scope`).
    pub twin: Option<Twin>,
}

impl Runtime {
    pub fn new(fault: RuntimeFault, twin: Option<Twin>) -> Self {
        Self {
            fault,
            restarts: 0,
            power_losses: 0,
            versions: 0,
            legacy_answers: 0,
            outcomes: Vec::new(),
            twin,
        }
    }
}

/// What the runtime injections of the whole run did: each must have run.
#[derive(Debug, Default)]
pub struct RuntimeTally {
    restarts: usize,
    power_losses: usize,
    versions: usize,
    legacy_answers: usize,
    twins: usize,
    twin_reports: usize,
}

impl RuntimeTally {
    pub fn add(&mut self, runtime: &Runtime) {
        self.restarts += runtime.restarts;
        self.power_losses += runtime.power_losses;
        self.versions += runtime.versions;
        self.legacy_answers += runtime.legacy_answers;
        if let Some(twin) = &runtime.twin {
            self.twins += 1;
            self.twin_reports += twin.reports;
        }
    }

    /// One restart, one power loss, and twins that answered reports.
    pub fn outcome(&self) -> Outcome {
        let mut failures = Vec::new();
        if self.restarts != 1 {
            failures.push(format!(
                "{} restarts during INSERT, 1 expected",
                self.restarts
            ));
        }
        if self.power_losses != 1 {
            failures.push(format!("{} power losses, 1 expected", self.power_losses));
        }
        if self.versions < VERSION_CASES.len() {
            failures.push(format!(
                "{} reports asked again with aged markers, at least one per case of {VERSION_CASES:?}",
                self.versions
            ));
        }
        // Without one answer that lists frozen legacy days, п. 12 would pass
        // on reports whose periods never reach a frozen day.
        if self.legacy_answers == 0 {
            failures.push(format!(
                "none of {} answers with aged markers listed legacy_metrics_v_days",
                self.versions
            ));
        }
        if self.twins == 0 || self.twin_reports == 0 {
            failures.push(format!(
                "{} twin projects answered {} reports",
                self.twins, self.twin_reports
            ));
        }
        Outcome::new(
            "ADR-0006 «Проверка»",
            format!(
                "runtime injections ran: {} restart, {} power loss, {} reports with aged metrics_v markers ({} listing legacy days), {} twin projects with {} reports",
                self.restarts,
                self.power_losses,
                self.versions,
                self.legacy_answers,
                self.twins,
                self.twin_reports
            ),
            verdict(failures),
        )
    }
}

fn container() -> String {
    super::journal::env(CONTAINER)
}

fn docker(args: &[&str]) -> Result<String, String> {
    let output = std::process::Command::new("docker")
        .args(args)
        .output()
        .map_err(|error| format!("docker {args:?}: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "docker {args:?}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Restarts the stand's ClickHouse without a graceful stop and waits for it.
async fn restart_clickhouse() {
    let name = container();
    tokio::task::spawn_blocking(move || docker(&["restart", "-t", "0", &name]))
        .await
        .expect("restart task")
        .unwrap_or_else(|error| panic!("restart ClickHouse: {error}"));
    warehouse::await_restarted().await;
}

#[derive(Clone, Debug, Deserialize, clickhouse::Row)]
struct Checkpoint {
    position_kind: u8,
    journal_txid: Option<u64>,
    journal_seq: Option<i64>,
    accepted_micros: Option<i64>,
    processed_micros: i64,
    written_micros: i64,
}

#[derive(Debug, Deserialize, clickhouse::Row)]
struct PartPath {
    path: String,
}

fn source_class(class: SourceClass) -> String {
    match class {
        SourceClass::PublicBrowser => "public_browser",
        SourceClass::TrustedServer => "trusted_server",
    }
    .to_owned()
}

fn identity(event: &LoadedEvent) -> Identity {
    (
        event.environment_id,
        source_class(event.source_class),
        event.event_id.clone(),
        event.accepted_at.timestamp_micros(),
    )
}

/// The plan's fields against the overlap checkpoint the harness chose.
fn plan_failures(plan: &UncleanRollbackPlan, expected: &Checkpoint) -> Vec<String> {
    let micros = |at: Option<DateTime<chrono::Utc>>| at.map(|at| at.timestamp_micros());
    let actual = (
        match plan.position_kind {
            PositionKind::BootstrapBottom => 0,
            PositionKind::Known => 1,
            PositionKind::RestoredMissing => 2,
        },
        plan.journal_txid,
        plan.journal_seq,
        micros(plan.accepted_at),
        plan.processed_until.timestamp_micros(),
        plan.written_at.timestamp_micros(),
    );
    let wanted = (
        expected.position_kind,
        expected.journal_txid,
        expected.journal_seq,
        expected.accepted_micros,
        expected.processed_micros,
        expected.written_micros,
    );
    if actual == wanted {
        Vec::new()
    } else {
        vec![format!(
            "rollback plan {actual:?}, overlap checkpoint {wanted:?}"
        )]
    }
}

fn verdict(failures: Vec<String>) -> Verdict {
    if failures.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Failed(failures.join("\n"))
    }
}

impl CaseRun<'_> {
    async fn journal_cursor(&self) -> (Option<String>, Option<i64>) {
        sqlx::query_as("SELECT txid::text, seq FROM journal.journal_cursor WHERE singleton")
            .fetch_one(&self.journal_admin)
            .await
            .expect("journal cursor")
    }

    /// п. 3 restart, once, at the first catch-up of [`RESTART_CASE`].
    pub(super) async fn restart_if_armed(&mut self) {
        if self.runtime.fault != RuntimeFault::Restart {
            return;
        }
        self.runtime.fault = RuntimeFault::None;
        let outcome = self.restart_during_insert().await;
        self.runtime.restarts += 1;
        self.runtime.outcomes.push(outcome);
    }

    async fn restart_during_insert(&mut self) -> Outcome {
        self.registry
            .refresh_if_stale()
            .await
            .unwrap_or_else(|error| panic!("{}: registry snapshot: {error}", self.name));
        assert!(
            !clickhouse_is_unclean(&warehouse::worker())
                .await
                .expect("unclean probe"),
            "{}: ClickHouse has broken parts before the restart (a kept stand after a power loss: start a fresh one)",
            self.name
        );
        let writer = AnalyticsWriter::new(warehouse::worker());
        let profile = replay::profile(MAX_ROWS);
        let gate = InFlightGate::new(profile);
        let cursor = self.journal_cursor().await;
        let before = faults::prewrite_counts(STREAM).await;
        let leader = self.leader.clone();
        let mut turn = leader.turn().await.expect("worker_reader leader session");
        // The restart starts once the first packet is written and counted, so
        // it races the repeated writes and never the count of the first one.
        let mut restart = None;
        let mut writes = 0;
        // One worker process writes every packet: its retries are no restarts.
        let mut process = RestartTracker::new();
        let failure = loop {
            let mut written_at = None;
            let written = durable_ch_before_cas(CycleDeps {
                journal: turn.connection(),
                writer: &writer,
                profile,
                stream: STREAM,
                degraded: None,
                registry: self.registry.current(),
                orphans: None,
                safeguard: None,
                watermark: &mut self.watermark,
                last_checkpoint_at: &mut written_at,
                gate: &gate,
                stop_after: WriteStopAfter::Checkpoint,
                restarts: &mut process,
            })
            .await;
            match written {
                Ok(()) if writes == 0 => {
                    let after = faults::prewrite_counts(STREAM).await;
                    assert!(
                        after.raw_rows() > before.raw_rows(),
                        "{}: nothing to write at the first catch-up, no restart to race",
                        self.name
                    );
                    writes += 1;
                    let name = container();
                    restart = Some(tokio::task::spawn_blocking(move || {
                        docker(&["restart", "-t", "0", &name])
                    }));
                }
                Ok(()) => writes += 1,
                Err(error) => break error,
            }
            assert!(
                writes < RESTART_WRITES,
                "{}: {RESTART_WRITES} writes and the restart never interrupted one",
                self.name
            );
        };
        // As the job does after a failed cycle.
        turn.discard();
        let Some(restart) = restart else {
            panic!(
                "{}: the first write failed before any restart: {failure}",
                self.name
            );
        };
        restart
            .await
            .expect("restart task")
            .unwrap_or_else(|error| panic!("{}: restart ClickHouse: {error}", self.name));
        warehouse::await_restarted().await;
        let mut failures = Vec::new();
        if !matches!(failure, CycleError::TemporaryRetry) {
            failures.push(format!("not a temporary failure (packet retry): {failure}"));
        }
        if self.journal_cursor().await != cursor {
            failures.push("the journal cursor moved".to_owned());
        }
        match check_or_plan_rollback(&warehouse::worker(), STREAM).await {
            Ok(None) => {}
            other => failures.push(format!("startup gate after a restart: {other:?}")),
        }
        Outcome::new(
            &self.name,
            format!(
                "ClickHouse restarted during repeated INSERTs: {writes} packets written, then «{failure}»; cursor still, startup gate clean"
            ),
            verdict(failures),
        )
    }

    /// п. 3 power loss and п. 6 overlap, right after the catch-up of the
    /// last report of [`POWER_LOSS_CASE`]: the rows it wrote are the newest.
    pub(super) async fn power_loss_if_armed(&mut self, index: usize) {
        let last = self.case["expected"]["reports"]
            .as_array()
            .map_or(0, |reports| reports.len().saturating_sub(1));
        if self.runtime.fault != RuntimeFault::PowerLoss || index != last {
            return;
        }
        self.runtime.power_losses += 1;
        let outcome = self.power_loss().await;
        self.runtime.outcomes.push(outcome);
    }

    async fn power_loss(&mut self) -> Outcome {
        // The copies the catch-up wrote are counted before any is lost.
        let short = replay::copies_short(&self.projects(), &mut self.faults.seen).await;
        self.faults.short_copies.extend(short);
        let checkpoints: Vec<Checkpoint> = warehouse::admin()
            .query(CHECKPOINTS)
            .param("stream", STREAM)
            .fetch_all()
            .await
            .expect("checkpoints");
        let newest = checkpoints.last().expect("a checkpoint").written_micros;
        let overlap = checkpoints
            .iter()
            .rev()
            .find(|checkpoint| checkpoint.written_micros <= newest - OVERLAP_MICROS)
            .unwrap_or_else(|| panic!("{}: no checkpoint 10 min before the newest", self.name))
            .clone();
        let (Some(txid), Some(seq)) = (overlap.journal_txid, overlap.journal_seq) else {
            panic!("{}: the overlap checkpoint has no position", self.name);
        };
        let projects = self.projects();
        let before = replay::membership(&projects).await;
        let admin = warehouse::admin();
        let mut found: Vec<PartPath> = admin
            .query(TORN_PARTS)
            .param("table", "events_raw")
            .param("txid", txid)
            .param("seq", seq)
            .fetch_all()
            .await
            .expect("raw parts written after the overlap checkpoint");
        let staging: Vec<PartPath> = admin
            .query(TORN_PARTS_STAGING)
            .param("table", "events_raw_staging")
            .param("txid", txid)
            .param("seq", seq)
            .fetch_all()
            .await
            .expect("staging parts written after the overlap checkpoint");
        found.extend(staging);
        let paths: Vec<String> = found.into_iter().map(|part| part.path).collect();
        assert!(
            !paths.is_empty(),
            "{}: no raw part written after the overlap checkpoint",
            self.name
        );
        let name = container();
        for path in &paths {
            // A torn write: the data files of an acknowledged part are empty.
            let args = [
                "exec", &name, "find", path, "-name", "*.bin", "-exec", "truncate", "-s", "0",
                "{}", "+",
            ];
            docker(&args).unwrap_or_else(|error| panic!("{}: tear {path}: {error}", self.name));
        }
        restart_clickhouse().await;
        let after = replay::membership(&projects).await;
        let lost: Vec<Member> = before
            .iter()
            .filter(|member| !after.contains(member))
            .cloned()
            .collect();
        let worker = warehouse::worker();
        let mut failures = Vec::new();
        if lost.is_empty() {
            failures.push("torn parts lost no raw row".to_owned());
        }
        if !clickhouse_is_unclean(&worker).await.expect("unclean probe") {
            failures.push("no broken part detached after the restart".to_owned());
        }
        let replayed = match check_or_plan_rollback(&worker, STREAM).await {
            Err(StartupError::Unclean { plan }) => {
                failures.extend(plan_failures(&plan, &overlap));
                self.journal_from(&plan).await
            }
            other => {
                failures.push(format!("the startup gate did not refuse: {other:?}"));
                Vec::new()
            }
        };
        let identities: BTreeSet<Identity> = replayed.iter().map(identity).collect();
        let missing = lost
            .iter()
            .filter(|member| !identities.contains(&member.identity()))
            .count();
        if missing > 0 {
            failures.push(format!(
                "{missing} of {} lost rows lie before the plan's position",
                lost.len()
            ));
        }
        self.rewrite(&replayed, &lost).await;
        let mut repaired = replay::membership(&projects).await;
        repaired.dedup();
        let mut expected = before.clone();
        expected.dedup();
        if repaired != expected {
            failures.push(format!(
                "raw after writing the journal read again: {} rows, {} before the power loss",
                repaired.len(),
                expected.len()
            ));
        }
        Outcome::new(
            &self.name,
            format!(
                "power loss: {} torn parts, {} raw rows lost; the worker refuses to start with the overlap checkpoint as plan, whose journal read returns every lost row and restores raw",
                paths.len(),
                lost.len()
            ),
            verdict(failures),
        )
    }

    /// The journal from the plan's position, as a restore replays it.
    async fn journal_from(&self, plan: &UncleanRollbackPlan) -> Vec<LoadedEvent> {
        let mut connection = self.worker_journal.acquire().await.expect("worker_reader");
        let snapshot = open_snapshot(&mut connection)
            .await
            .expect("journal snapshot");
        let cursor = CursorPosition {
            origin: snapshot.cursor.origin.clone(),
            timestamp_state: TimestampState::Known,
            txid: plan.journal_txid,
            seq: plan.journal_seq,
            accepted_at: plan.accepted_at,
            processed_until: Some(plan.processed_until),
            registry_seq: snapshot.cursor.registry_seq,
        };
        let events = fetch_events(
            &mut connection,
            &cursor,
            snapshot.horizon,
            u32::try_from(snapshot.meta.epoch).expect("epoch"),
            REPLAY_LIMIT,
        )
        .await
        .expect("journal read from the rollback plan");
        close_snapshot(&mut connection)
            .await
            .expect("close the journal snapshot");
        events
    }

    /// The restore's replay is 4-07: until then the harness maps the lost
    /// rows' journal records with the product mapping and writes them with
    /// the product writer, so the case goes on and its golden reports, raw
    /// membership and usage judge the result.
    async fn rewrite(&self, replayed: &[LoadedEvent], lost: &[Member]) {
        let lost: BTreeSet<Identity> = lost.iter().map(Member::identity).collect();
        let writer = AnalyticsWriter::new(warehouse::worker());
        let mut production = Vec::new();
        let mut staging = Vec::new();
        for event in replayed
            .iter()
            .filter(|event| lost.contains(&identity(event)))
        {
            let mapped = map_journal_event(
                &event.as_journal_event(),
                CURRENT_MAPPING_V,
                &BTreeSet::new(),
            )
            .unwrap_or_else(|error| panic!("{}: map {}: {error}", self.name, event.event_id));
            match mapped.target {
                RawTarget::Production => production.push(mapped.row),
                RawTarget::Staging => staging.push(mapped.row),
            }
        }
        for (table, rows) in [("events_raw", production), ("events_raw_staging", staging)] {
            if !rows.is_empty() {
                writer
                    .insert_raw(table, &rows)
                    .await
                    .unwrap_or_else(|error| panic!("{}: write {table} again: {error}", self.name));
            }
        }
    }
}
