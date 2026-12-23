//! Nine-step usage ledger cycle (metering.md §Цикл записи).

use chrono::Utc;
use thiserror::Error;
use tracing::warn;

use crate::alerts::{record_epoch_mismatch, record_lag, record_late};
use crate::cp::{self, CpError};
use crate::journal::{JournalReadError, fetch_events, load_head, mirror_position};
use crate::series;
use crate::types::{
    ApplyOutcome, EVENT_BATCH_LIMIT, LedgerCursor, advance_sealed_until, c_equals_j,
    classify_event, month_window_start, sealable_hours, sealed_until_for_processed,
};

#[derive(Debug, Error)]
pub enum CycleError {
    #[error("epoch mismatch")]
    EpochMismatch,
    #[error("journal: {0}")]
    Journal(crate::journal::JournalReadError),
    #[error("mirror: {0}")]
    Mirror(#[from] crate::journal::MirrorError),
    #[error("control plane: {0}")]
    Cp(#[from] CpError),
    /// An armed [`crate::crash`] stop (`test-hooks` only).
    #[cfg(feature = "test-hooks")]
    #[error("injected ledger crash: {0:?}")]
    Injected(crate::crash::LedgerCrash),
}

impl From<JournalReadError> for CycleError {
    fn from(value: JournalReadError) -> Self {
        match value {
            JournalReadError::ForeignOrigin { .. } => Self::EpochMismatch,
            other => Self::Journal(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CycleOutcome {
    Idle,
    Applied,
    CaughtUp,
}

#[derive(Debug)]
pub struct CyclePools {
    pub journal: sqlx::PgPool,
    pub control: sqlx::PgPool,
}

impl CyclePools {
    /// Run one ledger accounting cycle; mirror runs only after a successful COMMIT.
    pub async fn run_once(&self) -> Result<CycleOutcome, CycleError> {
        let mut journal = self.journal.acquire().await.map_err(CpError::Sql)?;
        let head = match load_head(&mut journal).await {
            Ok(head) => head,
            Err(JournalReadError::ForeignOrigin {
                meta_epoch,
                cursor_epoch,
            }) => {
                record_epoch_mismatch(cursor_epoch, meta_epoch);
                return Err(CycleError::EpochMismatch);
            }
            Err(error) => return Err(error.into()),
        };
        let processed_until = head.cursor.processed_until.unwrap_or_else(Utc::now);

        let mut tx = self.control.begin().await.map_err(CpError::Sql)?;
        let ledger = cp::lock_ledger_cursor(&mut tx).await?;
        if ledger.origin != head.cursor.origin {
            record_epoch_mismatch(ledger.origin.epoch, head.cursor.origin.epoch);
            let _ = tx.rollback().await;
            return Err(CycleError::EpochMismatch);
        }
        let ledger_position = ledger.position;
        let events = fetch_events(
            &mut journal,
            ledger_position,
            &head.cursor,
            EVENT_BATCH_LIMIT,
        )
        .await?;
        let caught_up_before = c_equals_j(&ledger, &head.cursor);
        if events.is_empty() && !caught_up_before {
            // C differs from J and nothing was readable (a gap): the lag
            // counts from the first cycle that saw C stuck here.
            series::observe_lag(false, ledger.position, None, Utc::now());
            tx.rollback().await.map_err(CpError::Sql)?;
            return Ok(CycleOutcome::Idle);
        }

        let mut sealed_until = ledger.sealed_until;
        let mut last_position = ledger.position;
        for event in &events {
            let (outcome, key) = classify_event(event, sealed_until);
            let Some(key) = key else {
                warn!(
                    target: "metrilark_metering::ledger",
                    code = "ledger_skip_invalid_dimension",
                    txid = event.txid,
                    seq = event.seq,
                    "skipped journal row with invalid accounting dimensions"
                );
                last_position = Some(crate::types::Position {
                    txid: event.txid,
                    seq: event.seq,
                });
                continue;
            };
            let window_start = month_window_start(event.accepted_at);
            match outcome {
                ApplyOutcome::Open => cp::add_open_units(&mut tx, &key).await?,
                ApplyOutcome::Late => {
                    record_late(
                        key.organization_id,
                        key.hour_utc,
                        key.env_kind.as_str(),
                        key.bill_class.as_str(),
                    );
                    cp::insert_late(
                        &mut tx,
                        &key,
                        window_start,
                        event.ref_json(ledger.origin.epoch),
                    )
                    .await?;
                }
                ApplyOutcome::SkipInvalidDimension => {}
            }
            last_position = Some(crate::types::Position {
                txid: event.txid,
                seq: event.seq,
            });
        }

        if !events.is_empty() {
            cp::advance_cursor(&mut tx, last_position, None).await?;
        }

        let caught_up = c_equals_j(
            &LedgerCursor {
                origin: ledger.origin.clone(),
                position: last_position,
                sealed_until,
            },
            &head.cursor,
        );
        if caught_up {
            let hours = cp::list_sealable_hours(&mut tx, processed_until).await?;
            let to_seal = sealable_hours(&hours, processed_until);
            for hour in &to_seal {
                cp::seal_hour(&mut tx, *hour).await?;
                // Paid window snapshot after sealing the last hour (ON CONFLICT DO NOTHING).
                if let Err(error) =
                    crate::window_close::snapshot_closed_windows_after_seal(&mut tx, *hour).await
                {
                    warn!(
                        target: "metrilark_metering::ledger",
                        code = "ledger_window_close_failed",
                        hour = %hour,
                        ?error,
                        "quota_window_close snapshot failed after seal"
                    );
                }
            }
            // Empty open hours still advance sealed_until when P crosses their end.
            let target = sealed_until_for_processed(processed_until);
            sealed_until = advance_sealed_until(sealed_until, &to_seal);
            sealed_until = advance_sealed_until(sealed_until, &[target]);
            cp::advance_cursor(&mut tx, last_position, sealed_until).await?;
        }

        #[cfg(feature = "test-hooks")]
        if crate::crash::fires(crate::crash::LedgerCrash::BeforeCommit) {
            // A crashed process loses the transaction with its connection;
            // here the connection goes back to the pool, so end it first.
            tx.rollback().await.map_err(CpError::Sql)?;
            return Err(CycleError::Injected(
                crate::crash::LedgerCrash::BeforeCommit,
            ));
        }
        tx.commit().await.map_err(CpError::Sql)?;
        #[cfg(feature = "test-hooks")]
        if crate::crash::fires(crate::crash::LedgerCrash::AfterCommit) {
            return Err(CycleError::Injected(crate::crash::LedgerCrash::AfterCommit));
        }

        let origin = ledger.origin;
        if let Err(error) = mirror_position(&mut journal, &origin, last_position, Utc::now()).await
        {
            warn!(
                target: "metrilark_metering::ledger",
                code = "ledger_mirror_failed",
                ?error,
                "ledger accounting committed; mirror will catch up on next cycle"
            );
        }

        let newest_applied = events.last().map(|event| event.accepted_at);
        let lag = series::observe_lag(caught_up, last_position, newest_applied, Utc::now());
        if !caught_up {
            record_lag(chrono::Duration::seconds(lag as i64));
        }

        Ok(if caught_up && events.is_empty() {
            CycleOutcome::CaughtUp
        } else if events.is_empty() {
            CycleOutcome::Idle
        } else {
            CycleOutcome::Applied
        })
    }
}
