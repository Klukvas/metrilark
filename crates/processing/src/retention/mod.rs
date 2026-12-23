//! Night retention for control-plane floors, digests and gaps (ticket 3-01).
//!
//! ClickHouse `DELETE IN PARTITION` for trial retention is 4-06 / `maint`.
//! Registry writes stay with 3-02.

mod dates;
mod job;
mod schedule;

pub use dates::{
    is_short_retention, paid_floor_targets, raise_floor, retention_paused, trial_floor_targets,
};
pub use job::{RetentionCounts, RetentionError, RetentionJob};
pub use schedule::NightlyRetention;
