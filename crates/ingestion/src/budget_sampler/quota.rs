//! Publish exactly twelve dimensions for each organization with a known window.
use super::error::ReportingError;
use super::quota_cache::{WindowCache, WindowEvidence};
use super::quota_windows::{self, QuotaWindow};
use super::unpublished::UnpublishedOrganizations;
use super::{CycleDelta, HookError, SamplerCycleHook, SamplerEvent};
use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use sqlx::PgPool;
use sqlx::Row as _;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;
use uuid::Uuid;

/// The cleanup of organizations without a window runs on a reporting tick of
/// its own, never inside the cycle transaction that moves the cursor
/// (ADR-0001 §9): at leadership and then hourly (2-35).
pub const WINDOWLESS_EVERY: Duration = Duration::from_secs(60 * 60);
/// A cleanup that ended its budget with full portions comes back sooner.
const WINDOWLESS_CATCH_UP: Duration = Duration::from_secs(5 * 60);
/// New portions start only within this budget: with one more statement at
/// its 10 s timeout and the detector delivery the tick keeps the 30 s bound.
const WINDOWLESS_BUDGET: Duration = Duration::from_secs(5);
const WINDOWLESS_PORTION: u64 = 1000;

#[derive(Debug)]
pub struct QuotaRows {
    pool: PgPool,
    mirror: Mutex<super::mirror::Mirror>,
    anomaly: Mutex<super::anomaly::Detector>,
    cache: Mutex<WindowCache>,
    /// Admission's refusals for lack of quota rows (shared with `PgControl`).
    unpublished: std::sync::Arc<UnpublishedOrganizations>,
    evidence: Mutex<PublicationWindows>,
    events: std::sync::Mutex<Vec<SamplerEvent>>,
    /// The previous reporting tick read the mirror snapshot.
    mirror_turn: AtomicBool,
    /// When the windowless cleanup is due again; `None` is due now.
    windowless_at: std::sync::Mutex<Option<Instant>>,
    #[cfg(feature = "test-hooks")]
    fixed: bool,
}

/// One reporting tick reads either a detector page or the mirror snapshot
/// from the journal, never both: each alone stays within the runner's 30 s
/// bound even when every statement nears its 10 s timeout. The mirror takes
/// a tick only when it is due and has committed windows to publish, and
/// never two ticks in a row, so slow ticks cannot starve the detector.
fn mirror_turn(due: bool, has_windows: bool, previous_was_mirror: bool) -> bool {
    due && has_windows && !previous_was_mirror
}

/// The windowless cleanup yields to the mirror and needs a usable CP list:
/// only that list says which organizations have no window.
fn windowless_turn(due: bool, mirror: bool, listed: bool) -> bool {
    due && !mirror && listed
}

/// A drained cleanup waits an hour, one stopped by its budget five minutes;
/// a failed one an hour, so a broken statement never takes every tick.
fn windowless_next(drained: Option<bool>) -> Duration {
    match drained {
        Some(false) => WINDOWLESS_CATCH_UP,
        Some(true) | None => WINDOWLESS_EVERY,
    }
}

/// Only apply() stages bounds, and only its successful COMMIT makes them usable.
#[derive(Debug, Default)]
struct PublicationWindows {
    staged: Option<WindowEvidence>,
    committed: Option<WindowEvidence>,
}

impl PublicationWindows {
    fn committed(&mut self) {
        self.committed = self.staged.take();
    }
}

