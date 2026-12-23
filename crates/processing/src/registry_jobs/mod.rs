//! Hourly/daily event-name and property-key registry jobs (3-02 S6).
//!
//! Reads ClickHouse under the CH `worker` user, writes control plane under
//! `cp_collector`. Flag transitions call `registry_flag_mail` (3-04 S5) so
//! outbox letters go out without key/event names.

mod flags;
mod job;
mod plan;
mod schedule;
mod unknown;

pub use flags::{
    EVENT_NAMES_DAILY_LIMIT, EXCLUDED_CARDINALITY, HIGH_CARDINALITY, LIVE_KEY_LIMIT,
    is_id_like_name,
};
pub use job::{RegistryJobCounts, RegistryJobError, RegistryJobs};
pub use plan::{
    EventNamePlan, ExistingPropertyKey, HoldSet, KeyAdmission, ObservedEventName,
    ObservedPropertyKey, PropertyKeyPlan, admit_new_key, plan_event_names, plan_property_keys,
};
pub use schedule::ScheduledRegistryJobs;
pub use unknown::{
    KnownObservations, REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER, SkippedUnknown, retain_known,
    zero_series as zero_unknown_project_series,
};
