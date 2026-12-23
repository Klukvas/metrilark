//! Observations of a project the control plane does not know.
//!
//! ClickHouse can hold rows of a project that has no `public.project` row: the
//! control plane was restored from a backup older than the project, or a
//! failover lost the newest projects (ADR-0007 п. 4). Both registry tables
//! reference `project(id)`, so upserting such an observation raises 23503 and
//! aborts the single transaction of the pass for every project. The pass drops
//! these observations instead and counts them.

use super::plan::{ObservedEventName, ObservedPropertyKey};
use std::collections::BTreeSet;
use tracing::warn;
use uuid::Uuid;

/// Observations of unknown projects skipped by registry passes: one count per
/// (project, key) or (project, name) pair per pass, so the same orphan counts
/// again every pass (twice when the hourly and the daily pass coincide). No
/// labels: a project id must never be a metric label.
pub const REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER: &str =
    "processing_registry_job_unknown_project_rows_total";

/// Created at 0 when the registry loop starts, so `increase()` sees the first
/// drop of a worker that never had one.
pub fn zero_series() {
    metrics::counter!(REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER).increment(0);
}

/// What one pass dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SkippedUnknown {
    pub projects: u64,
    pub key_rows: u64,
    pub name_rows: u64,
}

impl SkippedUnknown {
    pub fn rows(&self) -> u64 {
        self.key_rows.saturating_add(self.name_rows)
    }
}

/// The observations of known projects, in their original order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownObservations {
    pub keys: Vec<ObservedPropertyKey>,
    pub names: Vec<ObservedEventName>,
    pub skipped: SkippedUnknown,
}

/// Splits off the rows whose project is not in `known`.
pub fn retain_known(
    observed_keys: &[ObservedPropertyKey],
    observed_names: &[ObservedEventName],
    known: &BTreeSet<Uuid>,
) -> KnownObservations {
    let mut result = KnownObservations::default();
    let mut unknown: BTreeSet<Uuid> = BTreeSet::new();
    for row in observed_keys {
        if known.contains(&row.project_id) {
            result.keys.push(row.clone());
        } else {
            unknown.insert(row.project_id);
            result.skipped.key_rows += 1;
        }
    }
    for row in observed_names {
        if known.contains(&row.project_id) {
            result.names.push(row.clone());
        } else {
            unknown.insert(row.project_id);
            result.skipped.name_rows += 1;
        }
    }
    result.skipped.projects = unknown.len() as u64;
    result
}

/// Counts and logs one pass; silent when nothing was dropped.
pub fn report(skipped: &SkippedUnknown) {
    if skipped.rows() == 0 {
        return;
    }
    metrics::counter!(REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER).increment(skipped.rows());
    warn!(
        target: "metrilark_processing::registry_jobs",
        code = "registry_job_unknown_project_skipped",
        projects = skipped.projects,
        key_rows = skipped.key_rows,
        name_rows = skipped.name_rows,
        "registry pass skipped rows of projects the control plane does not know"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::metric_capture::Captured;
    use chrono::NaiveDate;

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 20).unwrap()
    }

    fn key(project: u128, name: &str) -> ObservedPropertyKey {
        ObservedPropertyKey {
            project_id: Uuid::from_u128(project),
            key: name.into(),
            events_7d: 1,
            max_daily_cardinality: 1,
            first_seen_on: day(),
            last_seen_on: day(),
            redacted_values_7d: 0,
        }
    }

    fn name(project: u128, event: &str) -> ObservedEventName {
        ObservedEventName {
            project_id: Uuid::from_u128(project),
            name: event.into(),
            events_7d: 1,
            source_class: "public_browser".into(),
            first_seen_on: day(),
            last_seen_on: day(),
            names_on_last_day: 1,
        }
    }

    #[test]
    fn drops_only_rows_of_unknown_projects_and_counts_them() {
        let known: BTreeSet<Uuid> = [Uuid::from_u128(1)].into();
        let keys = [key(1, "plan"), key(2, "a"), key(2, "b"), key(1, "tier")];
        let names = [name(2, "signup"), name(1, "view"), name(3, "x")];
        let split = retain_known(&keys, &names, &known);
        assert_eq!(split.keys, vec![key(1, "plan"), key(1, "tier")]);
        assert_eq!(split.names, vec![name(1, "view")]);
        assert_eq!(
            split.skipped,
            SkippedUnknown {
                projects: 2,
                key_rows: 2,
                name_rows: 2
            }
        );
        assert_eq!(split.skipped.rows(), 4);
    }

    #[test]
    fn everything_known_drops_nothing() {
        let known: BTreeSet<Uuid> = [Uuid::from_u128(1)].into();
        let split = retain_known(&[key(1, "a")], &[name(1, "b")], &known);
        assert_eq!(split.skipped, SkippedUnknown::default());
        assert_eq!((split.keys.len(), split.names.len()), (1, 1));
    }

    #[test]
    fn report_counts_rows_and_stays_silent_without_drops() {
        let captured = Captured::run(|| {
            report(&SkippedUnknown::default());
            report(&SkippedUnknown {
                projects: 1,
                key_rows: 3,
                name_rows: 2,
            });
        });
        assert_eq!(
            captured.counter(REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER),
            5.0
        );
        let quiet = Captured::run(|| report(&SkippedUnknown::default()));
        assert_eq!(quiet.gauge(REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER), None);
    }

    #[test]
    fn series_exists_at_zero_from_the_start() {
        let captured = Captured::run(zero_series);
        assert_eq!(
            captured.gauge(REGISTRY_JOB_UNKNOWN_PROJECT_ROWS_COUNTER),
            Some(0.0)
        );
    }
}
