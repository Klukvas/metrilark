//! Pure ledger accounting types and helpers (metering.md usage ledger).

use chrono::{DateTime, Datelike, Duration, TimeZone, Timelike, Utc};
use uuid::Uuid;

/// Max journal rows per cycle batch (R3 first101).
pub const EVENT_BATCH_LIMIT: i64 = 101;

/// Partition pruning slack on the ledger lower bound C (ADR-0001 / 2-16).
/// Must match the `interval '5 minutes'` literal in `journal/read.rs` SQL.
pub const ACCEPTED_AT_PARTITION_GUARD: Duration = Duration::minutes(5);

/// Mirror history retention on journal-pg.
pub const MIRROR_HISTORY: Duration = Duration::hours(1);

/// Journal purge uses history with `at <= now - 15 min`.
pub const MIRROR_PURGE_LAG: Duration = Duration::minutes(15);

/// Alert when `ledger_cursor` lags `journal_cursor` longer than this.
pub const LAG_ALERT_THRESHOLD: Duration = Duration::minutes(15);

/// Page when lag exceeds this.
pub const LAG_PAGE_THRESHOLD: Duration = Duration::hours(24);

/// Daily reconcile relative threshold (decision 2-14); enforced in S5.
pub const RECONCILE_RELATIVE_PCT: f64 = 0.1;

/// Daily reconcile absolute event threshold.
pub const RECONCILE_ABSOLUTE_EVENTS: i64 = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampState {
    Bottom,
    Known,
    RestoredMissing,
}

impl TimestampState {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "bottom" => Some(Self::Bottom),
            "known" => Some(Self::Known),
            "restored_missing" => Some(Self::RestoredMissing),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub dataset_id: Uuid,
    pub activation_id: Uuid,
    pub epoch: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub txid: u64,
    pub seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorPosition {
    pub origin: Origin,
    pub timestamp_state: TimestampState,
    pub txid: Option<u64>,
    pub seq: Option<i64>,
    pub accepted_at: Option<DateTime<Utc>>,
    pub processed_until: Option<DateTime<Utc>>,
}

impl CursorPosition {
    pub fn is_bottom(&self) -> bool {
        self.timestamp_state == TimestampState::Bottom && self.txid.is_none()
    }

