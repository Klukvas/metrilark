//! Golden cases through ingestion HTTP → journal → worker → ClickHouse → day
//! builder → query API (3-07 S1). Every component is the product code under
//! its own login, the worker with the deletion registry it loads from the
//! control plane; only the clocks are the harness's (fixtures/README.md,
//! «Часы и момент отчёта»).
use super::case::{self, Step};
use super::collection;
use super::compat::CompatTally;
use super::control::{self, Tenant};
use super::estimate;
use super::faults::{self, FaultTally, Faults, Turns};
use super::faults_runtime::{self, Runtime, RuntimeFault, RuntimeTally};
use super::faults_runtime_scope;
use super::journal::{self, Cluster};
use super::property;
use super::replay;
use super::report::{self, Outcome};
use super::stand::{GlobalPace, Sampler, ingest_router, start_sampler};
use super::usage::{self, Usage};
use super::warehouse;
use super::wire;
use axum::Router;
use chrono::{DateTime, Duration as Span, Utc};
use metrilark_metering::CyclePools;
use metrilark_processing::write::{AnalyticsWriter, WriteStopAfter};
use metrilark_processing::{
    CycleDeps, DayBuilder, InFlightGate, LeaderSession, RegistryCache, RestartTracker,
    WatermarkRing, durable_ch_before_cas, run_once,
};
use serde_json::Value;
use sqlx::PgPool;
use std::path::Path;
use std::time::{Duration, Instant};

/// `processing.stream` of the harness's worker and report API.
pub(super) const STREAM: &str = "e2e-golden";
/// Worker watermark lag (ADR-0006): `processed_until = M − 31 s`.
const WATERMARK_LAG_SECS: i64 = 31;
/// Debugging aid: comma-separated case prefixes. A run with it never passes.
pub(super) const ONLY: &str = "METRILARK_E2E_ONLY";
/// Waits on one input's local rate limit before it is a failure.
const RATE_RETRIES: usize = 120;
/// Day-builder runs of one catch-up before it is a failure.
const BUILDER_RUNS: usize = 20;
/// Cycles of one catch-up before it is a failure, not a slow worker.
const CATCH_UP_CYCLES: usize = 1000;
/// Rows of the packet written before the CAS in every cycle (`catch_up`).
const PREWRITE_ROWS: u32 = 100;
/// Rows of the packet the same cycle commits (`catch_up`).
const COMMIT_ROWS: u32 = 7;

/// Both PostgreSQL clusters of the fixture, shared by all cases.
pub struct Fixture {
    pub journal: Cluster,
    pub control: Cluster,
}

impl Fixture {
    pub async fn new() -> Self {
        Self {
            journal: Cluster::new(
                "METRILARK_E2E_JOURNAL_URL",
                "METRILARK_E2E_JOURNAL_TEMPLATE",
            )
            .await,
            control: Cluster::new(
                "METRILARK_E2E_CONTROL_URL",
                "METRILARK_E2E_CONTROL_TEMPLATE",
            )
            .await,
        }
    }
}

/// Everything one case runs on; dropped (sampler stopped, databases dropped)
/// by [`CaseRun::finish`].
pub(super) struct CaseRun<'a> {
    fixture: &'a Fixture,
    pub(super) name: String,
    pub(super) case: Value,
    raw: wire::RawCase,
    journal_db: String,
    control_db: String,
    pub(super) journal_admin: PgPool,
    pub(super) control_admin: PgPool,
    pub(super) worker_journal: PgPool,
    /// The leader session of the worker and the day builder, as in the
    /// worker binary.
    pub(super) leader: LeaderSession,
    collector: PgPool,
    pub(super) tenants: Vec<Tenant>,
    ingest: Router,
    pub(super) api: wire::Api,
    sampler: Option<Sampler>,
    pace: GlobalPace,
    /// Rate-limit waits of the case, reported with its duration.
    rate_waits: usize,
    /// The deletion registry and live projects from the control plane, as
    /// the worker job keeps them (`processing::job`).
    pub(super) registry: RegistryCache,
    pub(super) watermark: WatermarkRing,
    has_watermark: bool,
    /// The first answer of every input, as `expected.ingest` projects it.
    pub(super) answers: Vec<Vec<Value>>,
    /// The usage ledger cycle under `ledger_journal` and `ledger_writer`.
    pub(super) ledger: CyclePools,
    /// `quota_usage` of every part, read as each UTC month's inputs end.
    quota: Vec<Usage>,
    /// The second answer of every input (case 12 resend).
    resends: Vec<Vec<Value>>,
    /// What the crash injections of the case did (`faults`).
    pub(super) faults: Faults,
    /// The ClickHouse runtime injections of the case (`faults_runtime`).
    pub(super) runtime: Runtime,
}

