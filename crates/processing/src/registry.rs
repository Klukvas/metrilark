//! Deletion-registry snapshot and generation fence (ADR-0007 §4–§5).
//!
//! Reads control plane under `cp_collector` (Q5: shared pool with retention,
//! short client timeout so a ≤5 s snapshot never waits on night retention).

use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;
use thiserror::Error;
use tracing::{info, warn};
use uuid::Uuid;

/// Maximum age of an in-memory registry snapshot before refresh.
pub const SNAPSHOT_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(5);

/// Registry snapshot query budget (separate from night retention).
pub const SNAPSHOT_STATEMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Unknown `project_id` becomes an orphan candidate after this age.
pub const ORPHAN_AFTER: Duration = Duration::days(7);

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum RegistryError {
    /// Closed sqlx class only — never the driver message (privacy.md).
    #[error("deletion registry sql: {0}")]
    Db(&'static str),
    #[error("registry snapshot timed out")]
    Timeout,
    #[error("registry_seq regress: cursor {cursor} > snapshot max {snapshot}")]
    Regress { cursor: i64, snapshot: i64 },
}

impl From<sqlx::Error> for RegistryError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(sqlx_error_class(&error))
    }
}

/// Stable sqlx class for logs (privacy.md): no driver text / DSN / SQL.
///
/// Does not match `sqlx::Error::Variant` (closed SQLx source boundary for
/// processing). Database failures expose SQLSTATE class only via
/// `as_database_error`; everything else is the closed `db_error` token.
pub fn sqlx_error_class(error: &sqlx::Error) -> &'static str {
    if let Some(database) = error.as_database_error() {
        return sqlstate_class(database.code().as_deref());
    }
    "db_error"
}

fn sqlstate_class(sqlstate: Option<&str>) -> &'static str {
    match sqlstate.unwrap_or("") {
        "57014" => "db_timeout",
        "42501" => "db_permission_denied",
        s if s.starts_with("08") || s.starts_with("57") => "db_connection",
        s if s.starts_with("53") => "db_resources",
        s if s.starts_with("23") => "db_constraint",
        s if s.starts_with("40") => "db_conflict",
        _ => "db_error",
    }
}

/// One append-only deletion_registry row used by the write filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryEntry {
    pub registry_seq: i64,
    pub kind: String,
    pub organization_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub up_to_generation: Option<i64>,
    pub key_name: Option<String>,
}

/// In-memory snapshot applied to a packet (and CAS `registry_seq`).
#[derive(Debug, Clone, Default)]
pub struct RegistrySnapshot {
    /// Max `registry_seq` observed (0 when empty).
    pub registry_seq: i64,
    /// Fenced / deleted projects: `project_id → up_to_generation` (drop if generation ≤).
    pub projects: HashMap<Uuid, u64>,
    /// Deleted organizations (drop every event of the org).
    pub organizations: HashSet<Uuid>,
    /// Deleted property keys keyed by project.
    pub deleted_keys: BTreeMap<Uuid, BTreeSet<String>>,
    /// Live project ids from control plane (`project.deleted_at IS NULL`).
    pub known_projects: HashSet<Uuid>,
    /// The organization of each `project` entry: `restore verify` counts the
    /// project's journal rows and export objects, both keyed by it.
    pub project_organizations: HashMap<Uuid, Uuid>,
    pub fetched_at: Option<Instant>,
}

impl RegistrySnapshot {
    pub fn is_fresh(&self, now: Instant) -> bool {
        self.fetched_at
            .is_some_and(|at| now.saturating_duration_since(at) < SNAPSHOT_MAX_AGE)
    }

