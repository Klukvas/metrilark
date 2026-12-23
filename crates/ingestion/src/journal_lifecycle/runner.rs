//! The scheduler: leader lock, discovery of hourly leaves, the queue of due
//! pairs and unfinished rounds (oldest deadline first), bounded forward
//! precreation that yields only to the nearest due, standby confirmations
//! deferred to the end of the pass, and the retired-kid cut.
use super::actor::ReadbackActor;
use super::closure;
use super::events::LifecycleEvent;
use super::hooks::Hooks;
use super::round::RoundOutcome;
use super::schedule;
use super::sql;
use super::timings::LifecycleTimings;
use crate::journal_readback::LEAF_SCHEMA;
use chrono::{DateTime, Utc};
use filing::{Filing, Position};
use sqlx::PgPool;
#[cfg(feature = "test-hooks")]
use std::collections::BTreeMap;
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use uuid::Uuid;

mod filing;
mod forward;
mod queue;
mod retired;

/// The three parents in precreation order; the last two are keytables.
pub const PARENTS: [&str; 3] = ["event", "dedup_event_key", "dedup_business_key"];
/// Forward DDL transactions per pass (bounded forward work).
pub const FORWARD_PER_TICK: usize = 6;

/// Dedicated `journal_maint` sessions: the reserved slots of both keytables.
/// Each pool holds exactly one connection; `primary` also holds the leader lock.
#[derive(Clone, Debug)]
pub struct LifecyclePools {
    pub primary: PgPool,
    pub detach: PgPool,
    pub standby: PgPool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum LifecycleError {
    #[error("journal_lifecycle_sql")]
    Sql {
        step: &'static str,
        sqlstate: Option<String>,
    },
    #[error("journal_lifecycle_not_leader")]
    NotLeader,
    #[error("journal_lifecycle_journal_not_active")]
    NotActive,
    #[error("journal_lifecycle_export")]
    Export(&'static str),
}

impl LifecycleError {
    pub fn sql(step: &'static str) -> impl FnOnce(sqlx::Error) -> Self {
        move |error| Self::Sql {
            step,
            sqlstate: sql::sqlstate(&error),
        }
    }
}

/// One discovered lifecycle leaf.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leaf {
    pub parent: &'static str,
    pub oid: i64,
    pub hour: DateTime<Utc>,
    pub pending: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub leaves: Vec<Leaf>,
    pub foreign: Vec<i64>,
}

impl Catalog {
    pub fn leaf(&self, parent: &str, hour: DateTime<Utc>) -> Option<&Leaf> {
        self.leaves
            .iter()
            .find(|leaf| leaf.parent == parent && leaf.hour == hour)
    }