/// Where each case run adds what its injections did.
type Tallies<'a> = (
    &'a mut FaultTally,
    &'a mut RuntimeTally,
    Option<&'a mut CompatTally>,
);

/// The whole S1 run: every golden case, every report compared.
pub async fn run_all() -> Vec<Outcome> {
    warehouse::migrate().await;
    let fixture = Fixture::new().await;
    let only = std::env::var(ONLY).ok();
    let mut outcomes = Vec::new();
    let mut tally = FaultTally::default();
    let mut runtime = RuntimeTally::default();
    let mut compat = CompatTally::default();
    let selected = |path: &Path| {
        only.as_deref().is_none_or(|only| {
            only.split(',')
                .any(|name| case::case_name(path).starts_with(name))
        })
    };
    for path in case::golden_files()
        .into_iter()
        .filter(|path| selected(path))
    {
        let value = case::load(&path);
        if value.get("kind").and_then(Value::as_str) == Some("replay") {
            // 12-replay is a procedure over the other cases: slicing S3.
            continue;
        }
        let fault = RuntimeFault::of(&case::case_name(&path));
        let tallies = (&mut tally, &mut runtime, Some(&mut compat));
        outcomes.extend(run_case(&fixture, &path, value, fault, tallies).await);
    }
    let properties = property::cases();
    let mut ran = Vec::new();
    for path in properties.paths.iter().filter(|path| selected(path)) {
        // Random streams: their record shapes are not frozen (compat).
        let tallies = (&mut tally, &mut runtime, None);
        let case_outcomes = run_case(
            &fixture,
            path,
            case::load(path),
            RuntimeFault::None,
            tallies,
        )
        .await;
        ran.push((case::case_name(path), case_outcomes.clone()));
        outcomes.extend(case_outcomes);
    }
    outcomes.push(properties.outcome(&ran));
    outcomes.extend(faults_runtime::not_tested());
    outcomes.push(tally.outcome());
    outcomes.push(runtime.outcome());
    outcomes.push(compat.outcome());
    outcomes.push(estimate::coverage(&outcomes));
    outcomes.push(collection::coverage(&outcomes));
    outcomes
}

async fn run_case(
    fixture: &Fixture,
    path: &Path,
    case: Value,
    fault: RuntimeFault,
    (tally, runtime, compat): Tallies<'_>,
) -> Vec<Outcome> {
    let started = Instant::now();
    let name = case::case_name(path);
    let mut run = CaseRun::start(fixture, path, name.clone(), case, (tally.turns(), fault)).await;
    let mut outcomes = Vec::new();
    let timeline = case::timeline(&run.case);
    for (index, (at, step)) in timeline.iter().enumerate() {
        match *step {
            Step::TimezoneSwitch { part, history } => run.switch_timezone(part, history).await,
            Step::Input { part, input } => {
                run.send(*at, part, input).await;
                if case::closes_month(&timeline, index) {
                    run.count_quota(*at).await;
                }
            }
            Step::Report { report } => outcomes.extend(run.report(*at, report).await),
        }
    }
    let last = case::timeline(&run.case)
        .last()
        .map(|(at, _)| *at)
        .expect("a case has steps");
    outcomes.extend(run.check_ingest_and_raw(last, compat).await);
    outcomes.append(&mut run.runtime.outcomes);
    let rate_waits = run.rate_waits;
    tally.add(&run.faults);
    runtime.add(&run.runtime);
    run.finish().await;
    eprintln!(
        "e2e-golden: {name} {:.1} s, {rate_waits} rate-limit waits",
        started.elapsed().as_secs_f64()
    );
    outcomes
}

