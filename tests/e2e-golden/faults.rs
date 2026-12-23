//! ADR-0006 «Проверка» (3-07 S4): crash boundaries on the product paths that
//! exist, judged by the same golden reports.
//!
//! - п. 2: before every commit the worker writes a packet to ClickHouse and
//!   stops before the journal CAS at a rotating boundary: after raw, after
//!   quarantine and dirty days, after the checkpoint (`chain::catch_up`);
//! - п. 5: the day builder is armed to crash before, in the middle of and
//!   after `REPLACE PARTITION` (product hook `builder::crash`, `test-hooks`
//!   only), leaving its scratch tables; then it runs again until it builds
//!   nothing more (`chain::catch_up`);
//! - п. 7: every report is asked under `SYSTEM STOP MERGES`, then again after
//!   `OPTIMIZE … FINAL` of raw and staging; the answers must be equal;
//! - the ledger is armed to crash inside the transaction that writes usage
//!   and its cursor, or after the commit before the journal mirror (product
//!   hook `metrilark_metering::crash`, `test-hooks` only), then catches up;
//!   `expected.usage` judges it (`usage`);
//! - п. 13: at the end of a case [`QUIET_DAYS`] pass without input: empty
//!   worker cycles move `processed_until` and every raw day gets built.
use super::chain::CaseRun;
use super::replay;
use super::report::{Outcome, Verdict, comparable, compare_days, mismatch, same};
use super::warehouse::{self, DayStage};
use chrono::{DateTime, Duration, Utc};
use metrilark_metering::CycleError;
use metrilark_metering::crash::{self as ledger_crash, LedgerCrash};
use metrilark_processing::builder::crash::{self, ReplaceCrash};
use metrilark_processing::{BuildChError, BuilderError, DayBuilder, WriteStopAfter};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// Boundaries the pre-CAS write stops at, in turn (п. 2).
const PREWRITE_STOPS: [WriteStopAfter; 3] = [
    WriteStopAfter::Raw,
    WriteStopAfter::BeforeCheckpoint,
    WriteStopAfter::Checkpoint,
];
/// Builder crashes, in turn (п. 5).
const BUILDER_CRASHES: [ReplaceCrash; 3] = [
    ReplaceCrash::BeforeReplace,
    ReplaceCrash::MidReplace,
    ReplaceCrash::AfterReplace,
];
/// Ledger crashes, in turn.
const LEDGER_CRASHES: [LedgerCrash; 2] = [LedgerCrash::BeforeCommit, LedgerCrash::AfterCommit];
/// Days without input at the end of a case (п. 13): enough to close the
/// last analytic day in any allowed timezone.
const QUIET_DAYS: i64 = 3;
/// The merge of `OPTIMIZE FINAL`, raw and staging only. TTL merges stay
/// stopped: the fixtures' dates lie behind the server clock, so a TTL merge
/// would drop staging, dirty-day and checkpoint rows the frozen case clock
/// still counts as fresh.
const STOP_TTL_MERGES: &str = include_str!("sql/stop_ttl_merges.ch.sql");
const START_MERGES_RAW: &str = include_str!("sql/start_merges_raw.ch.sql");
const START_MERGES_STAGING: &str = include_str!("sql/start_merges_staging.ch.sql");
const OPTIMIZE_RAW: &str = include_str!("sql/optimize_raw.ch.sql");
const OPTIMIZE_STAGING: &str = include_str!("sql/optimize_staging.ch.sql");
const STOP_MERGES_RAW: &str = include_str!("sql/stop_merges_raw.ch.sql");
const STOP_MERGES_STAGING: &str = include_str!("sql/stop_merges_staging.ch.sql");
const PREWRITE_COUNTS: &str = include_str!("sql/prewrite_counts.ch.sql");

/// Where each rotation stands. Carried from case to case (`chain::run_all`):
/// a point a short case never reaches gets its turn in the next one.
#[derive(Debug, Default, Clone, Copy)]
pub struct Turns {
    stop: usize,
    builder: usize,
    ledger: usize,
}

/// Rows of the tables a pre-CAS write fills, in the case's warehouse.
#[derive(Debug, Clone, Copy, Deserialize, clickhouse::Row)]
pub struct PrewriteCounts {
    /// `events_raw`: the only rows that dirty a day (`DirtyDays::note`).
    raw: u64,
    /// `events_raw_staging`: staging environments and diagnostics.
    staging: u64,
    quarantine: u64,
    dirty_days: u64,
    checkpoints: u64,
}

