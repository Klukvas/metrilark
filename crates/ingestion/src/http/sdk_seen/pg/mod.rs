//! [`super::SdkSeenSink`] over `public.sdk_seen_report` on the control plane.
use super::{SdkSeenKey, SdkSeenReport, SdkSeenSink};
use crate::budget_sampler::mirror_rows::SdkSeenInput;
use crate::http::outcome::ReportError;
use crate::pg_control;
use sqlx::PgPool;

#[derive(Clone, Debug)]
pub struct PgSdkSeenSink {
    pool: PgPool,
}

impl PgSdkSeenSink {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

impl SdkSeenSink for PgSdkSeenSink {
    async fn report(&self, instance_id: &str, report: &SdkSeenReport) -> Result<u32, ReportError> {
        let rows = report
            .rows
            .iter()
            .map(SdkSeenInput::from)
            .collect::<Vec<_>>();
        let mut transaction = match self.pool.begin().await {
            Ok(transaction) => transaction,
            Err(_) => return Err(ReportError::Refused),
        };
        let skipped = match pg_control::sdk_seen_report(&mut transaction, instance_id, &rows).await
        {
            Ok(skipped) => skipped,
            Err(_) => {
                let _ = transaction.rollback().await;
                return Err(ReportError::Refused);
            }
        };
        match transaction.commit().await {
            Ok(()) => Ok(skipped),
            Err(_) => Err(ReportError::Ambiguous),
        }
    }
}

impl From<&SdkSeenKey> for SdkSeenInput {
    fn from(row: &SdkSeenKey) -> Self {
        Self {
            project_id: row.project_id,
            environment_id: row.environment_id,
            source_class: row.source_class.as_str().to_owned(),
            sdk_name: row.version.sdk_name.to_owned(),
            major: row.version.major,
            minor: row.version.minor,
            patch: row.version.patch,
        }
    }
}

#[cfg(test)]
mod tests;
