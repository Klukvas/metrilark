//! The mutation queue (ADR-0006 §9, ADR-0007 п. 8; 4-06 S17). Once per
//! runner cycle, under the processing leader lock it shares with the day
//! builder, so no day build is in flight while a batch goes out:
//! - a failed mutation, or one running past 2 h, is killed; any unfinished
//!   mutation on the deletion tables holds the next batch back (this also
//!   covers a restart, and the backup's `KILL MUTATION` of a night batch:
//!   the partitions keep their rows and the day window takes them again);
//! - inside a window only, a batch of at most [`BATCH_LIMIT`] mutations in
//!   ADR order: property keys, then deletions by the age of `fence_ack`,
//!   then trial retention below the 3-01 floors; one `DELETE IN PARTITION`
//!   per table and partition for every pending project with rows there, and
//!   no partition twice in one window;
//! - a key whose raw rows are clean asks for a rebuild of its days: the
//!   worker hands [`MutationQueue::take_rebuild`] to the day builder after
//!   the runner's leader turn ends (the builder takes the same lock).
//!
//! Nothing here waits: a job inside its zombie-INSERT wait is left for a
//! later cycle, and mutations run on after the cycle.
use super::client::{MaintClient, MaintError};
use super::keys::{self, Key, KeyWork};
use super::mutation::{HUNG_AFTER, MaintTable, Mutation, delete_projects, kill};
use super::partitions::{remaining, unfinished, with_rows};
use super::plan::{Rows, plan};
use super::retention::{self, Floors};
use super::window::Window;
use super::zombie::{ZombieStep, zombie_step};
use crate::builder::ProjectDay;
use crate::deletion::ack::JournalSide;
use crate::journal::LeaderError;
use chrono::{DateTime, NaiveDate, Utc};
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;
use uuid::Uuid;

/// Mutations per batch, far below `number_of_mutations_to_delay` (26.8).
pub const BATCH_LIMIT: usize = 50;

/// The projects of a fenced, acked project or organization job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeTarget {
    pub job: Uuid,
    pub projects: Vec<Uuid>,
    /// `fence_acked_at`, on ClickHouse's clock.
    pub acked_at: DateTime<Utc>,
}

/// The keys of a fenced, acked property-key job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTarget {
    pub job: Uuid,
    pub project: Uuid,
    pub keys: Vec<String>,
    pub acked_at: DateTime<Utc>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct QueueReport {
    pub contended: bool,
    /// Unfinished mutations held the batch back.
    pub waiting: bool,
    pub killed: Vec<Mutation>,
    /// Jobs left out this cycle: their zombie-INSERT wait is not over.
    pub zombie_wait: Vec<Uuid>,
    pub issued: Vec<Mutation>,
    /// Project-days handed to the rebuild.
    pub rebuild: usize,
    /// Mutations on the deletion tables still unfinished when the cycle
    /// started (killed ones included); 0 when this process did not lead.
    pub unfinished: usize,
    /// Consecutive windows that closed with targets and no batch sent;
    /// in memory, so a restart starts at 0 (4-08).
    pub windows_missed: u32,
    /// Mutation work existed this cycle: rows or partitions to rewrite were
    /// found, or targets sat behind unfinished mutations. Rebuild-only keys,
    /// zombie waits and nothing-to-do targets are not work.
    pub work_pending: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    #[error("{}", .0.code())]
    ClickHouse(#[from] MaintError),
    #[error("deletion_queue_journal")]
    Journal(#[from] LeaderError),
}

impl QueueError {
    pub fn code(&self) -> &'static str {
        match self {
            QueueError::ClickHouse(error) => error.code(),
            QueueError::Journal(_) => "deletion_queue_journal",
        }
    }
}

/// A partition rewritten this window; key mutations also name project and key.
type Rewrite = (MaintTable, NaiveDate, Option<(Uuid, u64)>);

/// What one window saw, to tell at its close whether it was missed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    window: Window,
    /// A cycle of the window had mutation work pending.
    had_work: bool,
    /// A batch went out in the window.
    sent: bool,
}