impl PrewriteCounts {
    /// Raw and staging rows together.
    pub fn raw_rows(&self) -> u64 {
        self.raw + self.staging
    }
}

/// The counts before or after one pre-CAS write of `stream`.
pub async fn prewrite_counts(stream: &str) -> PrewriteCounts {
    warehouse::admin()
        .query(PREWRITE_COUNTS)
        .param("stream", stream)
        .fetch_one()
        .await
        .expect("pre-CAS write counts")
}

/// What one pre-CAS write that stopped at `stop` left behind, against the
/// boundary: raw only at `Raw`; quarantine and dirty days (wherever `events_raw` got
/// rows) but no checkpoint at `BeforeCheckpoint`; and the checkpoint at
/// `Checkpoint`.
pub fn boundary_failures(
    stop: WriteStopAfter,
    before: PrewriteCounts,
    after: PrewriteCounts,
) -> Vec<String> {
    let grew = |of: fn(&PrewriteCounts) -> u64| of(&after) - of(&before);
    let (raw, staging) = (grew(|c| c.raw), grew(|c| c.staging));
    let quarantine = grew(|c| c.quarantine);
    let (dirty_days, checkpoints) = (grew(|c| c.dirty_days), grew(|c| c.checkpoints));
    let mut failures = Vec::new();
    let mut expect = |holds: bool, what: &str| {
        if !holds {
            failures.push(format!(
                "{stop:?}: {what} (raw +{raw}, staging +{staging}, quarantine +{quarantine}, dirty days +{dirty_days}, checkpoints +{checkpoints})"
            ));
        }
    };
    match stop {
        WriteStopAfter::Raw => {
            expect(quarantine == 0, "quarantine written");
            expect(dirty_days == 0, "dirty days written");
            expect(checkpoints == 0, "checkpoint written");
        }
        WriteStopAfter::BeforeCheckpoint => {
            expect(raw + staging + quarantine > 0, "nothing written");
            expect(
                (dirty_days > 0) == (raw > 0),
                "dirty days do not follow raw",
            );
            expect(checkpoints == 0, "checkpoint written");
        }
        WriteStopAfter::Checkpoint => {
            expect(
                (dirty_days > 0) == (raw > 0),
                "dirty days do not follow raw",
            );
            expect(checkpoints == 1, "not one checkpoint");
        }
    }
    failures
}

/// What the injections of one case did.
#[derive(Debug, Default)]
pub struct Faults {
    turns: Turns,
    /// Packets written before the CAS, by the boundary they stopped at.
    stops: BTreeMap<String, u32>,
    /// Quarantine rows the packets stopped at `BeforeCheckpoint` wrote.
    quarantined: u64,
    /// Pre-CAS writes whose tables did not match their boundary.
    boundary_failures: Vec<String>,
    /// Builder crashes that fired.
    crashes: Vec<ReplaceCrash>,
    /// Builder runs with a crash armed that built nothing, so it never fired.
    idle_builder_runs: u32,
    /// Ledger crashes that fired.
    ledger_crashes: Vec<LedgerCrash>,
    /// Identities seen with [`replay::COPIES`] physical rows.
    pub seen: replay::Seen,
    /// Identities below [`replay::COPIES`] before an `OPTIMIZE FINAL`.
    pub short_copies: Vec<String>,
}

impl Faults {
    pub fn starting_at(turns: Turns) -> Self {
        Self {
            turns,
            ..Self::default()
        }
    }

    pub fn next_stop(&self) -> WriteStopAfter {
        PREWRITE_STOPS[self.turns.stop % PREWRITE_STOPS.len()]
    }

    /// Only a packet that had rows counts, is judged against its boundary
    /// and moves the rotation on.
    pub fn stopped(
        &mut self,
        stop: WriteStopAfter,
        had_rows: bool,
        (before, after): (PrewriteCounts, PrewriteCounts),
    ) {
        if had_rows {
            *self.stops.entry(format!("{stop:?}")).or_default() += 1;
            self.turns.stop += 1;
            self.boundary_failures
                .extend(boundary_failures(stop, before, after));
            if stop == WriteStopAfter::BeforeCheckpoint {
                self.quarantined += after.quarantine - before.quarantine;
            }
        }
    }
}