    /// Keys deleted for `project_id` as a borrowed set for `map_journal_event`.
    pub fn keys_for(&self, project_id: Uuid) -> BTreeSet<&str> {
        self.deleted_keys
            .get(&project_id)
            .map(|set| set.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// Generation fence / org delete before quarantine (ADR-0006 §9 / ADR-0007 §4).
    pub fn drops_event(&self, organization_id: Uuid, project_id: Uuid, generation: u64) -> bool {
        if self.organizations.contains(&organization_id) {
            return true;
        }
        if let Some(&up_to) = self.projects.get(&project_id) {
            return generation <= up_to;
        }
        false
    }

    /// A `project` entry. `up_to_generation` NULL means every generation
    /// (ADR-0007 п. 4) — what a project deletion and an orphan fence write.
    pub fn fence_project(&mut self, project_id: Uuid, up_to_generation: Option<i64>) {
        let up_to = up_to_generation.map_or(u64::MAX, |g| u64::try_from(g).unwrap_or(u64::MAX));
        self.projects
            .entry(project_id)
            .and_modify(|g| *g = (*g).max(up_to))
            .or_insert(up_to);
    }

    /// Stop the worker when the cursor has acked a seq the control plane lost.
    pub fn check_regress(&self, cursor_registry_seq: i64) -> Result<(), RegistryError> {
        if cursor_registry_seq > self.registry_seq {
            return Err(RegistryError::Regress {
                cursor: cursor_registry_seq,
                snapshot: self.registry_seq,
            });
        }
        Ok(())
    }
}

/// Rows written for a `project_id` the control plane does not know
/// (`registry_unknown_project`). One per row, orphan or not yet 7 days old.
pub const UNKNOWN_PROJECT_ROWS_COUNTER: &str = "processing_unknown_project_rows_total";

/// Tracks unknown project ids written with an alert (ADR-0007 §4 orphans).
#[derive(Debug, Default, Clone)]
pub struct OrphanTracker {
    first_seen: HashMap<Uuid, DateTime<Utc>>,
}

impl OrphanTracker {
    pub fn note_unknown(&mut self, project_id: Uuid, now: DateTime<Utc>) -> OrphanNote {
        metrics::counter!(UNKNOWN_PROJECT_ROWS_COUNTER).increment(1);
        let first = *self.first_seen.entry(project_id).or_insert(now);
        let age = now - first;
        if age >= ORPHAN_AFTER {
            warn!(
                target: "metrilark_processing::registry",
                code = "orphan_project_ready",
                project_id = %project_id,
                age_days = age.num_days(),
                "unknown project_id older than 7d; registry project entry required"
            );
            OrphanNote::ReadyForRegistry { first_seen: first }
        } else {
            warn!(
                target: "metrilark_processing::registry",
                code = "unknown_project_id",
                project_id = %project_id,
                "unknown project_id written; alerting"
            );
            OrphanNote::Alerted { first_seen: first }
        }
    }

    pub fn forget(&mut self, project_id: Uuid) {
        self.first_seen.remove(&project_id);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrphanNote {
    Alerted { first_seen: DateTime<Utc> },
    ReadyForRegistry { first_seen: DateTime<Utc> },
}

/// Cached snapshot with ≤5 s refresh under `cp_collector`.
#[derive(Debug, Clone)]
pub struct RegistryCache {
    pool: PgPool,
    snapshot: RegistrySnapshot,
}

impl RegistryCache {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            snapshot: RegistrySnapshot::default(),
        }
    }

    pub fn current(&self) -> &RegistrySnapshot {
        &self.snapshot
    }

    /// Refresh when stale. Uses a short client timeout (Q5).
    pub async fn refresh_if_stale(&mut self) -> Result<&RegistrySnapshot, RegistryError> {
        if self.snapshot.is_fresh(Instant::now()) {
            return Ok(&self.snapshot);
        }
        self.snapshot = load_snapshot(&self.pool).await?;
        Ok(&self.snapshot)
    }
}

/// Load a full snapshot under a short client timeout (Q5).
pub async fn load_snapshot(pool: &PgPool) -> Result<RegistrySnapshot, RegistryError> {
    let fut = async {
        let mut tx = pool.begin().await?;
        let entries = sqlx::query!(
            "/*cp:deletion_registry_snapshot*/ SELECT registry_seq,kind,organization_id,project_id,up_to_generation,key_name FROM public.deletion_registry WHERE registry_seq >= 0 ORDER BY registry_seq"
        )
        .fetch_all(&mut *tx)
        .await?;
        let projects = sqlx::query!(
            "/*cp:known_projects*/ SELECT id FROM public.project WHERE deleted_at IS NULL"
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;

        let mut snap = RegistrySnapshot {
            known_projects: projects.into_iter().map(|row| row.id).collect(),
            fetched_at: Some(Instant::now()),
            ..RegistrySnapshot::default()
        };
        for row in entries {
            snap.registry_seq = snap.registry_seq.max(row.registry_seq);
            match row.kind.as_str() {
                "organization" => {
                    if let Some(org) = row.organization_id {
                        snap.organizations.insert(org);
                    }
                }
                "project" => {
                    if let Some(project) = row.project_id {
                        snap.fence_project(project, row.up_to_generation);
                        if let Some(organization) = row.organization_id {
                            snap.project_organizations.insert(project, organization);
                        }
                    }
                }
                "property_key" => {
                    if let (Some(project), Some(key)) = (row.project_id, row.key_name) {
                        snap.deleted_keys.entry(project).or_default().insert(key);
                    }
                }
                _ => {
                    // `user` and future kinds: fence does not drop analytics rows here.
                    info!(
                        target: "metrilark_processing::registry",
                        kind = %row.kind,
                        seq = row.registry_seq,
                        "registry kind ignored by write filter"
                    );
                }
            }
        }
        Ok::<RegistrySnapshot, RegistryError>(snap)
    };
    match tokio::time::timeout(SNAPSHOT_STATEMENT_TIMEOUT, fut).await {
        Ok(result) => result,
        Err(_) => Err(RegistryError::Timeout),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_fence_drops_old_project_generation() {
        let mut snap = RegistrySnapshot::default();
        let project = Uuid::from_u128(1);
        snap.projects.insert(project, 3);
        assert!(snap.drops_event(Uuid::nil(), project, 3));
        assert!(snap.drops_event(Uuid::nil(), project, 2));
        assert!(!snap.drops_event(Uuid::nil(), project, 4));
    }

    #[test]
    fn project_fence_without_generation_drops_every_generation() {
        let mut snap = RegistrySnapshot::default();
        let project = Uuid::from_u128(1);
        snap.fence_project(project, None);
        assert!(snap.drops_event(Uuid::nil(), project, 1));
        assert!(snap.drops_event(Uuid::nil(), project, u64::MAX));
        let mut reset = RegistrySnapshot::default();
        reset.fence_project(project, Some(3));
        assert!(!reset.drops_event(Uuid::nil(), project, 4));
        reset.fence_project(project, None);
        assert!(reset.drops_event(Uuid::nil(), project, 4), "NULL widens");
    }

    #[test]
    fn org_delete_drops_all_events() {
        let mut snap = RegistrySnapshot::default();
        let org = Uuid::from_u128(9);
        snap.organizations.insert(org);
        assert!(snap.drops_event(org, Uuid::from_u128(1), 99));
    }

    #[test]
    fn hold_is_not_in_snapshot_filter() {
        // registry_hold is never loaded into RegistrySnapshot (ADR-0007 §4).
        let snap = RegistrySnapshot::default();
        assert!(!snap.drops_event(Uuid::from_u128(1), Uuid::from_u128(2), 1));
        assert!(snap.keys_for(Uuid::from_u128(2)).is_empty());
    }

    #[test]
    fn regress_stops() {
        let snap = RegistrySnapshot {
            registry_seq: 10,
            ..RegistrySnapshot::default()
        };
        assert!(snap.check_regress(10).is_ok());
        assert!(snap.check_regress(11).is_err());
    }

    #[test]
    fn every_unknown_project_row_is_counted() {
        use crate::job::metric_capture::Captured;
        let mut tracker = OrphanTracker::default();
        let t0 = Utc::now();
        let captured = Captured::run(|| {
            tracker.note_unknown(Uuid::from_u128(7), t0);
            tracker.note_unknown(Uuid::from_u128(7), t0);
            tracker.note_unknown(Uuid::from_u128(8), t0 + ORPHAN_AFTER);
        });
        assert_eq!(captured.counter(UNKNOWN_PROJECT_ROWS_COUNTER), 3.0);
    }

    #[test]
    fn orphan_ready_after_seven_days() {
        let mut tracker = OrphanTracker::default();
        let project = Uuid::from_u128(7);
        let t0 = Utc::now();
        assert!(matches!(
            tracker.note_unknown(project, t0),
            OrphanNote::Alerted { .. }
        ));
        let later = t0 + ORPHAN_AFTER;
        assert!(matches!(
            tracker.note_unknown(project, later),
            OrphanNote::ReadyForRegistry { .. }
        ));
    }
}
