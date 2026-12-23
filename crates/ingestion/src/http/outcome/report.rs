//! The report handed to the control plane and the sink seam 3-06 implements
//! over `ingest_outcome_report(instance_id, rows)`.
use super::{Outcome, OutcomeScope};
use chrono::{DateTime, Utc};
use std::{future::Future, sync::Arc};

/// One `ingest_outcome_hourly` delta row; `events` is added on the SQL side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HourlyRow {
    pub scope: OutcomeScope,
    pub hour_utc: DateTime<Utc>,
    pub outcome: Outcome,
    pub events: u64,
}
/// One changed `ingest_last` scope; the SQL side applies `GREATEST`.
/// `last_reject_code` is never [`Outcome::Accepted`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastRow {
    pub scope: OutcomeScope,
    pub last_accepted_at: Option<DateTime<Utc>>,
    pub last_rejected_at: Option<DateTime<Utc>>,
    pub last_reject_code: Option<Outcome>,
}
/// One flush: `hourly` is sorted by key, `last` by scope, and together they
/// hold at most [`super::MAX_REPORT_ROWS`] rows. Both may be empty: the call
/// still refreshes the instance's `ingest_outcome_flush`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutcomeReport {
    pub hourly: Vec<HourlyRow>,
    pub last: Vec<LastRow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReportError {
    /// Nothing was written: an explicit refusal before COMMIT, or the control
    /// plane is unreachable. The delta returns to the buffer.
    #[error("outcome report refused")]
    Refused,
    /// The write may or may not have committed (e.g. a timeout on COMMIT). The
    /// delta is dropped: an undercount is acceptable, a double count is not.
    #[error("outcome report outcome unknown")]
    Ambiguous,
}

/// One call per flush. The reporter bounds every call with
/// [`super::REPORT_TIMEOUT`] and treats its expiry as [`ReportError::Ambiguous`]:
/// it cannot tell a slow connect from a slow COMMIT. A sink therefore has to
/// answer [`ReportError::Refused`] well inside that timeout whenever nothing
/// could be written (an unreachable control plane, a refused connection);
/// otherwise every outage drops the counters instead of merging them into the
/// next flush.
pub trait OutcomeSink: Send + Sync {
    fn report(
        &self,
        instance_id: &str,
        report: &OutcomeReport,
    ) -> impl Future<Output = Result<(), ReportError>> + Send;
}
impl<S: OutcomeSink> OutcomeSink for Arc<S> {
    fn report(
        &self,
        instance_id: &str,
        report: &OutcomeReport,
    ) -> impl Future<Output = Result<(), ReportError>> + Send {
        self.as_ref().report(instance_id, report)
    }
}

const INSTANCE_ID_MAX_LEN: usize = 64;

/// `^[a-z0-9-]{1,64}$`, the format `ingest_outcome_flush.instance_id` checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceId(String);
impl InstanceId {
    pub fn parse(value: &str) -> Result<Self, InvalidInstanceId> {
        let valid = (1..=INSTANCE_ID_MAX_LEN).contains(&value.len())
            && value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(InvalidInstanceId)
        }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("instance_id must match ^[a-z0-9-]{{1,64}}$")]
pub struct InvalidInstanceId;