    fn hours(&self, parent: &str) -> BTreeSet<DateTime<Utc>> {
        self.leaves
            .iter()
            .filter(|leaf| leaf.parent == parent)
            .map(|leaf| leaf.hour)
            .collect()
    }
}

#[derive(Debug, Default)]
pub struct TickReport {
    pub rounds: Vec<(Uuid, RoundOutcome)>,
    pub created: usize,
    pub margin_low: Vec<&'static str>,
}

pub type EventSink = Box<dyn FnMut(LifecycleEvent) + Send + Sync>;

pub struct Lifecycle {
    pub(super) pools: LifecyclePools,
    pub(super) timings: LifecycleTimings,
    pub(super) primary_actor: Arc<dyn ReadbackActor>,
    pub(super) standby_actor: Arc<dyn ReadbackActor>,
    pub(super) hooks: Hooks,
    sink: EventSink,
    /// Incidents whose seal succeeded in this process.
    reported: HashSet<(Option<Uuid>, &'static str)>,
    /// Incidents whose event this process emitted: a seal that keeps failing
    /// is retried every pass, its event is not repeated.
    announced: HashSet<(Option<Uuid>, &'static str)>,
    /// Incident records this process appended, so a drive that has not
    /// re-read the manifest yet does not append the same reason twice.
    recorded_incidents: HashSet<(Uuid, &'static str)>,
    foreign_reported: HashSet<i64>,
    /// Unfinished rounds between passes, by what is left to do.
    filing: Filing,
    /// Event hours of the due pairs the queue of the current pass left
    /// without a capture; they hold forward work and confirmations (see
    /// `schedule::holds_for_dispatch`).
    awaiting_dispatch: Vec<DateTime<Utc>>,
    /// The manifests of the lookback were read under the current lead.
    scanned: bool,
    rounds_disabled_due: Option<i64>,
    /// Set only while a deferred standby confirmation is driven: the local
    /// monotonic instant the nearest due pair matures (None: no pair).
    pub(super) yield_at: Option<tokio::time::Instant>,
    /// `test-hooks` only: E5 fixture leaves of past hours are due long ago;
    /// the anchor states when the fixture made each pair due (an explicit
    /// model shift of dispatch/privacy evaluation, never of the SQL due check).
    #[cfg(feature = "test-hooks")]
    due_anchors: BTreeMap<DateTime<Utc>, DateTime<Utc>>,
    /// `test-hooks` only: one more due pair as the fixture states it (an
    /// explicit model shift; fixture leaves cannot mature at a chosen
    /// instant), weighed with the catalog's pairs under the same bound.
    #[cfg(feature = "test-hooks")]
    next_due_anchor: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for Lifecycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lifecycle")
            .field("timings", &self.timings)
            .field("filing", &self.filing)
            .finish_non_exhaustive()
    }
}

impl Lifecycle {
    pub fn new(
        pools: LifecyclePools,
        timings: LifecycleTimings,
        primary_actor: Arc<dyn ReadbackActor>,
        standby_actor: Arc<dyn ReadbackActor>,
        sink: EventSink,
    ) -> Self {
        let mut lifecycle = Self {
            pools,
            timings,
            primary_actor,
            standby_actor,
            hooks: Hooks::default(),
            sink,
            reported: HashSet::new(),
            announced: HashSet::new(),
            recorded_incidents: HashSet::new(),
            foreign_reported: HashSet::new(),
            filing: Filing::default(),
            awaiting_dispatch: Vec::new(),
            scanned: false,
            rounds_disabled_due: None,
            yield_at: None,
            #[cfg(feature = "test-hooks")]
            due_anchors: BTreeMap::new(),
            #[cfg(feature = "test-hooks")]
            next_due_anchor: None,
        };
        let label = timings.label();
        lifecycle.emit(LifecycleEvent::Started { timings: label });
        lifecycle
    }

    #[cfg(feature = "test-hooks")]
    pub fn with_hooks(mut self, hooks: Hooks) -> Self {
        self.hooks = hooks;
        self
    }

    /// Graceful stop: closes the dedicated sessions (the leader lock goes with them).
    pub async fn shutdown(self) {
        self.pools.primary.close().await;
        self.pools.detach.close().await;
        self.pools.standby.close().await;
    }

    pub fn timings(&self) -> &LifecycleTimings {
        &self.timings
    }

    /// `test-hooks` only: evaluate dispatch/privacy of the pair of `event_hour`
    /// as if it became due at `at` (E5 fixture of past hours).
    #[cfg(feature = "test-hooks")]
    pub fn anchor_due(&mut self, event_hour: DateTime<Utc>, at: DateTime<Utc>) {
        self.due_anchors.insert(event_hour, at);
    }

    /// `test-hooks` only: add a due pair at `at` to the catalog's pairs (None:
    /// the catalog alone decides again).
    #[cfg(feature = "test-hooks")]
    pub fn anchor_next_due(&mut self, at: Option<DateTime<Utc>>) {
        self.next_due_anchor = at;
    }

    /// Due and privacy deadline used for the missed-bound evaluation.
    pub(super) fn due_and_privacy(
        &self,
        event_hour: DateTime<Utc>,
    ) -> (DateTime<Utc>, DateTime<Utc>) {
        let due = schedule::due(event_hour);
        let privacy = schedule::privacy_deadline(event_hour, schedule::EVENT_WINDOW_H);
        #[cfg(feature = "test-hooks")]
        if let Some(anchor) = self.due_anchors.get(&event_hour) {
            return (*anchor, privacy + (*anchor - due));
        }
        (due, privacy)
    }

    pub(super) fn emit(&mut self, event: LifecycleEvent) {
        (self.sink)(event);
    }

    /// A failed step outside the scheduler pass, as a lifecycle event.
    pub fn emit_step_failed(&mut self, step: &'static str, sqlstate: Option<String>) {
        self.emit(LifecycleEvent::StepFailed { step, sqlstate });
    }

    /// Reports a privacy incident once per operation and reason: the event,
    /// then the seal. It counts as reported only once the seal succeeded, so
    /// a failed seal is retried by the next report of the same incident; the
    /// event is emitted only the first time.
    pub(super) async fn report_incident(
        &mut self,
        operation_id: Option<Uuid>,
        reason: &'static str,
        recorded: bool,
    ) -> Result<(), LifecycleError> {
        let key = (operation_id, reason);
        if self.reported.contains(&key) {
            return Ok(());
        }
        if self.announced.insert(key) {
            self.emit(LifecycleEvent::Incident {
                operation_id,
                reason,
                recorded,
            });
        }
        self.seal(reason).await?;
        self.reported.insert(key);
        Ok(())
    }

    /// This process appended the incident record of this reason.
    pub(super) fn incident_recorded_here(&self, operation_id: Uuid, reason: &'static str) -> bool {
        self.recorded_incidents.contains(&(operation_id, reason))
    }

    pub(super) fn note_incident_recorded(&mut self, operation_id: Uuid, reason: &'static str) {
        self.recorded_incidents.insert((operation_id, reason));
    }

    /// Q1 sticks the flag through `journal.privacy_close`. Q2 only records
    /// that admission stayed open; rebuilding the standby is 4-08.
    pub(super) async fn seal(&mut self, reason: &'static str) -> Result<(), LifecycleError> {
        if closure::closes_admission(reason) {
            sql::privacy_close(&self.pools.primary, reason)
                .await
                .map_err(LifecycleError::sql("privacy_close"))?;
        }
        self.emit(closure::closure_event(reason));
        Ok(())
    }

    /// A term of the lead is one session's unbroken hold of the key. A
    /// session that does not hold it starts a new term when it takes the
    /// key: another leader may have begun rounds meanwhile whose leaves are
    /// gone by now, so no discovery lists them and the next pass reads the
    /// manifests again. This holds for a refused pass and for a key taken
    /// silently on a reconnected session alike.
    pub(super) async fn ensure_leader(&mut self) -> Result<(), LifecycleError> {
        if self.owns_leader().await? {
            return Ok(());
        }
        self.scanned = false;
        if sql::leader(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("leader"))?
        {
            Ok(())
        } else {
            Err(LifecycleError::NotLeader)
        }
    }

    /// Reconfirm the current primary session after an ambiguous step failure.
    pub(crate) async fn owns_leader(&self) -> Result<bool, LifecycleError> {
        sql::owns_leader(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("leader_ownership"))
    }

    /// Lifecycle leaves of journal_part; anything else is a foreign leaf.
    pub async fn discover(&mut self) -> Result<Catalog, LifecycleError> {
        self.discover_with_sealing(true).await
    }

    async fn discover_with_sealing(&mut self, seal: bool) -> Result<Catalog, LifecycleError> {
        let partitions = sql::partitions(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("partitions"))?;
        let mut catalog = Catalog::default();
        for partition in partitions {
            let parent = PARENTS
                .into_iter()
                .find(|parent| *parent == partition.parent)
                .unwrap_or("unknown");
            match partition.lower {
                Some(hour)
                    if partition.hourly
                        && partition.schema == LEAF_SCHEMA
                        && parent != "unknown" =>
                {
                    catalog.leaves.push(Leaf {
                        parent,
                        oid: partition.oid,
                        hour,
                        pending: partition.pending,
                    });
                }
                _ => {
                    catalog.foreign.push(partition.oid);
                    if self.foreign_reported.insert(partition.oid) {
                        self.emit(LifecycleEvent::ForeignLeaf {
                            parent,
                            oid: partition.oid,
                        });
                    }
                    if seal {
                        self.report_incident(None, "foreign_leaf", false).await?;
                    }
                }
            }
        }
        Ok(catalog)
    }

    /// After a restart or at a new term of the lead: every unfinished round
    /// the journal lists, however old (a standby down for longer than the
    /// 72 h of discovery still leaves rounds waiting for it), filed by
    /// position exactly as a running process files them after a pass. The
    /// event hour of each comes from its deterministic operation id. A
    /// filing left from before is harmless: each drive observes the manifest
    /// again.
    async fn scan_open(&mut self, dataset_id: Uuid) -> Result<(), LifecycleError> {
        let open = sql::open_operations(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("open_operations"))?;
        for (operation_id, captured_at) in open {
            let Some(hour) = schedule::event_hour_of(dataset_id, operation_id, captured_at) else {
                self.emit(LifecycleEvent::UnresolvedRound { operation_id });
                continue;
            };
            let Some((recorded, standby_end)) = self.recorded_of(operation_id).await? else {
                continue;
            };
            if !recorded.resumable() {
                continue;
            }
            let position = if recorded.awaits_standby_only() {
                Position::StandbyOnly { standby_end }
            } else {
                Position::PrimaryWork
            };
            self.filing = std::mem::take(&mut self.filing).filed(hour, position);
        }
        self.scanned = true;
        Ok(())
    }

    /// One scheduler pass: unfinished rounds with work left on the primary
    /// and due pairs (oldest deadline first, one round at a time, see
    /// `drive_queue` for what follows a round error); then
    /// bounded forward work and, after it, the rounds that were already
    /// waiting only for the standby, both only while the nearest due is
    /// further than the forward yield; last the low-margin signal.
    /// Leadership and the active phase are re-read before each: a round can
    /// end normally on a reconnected session or after the journal left
    /// `active`, and without either the pass stops there. Otherwise an error
    /// of one part never cancels the next. One error reaches the caller (see
    /// `pass_errors`); every other one is a `StepFailed` event.
    pub async fn tick(&mut self) -> Result<TickReport, LifecycleError> {
        self.ensure_leader().await?;
        let meta = sql::meta(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("meta"))?;
        if !meta.active {
            return Err(LifecycleError::NotActive);
        }
        if !self.scanned {
            self.scan_open(meta.dataset_id).await?;
        }
        let catalog = self.discover().await?;
        // A fresh round waits for its standby inside its own drive; only the
        // rounds resumed in that state are deferred, so none waits twice.
        let deferred = self.filing.awaiting_standby();
        let mut report = TickReport::default();
        let (rounds, awaiting_dispatch) = self
            .drive_queue(meta.dataset_id, meta.now, &catalog, &mut report)
            .await;
        self.awaiting_dispatch = awaiting_dispatch;
        let mut parts = vec![("rounds", rounds.err())];
        if !ends_pass(&parts) {
            let forward = self.forward_step(meta.now).await;
            report.created = forward.as_ref().map_or(0, |created| *created);
            parts.push(("forward", forward.err()));
        }
        if !ends_pass(&parts) {
            let confirmed = self
                .confirm_standby(&deferred, meta.now, meta.dataset_id, &mut report)
                .await;
            parts.push(("confirm_standby", confirmed.err()));
        }
        if !ends_pass(&parts) {
            let margin = self.margin_step(meta.now).await;
            report.margin_low = margin.as_ref().map_or_else(|_| Vec::new(), Clone::clone);
            parts.push(("margin", margin.err()));
        }
        self.pass_error(parts).map_or(Ok(report), Err)
    }

    /// The error of the pass for the caller; every other one stays visible
    /// as an event.
    fn pass_error(
        &mut self,
        parts: Vec<(&'static str, Option<LifecycleError>)>,
    ) -> Option<LifecycleError> {
        let (returned, reported) = pass_errors(parts);
        for (step, error) in reported {
            self.emit(LifecycleEvent::StepFailed {
                step,
                sqlstate: error_sqlstate(&error),
            });
        }
        returned
    }

    /// Primary clock and catalog under a confirmed leader of an active
    /// journal, and whether the nearest due is at least the forward yield
    /// away. The nearest due is weighed from `pass_start`, the clock the
    /// pass built its queue on: a pair that matured since is not in that
    /// queue, so it stays the nearest due also once its due has passed, and
    /// the next pass takes it. A pair due by `pass_start` that the queue left
    /// without a capture is not clear either, up to its dispatch deadline.
    pub(super) async fn clear_of_due(
        &mut self,
        pass_start: DateTime<Utc>,
    ) -> Result<Clearance, LifecycleError> {
        self.ensure_leader().await?;
        let read_at = tokio::time::Instant::now();
        let meta = sql::meta(&self.pools.primary)
            .await
            .map_err(LifecycleError::sql("meta"))?;
        if !meta.active {
            return Err(LifecycleError::NotActive);
        }
        let catalog = self.discover().await?;
        let next_due = self.nearest_due(pass_start, &catalog);
        let clear = !self.holds_for_dispatch(meta.now)
            && schedule::forward_allowed(meta.now, next_due, &self.timings);
        Ok(Clearance {
            read_at,
            now: meta.now,
            catalog,
            next_due,
            clear,
        })
    }

    /// A pair the queue of this pass left without a capture is still inside
    /// its dispatch deadline.
    fn holds_for_dispatch(&self, now: DateTime<Utc>) -> bool {
        self.awaiting_dispatch.iter().any(|hour| {
            let (due, _) = self.due_and_privacy(*hour);
            schedule::holds_for_dispatch(now, due, &self.timings)
        })
    }

    /// The nearest due after `after`; a `test-hooks` fixture may add one.
    fn nearest_due(&self, after: DateTime<Utc>, catalog: &Catalog) -> Option<DateTime<Utc>> {
        #[cfg(feature = "test-hooks")]
        let anchor = self.next_due_anchor;
        #[cfg(not(feature = "test-hooks"))]
        let anchor = None;
        Self::next_due(after, catalog, anchor)
    }

    /// Bounded forward leaves unless a due is near; never gated by rounds.
    async fn forward_step(&mut self, pass_start: DateTime<Utc>) -> Result<usize, LifecycleError> {
        let Clearance {
            now,
            catalog,
            clear,
            ..
        } = self.clear_of_due(pass_start).await?;
        if !clear {
            return Ok(0);
        }
        self.precreate(now, &catalog, FORWARD_PER_TICK).await
    }

    /// The low-margin signal on the catalog as the pass leaves it.
    async fn margin_step(
        &mut self,
        pass_start: DateTime<Utc>,
    ) -> Result<Vec<&'static str>, LifecycleError> {
        let Clearance { now, catalog, .. } = self.clear_of_due(pass_start).await?;
        Ok(self.margin_low(now, &catalog))
    }
}

/// What a pass may still do, read at one instant of the primary clock.
pub(super) struct Clearance {
    /// Local monotonic instant taken just before the clock was read.
    read_at: tokio::time::Instant,
    now: DateTime<Utc>,
    catalog: Catalog,
    next_due: Option<DateTime<Utc>>,
    clear: bool,
}

fn error_sqlstate(error: &LifecycleError) -> Option<String> {
    match error {
        LifecycleError::Sql { sqlstate, .. } => sqlstate.clone(),
        _ => None,
    }
}

/// Without the lead or an active journal nothing more of the pass runs.
fn terminal(error: &LifecycleError) -> bool {
    matches!(error, LifecycleError::NotLeader | LifecycleError::NotActive)
}

/// What ends the rest of the pass: a terminal error, or a query that got no
/// answer from the primary (client limit, I/O, no session from the pool).
/// Every later step of the pass needs the same primary, so it would only
/// wait out the same limit again; the next pass tries anew.
fn ends_rest(error: &LifecycleError) -> bool {
    terminal(error) || matches!(error, LifecycleError::Sql { sqlstate: None, .. })
}

/// The parts run so far ended the pass (see `ends_rest`).
fn ends_pass(parts: &[(&'static str, Option<LifecycleError>)]) -> bool {
    parts
        .last()
        .is_some_and(|(_, error)| error.as_ref().is_some_and(ends_rest))
}

/// The error a pass returns, and the failed parts only an event can still
/// show (never the returned one). A terminal error (no lead, journal not
/// active) is returned, since it decides what the caller does next; else
/// the first error in the order the parts ran.
fn pass_errors(
    parts: impl IntoIterator<Item = (&'static str, Option<LifecycleError>)>,
) -> (Option<LifecycleError>, Vec<(&'static str, LifecycleError)>) {
    let failed: Vec<(&'static str, LifecycleError)> = parts
        .into_iter()
        .filter_map(|(part, error)| error.map(|error| (part, error)))
        .collect();
    let chosen = failed
        .iter()
        .position(|(_, error)| terminal(error))
        .or_else(|| (!failed.is_empty()).then_some(0));
    let Some(chosen) = chosen else {
        return (None, failed);
    };
    let (returned, reported): (Vec<_>, Vec<_>) = failed
        .into_iter()
        .enumerate()
        .partition(|(at, _)| *at == chosen);
    (
        returned.into_iter().next().map(|(_, (_, error))| error),
        reported.into_iter().map(|(_, part)| part).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::{LifecycleError, ends_pass, ends_rest, pass_errors};

    fn sql(step: &'static str) -> LifecycleError {
        LifecycleError::Sql {
            step,
            sqlstate: Some("42501".to_owned()),
        }
    }

    type Parts = Vec<(&'static str, Option<LifecycleError>)>;
    type Settled = (Option<LifecycleError>, Vec<(&'static str, LifecycleError)>);

    fn settles(table: Vec<(Parts, Settled)>) {
        for (parts, expected) in table {
            let shown = format!("{parts:?}");
            assert_eq!(pass_errors(parts), expected, "{shown}");
        }
    }

    #[test]
    fn a_pass_returns_its_first_error_and_reports_the_later_ones() {
        settles(vec![
            (
                vec![("rounds", None), ("forward", None), ("margin", None)],
                (None, vec![]),
            ),
            (
                vec![
                    ("rounds", None),
                    ("forward", Some(sql("create_leaf"))),
                    ("confirm_standby", None),
                    ("margin", Some(sql("partitions"))),
                ],
                (
                    Some(sql("create_leaf")),
                    vec![("margin", sql("partitions"))],
                ),
            ),
            (
                vec![
                    ("rounds", Some(sql("detach"))),
                    ("forward", Some(sql("create_leaf"))),
                    ("confirm_standby", Some(sql("export"))),
                    ("margin", None),
                ],
                (
                    Some(sql("detach")),
                    vec![
                        ("forward", sql("create_leaf")),
                        ("confirm_standby", sql("export")),
                    ],
                ),
            ),
        ]);
    }

    /// A part without the lead or an active journal ends the pass: its error
    /// is returned, every earlier one is reported.
    #[test]
    fn a_pass_that_ends_without_the_lead_reports_its_earlier_errors() {
        settles(vec![
            (
                vec![
                    ("rounds", Some(sql("append_drop_committed"))),
                    ("forward", Some(LifecycleError::NotLeader)),
                ],
                (
                    Some(LifecycleError::NotLeader),
                    vec![("rounds", sql("append_drop_committed"))],
                ),
            ),
            (
                vec![
                    ("rounds", Some(sql("detach"))),
                    ("forward", Some(sql("create_leaf"))),
                    ("confirm_standby", Some(LifecycleError::NotActive)),
                ],
                (
                    Some(LifecycleError::NotActive),
                    vec![("rounds", sql("detach")), ("forward", sql("create_leaf"))],
                ),
            ),
            (
                vec![("rounds", Some(LifecycleError::NotLeader))],
                (Some(LifecycleError::NotLeader), vec![]),
            ),
            (
                vec![
                    ("rounds", None),
                    ("forward", None),
                    ("confirm_standby", None),
                    ("margin", Some(LifecycleError::NotLeader)),
                ],
                (Some(LifecycleError::NotLeader), vec![]),
            ),
        ]);
    }

    /// 2-33: a query the primary never answered ends the queue and the pass
    /// like a lost lead; an error the server answered (with a SQLSTATE) is
    /// the round's own and the rest goes on.
    #[test]
    fn an_unanswered_query_ends_the_rest_of_the_pass() {
        let unanswered = LifecycleError::Sql {
            step: "detach",
            sqlstate: None,
        };
        assert!(ends_rest(&unanswered));
        assert!(ends_rest(&LifecycleError::NotLeader));
        assert!(ends_rest(&LifecycleError::NotActive));
        assert!(!ends_rest(&sql("detach")));
        assert!(!ends_rest(&LifecycleError::Export("digest")));
        assert!(ends_pass(&[("rounds", Some(unanswered))]));
        assert!(!ends_pass(&[("rounds", Some(sql("detach")))]));
        assert!(!ends_pass(&[("rounds", None)]));
    }
}