impl<'a> CaseRun<'a> {
    async fn start(
        fixture: &'a Fixture,
        path: &Path,
        name: String,
        case: Value,
        (turns, fault): (Turns, RuntimeFault),
    ) -> Self {
        let raw = wire::RawCase::load(path);
        let steps = case::timeline(&case);
        let first = steps.first().map(|(at, _)| *at).expect("a case has steps");
        warehouse::truncate().await;
        let control_db = fixture.control.copy("cp").await;
        let journal_db = fixture.journal.copy("journal").await;
        let control_url = fixture.control.url.clone();
        let journal_url = fixture.journal.url.clone();
        let control_admin =
            journal::pool(journal::options(&control_url, "postgres", &control_db), 2).await;
        let journal_admin =
            journal::pool(journal::options(&journal_url, "postgres", &journal_db), 2).await;
        fixture.journal.set_clock(first - Span::minutes(1)).await;
        let hours: Vec<DateTime<Utc>> = steps
            .iter()
            .filter(|(_, step)| matches!(step, Step::Input { .. }))
            .map(|(at, _)| *at)
            .collect();
        journal::prepare(&journal_admin, &hours).await;
        let control_options = journal::options(&control_url, "postgres", &control_db);
        usage::seed_ledger_cursor(&control_admin, &journal_admin).await;
        let organization = control::seed_organization(&control_admin, &case).await;
        let mut tenants = Vec::new();
        for part in case::parts(&case) {
            tenants.push(
                control::seed_project(&control_admin, &control_options, &organization, part).await,
            );
        }
        let twin = faults_runtime_scope::seed(
            &control_admin,
            &control_options,
            &organization,
            &case,
            fault,
        )
        .await;
        let cp_ingest =
            journal::pool(journal::options(&control_url, "cp_ingest", &control_db), 4).await;
        let ingest_writer = journal::pool(
            journal::options(&journal_url, "ingest_writer", &journal_db),
            4,
        )
        .await;
        let sampler = start_sampler(&journal_url, &journal_db, cp_ingest.clone());
        let ingest = ingest_router(ingest_writer, cp_ingest);
        let worker_journal = journal::pool(
            journal::options(&journal_url, "worker_reader", &journal_db),
            2,
        )
        .await;
        let collector = journal::pool(
            journal::options(&control_url, "cp_collector", &control_db),
            2,
        )
        .await;
        let api = wire::Api::new(&control_options, &organization, tenants[0].project, STREAM);
        let answers = case::parts(&case).iter().map(|_| Vec::new()).collect();
        let registry = RegistryCache::new(collector.clone());
        let ledger = CyclePools {
            journal: journal::pool(
                journal::options(&journal_url, "ledger_journal", &journal_db),
                2,
            )
            .await,
            control: journal::pool(
                journal::options(&control_url, "ledger_writer", &control_db),
                2,
            )
            .await,
        };
        let quota = case::parts(&case).iter().map(|_| Usage::new()).collect();
        let resends = case::parts(&case).iter().map(|_| Vec::new()).collect();
        let run = Self {
            fixture,
            name,
            case,
            raw,
            journal_db,
            control_db,
            journal_admin,
            control_admin,
            leader: LeaderSession::new(worker_journal.clone()),
            worker_journal,
            collector,
            tenants,
            ingest,
            api,
            sampler: Some(sampler),
            pace: GlobalPace::new(),
            rate_waits: 0,
            registry,
            watermark: WatermarkRing::new(),
            has_watermark: false,
            answers,
            ledger,
            quota,
            resends,
            faults: Faults::starting_at(turns),
            runtime: Runtime::new(fault, twin),
        };
        journal::await_snapshot(&run.journal_admin, first - Span::minutes(1)).await;
        run
    }

    /// Sets the journal clock and ingestion's own wall clocks (salt day,
    /// budget coverage) to `at`, then waits for a budget snapshot taken at it.
    pub(super) async fn set_journal_clock(&self, at: DateTime<Utc>) {
        self.fixture.journal.set_clock(at).await;
        metrilark_ingestion::salt::set_clock(Some(at));
        metrilark_ingestion::pg_control::set_control_clock(Some(at));
        journal::await_snapshot(&self.journal_admin, at).await;
    }

    async fn switch_timezone(&self, part: usize, history: usize) {
        let project = &case::parts(&self.case)[part]["project"];
        let admin = journal::pool(
            journal::options(&self.fixture.control.url, "postgres", &self.control_db),
            1,
        )
        .await;
        control::switch_timezone(&admin, self.tenants[part].project, project, history).await;
        admin.close().await;
    }

