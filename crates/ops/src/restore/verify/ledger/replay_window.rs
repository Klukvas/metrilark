//! Step 15 observes the three live cursors on both sides of the verification
//! reads. Matching positions are necessary, but never attest hourly counts.
use super::{Outcome, unavailable};
use crate::restore::{
    cp_failover::Failover,
    cp_restore::{LedgerCursorSnapshot, RestoreReader},
    journal::cursors::{self, JournalSnapshot},
    verify::pending,
};
use chrono::NaiveDate;
use metrilark_ingestion::budget_sampler::seed::{Cursor, OrganizationScope, Origin, Scope};
use metrilark_processing::builder::{SourceCursor, newest_checkpoint_source};
use sqlx::PgPool;

#[derive(Debug, PartialEq, Eq)]
pub struct ReplayWindow {
    pub(crate) cut: Cursor,
    pub(crate) target: Origin,
    pub(crate) scope: Scope,
    pub(crate) organizations: [u8; 32],
    pub(crate) archive_from: NaiveDate,
    pub(crate) archive_through: NaiveDate,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Observation {
    cp: LedgerCursorSnapshot,
    organizations: [u8; 32],
    journal: JournalSnapshot,
    analytics: SourceCursor,
}

impl Observation {
    pub async fn read(
        failover: &Failover,
        journal: &PgPool,
        restore: &RestoreReader,
        builder: &clickhouse::Client,
        stream: &str,
    ) -> Result<Self, &'static str> {
        // Include organizations with no projects and no billable events.
        let members = failover
            .restore_organizations()
            .await
            .map_err(|_| "ledger_organization_inventory")?;
        let cp = restore
            .ledger_cursor()
            .await
            .map_err(|_| "ledger_cursor_read")?
            .ok_or("ledger_cursor_missing")?;
        let journal = cursors::snapshot(journal)
            .await
            .map_err(|_| "ledger_journal_read")?;
        let analytics = newest_checkpoint_source(builder, stream)
            .await
            .map_err(|_| "ledger_checkpoint_read")?
            .ok_or("ledger_checkpoint_missing")?;
        Ok(Self {
            cp,
            organizations: Failover::organization_digest(&members),
            journal,
            analytics,
        })
    }
}

