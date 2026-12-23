//! Bounded, process-local committed rows not yet covered by the sampler.
use super::QuotaCell;
use chrono::{DateTime, Timelike, Utc};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Conservative sampler transaction cut. `None` is confirmed bottom, not an unknown boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CountedBoundary {
    pub epoch: i32,
    pub txid: Option<u64>,
}

/// A hard memory bound, not a TTL: no row is evicted before a proved cut.
/// Counted in rows, including repeated cells: 200,000 / 600 EPS is over five
/// minutes. Grouping by transaction cannot bypass the bound. Exceeding it closes
/// quota admission until the published cursor covers the discarded extent.
const MAX_ROWS: usize = 200_000;

#[derive(Debug, Default)]
struct State {
    epoch: Option<i32>,
    rows: BTreeMap<u64, Vec<(QuotaCell, DateTime<Utc>)>>,
    totals: HashMap<Uuid, HashMap<QuotaCell, BTreeMap<DateTime<Utc>, i64>>>,
    floor: Option<u64>,
    discarded: Option<u64>,
    invalid: bool,
    row_count: usize,
}

/// Clones share the same bounded journal. Poisoning or invalid input closes
/// admission; callers cannot accidentally replace a failed reading with zero.
#[derive(Clone, Debug)]
pub struct LocalDelta {
    state: Arc<Mutex<State>>,
    capacity: usize,
}

impl Default for LocalDelta {
    fn default() -> Self {
        Self::with_capacity(MAX_ROWS)
    }
}

impl LocalDelta {
    /// No producer proof yet: never present a missing writer overlay as zero.
    pub(crate) fn unavailable() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                invalid: true,
                ..State::default()
            })),
            capacity: MAX_ROWS,
        }
    }
    fn with_capacity(capacity: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            capacity,
        }
    }

    /// One committed transaction; the cursor may stop inside its rows, so all
    /// rows remain in the overlay until the cursor advances to a newer txid.
    pub fn record(&self, epoch: i32, txid: u64, cells: &[QuotaCell], accepted_at: DateTime<Utc>) {
        let hour = accepted_at
            .with_minute(0)
            .and_then(|at| at.with_second(0))
            .and_then(|at| at.with_nanosecond(0));
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let Some(hour) = hour else {
            state.invalid = true;
            return;
        };
        if state.invalid {
            return;
        }
        if !(1..=8_388_607).contains(&epoch)
            || state.epoch.is_some_and(|known| known != epoch)
            || state.rows.contains_key(&txid)
        {
            state.invalid = true;
            return;
        }
        state.epoch = Some(epoch);
        if state.floor.is_some_and(|floor| txid < floor) || cells.is_empty() {
            return;
        }
        if cells.len() > self.capacity.saturating_sub(state.row_count) {
            state.discarded = Some(state.discarded.map_or(txid, |old| old.max(txid)));
            return;
        }
        state
            .rows
            .insert(txid, cells.iter().map(|cell| (*cell, hour)).collect());
        state.row_count += cells.len();
        for &cell in cells {
            let count = state
                .totals
                .entry(cell.organization_id)
                .or_default()
                .entry(cell)
                .or_default()
                .entry(hour)
                .or_default();
            let Some(next) = count.checked_add(1) else {
                state.invalid = true;
                return;
            };
            *count = next;
        }
    }

    /// Returns a coherent overlay and prunes only rows proved counted. A
    /// caller holding an older cached snapshot cannot use the pruned data.
    pub fn uncounted(&self, boundary: CountedBoundary) -> Option<HashMap<QuotaCell, i64>> {
        let mut state = self.state.lock().ok()?;
        prune(&mut state, boundary)?;
        Some(
            state
                .totals
                .values()
                .flat_map(|cells| {
                    cells
                        .iter()
                        .map(|(cell, hours)| (*cell, hours.values().sum()))
                })
                .collect(),
        )
    }
    /// Admission reads at most its own twelve cells and their uncounted hours.
    /// Contract windows start/end on UTC hours; an unproved boundary closes.
    pub fn uncounted_for(
        &self,
        boundary: CountedBoundary,
        organization: Uuid,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Option<HashMap<QuotaCell, i64>> {
        if start >= end
            || [start, end]
                .iter()
                .any(|at| at.minute() != 0 || at.second() != 0 || at.nanosecond() != 0)
        {
            return None;
        }
        let mut state = self.state.lock().ok()?;
        prune(&mut state, boundary)?;
        Some(
            state
                .totals
                .get(&organization)
                .into_iter()
                .flat_map(|cells| {
                    cells.iter().map(|(cell, hours)| {
                        (
                            *cell,
                            hours.range(start..end).map(|(_, count)| *count).sum(),
                        )
                    })
                })
                .collect(),
        )
    }
}

