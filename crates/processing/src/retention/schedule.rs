//! Nightly window for CP retention: once in 03:00–04:00 UTC, like `PgJanitor`.

use super::job::{RetentionCounts, RetentionError, RetentionJob};
use chrono::{DateTime, NaiveDate, Timelike, Utc};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Pollable night retention. The pool inside [`RetentionJob`] must be `cp_collector`.
#[derive(Clone)]
pub struct NightlyRetention {
    job: RetentionJob,
    last_run: Arc<Mutex<Option<NaiveDate>>>,
}

impl std::fmt::Debug for NightlyRetention {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NightlyRetention").finish_non_exhaustive()
    }
}

impl NightlyRetention {
    pub fn new(job: RetentionJob) -> Self {
        Self {
            job,
            last_run: Arc::new(Mutex::new(None)),
        }
    }

    /// Worker may poll every minute; retention executes once in the
    /// 03:00–04:00 UTC nightly window. A pause leaves the night unmarked so
    /// the next poll in the window retries.
    ///
    /// The local hour is checked before any collector_db round-trip: compat
    /// leaves that login unreachable, and a failure every minute would trip
    /// `cp_compat`'s `failure_events` filter. Inside the window a DB error
    /// still yields `retention_job_failed` and the next poll retries.
    pub async fn run_due(&self) -> Result<RetentionCounts, RetentionError> {
        self.run_due_with_wall(Utc::now()).await
    }

    async fn run_due_with_wall(
        &self,
        wall: DateTime<Utc>,
    ) -> Result<RetentionCounts, RetentionError> {
        if !in_local_window(wall) {
            return Ok(RetentionCounts::default());
        }
        let now = self.job.server_now().await?;
        self.run_due_at(now).await
    }

    async fn run_due_at(&self, now: DateTime<Utc>) -> Result<RetentionCounts, RetentionError> {
        let mut last_run = self.last_run.lock().await;
        if !is_due(now, *last_run) {
            return Ok(RetentionCounts::default());
        }
        let result = self.job.run_at(now).await?;
        if !result.paused {
            *last_run = Some(now.date_naive());
        }
        Ok(result)
    }

    /// Test hook: force `run_at` without the nightly window gate.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn run_at_for_test(
        &self,
        now: DateTime<Utc>,
    ) -> Result<RetentionCounts, RetentionError> {
        self.job.run_at(now).await
    }

    /// Test hook: exercise the due-window gate with an injected clock.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn run_due_at_for_test(
        &self,
        now: DateTime<Utc>,
    ) -> Result<RetentionCounts, RetentionError> {
        self.run_due_at(now).await
    }
}

fn in_local_window(wall: DateTime<Utc>) -> bool {
    wall.hour() == 3
}

fn is_due(now: DateTime<Utc>, last: Option<NaiveDate>) -> bool {
    in_local_window(now) && last != Some(now.date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::time::Duration;

    #[test]
    fn nightly_window_matches_janitor_utc_hour() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 7).expect("date");
        let at = |h, m, s| date.and_hms_opt(h, m, s).expect("time").and_utc();
        assert!(!is_due(at(2, 59, 59), None));
        assert!(is_due(at(3, 0, 0), None));
        assert!(is_due(at(3, 59, 59), None));
        assert!(!is_due(at(4, 0, 0), None));
        assert!(!is_due(at(3, 0, 0), Some(date)));
        assert!(is_due(
            at(3, 0, 0),
            Some(date.pred_opt().expect("yesterday"))
        ));
    }

    #[tokio::test]
    async fn outside_local_window_does_not_touch_the_database() {
        let pool = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(50))
            .connect_lazy_with(
                PgConnectOptions::new()
                    .host("127.0.0.1")
                    .port(1)
                    .username("cp_collector")
                    .database("metrilark"),
            );
        let nightly = NightlyRetention::new(RetentionJob::new(pool));
        let date = NaiveDate::from_ymd_opt(2026, 12, 7).expect("date");
        let outside = date.and_hms_opt(2, 59, 59).expect("time").and_utc();
        assert_eq!(
            nightly.run_due_with_wall(outside).await.expect("no db"),
            RetentionCounts::default()
        );
    }
}
