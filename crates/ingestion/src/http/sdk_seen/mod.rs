//! Bounded in-memory SDK version sightings and hourly/`SIGTERM` flush to
//! `sdk_seen_report` (3-06 S6, data-model `sdk_version_seen`).
mod flush;
mod parse;
mod pg;
mod releases;
mod set;

pub use flush::{
    ALERT_STALE, FLUSH_INTERVAL, MAX_REPORT_ROWS, REPORT_TIMEOUT, SHUTDOWN_DRAIN, SdkSeenReporter,
    run,
};
pub use parse::{SdkQuery, SdkVersion, parse_query};
pub use pg::PgSdkSeenSink;
pub use releases::{SdkReleaseAllowlist, observe_other, observe_release};
pub use set::{MAX_SET_KEYS, SdkSeenKey, SdkSeenSet};

use crate::http::outcome::ReportError;
use std::{future::Future, sync::Arc};

/// Rows handed to `sdk_seen_report`; may be empty (heartbeat still updates flush).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SdkSeenReport {
    pub rows: Vec<SdkSeenKey>,
}

/// One call of `sdk_seen_report`. Same Refused/Ambiguous contract as outcome.
pub trait SdkSeenSink: Send + Sync {
    fn report(
        &self,
        instance_id: &str,
        report: &SdkSeenReport,
    ) -> impl Future<Output = Result<u32, ReportError>> + Send;
}
impl<S: SdkSeenSink> SdkSeenSink for Arc<S> {
    fn report(
        &self,
        instance_id: &str,
        report: &SdkSeenReport,
    ) -> impl Future<Output = Result<u32, ReportError>> + Send {
        self.as_ref().report(instance_id, report)
    }
}