impl QuotaRows {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            mirror: Mutex::default(),
            anomaly: Mutex::default(),
            evidence: Mutex::default(),
            cache: Mutex::new(WindowCache::default()),
            unpublished: std::sync::Arc::default(),
            events: std::sync::Mutex::default(),
            mirror_turn: AtomicBool::new(false),
            windowless_at: std::sync::Mutex::new(None),
            #[cfg(feature = "test-hooks")]
            fixed: false,
        }
    }

    /// Read the CP windows early for organizations admission refused because
    /// their quota rows are not published yet (a new organization).
    pub fn with_unpublished(
        mut self,
        unpublished: std::sync::Arc<UnpublishedOrganizations>,
    ) -> Self {
        self.unpublished = unpublished;
        self
    }

    #[cfg(feature = "test-hooks")]
    pub async fn flush_for_test(
        &self,
        connection: &mut PgConnection,
        instance_id: &str,
    ) -> Result<(), super::SamplerError> {
        self.anomaly_for_publication(connection, true).await?;
        let Some(windows) = self.evidence.lock().await.committed.clone() else {
            self.failed(
                "publication_unavailable",
                self.cache.lock().await.report(Instant::now()),
            );
            return Ok(());
        };
        let events = self
            .mirror
            .lock()
            .await
            .publish(
                connection,
                &self.pool,
                instance_id,
                &windows.windows,
                windows.skipped,
                true,
            )
            .await?;
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(events);
        Ok(())
    }

    #[cfg(feature = "test-hooks")]
    pub async fn anomaly_for_test(
        &self,
        connection: &mut PgConnection,
    ) -> Result<(), super::SamplerError> {
        let events = self
            .anomaly
            .lock()
            .await
            .run(connection, &self.pool, true)
            .await?;
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(events);
        Ok(())
    }

    #[cfg(feature = "test-hooks")]
    pub async fn anomaly_scanned_for_test(&self, hour: DateTime<Utc>) -> bool {
        self.anomaly.lock().await.scanned_for_test(hour)
    }

    #[cfg(feature = "test-hooks")]
    pub async fn anomaly_queued_for_test(
        &self,
        hour: DateTime<Utc>,
        projects: &[Uuid],
    ) -> Vec<usize> {
        self.anomaly.lock().await.queued_for_test(hour, projects)
    }

    /// The windowless retention SQL with an explicit CP listing.
    #[cfg(feature = "test-hooks")]
    pub async fn prune_windowless_for_test(
        connection: &mut PgConnection,
        listed: &[Uuid],
    ) -> Result<u64, HookError> {
        prune_windowless(connection, listed)
            .await
            .map_err(|error| HookError::database("quota_retention_windowless", &error))
    }

    /// Exercise the production SQL pause independently of the runner's early gate.
    #[cfg(feature = "test-hooks")]
    pub async fn prune_for_test(
        connection: &mut PgConnection,
        windows: &[QuotaWindow],
        now: DateTime<Utc>,
    ) -> Result<(), HookError> {
        prune(connection, windows, now).await
    }

    /// Journal integration fixtures supply explicit CP evidence, never inferred bounds.
    #[cfg(feature = "test-hooks")]
    pub fn with_windows(pool: PgPool, windows: Vec<QuotaWindow>) -> Self {
        Self {
            pool,
            mirror: Mutex::default(),
            anomaly: Mutex::default(),
            evidence: Mutex::default(),
            cache: Mutex::new(WindowCache::default().after_attempt(Instant::now(), Some(windows))),
            unpublished: std::sync::Arc::default(),
            events: std::sync::Mutex::default(),
            mirror_turn: AtomicBool::new(false),
            windowless_at: std::sync::Mutex::new(None),
            fixed: true,
        }
    }
}

