//! What the copy says about open jobs (ADR-0007 п. 5, 11): the fence needs
//! the job's `scheduled` event with its current number in the copy and no
//! later `cancelled`; a later `cancelled` is a cancel whose PUT landed and
//! whose COMMIT did not, and the runner applies it.
use metrilark_storage::lifecycle_copy::{CopyError, CopyPrefix, CopyStore, LifecycleKey, event_at};
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

#[derive(Debug, Default)]
struct JobEvents {
    scheduled: BTreeSet<i64>,
    cancelled: BTreeSet<i64>,
}

/// The `lifecycle/` keys of the copy, by job.
#[derive(Debug, Default)]
pub struct CopyView {
    jobs: HashMap<Uuid, JobEvents>,
}

/// What the copy allows for a `deleting.scheduled` job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyVerdict {
    /// `scheduled` with the job's number is there and nothing cancels it.
    Fence,
    /// The copy holds no `scheduled` with the job's number yet.
    NotInCopy,
    /// A `cancelled` newer than the job's last event: apply it.
    Cancel { lifecycle_seq: i64 },
}

impl CopyView {
    /// Reads the keys only; bodies are read for a cancel to apply.
    pub async fn load(store: &dyn CopyStore) -> Result<Self, CopyError> {
        let keys = store.list(CopyPrefix::Lifecycle).await?;
        Ok(Self::from_keys(keys.iter().map(String::as_str)))
    }

    pub fn from_keys<'a>(keys: impl IntoIterator<Item = &'a str>) -> Self {
        let mut jobs: HashMap<Uuid, JobEvents> = HashMap::new();
        for key in keys.into_iter().filter_map(LifecycleKey::parse) {
            let events = jobs.entry(key.deletion_job_id).or_default();
            match key.event.as_str() {
                "scheduled" => events.scheduled.insert(key.lifecycle_seq),
                "cancelled" => events.cancelled.insert(key.lifecycle_seq),
                _ => false,
            };
        }
        Self { jobs }
    }

    pub fn verdict(&self, job: Uuid, lifecycle_seq: i64) -> CopyVerdict {
        let Some(events) = self.jobs.get(&job) else {
            return CopyVerdict::NotInCopy;
        };
        if let Some(newest) = events.cancelled.range(lifecycle_seq + 1..).next_back() {
            return CopyVerdict::Cancel {
                lifecycle_seq: *newest,
            };
        }
        if events.scheduled.contains(&lifecycle_seq) {
            CopyVerdict::Fence
        } else {
            CopyVerdict::NotInCopy
        }
    }
}

/// The time of a `cancelled` event the copy holds, from its body.
pub async fn cancelled_at(
    store: &dyn CopyStore,
    job: Uuid,
    lifecycle_seq: i64,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, CopyError> {
    let key = LifecycleKey {
        lifecycle_seq,
        deletion_job_id: job,
        event: "cancelled".to_owned(),
    };
    Ok(store
        .get(&key.key())
        .await?
        .and_then(|body| event_at(&key, &body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seq: i64, job: Uuid, event: &str) -> String {
        format!("lifecycle/{seq}-{job}-{event}.json")
    }

    #[test]
    fn fence_only_on_the_current_scheduled_without_a_later_cancel() {
        let (job, other) = (Uuid::new_v4(), Uuid::new_v4());
        let keys = [
            key(5, job, "scheduled"),
            key(3, job, "cancelled"),
            key(9, other, "scheduled"),
            key(12, other, "cancelled"),
            "lifecycle/garbage".to_owned(),
        ];
        let view = CopyView::from_keys(keys.iter().map(String::as_str));
        assert_eq!(
            view.verdict(job, 5),
            CopyVerdict::Fence,
            "an older cancel is history"
        );
        assert_eq!(
            view.verdict(job, 6),
            CopyVerdict::NotInCopy,
            "a newer schedule not copied yet"
        );
        assert_eq!(
            view.verdict(other, 9),
            CopyVerdict::Cancel { lifecycle_seq: 12 }
        );
        assert_eq!(view.verdict(Uuid::new_v4(), 1), CopyVerdict::NotInCopy);
    }
}
