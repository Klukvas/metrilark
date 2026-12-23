//! The two I/O seams of the control-plane core and its UTC clock. The core
//! owns caching and timing; implementations only read.
use crate::http::{Credential, Resolved};
use crate::journal_pg::BudgetSnapshot;
use chrono::{DateTime, Utc};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::time::Instant;

/// Why a record could not be produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadError {
    /// A definite "no": no live key row, or the key prefix names another
    /// environment than its row. The only answer the negative cache keeps.
    Unknown,
    /// Anything else: primary error, unreadable or missing dependent row.
    Unavailable,
    /// The key and its scope were read, but organization_plan_view was unavailable.
    PlanUnavailable,
}

/// A read cancelled by the outer deadline must retain the failed CP stage.
/// This belongs to one request and does not move its deadline or cache age.
#[derive(Default)]
pub(crate) struct LoadProgress(AtomicBool);
impl LoadProgress {
    pub(crate) fn plan(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub(crate) fn record(&self) {
        self.0.store(false, Ordering::Relaxed);
    }
    pub(crate) fn timeout(&self) -> LoadError {
        if self.0.load(Ordering::Relaxed) {
            LoadError::PlanUnavailable
        } else {
            LoadError::Unavailable
        }
    }
}

/// Reads one control-plane record from primary.
///
/// The returned record carries no budget verdict: the core overlays one from
/// the current snapshot on every serve. `sent`/`sent_utc` are the request send
/// instants and become `fetched_at`/`fetched_at_utc`.
pub(crate) trait RecordLoader: Send + Sync + 'static {
    fn load(
        &self,
        credential: &Credential,
        sent: Instant,
        sent_utc: DateTime<Utc>,
        progress: &LoadProgress,
    ) -> impl Future<Output = Result<Resolved, LoadError>> + Send;
}

/// One read of the journal budget snapshot.
#[derive(Clone, Debug)]
pub(crate) enum BudgetRead {
    Snapshot(Box<BudgetSnapshot>),
    /// A successful read without a global row.
    NoGlobalRow,
    Failed,
}

pub(crate) trait BudgetSource: Send + Sync + 'static {
    fn read(&self) -> impl Future<Output = BudgetRead> + Send;
}

pub(crate) trait UtcClock: Send + Sync + 'static {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SystemClock;

impl UtcClock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        #[cfg(feature = "test-hooks")]
        if let Some(fixed) = *control_clock().lock().expect("control clock") {
            return fixed;
        }
        Utc::now()
    }
}

/// Pin (or clear) the wall clock of [`SystemClock`]: the golden end-to-end
/// harness (3-07) runs the journal on a fixture clock, and the budget coverage
/// the writer compares with `received_at` is built from this one. Compiled
/// only with `test-hooks`.
#[cfg(feature = "test-hooks")]
pub fn set_control_clock(fixed: Option<DateTime<Utc>>) {
    *control_clock().lock().expect("control clock") = fixed;
}

#[cfg(feature = "test-hooks")]
fn control_clock() -> &'static std::sync::Mutex<Option<DateTime<Utc>>> {
    use std::sync::{Mutex, OnceLock};
    static CLOCK: OnceLock<Mutex<Option<DateTime<Utc>>>> = OnceLock::new();
    CLOCK.get_or_init(|| Mutex::new(None))
}

impl BudgetRead {
    pub(crate) fn snapshot(snapshot: BudgetSnapshot) -> Self {
        Self::Snapshot(Box::new(snapshot))
    }
}