fn prune(state: &mut State, boundary: CountedBoundary) -> Option<()> {
    if state.invalid
        || !(1..=8_388_607).contains(&boundary.epoch)
        || state.epoch.is_some_and(|epoch| epoch != boundary.epoch)
        || boundary.txid < state.floor
    {
        return None;
    }
    state.epoch = Some(boundary.epoch);
    while state
        .rows
        .first_key_value()
        .is_some_and(|(position, _)| Some(*position) < boundary.txid)
    {
        let (_, rows) = state.rows.pop_first()?;
        state.row_count -= rows.len();
        for (cell, hour) in rows {
            let cells = state.totals.get_mut(&cell.organization_id)?;
            let hours = cells.get_mut(&cell)?;
            let count = hours.get_mut(&hour)?;
            *count -= 1;
            if *count == 0 {
                hours.remove(&hour);
            }
            if hours.is_empty() {
                cells.remove(&cell);
            }
            if cells.is_empty() {
                state.totals.remove(&cell.organization_id);
            }
        }
    }
    state.floor = boundary.txid;
    if let Some(discarded) = state.discarded {
        if boundary.txid.is_some_and(|cut| cut > discarded) {
            state.discarded = None;
        } else {
            return None;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cell(bill_class: i16) -> QuotaCell {
        QuotaCell {
            organization_id: Uuid::nil(),
            env_kind: 1,
            source_class: 1,
            bill_class,
        }
    }
    fn cut(epoch: i32, txid: Option<u64>) -> CountedBoundary {
        CountedBoundary { epoch, txid }
    }
    fn record(delta: &LocalDelta, txid: u64, cells: &[QuotaCell]) {
        delta.record(1, txid, cells, DateTime::<Utc>::MIN_UTC);
    }
    #[test]
    fn bottom_keeps_all_equal_keeps_whole_transaction_and_only_strictly_older_is_pruned() {
        let delta = LocalDelta::default();
        record(&delta, 41, &[cell(1)]);
        record(&delta, 42, &[cell(1), cell(2), cell(1)]);
        record(&delta, 43, &[cell(2)]);
        assert_eq!(
            delta.uncounted(cut(1, None)).unwrap(),
            HashMap::from([(cell(1), 3), (cell(2), 2)])
        );
        assert_eq!(
            delta.uncounted(cut(1, Some(42))).unwrap(),
            HashMap::from([(cell(1), 2), (cell(2), 2)])
        );
        assert_eq!(
            delta.uncounted(cut(1, Some(43))).unwrap(),
            HashMap::from([(cell(2), 1)])
        );
        assert!(delta.uncounted(cut(1, None)).is_none());
        assert!(delta.uncounted(cut(2, None)).is_none());
    }
    #[test]
    fn late_record_retains_equal_txid_and_discards_only_older() {
        let delta = LocalDelta::default();
        assert!(delta.uncounted(cut(1, Some(42))).unwrap().is_empty());
        record(&delta, 41, &[cell(1)]);
        record(&delta, 42, &[cell(1); 3]);
        assert_eq!(delta.uncounted(cut(1, Some(42))).unwrap()[&cell(1)], 3);
    }
    #[test]
    fn overflow_closes_until_cursor_is_strictly_newer_than_discarded_transaction() {
        let delta = LocalDelta::with_capacity(2);
        record(&delta, 42, &[cell(1); 3]);
        assert!(delta.uncounted(cut(1, None)).is_none());
        assert!(delta.uncounted(cut(1, Some(42))).is_none());
        record(&delta, 43, &[cell(2)]);
        assert_eq!(
            delta.uncounted(cut(1, Some(43))).unwrap(),
            HashMap::from([(cell(2), 1)])
        );
    }
    #[test]
    fn window_uses_accepted_hour_and_foreign_epoch_is_unknown() {
        let delta = LocalDelta::default();
        let start = DateTime::parse_from_rfc3339("2030-12-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        delta.record(1, 40, &[cell(1)], start - chrono::Duration::seconds(1));
        delta.record(1, 41, &[cell(1)], start);
        let end = start + chrono::Duration::days(30);
        delta.record(1, 43, &[cell(1)], end);
        let other = QuotaCell {
            organization_id: Uuid::from_u128(4),
            ..cell(1)
        };
        delta.record(1, 42, &[other], start);
        assert_eq!(
            delta
                .uncounted_for(
                    cut(1, None),
                    Uuid::nil(),
                    start,
                    start + chrono::Duration::days(30)
                )
                .unwrap(),
            HashMap::from([(cell(1), 1)])
        );
        assert_eq!(
            delta
                .uncounted_for(cut(1, None), other.organization_id, start, end)
                .unwrap(),
            HashMap::from([(other, 1)])
        );
        assert!(
            delta
                .uncounted_for(
                    cut(1, None),
                    Uuid::nil(),
                    start + chrono::Duration::seconds(1),
                    end
                )
                .is_none()
        );
        assert!(delta.uncounted(cut(2, None)).is_none());
        assert!(LocalDelta::unavailable().uncounted(cut(1, None)).is_none());
    }
    #[test]
    fn committed_without_ack_retains_usage_after_the_actual_ack_deadline_decision() {
        use crate::journal_pg::{Deadlines, Persistence};
        use crate::journal_pg::{
            PayloadFormat, RecordInsert,
            attempt::{PendingCommit, ack_result},
            deadlines::Clock,
        };
        let delta = LocalDelta::default();
        let body_completed = tokio::time::Instant::now();
        let clock = Clock::new(body_completed, &Deadlines::PRODUCTION);
        let row = RecordInsert {
            organization_id: Uuid::nil(),
            project_id: Uuid::nil(),
            environment_id: Uuid::nil(),
            env_kind: 2,
            source_class: 2,
            bill_class: 3,
            event_id: "committed".into(),
            generation: 1,
            analytic_date: chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            tariff_rules_version: 1,
            schema_version: 1,
            cleaner_version: 1,
            payload_format: PayloadFormat::V1,
            batch_index: 0,
            late: false,
            clock_skew: false,
            has_business_key: false,
            payload: b"{}".to_vec(),
        };
        drop(PendingCommit::new(
            delta.clone(),
            1,
            41,
            &[],
            DateTime::<Utc>::MIN_UTC,
        ));
        assert!(delta.uncounted(cut(1, None)).unwrap().is_empty());
        drop(PendingCommit::new(
            delta.clone(),
            1,
            42,
            &[row.clone(), row],
            DateTime::<Utc>::MIN_UTC,
        ));
        let error = ack_result(clock, clock.ack_by, 2).unwrap_err();
        assert_eq!(
            error.disposition().persistence,
            Persistence::CommittedWithoutAck
        );
        assert_eq!(
            delta.uncounted(cut(1, None)).unwrap(),
            HashMap::from([(
                QuotaCell {
                    organization_id: Uuid::nil(),
                    env_kind: 2,
                    source_class: 2,
                    bill_class: 3
                },
                2
            )])
        );
    }
}