/// Counts the windows in a row that closed with mutation work pending and
/// no batch sent (ADR-0007 п. 13 «два пропуска окна подряд»). A window
/// without work says nothing; a window that sent a batch resets the count.
#[derive(Debug, Default)]
struct WindowWatch {
    seen: Option<Seen>,
    missed: u32,
}

impl WindowWatch {
    /// One leading cycle at `now`: closes the window seen before when `now`
    /// is outside it, then records what this cycle did.
    fn note(&mut self, now: DateTime<Utc>, work_pending: bool, sent: bool) {
        let here = Window::at(now);
        if self.seen.map(|seen| seen.window) != here {
            self.close();
        }
        let Some(window) = here else {
            return;
        };
        let seen = self.seen.get_or_insert(Seen {
            window,
            had_work: false,
            sent: false,
        });
        seen.had_work |= work_pending;
        seen.sent |= sent;
    }

    fn close(&mut self) {
        match self.seen.take() {
            Some(seen) if seen.sent => self.missed = 0,
            Some(seen) if seen.had_work => self.missed = self.missed.saturating_add(1),
            _ => {}
        }
    }

    /// Another process leads: its count is the one that matters.
    fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Default)]
struct State {
    window: Option<Window>,
    watch: WindowWatch,
    rewritten: HashSet<Rewrite>,
    purges: BTreeMap<Uuid, PurgeTarget>,
    keys: BTreeMap<Uuid, KeyTarget>,
    rebuild: HashSet<ProjectDay>,
}

pub struct MutationQueue {
    client: MaintClient,
    zombie_wait: Duration,
    state: Mutex<State>,
}

impl std::fmt::Debug for MutationQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MutationQueue").finish_non_exhaustive()
    }
}

impl MutationQueue {
    /// `zombie_wait` is `ZOMBIE_WAIT` in production; tests pass less.
    pub fn new(client: MaintClient, zombie_wait: Duration) -> Self {
        Self {
            client,
            zombie_wait,
            state: Mutex::new(State::default()),
        }
    }

    pub fn client(&self) -> &MaintClient {
        &self.client
    }

    /// The purge step asks for its job's partitions in the next cycle.
    pub fn want(&self, target: PurgeTarget) {
        self.lock().purges.insert(target.job, target);
    }

    pub fn want_keys(&self, target: KeyTarget) {
        self.lock().keys.insert(target.job, target);
    }

    /// Days to rebuild from raw, outside the runner's leader turn.
    pub fn take_rebuild(&self) -> Vec<ProjectDay> {
        let mut days: Vec<ProjectDay> = self.lock().rebuild.drain().collect();
        days.sort_by_key(|day| (day.analytic_date, day.project_id, day.environment_id));
        days
    }

    /// No row of the projects is left and no mutation is running.
    pub async fn purged(&self, projects: &[Uuid]) -> Result<bool, MaintError> {
        Ok(unfinished(&self.client).await?.is_empty()
            && remaining(&self.client, projects).await? == 0)
    }

    /// One cycle; `now` places it in or out of a window.
    pub async fn tick(
        &self,
        journal: &mut impl JournalSide,
        floors: &[Floors],
        now: DateTime<Utc>,
    ) -> Result<QueueReport, QueueError> {
        let (purges, key_targets) = {
            let mut state = self.lock();
            let purges: Vec<PurgeTarget> =
                std::mem::take(&mut state.purges).into_values().collect();
            let keys: Vec<KeyTarget> = std::mem::take(&mut state.keys).into_values().collect();
            (purges, keys)
        };
        let mut report = QueueReport::default();
        if !journal.lead().await? {
            report.contended = true;
            self.lock().watch.reset();
            return Ok(report);
        }
        let worked = self
            .work(purges, key_targets, floors, now, &mut report)
            .await;
        let mut state = self.lock();
        state
            .watch
            .note(now, report.work_pending, !report.issued.is_empty());
        report.windows_missed = state.watch.missed;
        drop(state);
        worked?;
        Ok(report)
    }