/// The injections of every case so far (Major 2 of the S4 review): the run
/// fails unless each crash point and each stop fired at least once.
#[derive(Debug, Default)]
pub struct FaultTally {
    turns: Turns,
    stops: BTreeMap<String, u32>,
    builder: BTreeMap<String, u32>,
    ledger: BTreeMap<String, u32>,
    idle_builder_runs: u32,
    /// Boundary failures of pre-CAS writes after a case's own verdict (the
    /// «wrong MAX» control catches up once more).
    late_failures: Vec<String>,
}

impl FaultTally {
    /// Where the next case's rotations start.
    pub fn turns(&self) -> Turns {
        self.turns
    }

    pub fn add(&mut self, faults: &Faults) {
        self.turns = faults.turns;
        for (stop, count) in &faults.stops {
            *self.stops.entry(stop.clone()).or_default() += count;
        }
        for crash in &faults.crashes {
            *self.builder.entry(format!("{crash:?}")).or_default() += 1;
        }
        for crash in &faults.ledger_crashes {
            *self.ledger.entry(format!("{crash:?}")).or_default() += 1;
        }
        self.idle_builder_runs += faults.idle_builder_runs;
        self.late_failures
            .extend(faults.boundary_failures.iter().cloned());
    }

    pub fn outcome(&self) -> Outcome {
        let never = |fired: &BTreeMap<String, u32>, points: Vec<String>| -> Vec<String> {
            points
                .into_iter()
                .filter(|point| !fired.contains_key(point))
                .collect()
        };
        let missing: Vec<String> = never(&self.stops, names(&PREWRITE_STOPS))
            .into_iter()
            .chain(never(&self.builder, names(&BUILDER_CRASHES)))
            .chain(never(&self.ledger, names(&LEDGER_CRASHES)))
            .map(|point| format!("{point} never fired"))
            .chain(self.late_failures.iter().cloned())
            .collect();
        Outcome::new(
            "all cases",
            format!(
                "every injection fired: stops {:?}, builder {:?} ({} armed runs built nothing), ledger {:?}",
                self.stops, self.builder, self.idle_builder_runs, self.ledger
            ),
            verdict(missing),
        )
    }
}

fn names<T: std::fmt::Debug>(points: &[T]) -> Vec<String> {
    points.iter().map(|point| format!("{point:?}")).collect()
}

fn verdict(failures: Vec<String>) -> Verdict {
    if failures.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Failed(failures.join("\n"))
    }
}

async fn optimize_raw() {
    let admin = warehouse::admin();
    let step = "OPTIMIZE FINAL of raw";
    admin.query(STOP_TTL_MERGES).execute().await.expect(step);
    admin.query(START_MERGES_RAW).execute().await.expect(step);
    admin
        .query(START_MERGES_STAGING)
        .execute()
        .await
        .expect(step);
    admin.query(OPTIMIZE_RAW).execute().await.expect(step);
    admin.query(OPTIMIZE_STAGING).execute().await.expect(step);
    admin.query(STOP_MERGES_RAW).execute().await.expect(step);
    admin
        .query(STOP_MERGES_STAGING)
        .execute()
        .await
        .expect(step);
}

