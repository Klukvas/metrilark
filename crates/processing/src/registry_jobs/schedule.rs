//! Hourly and daily pacing for registry jobs.

use super::job::{RegistryJobCounts, RegistryJobError, RegistryJobs};
use chrono::{DateTime, NaiveDate, Timelike, Utc};
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct ScheduledRegistryJobs {
    job: RegistryJobs,
    last_hourly: Arc<Mutex<Option<(NaiveDate, u32)>>>,
    last_daily: Arc<Mutex<Option<NaiveDate>>>,
}

impl std::fmt::Debug for ScheduledRegistryJobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScheduledRegistryJobs")
            .finish_non_exhaustive()
    }
}

impl ScheduledRegistryJobs {
    pub fn new(job: RegistryJobs) -> Self {
        Self {
            job,
            last_hourly: Arc::new(Mutex::new(None)),
            last_daily: Arc::new(Mutex::new(None)),
        }
    }

    /// Worker may poll every minute. Runs an hourly pass on each new UTC hour
    /// and a daily pass once at 04:00–05:00 UTC (after retention's 03:00 window).
    pub async fn run_due(&self) -> Result<RegistryJobCounts, RegistryJobError> {
        self.run_due_with_wall(Utc::now()).await
    }

    pub async fn run_due_with_wall(
        &self,
        wall: DateTime<Utc>,
    ) -> Result<RegistryJobCounts, RegistryJobError> {
        let mut total = RegistryJobCounts::default();
        if hourly_due(wall, *self.last_hourly.lock().await) {
            let now = self.job.server_now().await?;
            let pass = self.job.run_at(now).await?;
            if !pass.paused {
                *self.last_hourly.lock().await = Some((wall.date_naive(), wall.hour()));
            }
            total = merge(total, pass);
            if total.paused {
                return Ok(total);
            }
        }
        if daily_due(wall, *self.last_daily.lock().await) {
            let now = self.job.server_now().await?;
            let pass = self.job.run_at(now).await?;
            if !pass.paused {
                *self.last_daily.lock().await = Some(wall.date_naive());
            }
            total = merge(total, pass);
        }
        Ok(total)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn run_at_for_test(
        &self,
        now: DateTime<Utc>,
    ) -> Result<RegistryJobCounts, RegistryJobError> {
        self.job.run_at(now).await
    }
}

fn hourly_due(wall: DateTime<Utc>, last: Option<(NaiveDate, u32)>) -> bool {
    match last {
        None => true,
        Some((date, hour)) => date != wall.date_naive() || hour != wall.hour(),
    }
}

fn daily_due(wall: DateTime<Utc>, last: Option<NaiveDate>) -> bool {
    wall.hour() == 4 && last != Some(wall.date_naive())
}

fn merge(mut a: RegistryJobCounts, b: RegistryJobCounts) -> RegistryJobCounts {
    a.paused |= b.paused;
    a.property_keys_upserted = a
        .property_keys_upserted
        .saturating_add(b.property_keys_upserted);
    a.event_names_upserted = a
        .event_names_upserted
        .saturating_add(b.event_names_upserted);
    a.event_names_zeroed = a.event_names_zeroed.saturating_add(b.event_names_zeroed);
    a.auto_denied = a.auto_denied.saturating_add(b.auto_denied);
    a.probable_identifier_hooks = a
        .probable_identifier_hooks
        .saturating_add(b.probable_identifier_hooks);
    a.over_daily_limit_hooks = a
        .over_daily_limit_hooks
        .saturating_add(b.over_daily_limit_hooks);
    a.unknown_projects = a.unknown_projects.max(b.unknown_projects);
    a.unknown_project_rows = a
        .unknown_project_rows
        .saturating_add(b.unknown_project_rows);
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hourly_fires_each_new_hour() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let at = |h| date.and_hms_opt(h, 0, 0).unwrap().and_utc();
        assert!(hourly_due(at(10), None));
        assert!(!hourly_due(at(10), Some((date, 10))));
        assert!(hourly_due(at(11), Some((date, 10))));
    }

    #[test]
    fn daily_window_is_utc_hour_4() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let at = |h| date.and_hms_opt(h, 30, 0).unwrap().and_utc();
        assert!(!daily_due(at(3), None));
        assert!(daily_due(at(4), None));
        assert!(!daily_due(at(4), Some(date)));
        assert!(!daily_due(at(5), None));
    }
}