    async fn work(
        &self,
        purges: Vec<PurgeTarget>,
        key_targets: Vec<KeyTarget>,
        floors: &[Floors],
        now: DateTime<Utc>,
        report: &mut QueueReport,
    ) -> Result<(), QueueError> {
        let has_targets = !purges.is_empty() || !key_targets.is_empty();
        if self.settle(report).await? {
            report.waiting = true;
            // Targets held back by running mutations are work the window
            // could not send.
            report.work_pending = has_targets;
            return Ok(());
        }
        let mut batch = Batch {
            left: BATCH_LIMIT,
            skip: Window::at(now).map(|window| self.rewritten_in(window)),
        };
        self.keys(key_targets, &mut batch, report).await?;
        if batch.skip.is_some() {
            self.purges(purges, floors, &mut batch, report).await?;
        }
        Ok(())
    }

    /// Kills failed and hung mutations; true while any is unfinished.
    async fn settle(&self, report: &mut QueueReport) -> Result<bool, QueueError> {
        let open = unfinished(&self.client).await?;
        report.unfinished = open.len();
        if open.is_empty() {
            return Ok(false);
        }
        let now = self.client.now().await?;
        for mutation in open {
            if mutation.failed || now - mutation.created > HUNG_AFTER {
                let killed = kill_one(&self.client, &mutation.table, mutation.mutation_id).await?;
                report.killed.push(killed);
            }
        }
        Ok(true)
    }

    async fn keys(
        &self,
        mut targets: Vec<KeyTarget>,
        batch: &mut Batch,
        report: &mut QueueReport,
    ) -> Result<(), QueueError> {
        targets.sort_by_key(|target| target.acked_at);
        for target in targets {
            if !self
                .past_zombies(target.job, target.acked_at, report)
                .await?
            {
                continue;
            }
            for name in &target.keys {
                let key = Key::resolve(&self.client, target.project, name).await?;
                let work = keys::work(&self.client, &key).await?;
                self.key_work(&key, work, batch, report).await?;
            }
        }
        Ok(())
    }

    async fn key_work(
        &self,
        key: &Key,
        work: KeyWork,
        batch: &mut Batch,
        report: &mut QueueReport,
    ) -> Result<(), QueueError> {
        let tag = Some((key.project, key.hash));
        report.work_pending |= needs_mutations(&work);
        match work {
            KeyWork::Rows { raw, quarantine } => {
                for (table, partition) in raw {
                    let slot = (table.into(), partition, tag);
                    if batch.take(slot) {
                        let mutation =
                            keys::drop_in_raw(&self.client, table, partition, key).await?;
                        self.issued(slot, mutation, report);
                    }
                }
                for rows in quarantine {
                    let slot = (MaintTable::Quarantine, rows.partition, tag);
                    if batch.take(slot) {
                        let mutation =
                            keys::purge_quarantine(&self.client, key.project, &rows).await?;
                        self.issued(slot, mutation, report);
                    }
                }
            }
            KeyWork::Rebuild(days) => {
                report.rebuild += days.len();
                self.lock().rebuild.extend(days);
            }
            KeyWork::Columns(columns) => {
                for (table, partition) in columns {
                    let slot = (table, partition, tag);
                    if batch.take(slot) {
                        let mutation =
                            keys::delete_column_rows(&self.client, table, partition, key).await?;
                        self.issued(slot, mutation, report);
                    }
                }
            }
            KeyWork::Done => {}
        }
        Ok(())
    }

