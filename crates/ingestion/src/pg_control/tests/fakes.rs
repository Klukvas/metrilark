//! Scripted loader, budget source and a UTC clock that follows tokio time,
//! so `tokio::time::advance` moves both clocks together; [`TokioClock::step`]
//! moves the UTC clock alone, as an NTP step would.
use super::super::engine::{ControlCore, LoadLimits};
use super::super::source::{
    BudgetRead, BudgetSource, LoadError, LoadProgress, RecordLoader, UtcClock,
};
use crate::SourceClass;
use crate::budget_sampler::{Mode, limits};
use crate::http::{
    Credential, EntitlementState, KeyChannel, PlanEntitlements, ProjectState, Resolved,
};
use crate::journal::{
    AuthorizedTenant, BudgetSnapshot as ContextBudget, Coverage, DurabilityMode, EnvKind,
    IngestContext, TariffVersion, TimezoneState,
};
use crate::journal_pg::{BudgetSnapshot, GlobalBudget, OrganizationBudget};
use chrono::{DateTime, Duration as Signed, Utc};
use secrecy::ExposeSecret;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

pub(super) const ORGANIZATION: Uuid = Uuid::from_u128(1);

pub(super) fn start() -> DateTime<Utc> {
    "2026-11-11T10:00:00Z".parse().expect("time")
}

/// Generous limits for the tests that are not about them.
pub(super) const LIMITS: LoadLimits = LoadLimits {
    sync: 16,
    background: 8,
};

#[derive(Clone, Debug)]
pub(super) struct TokioClock {
    utc: DateTime<Utc>,
    base: Instant,
    step: Arc<Mutex<Signed>>,
}

impl TokioClock {
    pub(super) fn new() -> Self {
        Self {
            utc: start(),
            base: Instant::now(),
            step: Arc::new(Mutex::new(Signed::zero())),
        }
    }
    /// Moves the UTC clock by `by` (negative: back) without moving tokio time.
    pub(super) fn step(&self, by: Signed) {
        *self.step.lock().expect("step") += by;
    }
}

impl UtcClock for TokioClock {
    fn now(&self) -> DateTime<Utc> {
        let step = *self.step.lock().expect("step");
        self.utc + Signed::from_std(Instant::now() - self.base).expect("elapsed") + step
    }
}

#[derive(Clone, Debug)]
pub(super) enum Reply {
    Record,
    /// Answers after this long (tokio time).
    Slow(Duration),
    Unknown,
    /// Answers "unknown" after this long (tokio time).
    SlowUnknown(Duration),
    Fail,
    PlanFail,
    PlanHang,
    Hang,
    /// A record for this one credential, "unknown" for every other.
    Only(String),
}

/// Every reply shares one template; the loader stamps the send instants.
#[derive(Debug)]
pub(super) struct FakeLoader {
    reply: Mutex<Reply>,
    template: Mutex<Resolved>,
    calls: AtomicUsize,
    running: AtomicUsize,
    peak: AtomicUsize,
}

/// One load in progress; counted out on drop, so a cancelled load leaves too.
struct Running<'a>(&'a FakeLoader);