impl SamplerCycleHook for QuotaRows {
    async fn prepare(&self, observed_at: DateTime<Utc>) -> Result<(), HookError> {
        #[cfg(feature = "test-hooks")]
        if self.fixed {
            return Ok(());
        }
        let now = Instant::now();
        let mut cache = self.cache.lock().await;
        cache.note_refused(self.unpublished.take());
        if !cache.due(now, observed_at) {
            return Ok(());
        }
        drop(cache);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            quota_windows::load(&self.pool),
        )
        .await;
        let mut cache = self.cache.lock().await;
        let (windows, failure) = match result {
            Ok(Ok(windows)) => (Some(windows), None),
            Ok(Err(_)) => (None, Some("database")),
            Err(_) => (None, Some("timeout")),
        };
        if let Some(reason) = failure {
            self.failed(reason, cache.report(now));
        }
        *cache = cache.after_attempt(now, windows);
        // A failed refresh keeps evidence only until the original deadline of
        // the last successful read (`quota_cache::MAX_AGE`: stale-if-error
        // horizon plus one read interval). An expired/unknown window produces
        // no current quota row.
        Ok(())
    }

    async fn committed(&self, publication: super::CyclePublication) {
        let mut evidence = self.evidence.lock().await;
        evidence.committed();
        drop(evidence);
        self.mirror.lock().await.observe(publication);
        self.anomaly.lock().await.observe(publication);
    }
    async fn leadership_acquired(&self) {
        self.mirror_turn.store(false, Ordering::Relaxed);
        *self
            .windowless_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.mirror.lock().await.leadership_acquired();
        *self.anomaly.lock().await = super::anomaly::Detector::default();
        *self.evidence.lock().await = PublicationWindows::default();
    }
    async fn leadership_lost(&self) {
        self.mirror.lock().await.failed();
        *self.anomaly.lock().await = super::anomaly::Detector::default();
        *self.evidence.lock().await = PublicationWindows::default();
    }
    async fn reporting_failed(&self) {
        self.mirror.lock().await.failed();
    }
    async fn published(
        &self,
        connection: &mut PgConnection,
        instance_id: &str,
    ) -> Result<(), super::SamplerError> {
        let committed = self.evidence.lock().await.committed.clone();
        let due = self.mirror.lock().await.due(Instant::now());
        let previous = self.mirror_turn.load(Ordering::Relaxed);
        let mirror = mirror_turn(due, committed.is_some(), previous);
        self.mirror_turn.store(mirror, Ordering::Relaxed);
        let now = Instant::now();
        let listed = self.cache.lock().await.listed(now);
        let windowless = windowless_turn(self.windowless_due(now), mirror, listed.is_some());
        // On a mirror or cleanup tick the detector only delivers queued keys.
        self.anomaly_for_publication(connection, !mirror && !windowless)
            .await?;
        if let Some(listed) = listed.filter(|_| windowless) {
            self.windowless(connection, &listed).await?;
        }
        let Some(windows) = committed else {
            self.failed(
                "publication_unavailable",
                self.cache.lock().await.report(Instant::now()),
            );
            return Ok(());
        };
        if !mirror {
            return Ok(());
        }
        let events = self
            .mirror
            .lock()
            .await
            .publish(
                connection,
                &self.pool,
                instance_id,
                &windows.windows,
                windows.skipped,
                false,
            )
            .await?;
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(events);
        Ok(())
    }

    async fn apply(
        &self,
        transaction: &mut PgConnection,
        delta: &CycleDelta,
    ) -> Result<(), HookError> {
        let cache = self.cache.lock().await;
        let now = Instant::now();
        let windows = cache.usable(now).to_vec();
        drop(cache);
        // 2-38: a window that ended while the CP read is behind keeps its own
        // publication. Retention authority is not extended with it: `retention`
        // answers None for a window that is no longer active, so the bridge
        // prunes nothing.
        let published: Vec<_> = windows
            .into_iter()
            .filter(|window| window.published(delta.observed_at).is_some())
            .collect();
        publish(transaction, &published).await?;
        prune(transaction, &published, delta.observed_at).await?;
        let known = self.cache.lock().await.known();
        let unknown = unknown_counted(transaction, delta, &known).await?;
        let mut cache = self.cache.lock().await;
        let evidence = cache.counted_evidence(Instant::now(), delta.observed_at, unknown);
        drop(cache);
        self.evidence.lock().await.staged = evidence;
        Ok(())
    }

    fn take_events(&self) -> Vec<SamplerEvent> {
        std::mem::take(&mut *self.events.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl QuotaRows {
    async fn anomaly_for_publication(
        &self,
        connection: &mut PgConnection,
        scan: bool,
    ) -> Result<(), super::SamplerError> {
        let events = self
            .anomaly
            .lock()
            .await
            .run(connection, &self.pool, scan)
            .await?;
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(events);
        Ok(())
    }

    fn windowless_due(&self, now: Instant) -> bool {
        self.windowless_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_none_or(|at| at <= now)
    }

    /// Portions in autocommit, each its own short transaction, until one
    /// comes back short or the budget ends. A server error is reported and
    /// retried on the next turn; a lost session ends the tick.
    async fn windowless(
        &self,
        connection: &mut PgConnection,
        listed: &[Uuid],
    ) -> Result<(), super::SamplerError> {
        let started = Instant::now();
        let result = loop {
            match prune_windowless(connection, listed).await {
                Ok(deleted) if deleted < WINDOWLESS_PORTION => break Ok(true),
                Ok(_) if started.elapsed() >= WINDOWLESS_BUDGET => break Ok(false),
                Ok(_) => {}
                Err(error) => break Err(error),
            }
        };
        *self
            .windowless_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            Some(Instant::now() + windowless_next(result.as_ref().ok().copied()));
        let Err(error) = result else {
            return Ok(());
        };
        ReportingError::journal("quota_retention_windowless", error).reason()?;
        metrics::counter!("budget_sampler_quota_retention_failures_total", "reason" => "database")
            .increment(1);
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(SamplerEvent::QuotaRetentionFailed { reason: "database" });
        Ok(())
    }

    /// Failures affect both the metric and error event at most once a minute.
    fn failed(&self, reason: &'static str, report: bool) {
        if !report {
            return;
        }
        metrics::counter!("budget_sampler_quota_window_refresh_failures_total", "reason" => reason)
            .increment(1);
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(SamplerEvent::QuotaWindowsUnavailable { reason });
    }
}

/// Organizations this cycle counted that the cache neither has nor knows to
/// be absent: an anti-join over the cycle's own primary-key range, bounded.
async fn unknown_counted(
    connection: &mut PgConnection,
    delta: &CycleDelta,
    known: &[Uuid],
) -> Result<Vec<Uuid>, HookError> {
    let Some(to) = delta.to.filter(|_| delta.rows > 0) else {
        return Ok(Vec::new());
    };
    let rows = match delta.from {
        Some(from) => sqlx::query("SELECT DISTINCT e.organization_id FROM journal.event e LEFT JOIN unnest($5::uuid[]) AS k(organization_id) ON k.organization_id = e.organization_id WHERE (e.txid, e.seq) > ($1::xid8, $2::bigint) AND (e.txid, e.seq) <= ($3::xid8, $4::bigint) AND k.organization_id IS NULL ORDER BY e.organization_id LIMIT 64")
            .bind(from.txid_text()).bind(from.seq).bind(to.txid_text()).bind(to.seq).bind(known)
            .fetch_all(&mut *connection).await,
        None => sqlx::query("SELECT DISTINCT e.organization_id FROM journal.event e LEFT JOIN unnest($3::uuid[]) AS k(organization_id) ON k.organization_id = e.organization_id WHERE (e.txid, e.seq) <= ($1::xid8, $2::bigint) AND k.organization_id IS NULL ORDER BY e.organization_id LIMIT 64")
            .bind(to.txid_text()).bind(to.seq).bind(known)
            .fetch_all(&mut *connection).await,
    }
    .map_err(|error| HookError::database("quota_unknown_organizations", &error))?;
    rows.iter()
        .map(|row| row.try_get(0))
        .collect::<Result<_, _>>()
        .map_err(|error| HookError::database("quota_unknown_organizations", &error))
}

/// budget_sampler has no DELETE on budget_snapshot: a quota row of an
/// organization whose window became unknown keeps its old `written_at`.
/// Only rows stamped with the global row's `written_at` are current.
async fn publish(connection: &mut PgConnection, windows: &[QuotaWindow]) -> Result<(), HookError> {
    let mut organizations = Vec::new();
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    for window in windows {
        if let (Some(start), Some(end)) = (window.start, window.end) {
            organizations.push(window.organization_id);
            starts.push(start);
            ends.push(end);
        }
    }
    sqlx::query("WITH windows AS MATERIALIZED (SELECT w.organization_id, w.start_at, w.end_at FROM unnest($1::uuid[], $2::timestamptz[], $3::timestamptz[]) w(organization_id, start_at, end_at) CROSS JOIN journal.budget_snapshot g WHERE g.scope = 'global' AND w.start_at <= g.written_at), counts AS MATERIALIZED (SELECT q.organization_id, q.env_kind, q.source_class, q.bill_class, pg_catalog.sum(q.count)::bigint AS count FROM journal.quota_usage q JOIN windows w ON q.organization_id = w.organization_id CROSS JOIN journal.budget_snapshot g WHERE g.scope = 'global' AND q.hour_utc >= w.start_at AND q.hour_utc <= g.written_at AND q.hour_utc < w.end_at GROUP BY 1,2,3,4) INSERT INTO journal.budget_snapshot AS s (scope, organization_id, env_kind, source_class, bill_class, window_count, window_start, unprocessed_bytes, organization_unprocessed_bytes, side_pool_bytes, organization_side_bytes, key_bytes, organization_key_bytes, free_bytes, mode, n_live, horizon_lag_ms, written_at) SELECT 'quota', w.organization_id, e.env_kind, c.source_class, b.bill_class, COALESCE(q.count, 0), w.start_at, g.unprocessed_bytes, 0, g.side_pool_bytes, 0, g.key_bytes, 0, g.free_bytes, g.mode, g.n_live, g.horizon_lag_ms, g.written_at FROM windows w CROSS JOIN journal.budget_snapshot g CROSS JOIN (VALUES (1::smallint),(2::smallint)) e(env_kind) CROSS JOIN (VALUES (1::smallint),(2::smallint)) c(source_class) CROSS JOIN (VALUES (1::smallint),(2::smallint),(3::smallint)) b(bill_class) LEFT JOIN counts q ON q.organization_id = w.organization_id AND q.env_kind = e.env_kind AND q.source_class = c.source_class AND q.bill_class = b.bill_class WHERE g.scope = 'global' ON CONFLICT (scope, organization_id, env_kind, source_class, bill_class) DO UPDATE SET window_count = EXCLUDED.window_count, window_start = EXCLUDED.window_start, unprocessed_bytes = EXCLUDED.unprocessed_bytes, organization_unprocessed_bytes = EXCLUDED.organization_unprocessed_bytes, side_pool_bytes = EXCLUDED.side_pool_bytes, organization_side_bytes = EXCLUDED.organization_side_bytes, key_bytes = EXCLUDED.key_bytes, organization_key_bytes = EXCLUDED.organization_key_bytes, free_bytes = EXCLUDED.free_bytes, mode = EXCLUDED.mode, n_live = EXCLUDED.n_live, horizon_lag_ms = EXCLUDED.horizon_lag_ms, written_at = EXCLUDED.written_at")
        .bind(organizations).bind(starts).bind(ends).execute(&mut *connection).await
        .map_err(|error| HookError::database("quota_publish", &error))?;
    Ok(())
}

/// Bounded per cycle. SQL repeats the pause so a held/staged seed image or an
/// unfinished journal operation is never pruned, whatever the caller decided,
/// and never removes an hour younger than 62 days before this publication.
async fn prune(
    connection: &mut PgConnection,
    windows: &[QuotaWindow],
    now: DateTime<Utc>,
) -> Result<(), HookError> {
    let mut organizations = Vec::new();
    let mut cutoffs = Vec::new();
    let mut ends = Vec::new();
    for window in windows {
        if let (Some(before), Some(end)) = (window.retention(now), window.end) {
            organizations.push(window.organization_id);
            cutoffs.push(before);
            ends.push(end);
        }
    }
    sqlx::query("DELETE FROM journal.quota_usage q WHERE q.ctid IN (SELECT old.ctid FROM journal.quota_usage old JOIN unnest($1::uuid[], $2::timestamptz[], $3::timestamptz[]) w(organization_id, before_at, end_at) ON old.organization_id = w.organization_id CROSS JOIN journal.budget_snapshot g CROSS JOIN journal.journal_meta m WHERE g.scope = 'global' AND g.written_at < w.end_at AND old.hour_utc < w.before_at AND old.hour_utc < g.written_at - interval '62 days' AND (g.seed_phase IS NULL OR g.seed_phase = 'verified') AND m.phase = 'active' AND (m.operation_id IS NULL OR (g.seed_phase = 'verified' AND g.seed_target_dataset_id = m.dataset_id AND g.seed_target_activation_id = m.activation_id AND g.seed_target_epoch = m.epoch)) ORDER BY old.hour_utc, old.organization_id, old.project_id, old.env_kind, old.source_class, old.bill_class LIMIT 1000)")
        .bind(organizations).bind(cutoffs).bind(ends).execute(&mut *connection).await
        .map_err(|error| HookError::database("quota_retention", &error))?;
    Ok(())
}

/// Organizations without a current window (trial over, subscription
/// cancelled, organization deleted): the hours older than 62 days before the
/// last publication, under the same pause as `prune`, one portion per call
/// (2-35). The organizations are walked along the primary-key prefix (one
/// index probe each), and only the rows of unlisted ones are read: no scan of
/// the whole table, no index on `hour_utc` to slow the hot upsert. Only a
/// usable CP read says who has no window; even a wrong absence keeps the 62
/// days that `journal.quota_usage_hourly` reconciliation and `restore_gap` read.
async fn prune_windowless(
    connection: &mut PgConnection,
    listed: &[Uuid],
) -> Result<u64, sqlx::Error> {
    let done = sqlx::query("WITH RECURSIVE orgs(organization_id) AS ((SELECT u.organization_id FROM journal.quota_usage u ORDER BY u.organization_id LIMIT 1) UNION ALL SELECT (SELECT u.organization_id FROM journal.quota_usage u WHERE u.organization_id > o.organization_id ORDER BY u.organization_id LIMIT 1) FROM orgs o WHERE o.organization_id IS NOT NULL) DELETE FROM journal.quota_usage q WHERE q.ctid IN (SELECT old.ctid FROM orgs o LEFT JOIN unnest($1::uuid[]) AS k(organization_id) ON k.organization_id = o.organization_id JOIN journal.quota_usage old ON old.organization_id = o.organization_id CROSS JOIN journal.budget_snapshot g CROSS JOIN journal.journal_meta m WHERE k.organization_id IS NULL AND g.scope = 'global' AND old.hour_utc < g.written_at - interval '62 days' AND (g.seed_phase IS NULL OR g.seed_phase = 'verified') AND m.phase = 'active' AND (m.operation_id IS NULL OR (g.seed_phase = 'verified' AND g.seed_target_dataset_id = m.dataset_id AND g.seed_target_activation_id = m.activation_id AND g.seed_target_epoch = m.epoch)) ORDER BY old.organization_id, old.hour_utc, old.project_id, old.env_kind, old.source_class, old.bill_class LIMIT 1000)")
        .bind(listed).execute(&mut *connection).await?;
    Ok(done.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::time::Duration;

    #[test]
    fn windowless_cleanup_takes_its_own_rare_tick() {
        assert!(windowless_turn(true, false, true));
        assert!(
            !windowless_turn(false, false, true),
            "not due: a plain tick"
        );
        assert!(
            !windowless_turn(true, true, true),
            "the mirror keeps its tick"
        );
        assert!(
            !windowless_turn(true, false, false),
            "no CP list, no cleanup"
        );
        assert_eq!(windowless_next(Some(true)), WINDOWLESS_EVERY);
        assert_eq!(windowless_next(None), WINDOWLESS_EVERY);
        assert_eq!(windowless_next(Some(false)), WINDOWLESS_CATCH_UP);
        assert!(WINDOWLESS_BUDGET + Duration::from_secs(10) < Duration::from_secs(30));
    }

    #[test]
    fn mirror_never_takes_a_tick_without_windows_or_two_in_a_row() {
        assert!(!mirror_turn(true, false, false), "nothing to publish: scan");
        assert!(!mirror_turn(false, true, false), "not due: scan");
        // Ticks slower than the mirror period keep it due on every tick; the
        // detector still gets every other one and its cursor advances.
        let mut previous = false;
        let turns: Vec<_> = (0..6)
            .map(|_| {
                previous = mirror_turn(true, true, previous);
                previous
            })
            .collect();
        assert_eq!(turns, [true, false, true, false, true, false]);
    }

    #[test]
    fn commit_preserves_concrete_window_evidence_and_unknown_is_not_confirmed_empty() {
        let old = QuotaWindow {
            organization_id: Uuid::nil(),
            start: Some(Utc::now()),
            end: Some(Utc::now() + chrono::Duration::days(30)),
            last_start: None,
            trial: true,
        };
        let mut evidence = PublicationWindows {
            staged: Some(WindowEvidence {
                windows: vec![old.clone()],
                skipped: 0,
            }),
            committed: None,
        };
        assert!(
            evidence.committed.is_none(),
            "staged bounds cannot heartbeat before COMMIT"
        );
        evidence.committed();
        // A subsequent apply/prepare cannot rename the already committed image.
        evidence.staged = Some(WindowEvidence {
            windows: Vec::new(),
            skipped: 0,
        });
        assert_eq!(
            evidence.committed,
            Some(WindowEvidence {
                windows: vec![old],
                skipped: 0
            })
        );
        evidence.committed();
        assert_eq!(
            evidence.committed,
            Some(WindowEvidence {
                windows: Vec::new(),
                skipped: 0
            }),
            "confirmed empty supports heartbeat"
        );
        evidence.staged = None;
        evidence.committed();
        assert!(
            evidence.committed.is_none(),
            "unavailable window refresh suppresses heartbeat"
        );
    }

    #[tokio::test]
    async fn a_failed_window_read_is_an_error_event_and_not_a_failed_cycle() {
        // Nothing listens on port 1: the read fails fast, as a lost CP would.
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy_with(PgConnectOptions::new().host("127.0.0.1").port(1));
        let quota = QuotaRows::new(pool);
        quota.prepare(Utc::now()).await.expect("cycle continues");
        let events = quota.take_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            SamplerEvent::QuotaWindowsUnavailable {
                reason: "database" | "timeout"
            }
        ));
        assert_eq!(events[0].level(), "error");
        assert!(quota.take_events().is_empty(), "each failure once");
        quota.prepare(Utc::now()).await.expect("not due again");
        assert!(quota.take_events().is_empty(), "no retry before its time");
    }
}