    /// Sends one input, then again right after it with the same
    /// `received_at` (case 12, `resend: interleaved`, offset 0).
    async fn send(&mut self, at: DateTime<Utc>, part: usize, index: usize) {
        self.set_journal_clock(at).await;
        let first = self.post(part, index).await;
        self.answers[part].push(first);
        let again = self.post(part, index).await;
        self.resends[part].push(again);
    }

    /// One input through the ingestion router, its answer projected as
    /// `expected.ingest` is.
    async fn post(&mut self, part: usize, index: usize) -> Value {
        let input = &case::parts(&self.case)[part]["inputs"][index];
        let events = input["body"]["events"].as_array().map_or(1, Vec::len);
        self.pace.admit(events).await;
        let body = self.raw.body(part, index);
        let mut retries = 0;
        let answer = loop {
            let request = wire::ingest_request(input, body, &self.tenants[part]);
            let (answer, retry_after) = wire::call_with_retry_after(&self.ingest, request).await;
            // The fixtures model no rate limits: days of traffic arrive here
            // within seconds of the real monotonic clock the local buckets
            // refill by. A refusal debits nothing, so the same input (same
            // frozen `received_at`) goes again after its Retry-After.
            match retry_after {
                Some(seconds) if answer.1["code"] == "rate_limited" => {
                    retries += 1;
                    assert!(
                        retries <= RATE_RETRIES,
                        "{} seq {}: still rate limited after {RATE_RETRIES} waits",
                        self.name,
                        input["seq"]
                    );
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                }
                _ => break answer,
            }
        };
        self.rate_waits += retries;
        wire::project_ingest(input, answer)
    }

    /// The procedure before a report at M: journal and worker clocks at M,
    /// cycles until the checkpoint says `processed_until = M − 31 s`, the
    /// day builder at M, then the query clock at M.
    async fn report(&mut self, at: DateTime<Utc>, index: usize) -> Vec<Outcome> {
        let report = self.case["expected"]["reports"][index].clone();
        let skip_worker = report["request"]["worker_has_watermark"] == Value::Bool(false);
        assert!(
            !(skip_worker && self.has_watermark),
            "{}#{index}: a watermark already exists (README: never reset it)",
            self.name
        );
        self.set_journal_clock(at).await;
        if !skip_worker {
            self.catch_up(at).await;
            self.power_loss_if_armed(index).await;
            self.has_watermark = true;
        }
        if report["request"]["operation"] == "getPortfolioReport" {
            collection::seed(&self.control_admin, &self.case, &self.tenants, at).await;
        }
        metrilark_query::set_clock(Some(at));
        let actual = self.api.request(&report["request"]).await;
        // 3-07 S8: the same moment, before any injection below.
        let estimate = self.estimate(index, &report).await;
        let stale = if report["request"]["operation"] == "getPortfolioReport" {
            self.stale_flush(index, &report, at).await
        } else {
            Vec::new()
        };
        let twin = self.twin_report(index, &report["request"], &actual).await;
        let merged = self
            .after_optimize(index, &report["request"], &actual)
            .await;
        let version = self
            .metrics_v_change(at, index, &report["request"], &actual)
            .await;
        let golden = report::compare(&self.name, index, &report, actual);
        [golden, merged]
            .into_iter()
            .chain(twin)
            .chain(version)
            .chain(estimate)
            .chain(stale)
            .collect()
    }