impl CaseRun<'_> {
    /// One builder run with the next crash armed (п. 5): it must fire at the
    /// first day it builds, or build nothing.
    pub(super) async fn crash_builder(&mut self, builder: &DayBuilder, at: DateTime<Utc>) {
        let armed = BUILDER_CRASHES[self.faults.turns.builder % BUILDER_CRASHES.len()];
        crash::arm(Some(armed));
        let result = builder.run_at(at).await;
        let unfired = crash::arm(None);
        match result {
            Err(BuilderError::ClickHouse(BuildChError::Injected(point)))
                if point == armed && unfired.is_none() =>
            {
                self.faults.crashes.push(point);
                self.faults.turns.builder += 1;
            }
            Ok(counts) if unfired == Some(armed) && counts.days_built == 0 => {
                self.faults.idle_builder_runs += 1;
            }
            other => panic!(
                "{}: day builder at {at} with {armed:?} armed: {other:?}",
                self.name
            ),
        }
    }

    /// One ledger cycle with the next crash armed: every cycle that does not
    /// end idle reaches the commit, so the crash fires.
    pub(super) async fn crash_ledger(&mut self) {
        let armed = LEDGER_CRASHES[self.faults.turns.ledger % LEDGER_CRASHES.len()];
        ledger_crash::arm(Some(armed));
        let result = self.ledger.run_once().await;
        let unfired = ledger_crash::arm(None);
        match result {
            Err(CycleError::Injected(point)) if point == armed && unfired.is_none() => {
                self.faults.ledger_crashes.push(point);
                self.faults.turns.ledger += 1;
            }
            other => panic!("{}: ledger with {armed:?} armed: {other:?}", self.name),
        }
    }

    /// п. 7: the answer to `request` again after `OPTIMIZE FINAL` of raw,
    /// against the answer under `SYSTEM STOP MERGES`, both as the golden
    /// comparison sees them (`report::comparable`). The physical copies
    /// are counted before the merge collapses them.
    pub(super) async fn after_optimize(
        &mut self,
        index: usize,
        request: &Value,
        first: &(u16, Value),
    ) -> Outcome {
        let projects = self.projects();
        let short = replay::copies_short(&projects, &mut self.faults.seen).await;
        self.faults.short_copies.extend(short);
        optimize_raw().await;
        let again = self.api.request(request).await;
        let (before, after) = (comparable(first.0, &first.1), comparable(again.0, &again.1));
        let verdict = if first.0 != again.0 {
            Verdict::Failed(format!("status {} then {}", first.0, again.0))
        } else if same(&before, &after) {
            Verdict::Passed
        } else {
            Verdict::Failed(mismatch(&before, &after))
        };
        Outcome::new(
            &self.name,
            format!("report#{index} after OPTIMIZE FINAL"),
            verdict,
        )
    }

    /// п. 13 at the end of a case: [`QUIET_DAYS`] pass, the worker commits
    /// nothing and still reaches `processed_until` (`catch_up` fails
    /// otherwise), and every raw day is built. Returns the new moment.
    pub(super) async fn quiet_days(
        &mut self,
        done: DateTime<Utc>,
        outcomes: &mut Vec<Outcome>,
    ) -> DateTime<Utc> {
        let later = done + Duration::days(QUIET_DAYS);
        self.set_journal_clock(later).await;
        let committed = self.catch_up(later).await;
        for (part, tenant) in self.tenants.iter().enumerate() {
            let days = warehouse::days(tenant.project).await;
            let closed = compare_days(&self.name, part, &days, later.date_naive());
            let verdict = if committed == 0 {
                closed.verdict
            } else {
                Verdict::Failed(format!("{committed} rows committed without input"))
            };
            outcomes.push(Outcome::new(
                &self.name,
                format!("{QUIET_DAYS} days without input: empty cycles reach {later}, days[{part}] built"),
                verdict,
            ));
        }
        later
    }

    /// Whether the injections ran wherever there was something to inject
    /// into: a case with raw rows had packets stopped before the CAS, a case
    /// with built days had a builder crash.
    pub(super) async fn fault_outcomes(&mut self) -> Vec<Outcome> {
        let mut has_raw = false;
        let mut has_built = false;
        for tenant in &self.tenants {
            for (stage, _, _) in warehouse::days(tenant.project).await {
                has_raw |= stage == DayStage::Raw;
                has_built |= stage == DayStage::Built;
            }
        }
        // Taken: what a later catch-up of the case adds goes to the tally.
        let mut stop_failures = std::mem::take(&mut self.faults.boundary_failures);
        let Faults {
            stops,
            quarantined,
            crashes,
            idle_builder_runs,
            ledger_crashes,
            ..
        } = &self.faults;
        if has_raw && stops.is_empty() {
            stop_failures.push("raw rows, but no packet was written before the CAS".into());
        }
        vec![
            Outcome::new(
                &self.name,
                format!(
                    "worker stopped before the CAS: {stops:?}, each as its boundary leaves the tables ({quarantined} quarantine rows before a checkpoint)"
                ),
                verdict(stop_failures),
            ),
            Outcome::new(
                &self.name,
                format!(
                    "day builder crashed and ran again: {crashes:?}, {idle_builder_runs} armed runs built nothing"
                ),
                verdict(if has_built && crashes.is_empty() {
                    vec!["built days, but no builder crash fired".into()]
                } else {
                    Vec::new()
                }),
            ),
            Outcome::new(
                &self.name,
                format!("ledger crashed and caught up: {ledger_crashes:?}"),
                verdict(if ledger_crashes.is_empty() {
                    vec!["no ledger crash fired".into()]
                } else {
                    Vec::new()
                }),
            ),
        ]
    }
}