impl<'a> Running<'a> {
    fn enter(loader: &'a FakeLoader) -> Self {
        let running = loader.running.fetch_add(1, Ordering::SeqCst) + 1;
        loader.peak.fetch_max(running, Ordering::SeqCst);
        Self(loader)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FakeLoader {
    pub(super) fn set(&self, reply: Reply) {
        *self.reply.lock().expect("reply") = reply;
    }
    pub(super) fn shape(&self, change: impl FnOnce(&mut Resolved)) {
        change(&mut self.template.lock().expect("template"));
    }
    pub(super) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    /// The most loads that were ever in progress at once.
    pub(super) fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
}

impl RecordLoader for Arc<FakeLoader> {
    async fn load(
        &self,
        credential: &Credential,
        sent: Instant,
        sent_utc: DateTime<Utc>,
        progress: &LoadProgress,
    ) -> Result<Resolved, LoadError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _running = Running::enter(self);
        let reply = self.reply.lock().expect("reply").clone();
        match reply {
            Reply::Record => {}
            Reply::Slow(delay) => tokio::time::sleep(delay).await,
            Reply::Unknown => return Err(LoadError::Unknown),
            Reply::SlowUnknown(delay) => {
                tokio::time::sleep(delay).await;
                return Err(LoadError::Unknown);
            }
            Reply::Fail => return Err(LoadError::Unavailable),
            Reply::PlanFail => return Err(LoadError::PlanUnavailable),
            Reply::PlanHang => {
                progress.plan();
                std::future::pending::<()>().await;
            }
            Reply::Hang => std::future::pending::<()>().await,
            Reply::Only(known) if credential.expose_secret() != known => {
                return Err(LoadError::Unknown);
            }
            Reply::Only(_) => {}
        }
        let template = self.template.lock().expect("template").clone();
        Ok(stamp(template, credential.channel, sent, sent_utc))
    }
}

fn stamp(template: Resolved, channel: KeyChannel, sent: Instant, at: DateTime<Utc>) -> Resolved {
    let until = template
        .not_after
        .map_or(at + Signed::seconds(60), |bound| {
            bound.min(at + Signed::seconds(60))
        });
    let coverage = Coverage { from: at, until };
    Resolved {
        key_channel: channel,
        tenant: AuthorizedTenant {
            source_class: match channel {
                KeyChannel::Public => SourceClass::PublicBrowser,
                KeyChannel::Backend => SourceClass::TrustedServer,
            },
            ..template.tenant.clone()
        },
        fetched_at: sent,
        fetched_at_utc: at,
        context: Arc::new(IngestContext {
            cp_valid_until: until,
            coverage,
            ..template.context.as_ref().clone()
        }),
        ..template
    }
}

#[derive(Debug)]
pub(super) struct FakeBudget {
    reply: Mutex<BudgetRead>,
    reads: AtomicUsize,
    delay: Mutex<Duration>,
    panics: AtomicUsize,
}

impl FakeBudget {
    pub(super) fn set(&self, reply: BudgetRead) {
        *self.reply.lock().expect("budget") = reply;
    }
    /// Every read takes this long (tokio time).
    pub(super) fn delay(&self, delay: Duration) {
        *self.delay.lock().expect("delay") = delay;
    }
    /// The next `count` reads panic.
    pub(super) fn panic_next(&self, count: usize) {
        self.panics.store(count, Ordering::SeqCst);
    }
    pub(super) fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

/// A budget source that always answers with every budget open.
pub(super) fn open_budget_source() -> Arc<FakeBudget> {
    Arc::new(FakeBudget {
        reply: Mutex::new(BudgetRead::snapshot(open_budget())),
        reads: AtomicUsize::new(0),
        delay: Mutex::new(Duration::ZERO),
        panics: AtomicUsize::new(0),
    })
}

impl BudgetSource for Arc<FakeBudget> {
    async fn read(&self) -> BudgetRead {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let delay = *self.delay.lock().expect("delay");
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let panicking = self
            .panics
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            });
        assert!(panicking.is_err(), "scripted budget read panic");
        self.reply.lock().expect("budget").clone()
    }
}

/// A snapshot written at the read: every budget open.
pub(in crate::pg_control) fn open_budget() -> BudgetSnapshot {
    BudgetSnapshot {
        global: GlobalBudget {
            unprocessed_bytes: 0,
            side_pool_bytes: 0,
            key_bytes: 0,
            free_bytes: 100 * limits().free_min_bytes,
            mode: Mode::Synchronous,
            n_live: 1,
            horizon_lag_ms: 0,
        },
        organizations: HashMap::new(),
        quota: HashMap::new(),
        counted: Some(crate::journal_pg::CountedBoundary {
            epoch: 1,
            txid: None,
        }),
        quota_epoch_ready: true,
        written_at: start(),
        server_age_ms: 0,
    }
}