    /// Worker cycles at `at` until the checkpoint says `processed_until =
    /// at − 31 s`. Every cycle first writes a packet of [`PREWRITE_ROWS`] to
    /// ClickHouse and stops before the journal CAS (the crash boundary of
    /// `durable_ch_before_cas`), then commits a packet of [`COMMIT_ROWS`]
    /// from the same cursor: every event reaches raw at least twice, in two
    /// slicings (ADR-0006 «Проверка» п. 1; case 12).
    pub(super) async fn catch_up(&mut self, at: DateTime<Utc>) -> i64 {
        metrilark_processing::set_worker_clock(Some(at));
        let target = at - Span::seconds(WATERMARK_LAG_SECS);
        let writer = AnalyticsWriter::new(warehouse::worker());
        let prewrite = replay::profile(PREWRITE_ROWS);
        let commit = replay::profile(COMMIT_ROWS);
        let gate = InFlightGate::new(prewrite);
        self.restart_if_armed().await;
        let leader = self.leader.clone();
        let mut turn = leader.turn().await.expect("worker_reader leader session");
        let mut caught_up = false;
        let mut committed = 0;
        for _ in 0..CATCH_UP_CYCLES {
            self.registry
                .refresh_if_stale()
                .await
                .unwrap_or_else(|error| panic!("{}: registry snapshot: {error}", self.name));
            let mut prewritten_at: Option<Instant> = None;
            let stop = self.faults.next_stop();
            let before = faults::prewrite_counts(STREAM).await;
            durable_ch_before_cas(CycleDeps {
                journal: turn.connection(),
                writer: &writer,
                profile: prewrite,
                stream: STREAM,
                degraded: None,
                registry: self.registry.current(),
                orphans: None,
                safeguard: None,
                watermark: &mut self.watermark,
                last_checkpoint_at: &mut prewritten_at,
                gate: &gate,
                stop_after: stop,
                // The prewrite is a process that dies before CAS: a fresh one.
                restarts: &mut RestartTracker::new(),
            })
            .await
            .unwrap_or_else(|error| panic!("{}: worker prewrite at {at}: {error}", self.name));
            let after = faults::prewrite_counts(STREAM).await;
            // A fresh interval: the checkpoint of an empty cycle is due now.
            let mut last_checkpoint_at: Option<Instant> = None;
            let receipt = run_once(CycleDeps {
                journal: turn.connection(),
                writer: &writer,
                profile: commit,
                stream: STREAM,
                degraded: None,
                registry: self.registry.current(),
                orphans: None,
                safeguard: None,
                watermark: &mut self.watermark,
                last_checkpoint_at: &mut last_checkpoint_at,
                gate: &gate,
                stop_after: WriteStopAfter::Checkpoint,
                restarts: &mut RestartTracker::new(),
            })
            .await
            .unwrap_or_else(|error| panic!("{}: worker cycle at {at}: {error}", self.name));
            self.faults
                .stopped(stop, receipt.row_count > 0, (before, after));
            committed += receipt.row_count;
            if receipt.row_count == 0
                && receipt.checkpoint_written
                && receipt.processed_until >= target
            {
                caught_up = true;
                break;
            }
        }
        assert!(
            caught_up,
            "{}: the worker never reached {target}",
            self.name
        );
        drop(turn);
        self.copy_to_twin().await;
        self.crash_ledger().await;
        usage::run_ledger(&self.name, &self.ledger).await;
        let builder = self.builder();
        // One run builds a bounded number of days; rerun until it builds
        // nothing more (`build_days`).
        self.crash_builder(&builder, at).await;
        self.build_days(&builder, at).await;
        committed
    }

    /// Runs the day builder at `at` until it builds nothing more. A run
    /// that built nothing yet left closed dirty days for later (lock,
    /// pause) is not done: fail closed (review 3-07 B1; `days[]` checks the
    /// markers on its own).
    pub(super) async fn build_days(&self, builder: &DayBuilder, at: DateTime<Utc>) {
        for _ in 0..BUILDER_RUNS {
            let counts = builder
                .run_at(at)
                .await
                .unwrap_or_else(|error| panic!("{}: day builder at {at}: {error}", self.name));
            if counts.days_built == 0 {
                assert!(
                    counts.days_deferred == 0 && !counts.paused && !counts.leader_contended,
                    "{}: the day builder at {at} left closed dirty days unbuilt: {counts:?}",
                    self.name
                );
                return;
            }
        }
        panic!(
            "{}: the day builder still builds after {BUILDER_RUNS} runs",
            self.name
        );
    }

    /// The day builder under its own login, as the builder job runs it.
    pub(super) fn builder(&self) -> DayBuilder {
        DayBuilder::new(
            warehouse::builder(),
            self.collector.clone(),
            self.leader.clone(),
            STREAM.into(),
        )
    }

