//! [`OutcomeSink`] over `public.ingest_outcome_report` on the control plane.
//!
//! The reporter bounds every call with [`super::REPORT_TIMEOUT`]. This adapter
//! answers [`ReportError::Refused`] when nothing could be written (pool /
//! connect / BEGIN / statement before COMMIT) and [`ReportError::Ambiguous`]
//! only when COMMIT itself fails: the write may or may not have landed.
//!
//! The SQL literal and `cp_ingest` inventory entry live in [`crate::pg_control`];
//! composite codecs live in [`crate::budget_sampler::mirror_rows`].
use super::{HourlyRow, LastRow, OutcomeReport, OutcomeSink, ReportError};
use crate::budget_sampler::mirror_rows::{IngestOutcomeHourlyInput, IngestOutcomeLastInput};
use crate::pg_control;
use sqlx::PgPool;

/// One call of `ingest_outcome_report` on a `cp_ingest` pool.
#[derive(Clone, Debug)]
pub struct PgOutcomeSink {
    pool: PgPool,
}

impl PgOutcomeSink {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

impl OutcomeSink for PgOutcomeSink {
    async fn report(&self, instance_id: &str, report: &OutcomeReport) -> Result<(), ReportError> {
        let hourly = report
            .hourly
            .iter()
            .map(IngestOutcomeHourlyInput::from)
            .collect::<Vec<_>>();
        let last = report
            .last
            .iter()
            .map(IngestOutcomeLastInput::from)
            .collect::<Vec<_>>();
        let mut transaction = match self.pool.begin().await {
            Ok(transaction) => transaction,
            Err(_) => return Err(ReportError::Refused),
        };
        if pg_control::ingest_outcome_report(&mut transaction, instance_id, &hourly, &last)
            .await
            .is_err()
        {
            // The statement failed inside an open transaction: nothing is
            // visible yet. Roll back; if that fails the session is gone and
            // still nothing was committed.
            let _ = transaction.rollback().await;
            return Err(ReportError::Refused);
        }
        match transaction.commit().await {
            Ok(()) => Ok(()),
            Err(_) => Err(ReportError::Ambiguous),
        }
    }
}

impl From<&HourlyRow> for IngestOutcomeHourlyInput {
    fn from(row: &HourlyRow) -> Self {
        Self {
            project_id: row.scope.project_id,
            environment_id: row.scope.environment_id,
            source_class: row.scope.source_class.as_str().to_owned(),
            hour_utc: row.hour_utc,
            outcome: row.outcome.as_str().to_owned(),
            // The SQL CHECK rejects values above 1e8; counters never exceed that.
            events: i64::try_from(row.events).unwrap_or(i64::MAX),
        }
    }
}

impl From<&LastRow> for IngestOutcomeLastInput {
    fn from(row: &LastRow) -> Self {
        Self {
            project_id: row.scope.project_id,
            environment_id: row.scope.environment_id,
            source_class: row.scope.source_class.as_str().to_owned(),
            last_accepted_at: row.last_accepted_at,
            last_rejected_at: row.last_rejected_at,
            last_reject_code: row.last_reject_code.map(|code| code.as_str().to_owned()),
        }
    }
}

#[cfg(test)]
mod tests;
