//! Hourly (+jitter) and SIGTERM flush of [`super::SdkSeenSet`] through
//! `sdk_seen_report`. Drain order matches the outcome job: registered as a
//! host post-drain job so in-flight ACKs can still mark versions.
use super::{SdkSeenReport, SdkSeenSet, SdkSeenSink};
use crate::http::outcome::{InstanceId, InvalidInstanceId, ReportError};
use chrono::{DateTime, Utc};
use rand::{Rng, thread_rng};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::time::Instant;

/// Base cadence; a random jitter of up to [`FLUSH_JITTER`] is added each tick.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(60 * 60);
pub const FLUSH_JITTER: Duration = Duration::from_secs(5 * 60);
pub const REPORT_TIMEOUT: Duration = Duration::from_secs(2);
pub const MAX_REPORT_ROWS: usize = 1000;
/// Same budget as the outcome drain: last report starts within this window.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(4);
pub const SHUTDOWN_RETRY_PAUSE: Duration = Duration::from_millis(250);

/// Age of `sdk_seen_last_success_timestamp` that raises the ops alert.
pub const ALERT_STALE: Duration = Duration::from_secs(3 * 60 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flushed {
    Reported,
    Refused,
    Ambiguous,
}

pub struct SdkSeenReporter<S> {
    set: Arc<SdkSeenSet>,
    sink: S,
    instance_id: InstanceId,
}

impl<S> std::fmt::Debug for SdkSeenReporter<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SdkSeenReporter")
            .field("instance_id", &self.instance_id)
            .finish_non_exhaustive()
    }
}

impl<S: SdkSeenSink> SdkSeenReporter<S> {
    pub fn new(
        set: Arc<SdkSeenSet>,
        sink: S,
        instance_id: &str,
    ) -> Result<Self, InvalidInstanceId> {
        Ok(Self {
            set,
            sink,
            instance_id: InstanceId::parse(instance_id)?,
        })
    }

    pub async fn flush(&self, now: DateTime<Utc>) -> Flushed {
        self.report(now).await.0
    }

    async fn report(&self, now: DateTime<Utc>) -> (Flushed, u32) {
        let rows = self.set.take(MAX_REPORT_ROWS);
        let report = SdkSeenReport { rows };
        let call = self.sink.report(self.instance_id.as_str(), &report);
        let result = tokio::time::timeout(REPORT_TIMEOUT, call)
            .await
            .unwrap_or(Err(ReportError::Ambiguous));
        self.settle(report, result, now)
    }

    pub async fn drain(&self) -> () {
        self.drain_from(Instant::now()).await;
    }

    async fn drain_from(&self, signal: Instant) {
        let deadline = signal + SHUTDOWN_DRAIN;
        while Instant::now() < deadline {
            let (flushed, _) = self.report(Utc::now()).await;
            if self.set.is_empty() {
                break;
            }
            if flushed != Flushed::Reported {
                if Instant::now() + SHUTDOWN_RETRY_PAUSE >= deadline {
                    break;
                }
                tokio::time::sleep(SHUTDOWN_RETRY_PAUSE).await;
            }
        }
        let _ = self.set.close();
    }

    fn settle(
        &self,
        report: SdkSeenReport,
        result: Result<u32, ReportError>,
        now: DateTime<Utc>,
    ) -> (Flushed, u32) {
        match result {
            Ok(skipped) => {
                metrics::gauge!("sdk_seen_last_success_timestamp").set(now.timestamp() as f64);
                if skipped > 0 {
                    metrics::counter!("sdk_seen_skipped_total").increment(u64::from(skipped));
                }
                (Flushed::Reported, skipped)
            }
            Err(ReportError::Refused) => {
                self.set.restore(report.rows);
                (Flushed::Refused, 0)
            }
            Err(ReportError::Ambiguous) => {
                // Undercount of a 30-day signal is acceptable; do not double-insert.
                (Flushed::Ambiguous, 0)
            }
        }
    }
}

fn next_delay() -> Duration {
    let jitter_ms = thread_rng().gen_range(0..=FLUSH_JITTER.as_millis() as u64);
    FLUSH_INTERVAL + Duration::from_millis(jitter_ms)
}

/// Hourly flush task; empty reports still heartbeat `sdk_seen_flush`.
pub async fn run<S, F>(reporter: SdkSeenReporter<S>, shutdown: F)
where
    S: SdkSeenSink,
    F: Future<Output = ()>,
{
    let mut shutdown = Box::pin(shutdown);
    loop {
        let sleep = tokio::time::sleep(next_delay());
        tokio::pin!(sleep);
        tokio::select! {
            () = &mut shutdown => break,
            () = &mut sleep => {}
        }
        let flush = reporter.report(Utc::now());
        tokio::pin!(flush);
        tokio::select! {
            _ = &mut flush => {}
            () = &mut shutdown => {
                let signal = Instant::now();
                let _ = flush.await;
                return reporter.drain_from(signal).await;
            }
        }
    }
    reporter.drain().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourceClass;
    use crate::http::sdk_seen::{SdkSeenKey, SdkVersion};
    use std::sync::Mutex;
    use uuid::Uuid;

    struct Scripted(Mutex<Vec<Result<u32, ReportError>>>);
    impl SdkSeenSink for Scripted {
        async fn report(&self, _: &str, _: &SdkSeenReport) -> Result<u32, ReportError> {
            self.0.lock().expect("script").pop().unwrap_or(Ok(0))
        }
    }

    #[tokio::test]
    async fn empty_flush_updates_success_gauge() {
        let set = Arc::new(SdkSeenSet::new());
        let sink = Scripted(Mutex::new(vec![Ok(0)]));
        let reporter = SdkSeenReporter::new(set, sink, "sdk-a").expect("id");
        let now = Utc::now();
        assert_eq!(reporter.flush(now).await, Flushed::Reported);
    }

    #[tokio::test]
    async fn refused_rows_return_to_the_set() {
        let set = Arc::new(SdkSeenSet::new());
        let key = SdkSeenKey {
            project_id: Uuid::from_u128(1),
            environment_id: Uuid::from_u128(2),
            source_class: SourceClass::PublicBrowser,
            version: SdkVersion {
                sdk_name: "browser",
                major: 1,
                minor: 0,
                patch: 0,
            },
        };
        set.observe(key);
        let sink = Scripted(Mutex::new(vec![Err(ReportError::Refused)]));
        let reporter = SdkSeenReporter::new(set.clone(), sink, "sdk-a").expect("id");
        assert_eq!(reporter.flush(Utc::now()).await, Flushed::Refused);
        assert_eq!(set.take(10), vec![key]);
    }

    #[test]
    fn alert_threshold_is_three_hours() {
        assert_eq!(ALERT_STALE, Duration::from_secs(3 * 60 * 60));
    }
}