    /// `expected.ingest` of every part, whole, then the stored raw fields
    /// once the worker has processed every input.
    async fn check_ingest_and_raw(
        &mut self,
        last: DateTime<Utc>,
        compat: Option<&mut CompatTally>,
    ) -> Vec<Outcome> {
        let done = last + Span::seconds(WATERMARK_LAG_SECS + 1);
        self.set_journal_clock(done).await;
        self.catch_up(done).await;
        let mut outcomes = Vec::new();
        for (part, project) in case::parts(&self.case).into_iter().enumerate() {
            let expected = project["expected"]["ingest"]
                .as_array()
                .expect("expected.ingest");
            outcomes.push(report::compare_ingest(
                &self.name,
                part,
                expected,
                &self.answers[part],
            ));
            outcomes.push(replay::compare_resend(
                &self.name,
                part,
                expected,
                &self.resends[part],
            ));
            let rows = warehouse::raw_rows(self.tenants[part].project).await;
            let environments = self.tenants[part]
                .environments
                .iter()
                .map(|(name, (id, _))| (name.clone(), *id))
                .collect();
            outcomes.push(report::compare_days(
                &self.name,
                part,
                &warehouse::days(self.tenants[part].project).await,
                done.date_naive(),
            ));
            outcomes.push(report::compare_raw(
                &self.name,
                part,
                project,
                &environments,
                &self.answers[part],
                &rows,
            ));
            outcomes.extend(self.compare_usage(part, project).await);
        }
        outcomes.extend(self.replay_end().await);
        let later = self.quiet_days(done, &mut outcomes).await;
        outcomes.extend(self.fault_outcomes().await);
        // Before the control, which drops a raw partition.
        outcomes.extend(self.twin_rows().await);
        outcomes.push(control::salt_outcome(&self.control_admin, &self.name).await);
        if let Some(compat) = compat {
            outcomes.push(self.compat(compat).await);
        }
        if replay::CONTROL_CASES.contains(&self.name.as_str()) {
            outcomes.push(self.wrong_max_control(later).await);
        }
        outcomes
    }

    /// The month of `at` in `quota_usage` once the sampler has counted the
    /// month's last input (`usage::quota_month`).
    async fn count_quota(&mut self, at: DateTime<Utc>) {
        usage::await_sampler(&self.name, &self.journal_admin).await;
        for (part, tenant) in self.tenants.iter().enumerate() {
            let kinds = tenant
                .environments
                .keys()
                .map(|name| (usage::env_kind(name), name.clone()))
                .collect();
            let month = usage::quota_month(&self.journal_admin, tenant.project, at, &kinds).await;
            for (key, counts) in month {
                assert!(
                    self.quota[part].insert(key.clone(), counts).is_none(),
                    "{}: quota_usage month {key:?} read twice",
                    self.name
                );
            }
        }
    }

    /// `expected.usage` of one part against the ledger (caught up with the
    /// worker by the last `catch_up`) and the `quota_usage` months.
    async fn compare_usage(&self, part: usize, project: &Value) -> Vec<Outcome> {
        let expected = &project["expected"]["usage"];
        let environments = self.tenants[part]
            .environments
            .iter()
            .map(|(name, (id, _))| (*id, name.clone()))
            .collect();
        let ledger = usage::ledger_usage(&self.control_admin, &environments).await;
        vec![
            usage::compare(&self.name, part, "ledger", expected, &ledger),
            usage::compare(&self.name, part, "quota_usage", expected, &self.quota[part]),
        ]
    }

    async fn finish(mut self) {
        if let Some((stop, task)) = self.sampler.take() {
            let _ = stop.send(());
            let stopped = tokio::time::timeout(Duration::from_secs(20), task).await;
            assert!(
                matches!(stopped, Ok(Ok(Ok(())))),
                "{}: the budget sampler did not stop cleanly: {stopped:?}",
                self.name
            );
        }
        metrilark_processing::set_worker_clock(None);
        metrilark_query::set_clock(None);
        metrilark_ingestion::salt::set_clock(None);
        metrilark_ingestion::pg_control::set_control_clock(None);
        self.journal_admin.close().await;
        self.control_admin.close().await;
        self.ledger.journal.close().await;
        self.ledger.control.close().await;
        self.worker_journal.close().await;
        self.collector.close().await;
        self.fixture.journal.drop_copy(&self.journal_db).await;
        self.fixture.control.drop_copy(&self.control_db).await;
    }
}

/// The ignored, fail-closed test run by `run.py` (`scripts/ci.sh --only e2e-golden`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the e2e-golden fixture: python3 -I tests/e2e-golden/run.py"]
async fn golden_cases_through_the_real_chain() {
    let outcomes = run_all().await;
    report::summarize(&outcomes);
    if let Ok(only) = std::env::var(ONLY) {
        panic!("{ONLY}={only}: a subset of the golden cases ran, which is not a pass");
    }
}
