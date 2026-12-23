//! ADR-0008 п. 14 step 14 (ADR-0006 §10 step 10): the periods restore did
//! not return go to `data_gaps`, one row per break and environment, so
//! reports show "data unavailable" instead of zeros and the ledger check
//! skips those hours.
//!
//! A break is either a copy older than the replay depth (the journal no
//! longer holds events from the copy's checkpoint on) or a new journal
//! epoch (the lost tail of the old one up to the first event of the new
//! one). The environments are those ClickHouse holds after the registry
//! pass together with every environment of the control plane (4-07 S21b),
//! so one created inside the lost window, with no rows, is covered too. The
//! control-plane read and write are `cp_restore::ch_steps` (role
//! `cp_restore`).
use super::ChRestoreError;
use chrono::{DateTime, Utc};
use clickhouse::Client;
use uuid::Uuid;

const ENVIRONMENTS: &str = include_str!("environments.ch.sql");

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GapReason {
    BackupOlderThanReplay,
    JournalNewEpoch,
}

impl GapReason {
    /// The `data_gaps.reason` CHECK values.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BackupOlderThanReplay => "restore_backup_older_than_replay",
            Self::JournalNewEpoch => "journal_new_epoch",
        }
    }
}

/// One period restore did not return, `[from, to)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Break {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub reason: GapReason,
}

impl Break {
    /// CLI and audit must refer to the same interval stored in PostgreSQL.
    /// Finer precision would silently change the key on a second read.
    pub fn parse(from: &str, to: &str, reason: &str) -> Option<Self> {
        fn instant(value: &str) -> Option<DateTime<Utc>> {
            // Chrono truncates digits past nanoseconds while parsing.
            if let Some((_, fraction)) = value.split_once('.')
                && fraction
                    .bytes()
                    .take_while(u8::is_ascii_digit)
                    .skip(6)
                    .any(|c| c != b'0')
            {
                return None;
            }
            Some(DateTime::parse_from_rfc3339(value).ok()?.to_utc())
        }
        let (from, to) = (instant(from)?, instant(to)?);
        let gap = match reason {
            "restore_backup_older_than_replay" => replay_depth_break(from, to),
            "journal_new_epoch" => new_epoch_break(from, to),
            _ => None,
        }?;
        gap.storable().then_some(gap)
    }

    pub(crate) fn storable(self) -> bool {
        self.from < self.to
            && [self.from, self.to]
                .into_iter()
                .all(|t| DateTime::from_timestamp_micros(t.timestamp_micros()) == Some(t))
    }

    fn new(from: DateTime<Utc>, to: DateTime<Utc>, reason: GapReason) -> Option<Self> {
        (from < to).then_some(Self { from, to, reason })
    }
}

/// The copy's checkpoint closed at `copy_until`; the journal keeps events
/// from `journal_from` on. A gap only when the journal starts later.
pub fn replay_depth_break(copy_until: DateTime<Utc>, journal_from: DateTime<Utc>) -> Option<Break> {
    Break::new(copy_until, journal_from, GapReason::BackupOlderThanReplay)
}

/// The old epoch's events after `lost_from` are gone; the new epoch starts
/// accepting at `child_from`.
pub fn new_epoch_break(lost_from: DateTime<Utc>, child_from: DateTime<Utc>) -> Option<Break> {
    Break::new(lost_from, child_from, GapReason::JournalNewEpoch)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GapRow {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub gap: Break,
}

/// Every break for every environment, each once.
pub fn gap_rows(breaks: &[Break], environments: &[(Uuid, Uuid)]) -> Vec<GapRow> {
    let mut breaks = breaks.to_vec();
    breaks.sort();
    breaks.dedup();
    let mut environments = environments.to_vec();
    environments.sort();
    environments.dedup();
    environments
        .iter()
        .flat_map(|(project_id, environment_id)| {
            breaks.iter().map(|gap| GapRow {
                project_id: *project_id,
                environment_id: *environment_id,
                gap: *gap,
            })
        })
        .collect()
}

#[derive(clickhouse::Row, serde::Deserialize)]
struct Environment {
    #[serde(with = "clickhouse::serde::uuid")]
    project_id: Uuid,
    #[serde(with = "clickhouse::serde::uuid")]
    environment_id: Uuid,
}

pub async fn environments(client: &Client) -> Result<Vec<(Uuid, Uuid)>, ChRestoreError> {
    let rows = client
        .query(ENVIRONMENTS)
        .fetch_all::<Environment>()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.project_id, row.environment_id))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, hour, 0, 0)
            .single()
            .expect("time")
    }

    #[test]
    fn restore_step14_gap_per_break_and_environment() {
        let breaks = [
            replay_depth_break(at(1), at(5)).expect("copy older than replay"),
            new_epoch_break(at(7), at(8)).expect("new epoch"),
        ];
        let envs = [
            (Uuid::from_u128(1), Uuid::from_u128(11)),
            (Uuid::from_u128(2), Uuid::from_u128(21)),
        ];
        let rows = gap_rows(&breaks, &envs);
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[0].gap.reason.as_str(),
            "restore_backup_older_than_replay"
        );
        assert_eq!(rows[1].gap.reason.as_str(), "journal_new_epoch");
        assert_eq!(
            gap_rows(&[breaks[0], breaks[0]], &envs[..1]).len(),
            1,
            "once"
        );
    }

    #[test]
    fn restore_step14_preserves_the_database_key() {
        let parse = |from| Break::parse(from, "2026-12-01T04:00:00Z", "journal_new_epoch");
        assert_eq!(
            parse("2026-12-01T03:00:00.001234000+02:00"),
            parse("2026-12-01T01:00:00.001234Z")
        );
        assert!(parse("2026-12-01T01:00:00.001234Z").is_some());
        for bad in [
            "2026-12-01T01:00:00.0012340001Z",
            "2026-12-01T00:59:60Z",
            "2026-12-01T04:00:00Z",
            "2026-12-01",
        ] {
            assert!(parse(bad).is_none());
        }
    }

    #[test]
    fn restore_step14_no_break_without_a_period() {
        assert_eq!(
            replay_depth_break(at(5), at(5)),
            None,
            "journal reaches the copy"
        );
        assert_eq!(replay_depth_break(at(5), at(1)), None);
        assert_eq!(new_epoch_break(at(8), at(8)), None);
    }
}