/// Free space below 2 GiB: `VolumeLow` for everyone.
pub(super) fn low_volume() -> BudgetSnapshot {
    let open = open_budget();
    BudgetSnapshot {
        global: GlobalBudget {
            free_bytes: 0,
            ..open.global
        },
        ..open
    }
}

/// The organization holds its whole key share: 429, not 503.
pub(super) fn key_share_full() -> BudgetSnapshot {
    let budget = OrganizationBudget {
        key_bytes: limits().organization_key_bytes,
        ..OrganizationBudget::default()
    };
    BudgetSnapshot {
        organizations: HashMap::from([(ORGANIZATION, budget)]),
        ..open_budget()
    }
}

pub(super) type Core = ControlCore<Arc<FakeLoader>, Arc<FakeBudget>, TokioClock>;

pub(super) struct Rig {
    pub(super) core: Core,
    pub(super) loader: Arc<FakeLoader>,
    pub(super) budget: Arc<FakeBudget>,
    pub(super) clock: TokioClock,
}

impl Rig {
    pub(super) fn new() -> Self {
        Self::with_limits(LIMITS)
    }
    pub(super) fn with_limits(limits: LoadLimits) -> Self {
        let loader = Arc::new(FakeLoader {
            reply: Mutex::new(Reply::Record),
            template: Mutex::new(template()),
            calls: AtomicUsize::new(0),
            running: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        });
        let budget = open_budget_source();
        let clock = TokioClock::new();
        Self {
            core: ControlCore::new(loader.clone(), budget.clone(), clock.clone(), limits)
                .with_local_delta(crate::journal_pg::LocalDelta::default()),
            loader,
            budget,
            clock,
        }
    }
    /// Shared between tasks, with `sync` request slots and `background` ones.
    pub(super) fn limited(sync: usize, background: usize) -> Arc<Self> {
        Arc::new(Self::with_limits(LoadLimits { sync, background }))
    }
    pub(super) fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }
}

pub(super) fn template() -> Resolved {
    Resolved {
        tenant: AuthorizedTenant {
            organization_id: ORGANIZATION,
            project_id: Uuid::from_u128(2),
            environment_id: Uuid::from_u128(3),
            env_kind: EnvKind::Production,
            source_class: SourceClass::PublicBrowser,
            generation: 1,
        },
        key_channel: KeyChannel::Public,
        project_state: ProjectState::Active,
        organization_hold: false,
        ingest_paused_at: None,
        fetched_at: Instant::now(),
        fetched_at_utc: start(),
        plan: PlanEntitlements {
            quota: None,
            state: EntitlementState::Internal,
            ingest_allowed_from: Some(start() - Signed::days(1)),
            ingest_stops_at: None,
        },
        context: Arc::new(context()),
        budget_refusal: None,
        admission: None,
        key_id: Uuid::from_u128(4),
        stale_until: None,
        not_after: None,
    }
}

fn context() -> IngestContext {
    let coverage = Coverage {
        from: start(),
        until: start() + Signed::seconds(60),
    };
    IngestContext {
        cp_version: 1,
        cp_valid_until: coverage.until,
        ingest_paused_at: None,
        config_version: 1,
        coverage: coverage.clone(),
        settings: Default::default(),
        tariff_versions: vec![TariffVersion {
            effective_from: start() - Signed::days(1),
            version: 1,
        }],
        timezone: TimezoneState {
            timezone: chrono_tz::UTC,
            floor_date: None,
            floor_day_start: None,
            effective_at: None,
            pending: None,
        },
        salts: vec![],
        budgets: ContextBudget {
            coverage,
            available_record_bytes: 0,
            available_event_keys: 0,
            available_business_keys: 0,
            durability: DurabilityMode::Synchronous,
        },
        step6: None,
        current_kid: 1,
    }
}
