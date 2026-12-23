//! Pacing for the day builder and night verify.

use super::job::{BuilderCounts, BuilderError, DayBuilder};
use chrono::{DateTime, Timelike, Utc};
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct ScheduledDayBuilder {
    job: DayBuilder,
    last_pass: Arc<Mutex<Option<DateTime<Utc>>>>,
}

impl std::fmt::Debug for ScheduledDayBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScheduledDayBuilder")
            .finish_non_exhaustive()
    }
}

impl ScheduledDayBuilder {
    pub fn new(job: DayBuilder) -> Self {
        Self {
            job,
            last_pass: Arc::new(Mutex::new(None)),
        }
    }

    /// Worker may poll every minute. Runs when not paused; night verify rides
    /// along inside `DayBuilder::run_at` (D−1 + random D−30).
    pub async fn run_due(&self) -> Result<BuilderCounts, BuilderError> {
        self.run_due_with_wall(Utc::now()).await
    }

    pub async fn run_due_with_wall(
        &self,
        wall: DateTime<Utc>,
    ) -> Result<BuilderCounts, BuilderError> {
        // Avoid hammering REPLACE: at most once per wall-clock minute.
        {
            let last = *self.last_pass.lock().await;
            if let Some(prev) = last
                && wall.date_naive() == prev.date_naive()
                && wall.hour() == prev.hour()
                && wall.minute() == prev.minute()
            {
                return Ok(BuilderCounts::default());
            }
        }
        let counts = self.job.run_at(wall).await?;
        if !counts.paused && !counts.leader_contended {
            *self.last_pass.lock().await = Some(wall);
        }
        Ok(counts)
    }

    pub fn job(&self) -> &DayBuilder {
        &self.job
    }
}