impl ReplayWindow {
    pub fn check(&self, observed: &Observation) -> Result<(), &'static str> {
        if self.organizations != observed.organizations {
            return Err("ledger_organization_inventory");
        }
        let cut = self.cut;
        let origin = cut.origin;
        let Some(pos) = cut.position else {
            return Err("ledger_cut_unavailable");
        };
        if cut.validate().is_err()
            || origin.epoch != 1
            || self.target != origin
            || pos.txid > i64::MAX as u64
        {
            return Err("ledger_cut_unavailable");
        }
        let Some(end) = self
            .archive_through
            .and_hms_opt(23, 0, 0)
            .map(|d| d.and_utc())
        else {
            return Err("ledger_archive_window");
        };
        if self.scope.validate().is_err()
            || self.scope.organization != OrganizationScope::All
            || self.archive_from > self.archive_through
            || self.scope.from_hour.date_naive() < self.archive_from
            || end
                .checked_add_signed(chrono::Duration::hours(1))
                .is_none_or(|upper| self.scope.to_hour > upper)
            || observed.cp.sealed_until != Some(end)
        {
            return Err("ledger_archive_window");
        }
        let j = &observed.journal;
        let c = &j.cursor;
        let m = j.ledger_position.as_ref().ok_or("ledger_mirror_missing")?;
        let cp = &observed.cp;
        let expected = (origin.dataset_id, origin.activation_id, origin.epoch);
        for identity in [
            (j.meta.dataset_id, j.meta.activation_id, j.meta.epoch),
            (c.dataset_id, c.activation_id, c.epoch),
            (m.dataset_id, m.activation_id, m.epoch),
            (cp.dataset_id, cp.activation_id, cp.epoch),
        ] {
            if identity != expected {
                return Err("ledger_cut_origin");
            }
        }
        let pair = Some((pos.txid, pos.seq));
        if c.position.as_ref().map(|p| (p.txid, p.seq)) != pair
            || m.position.as_ref().map(|p| (p.txid, p.seq)) != pair
            || cp.txid.zip(cp.seq) != Some((pos.txid as i64, pos.seq))
        {
            return Err("ledger_cut_position");
        }
        if (
            observed.analytics.epoch,
            observed.analytics.txid,
            observed.analytics.seq,
        ) != (origin.epoch as u32, pos.txid, pos.seq)
        {
            return Err("ledger_cut_checkpoint");
        }
        if c.processed_until.is_none_or(|t| t < self.scope.to_hour) {
            return Err("ledger_cut_processing");
        }
        Ok(())
    }

    /// The registered hour reader must still prove the data at this cut.
    pub fn diagnose(
        &self,
        before: Result<Observation, &'static str>,
        after: Result<Observation, &'static str>,
    ) -> Outcome {
        match self.confirm(before, after) {
            Ok(()) => pending::ledger(),
            Err(code) => unavailable(code),
        }
    }

    pub(crate) fn confirm(
        &self,
        before: Result<Observation, &'static str>,
        after: Result<Observation, &'static str>,
    ) -> Result<(), &'static str> {
        let first = before?;
        let last = after?;
        if first != last {
            return Err("ledger_cut_changed");
        }
        self.check(&first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;
    use cursors::{
        JournalCursorSnapshot, JournalMetaSnapshot, JournalPosition, LedgerPositionSnapshot,
    };
    use metrilark_ingestion::budget_sampler::seed::Position;
    use uuid::Uuid;

    fn sample() -> (ReplayWindow, Observation) {
        let dataset_id = Uuid::from_u128(51);
        let activation_id = Uuid::from_u128(52);
        let origin = Origin {
            dataset_id,
            activation_id,
            epoch: 1,
        };
        let cut = Cursor {
            origin,
            position: Some(Position { txid: 99, seq: 101 }),
        };
        let day = NaiveDate::from_ymd_opt(2026, 1, 1).expect("day");
        let from = day.and_hms_opt(23, 0, 0).expect("hour").and_utc();
        let to = from + Duration::hours(1);
        let organizations =
            Failover::organization_digest(&[Uuid::from_u128(7), Uuid::from_u128(17)].into());
        let window = ReplayWindow {
            organizations,
            cut,
            target: origin,
            archive_from: day,
            archive_through: day,
            scope: Scope {
                organization: OrganizationScope::All,
                from_hour: from,
                to_hour: to,
            },
        };
        let position = Some(JournalPosition { txid: 99, seq: 101 });
        let journal = JournalSnapshot {
            meta: JournalMetaSnapshot {
                dataset_id,
                activation_id,
                epoch: 1,
                generation: 1,
            },
            cursor: JournalCursorSnapshot {
                dataset_id,
                activation_id,
                epoch: 1,
                position: position.clone(),
                registry_seq: 1,
                certificate_kind: "ordinary".into(),
                processed_until: Some(to),
            },
            oldest: None,
            ledger_position: Some(LedgerPositionSnapshot {
                dataset_id,
                activation_id,
                epoch: 1,
                position,
                at: to,
            }),
        };
        let cp = LedgerCursorSnapshot {
            dataset_id,
            activation_id,
            epoch: 1,
            txid: Some(99),
            seq: Some(101),
            sealed_until: Some(from),
        };
        (
            window,
            Observation {
                organizations,
                journal,
                cp,
                analytics: SourceCursor {
                    epoch: 1,
                    txid: 99,
                    seq: 101,
                },
            },
        )
    }

    #[test]
    fn idle_organization_replacement_invalidates_even_an_equal_count() {
        let (window, mut state) = sample();
        let digest = |ids: &[u128]| {
            Failover::organization_digest(&ids.iter().copied().map(Uuid::from_u128).collect())
        };
        assert_eq!(window.organizations, digest(&[17, 7]));
        for ids in [&[7][..], &[7, 18], &[7, 17, 18]] {
            state.organizations = digest(ids);
            assert_eq!(window.check(&state), Err("ledger_organization_inventory"));
        }
        assert_eq!(
            window.diagnose(Ok(sample().1), Ok(state)),
            unavailable("ledger_cut_changed")
        );
    }

    #[test]
    fn exact_last_hour_still_needs_independent_evidence() {
        let (window, observed) = sample();
        assert_eq!(window.check(&observed), Ok(()));
        assert_eq!(
            window.diagnose(Ok(observed), Ok(sample().1)),
            pending::ledger()
        );
        assert_eq!(
            window.diagnose(Err("offline"), Ok(sample().1)),
            unavailable("offline")
        );
    }

    #[test]
    fn same_epoch_cannot_hide_a_different_origin_or_partial_cut() {
        for fault in 0..10 {
            let (window, mut state) = sample();
            match fault {
                0 => state.cp.activation_id = Uuid::nil(),
                1 => state.journal.meta.dataset_id = Uuid::from_u128(53),
                2 => state.journal.cursor.activation_id = Uuid::from_u128(54),
                3 => {
                    state
                        .journal
                        .ledger_position
                        .as_mut()
                        .expect("mirror")
                        .dataset_id = Uuid::nil()
                }
                4 => state.journal.ledger_position = None,
                5 => state.journal.cursor.position = None,
                6 => state.cp.txid = None,
                7 => state.cp.seq = Some(102),
                8 => state.analytics.txid += 1,
                _ => state.analytics.seq -= 1,
            }
            assert!(window.check(&state).is_err(), "fault {fault}");
            assert_eq!(
                window.diagnose(Ok(sample().1), Ok(state)),
                unavailable("ledger_cut_changed")
            );
        }
    }

    #[test]
    fn archive_limits_are_inclusive_and_processing_must_cover_the_full_hour() {
        for fault in 0..7 {
            let (mut window, mut state) = sample();
            match fault {
                0 => window.scope.from_hour -= Duration::days(1),
                1 => window.scope.to_hour += Duration::hours(1),
                2 => window.scope.to_hour -= Duration::seconds(1),
                3 => state.cp.sealed_until = None,
                4 => {
                    state.journal.cursor.processed_until =
                        Some(window.scope.to_hour - Duration::microseconds(1))
                }
                5 => window.scope.organization = OrganizationScope::One(Uuid::from_u128(1)),
                _ => window.cut.position = None,
            }
            assert!(window.check(&state).is_err(), "fault {fault}");
        }
    }

    #[test]
    fn a_rewritten_mirror_with_the_same_position_is_detected() {
        let (window, mut state) = sample();
        state.journal.ledger_position.as_mut().expect("mirror").at += Duration::microseconds(1);
        assert!(window.check(&state).is_ok());
        assert_eq!(
            window.diagnose(Ok(sample().1), Ok(state)),
            unavailable("ledger_cut_changed")
        );
    }
}