    async fn purges(
        &self,
        targets: Vec<PurgeTarget>,
        floors: &[Floors],
        batch: &mut Batch,
        report: &mut QueueReport,
    ) -> Result<(), QueueError> {
        let mut ready = Vec::new();
        for target in targets {
            if self
                .past_zombies(target.job, target.acked_at, report)
                .await?
            {
                ready.push(target);
            }
        }
        let projects: Vec<Uuid> = ready
            .iter()
            .flat_map(|target| target.projects.iter().copied())
            .collect();
        let mut rows = Rows::default();
        for table in MaintTable::ALL {
            rows.purge
                .extend(with_rows(&self.client, table, &projects).await?);
        }
        rows.retention = retention::below(&self.client, floors).await?;
        let skip: HashSet<(MaintTable, NaiveDate)> = batch
            .skip
            .iter()
            .flatten()
            .filter(|(_, _, key)| key.is_none())
            .map(|(table, partition, _)| (*table, *partition))
            .collect();
        let planned = plan(&ready, &rows, &skip, batch.left);
        report.work_pending |= !planned.is_empty();
        for planned in planned {
            let slot = (planned.table, planned.partition, None);
            batch.take(slot);
            let mutation = delete_projects(
                &self.client,
                planned.table,
                planned.partition,
                &planned.projects,
            )
            .await?;
            self.issued(slot, mutation, report);
        }
        Ok(())
    }

    async fn past_zombies(
        &self,
        job: Uuid,
        acked_at: DateTime<Utc>,
        report: &mut QueueReport,
    ) -> Result<bool, QueueError> {
        match zombie_step(&self.client, acked_at, self.zombie_wait).await? {
            ZombieStep::Clear => Ok(true),
            ZombieStep::Wait(_) | ZombieStep::Killed(_) => {
                report.zombie_wait.push(job);
                Ok(false)
            }
        }
    }

    fn issued(&self, slot: Rewrite, mutation: Mutation, report: &mut QueueReport) {
        self.lock().rewritten.insert(slot);
        report.issued.push(mutation);
    }