    pub fn position(&self) -> Option<Position> {
        Some(Position {
            txid: self.txid?,
            seq: self.seq?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerCursor {
    pub origin: Origin,
    pub position: Option<Position>,
    pub sealed_until: Option<DateTime<Utc>>,
}

/// Typed journal columns mapped to CP `usage_*` dimensions.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpenKey {
    pub organization_id: Uuid,
    pub environment_id: Uuid,
    pub env_kind: String,
    pub source_class: String,
    pub bill_class: String,
    pub tariff_rules_version: i32,
    pub hour_utc: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEvent {
    pub txid: u64,
    pub seq: i64,
    pub accepted_at: DateTime<Utc>,
    pub organization_id: Uuid,
    pub environment_id: Uuid,
    pub env_kind_code: i16,
    pub source_class_code: i16,
    pub bill_class_code: i16,
    pub tariff_rules_version: i32,
}

impl JournalEvent {
    pub fn hour_utc(&self) -> DateTime<Utc> {
        floor_hour_utc(self.accepted_at)
    }

    pub fn open_key(&self) -> Option<OpenKey> {
        Some(OpenKey {
            organization_id: self.organization_id,
            environment_id: self.environment_id,
            env_kind: env_kind_text(self.env_kind_code)?.to_owned(),
            source_class: source_class_text(self.source_class_code)?.to_owned(),
            bill_class: bill_class_text(self.bill_class_code)?.to_owned(),
            tariff_rules_version: self.tariff_rules_version,
            hour_utc: self.hour_utc(),
        })
    }

    pub fn ref_json(&self, epoch: i32) -> serde_json::Value {
        serde_json::json!({
            "epoch": epoch,
            "txid": self.txid,
            "seq": self.seq,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Open,
    Late,
    SkipInvalidDimension,
}

/// One unit per accepted journal row (dimensions carry billable/staging).
pub fn units_per_event() -> i64 {
    1
}

pub fn env_kind_text(code: i16) -> Option<&'static str> {
    match code {
        1 => Some("production"),
        2 => Some("staging"),
        _ => None,
    }
}

pub fn source_class_text(code: i16) -> Option<&'static str> {
    match code {
        1 => Some("public_browser"),
        2 => Some("trusted_server"),
        _ => None,
    }
}

pub fn bill_class_text(code: i16) -> Option<&'static str> {
    match code {
        1 => Some("billable"),
        2 => Some("bot"),
        3 => Some("diagnostic"),
        _ => None,
    }
}

/// Billable tariff units: production + billable only (metering «Что billable»).
pub fn is_billable_tariff(env_kind: &str, bill_class: &str) -> bool {
    env_kind == "production" && bill_class == "billable"
}

pub fn floor_hour_utc(at: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(at.year(), at.month(), at.day(), at.hour(), 0, 0)
        .unwrap()
}

pub fn month_window_start(at: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(at.year(), at.month(), 1, 0, 0, 0)
        .unwrap()
}

/// `IS NOT DISTINCT FROM` for cursor equality when C caught up to J (including bottom).
pub fn c_equals_j(ledger: &LedgerCursor, journal: &CursorPosition) -> bool {
    if ledger.origin != journal.origin {
        return false;
    }
    match (ledger.position, journal.position()) {
        (None, None) => journal.is_bottom(),
        (Some(c), Some(j)) => c.txid == j.txid && c.seq == j.seq,
        _ => false,
    }
}

/// Inclusive last sealed hour key: hour ≤ sealed_until counts as sealed.
pub fn hour_is_sealed(hour: DateTime<Utc>, sealed_until: Option<DateTime<Utc>>) -> bool {
    sealed_until.is_some_and(|bound| hour <= bound)
}

pub fn classify_event(
    event: &JournalEvent,
    sealed_until: Option<DateTime<Utc>>,
) -> (ApplyOutcome, Option<OpenKey>) {
    let Some(key) = event.open_key() else {
        return (ApplyOutcome::SkipInvalidDimension, None);
    };
    if hour_is_sealed(key.hour_utc, sealed_until) {
        (ApplyOutcome::Late, Some(key))
    } else {
        (ApplyOutcome::Open, Some(key))
    }
}

/// Hour end (exclusive UTC boundary) is `hour + 1h`; seal when end ≤ P.
pub fn hour_end(hour: DateTime<Utc>) -> DateTime<Utc> {
    hour + Duration::hours(1)
}

pub fn hour_ready_to_seal(hour: DateTime<Utc>, processed_until: DateTime<Utc>) -> bool {
    hour_end(hour) <= processed_until
}

/// Inclusive last sealed hour key once C has caught J: hours with end ≤ P.
///
/// `P=12:34` → `11:00`; `P=13:00` → `12:00`.
pub fn sealed_until_for_processed(processed_until: DateTime<Utc>) -> DateTime<Utc> {
    floor_hour_utc(processed_until - Duration::hours(1))
}

/// Sealed hours in ascending order that may be sealed given processed_until P.
pub fn sealable_hours(
    open_hours: &[DateTime<Utc>],
    processed_until: DateTime<Utc>,
) -> Vec<DateTime<Utc>> {
    let mut hours: Vec<_> = open_hours
        .iter()
        .copied()
        .filter(|h| hour_ready_to_seal(*h, processed_until))
        .collect();
    hours.sort_unstable();
    hours.dedup();
    hours
}

/// Monotone inclusive `sealed_until` advance across newly sealed hour keys.
pub fn advance_sealed_until(
    current: Option<DateTime<Utc>>,
    newly_sealed: &[DateTime<Utc>],
) -> Option<DateTime<Utc>> {
    let mut bound = current;
    for hour in newly_sealed {
        bound = Some(match bound {
            None => *hour,
            Some(prev) if *hour > prev => *hour,
            Some(prev) => prev,
        });
    }
    bound
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::collections::BTreeMap;

    fn compare_position(a: Position, b: Position) -> std::cmp::Ordering {
        (a.txid, a.seq).cmp(&(b.txid, b.seq))
    }

    fn position_gt(a: Position, b: Position) -> bool {
        compare_position(a, b) == std::cmp::Ordering::Greater
    }

    fn position_le(a: Position, b: Position) -> bool {
        compare_position(a, b) != std::cmp::Ordering::Greater
    }

    /// Strict lower bound: ledger cursor C < event position.
    fn event_after_cursor(cursor: &LedgerCursor, event: &JournalEvent) -> bool {
        let Some(c) = cursor.position else {
            return true;
        };
        position_gt(
            Position {
                txid: event.txid,
                seq: event.seq,
            },
            c,
        )
    }

    /// Inclusive upper bound J: event position ≤ J.
    fn event_within_journal_head(j: &CursorPosition, event: &JournalEvent) -> bool {
        let Some(head) = j.position() else {
            return false;
        };
        position_le(
            Position {
                txid: event.txid,
                seq: event.seq,
            },
            head,
        )
    }

    #[derive(Debug, Default, Clone)]
    struct UsageScratch {
        open: BTreeMap<OpenKey, i64>,
        late: BTreeMap<OpenKey, i64>,
        cursor: Option<Position>,
    }

    impl UsageScratch {
        fn apply_events(
            &mut self,
            events: &[JournalEvent],
            sealed_until: Option<DateTime<Utc>>,
        ) -> Vec<ApplyOutcome> {
            let mut outcomes = Vec::with_capacity(events.len());
            for event in events {
                let (outcome, key) = classify_event(event, sealed_until);
                if let Some(key) = key {
                    let units = units_per_event();
                    match outcome {
                        ApplyOutcome::Open => {
                            *self.open.entry(key).or_insert(0) += units;
                        }
                        ApplyOutcome::Late => {
                            *self.late.entry(key).or_insert(0) += units;
                        }
                        ApplyOutcome::SkipInvalidDimension => {}
                    }
                }
                outcomes.push(outcome);
                self.cursor = Some(Position {
                    txid: event.txid,
                    seq: event.seq,
                });
            }
            outcomes
        }
    }

    fn hour(y: i32, m: u32, d: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap()
    }

    fn pos(txid: u64, seq: i64) -> Position {
        Position { txid, seq }
    }

    fn sample_event(at: DateTime<Utc>, txid: u64, seq: i64) -> JournalEvent {
        JournalEvent {
            txid,
            seq,
            accepted_at: at,
            organization_id: Uuid::nil(),
            environment_id: Uuid::nil(),
            env_kind_code: 1,
            source_class_code: 1,
            bill_class_code: 1,
            tariff_rules_version: 1,
        }
    }

    #[test]
    fn replay_chunking_is_idempotent_on_scratch() {
        let sealed = Some(hour(2026, 1, 1, 10));
        let events: Vec<_> = (1..=5)
            .map(|seq| sample_event(hour(2026, 1, 1, 12), 100, seq))
            .collect();
        let mut full = UsageScratch::default();
        full.apply_events(&events, sealed);
        let mut first = UsageScratch::default();
        first.apply_events(&events[..3], sealed);
        first.apply_events(&events[3..], sealed);
        assert_eq!(full.open, first.open);
        assert_eq!(full.late, first.late);
        assert_eq!(full.cursor, first.cursor);
    }

    #[test]
    fn month_boundary_uses_accepted_at_utc() {
        let end_of_jan = Utc.with_ymd_and_hms(2026, 1, 31, 23, 59, 59).unwrap();
        assert_eq!(month_window_start(end_of_jan), hour(2026, 1, 1, 0));
        let start_feb = hour(2026, 2, 1, 0);
        assert_eq!(month_window_start(start_feb), hour(2026, 2, 1, 0));
    }

    #[test]
    fn late_adjustment_when_hour_sealed() {
        let sealed = Some(hour(2026, 1, 1, 11));
        let event = sample_event(hour(2026, 1, 1, 11), 10, 1);
        let (outcome, _) = classify_event(&event, sealed);
        assert_eq!(outcome, ApplyOutcome::Late);
        let open_hour = sample_event(hour(2026, 1, 1, 12), 10, 2);
        let (outcome, _) = classify_event(&open_hour, sealed);
        assert_eq!(outcome, ApplyOutcome::Open);
    }

    #[test]
    fn foreign_epoch_detected_by_origin_mismatch() {
        let ledger = LedgerCursor {
            origin: Origin {
                dataset_id: Uuid::nil(),
                activation_id: Uuid::nil(),
                epoch: 1,
            },
            position: Some(pos(1, 1)),
            sealed_until: None,
        };
        let journal = CursorPosition {
            origin: Origin {
                dataset_id: Uuid::nil(),
                activation_id: Uuid::nil(),
                epoch: 2,
            },
            timestamp_state: TimestampState::Known,
            txid: Some(1),
            seq: Some(1),
            accepted_at: None,
            processed_until: None,
        };
        assert_ne!(ledger.origin.epoch, journal.origin.epoch);
        assert!(!c_equals_j(&ledger, &journal));
    }

    #[test]
    fn mirror_purge_and_lag_constants_match_contract() {
        assert_eq!(MIRROR_HISTORY, Duration::hours(1));
        assert_eq!(MIRROR_PURGE_LAG, Duration::minutes(15));
        assert_eq!(LAG_ALERT_THRESHOLD, Duration::minutes(15));
        assert_eq!(LAG_PAGE_THRESHOLD, Duration::hours(24));
        assert_eq!(ACCEPTED_AT_PARTITION_GUARD, Duration::minutes(5));
        assert_eq!(RECONCILE_ABSOLUTE_EVENTS, 1_000);
        assert!((RECONCILE_RELATIVE_PCT - 0.1).abs() < f64::EPSILON);
    }

    #[test]
    fn bottom_empty_cycle_cursor_equality() {
        let origin = Origin {
            dataset_id: Uuid::nil(),
            activation_id: Uuid::nil(),
            epoch: 1,
        };
        let ledger = LedgerCursor {
            origin: origin.clone(),
            position: None,
            sealed_until: None,
        };
        let journal = CursorPosition {
            origin,
            timestamp_state: TimestampState::Bottom,
            txid: None,
            seq: None,
            accepted_at: None,
            processed_until: None,
        };
        assert!(c_equals_j(&ledger, &journal));
    }

    #[test]
    fn sealed_until_advances_monotone_inclusive() {
        let hours = vec![hour(2026, 1, 1, 8), hour(2026, 1, 1, 10)];
        assert_eq!(
            advance_sealed_until(Some(hour(2026, 1, 1, 9)), &hours),
            Some(hour(2026, 1, 1, 10))
        );
    }

    #[test]
    fn billable_tariff_rule() {
        assert!(is_billable_tariff("production", "billable"));
        assert!(!is_billable_tariff("staging", "billable"));
        assert!(!is_billable_tariff("production", "bot"));
    }

    #[test]
    fn crash_skip_mirror_does_not_double_apply_on_replay() {
        let mut scratch = UsageScratch::default();
        let events = vec![sample_event(hour(2026, 1, 1, 5), 50, 101)];
        scratch.apply_events(&events, None);
        let committed_cursor = scratch.cursor;
        // Mirror skipped: re-run from same CP cursor would see no new rows.
        let mut retry = UsageScratch {
            cursor: None,
            ..UsageScratch::default()
        };
        assert!(events.iter().all(|event| !event_after_cursor(
            &LedgerCursor {
                origin: Origin {
                    dataset_id: Uuid::nil(),
                    activation_id: Uuid::nil(),
                    epoch: 1,
                },
                position: committed_cursor,
                sealed_until: None,
            },
            event
        )));
        retry.apply_events(&[], None);
        assert!(retry.open.is_empty());
    }

    #[test]
    fn seal_until_respects_processed_until() {
        let p = hour(2026, 1, 1, 13);
        let hours = vec![hour(2026, 1, 1, 11), hour(2026, 1, 1, 12)];
        assert_eq!(sealable_hours(&hours, p), hours);
        assert!(sealable_hours(&[hour(2026, 1, 1, 13)], p).is_empty());
        assert_eq!(
            sealed_until_for_processed(Utc.with_ymd_and_hms(2026, 1, 1, 12, 34, 0).unwrap()),
            hour(2026, 1, 1, 11)
        );
        assert_eq!(
            sealed_until_for_processed(hour(2026, 1, 1, 13)),
            hour(2026, 1, 1, 12)
        );
    }

    #[test]
    fn journal_upper_bottom_yields_no_rows_shape() {
        let j = CursorPosition {
            origin: Origin {
                dataset_id: Uuid::nil(),
                activation_id: Uuid::nil(),
                epoch: 1,
            },
            timestamp_state: TimestampState::Bottom,
            txid: None,
            seq: None,
            accepted_at: None,
            processed_until: None,
        };
        let event = sample_event(hour(2026, 1, 1, 1), 1, 101);
        assert!(!event_within_journal_head(&j, &event));
    }
}