    fn rewritten_in(&self, window: Window) -> HashSet<Rewrite> {
        let mut state = self.lock();
        if state.window != Some(window) {
            state.window = Some(window);
            state.rewritten.clear();
        }
        state.rewritten.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // The state is this process's bookkeeping; a poisoned one is still usable.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// `KILL MUTATION` of every unfinished mutation on the deletion tables: the
/// backup's request after its 30-minute wait for the maintenance lock
/// (ADR-0007 п. 8). The partitions keep their rows; the day window takes
/// them again.
pub async fn kill_for_backup(client: &MaintClient) -> Result<Vec<Mutation>, MaintError> {
    let mut killed = Vec::new();
    for mutation in unfinished(client).await? {
        killed.push(kill_one(client, &mutation.table, mutation.mutation_id).await?);
    }
    Ok(killed)
}

async fn kill_one(client: &MaintClient, table: &str, id: String) -> Result<Mutation, MaintError> {
    let table = MaintTable::parse(table).ok_or(MaintError::UnexpectedValue)?;
    let mutation = Mutation { table, id };
    kill(client, &mutation).await?;
    Ok(mutation)
}

/// Whether a key's work takes mutations: a rebuild of days and a finished
/// key send none.
fn needs_mutations(work: &KeyWork) -> bool {
    match work {
        KeyWork::Rows { raw, quarantine } => !raw.is_empty() || !quarantine.is_empty(),
        KeyWork::Columns(columns) => !columns.is_empty(),
        KeyWork::Rebuild(_) | KeyWork::Done => false,
    }
}

/// What the current batch may still issue; `skip` is None outside a window.
struct Batch {
    left: usize,
    skip: Option<HashSet<Rewrite>>,
}

impl Batch {
    /// Room in the batch, inside a window, for a slot not rewritten yet.
    fn take(&mut self, slot: Rewrite) -> bool {
        let Some(skip) = self.skip.as_mut() else {
            return false;
        };
        if self.left == 0 || !skip.insert(slot) {
            return false;
        }
        self.left -= 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 16, hour, minute, 0).unwrap()
    }

    #[test]
    fn a_closed_window_with_targets_and_no_batch_is_missed() {
        let mut watch = WindowWatch::default();
        watch.note(at(1, 0), true, false);
        watch.note(at(2, 59), true, false);
        assert_eq!(watch.missed, 0, "still open");
        watch.note(at(3, 0), false, false);
        assert_eq!(watch.missed, 1, "night closed unsent");
        watch.note(at(10, 1), true, false);
        watch.note(at(12, 0), false, false);
        assert_eq!(watch.missed, 2, "two in a row");
    }

    #[test]
    fn a_sent_batch_resets_and_a_window_without_targets_changes_nothing() {
        let mut watch = WindowWatch::default();
        watch.note(at(1, 0), true, false);
        watch.note(at(5, 0), false, false);
        assert_eq!(watch.missed, 1);
        watch.note(at(10, 0), false, false);
        watch.note(at(13, 0), false, false);
        assert_eq!(watch.missed, 1, "no targets: neither missed nor reset");
        watch.note(at(1, 0), true, false);
        watch.note(at(1, 30), true, true);
        watch.note(at(4, 0), false, false);
        assert_eq!(watch.missed, 0, "a batch went out in the window");
    }

    #[test]
    fn rebuild_only_and_finished_keys_are_not_mutation_work() {
        let day = NaiveDate::from_ymd_opt(2090, 1, 1).unwrap();
        assert!(!needs_mutations(&KeyWork::Rebuild(Vec::new())));
        assert!(!needs_mutations(&KeyWork::Done));
        assert!(!needs_mutations(&KeyWork::Rows {
            raw: Vec::new(),
            quarantine: Vec::new()
        }));
        assert!(!needs_mutations(&KeyWork::Columns(Vec::new())));
        assert!(needs_mutations(&KeyWork::Columns(vec![(
            MaintTable::AggDay,
            day
        )])));
    }

    #[test]
    fn windows_without_pending_work_are_never_missed() {
        // Rebuild-only keys, a zombie wait and targets with nothing to do all
        // reach `note` as no pending work.
        let mut watch = WindowWatch::default();
        for hour in [1, 2, 10, 11] {
            watch.note(at(hour, 0), false, false);
        }
        watch.note(at(13, 0), false, false);
        assert_eq!(watch.missed, 0);
    }

    #[test]
    fn a_window_whose_slots_were_all_sent_earlier_is_not_missed() {
        let mut watch = WindowWatch::default();
        watch.note(at(1, 0), true, true);
        // Later cycles find the same partitions skipped: work, nothing new sent.
        watch.note(at(1, 30), true, false);
        watch.note(at(4, 0), false, false);
        assert_eq!(watch.missed, 0);
    }

    #[test]
    fn another_leader_drops_the_count() {
        let mut watch = WindowWatch::default();
        watch.note(at(1, 0), true, false);
        watch.note(at(4, 0), false, false);
        assert_eq!(watch.missed, 1);
        watch.reset();
        assert_eq!(watch.missed, 0);
        watch.note(at(4, 1), false, false);
        assert_eq!(watch.missed, 0);
    }

    fn day(n: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2090, 1, n).unwrap()
    }

    #[test]
    fn batch_takes_nothing_outside_a_window_or_twice() {
        let slot = (MaintTable::Visits, day(1), None);
        let mut closed = Batch {
            left: 5,
            skip: None,
        };
        assert!(!closed.take(slot));
        let mut open = Batch {
            left: 1,
            skip: Some(HashSet::new()),
        };
        assert!(open.take(slot));
        assert!(!open.take(slot), "once per window");
        assert!(
            !open.take((MaintTable::AggDay, day(1), None)),
            "limit reached"
        );
    }
}
