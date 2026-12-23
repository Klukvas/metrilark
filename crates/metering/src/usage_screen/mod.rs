//! The usage screen (ADR-0004 п. 11, metering.md «Экран потребления»,
//! OpenAPI `Usage`): operational counters from the control-plane mirror,
//! the financial total of sealed hours from the ledger. One pure assembly
//! from rows already read; the API reads them as `cp_api`, never journal-pg.

mod counts;
mod terms;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use thiserror::Error;
use uuid::Uuid;

pub use counts::{MirrorCounts, SignedTotals, UsageCounts};
pub use terms::{
    Freshness, MIRROR_STALE_AFTER, PlanKind, PlanTerms, StopFlags, TRIAL_WINDOW, UsagePlan,
    UsageWindow, WindowInput, WindowKind, sealed_hours, windowless_mirror_start,
};

/// `Usage.by_project` `maxItems`: at most 100 projects live at the window
/// start plus 100 created within it (ADR-0004 п. 5, m-32).
pub const BY_PROJECT_LIMIT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum UsageScreenError {
    #[error("window and plan must both be present or both absent")]
    WindowPlanMismatch,
    #[error("window ends before it starts")]
    EmptyWindow,
    #[error("mirror rows exceed the project limit of the window")]
    TooManyProjects,
    #[error("mirror row without a project row")]
    UnknownProject,
    #[error("project appears twice in the mirror window")]
    DuplicateProject,
    #[error("unknown quota_state.stop_state flag")]
    UnknownStopFlag,
}

/// `project.lifecycle_state` and `project.name` as the screen needs them.
/// The tombstone of a deleted project keeps its row with a NULL name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectLabel {
    /// Active or `deleting.*`: the name is still shown.
    Named(String),
    Deleted,
}

impl ProjectLabel {
    /// None for a project that is not deleted yet has no name: data the
    /// screen refuses rather than shows as deleted.
    pub fn from_row(lifecycle_state: &str, name: Option<String>) -> Option<Self> {
        if lifecycle_state == "deleted" {
            return Some(Self::Deleted);
        }
        name.map(Self::Named)
    }
}

/// One `quota_state_project` row of the chosen window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MirrorProjectRow {
    pub project_id: Uuid,
    pub counts: MirrorCounts,
}

/// The window's `quota_state` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirrorState {
    pub stop_state: Vec<String>,
    pub mirrored_at: DateTime<Utc>,
}

/// What the ledger holds for the window (or, without one, for the current
/// calendar month UTC): `ledger_cursor.sealed_until` and the signed sum of
/// [`crate::window_billable_units`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerTotal {
    pub sealed_until: Option<DateTime<Utc>>,
    pub billable_units: i64,
}

/// Rows read for one organization in one snapshot. The caller picks the
/// mirror window: the current one, or the rule of «Окна нет» without it.
#[derive(Debug, Clone)]
pub struct UsageInputs {
    pub now: DateTime<Utc>,
    pub window: Option<WindowInput>,
    pub plan: Option<PlanTerms>,
    /// The current window's `quota_state` row; ignored without a window.
    pub mirror_state: Option<MirrorState>,
    pub project_rows: Vec<MirrorProjectRow>,
    pub labels: HashMap<Uuid, ProjectLabel>,
    /// `max(quota_mirror_flush.flushed_at)`.
    pub latest_flush: Option<DateTime<Utc>>,
    pub ledger: LedgerTotal,
}

/// One `Usage.by_project` item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectUsage {
    pub project_id: Uuid,
    /// None only for a deleted project: the UI writes «Удалённый проект».
    pub name: Option<String>,
    pub deleted: bool,
    pub counts: UsageCounts,
}

/// `Usage.sealed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SealedUsage {
    pub until: Option<DateTime<Utc>>,
    pub billable: i64,
}

/// `Usage` without the subscription block, which the API takes from the
/// same `organization_billing_state` reading as `getSubscription`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageScreen {
    pub window: Option<UsageWindow>,
    pub plan: Option<UsagePlan>,
    pub counts: UsageCounts,
    pub credits: i64,
    pub by_project: Vec<ProjectUsage>,
    pub stop_state: StopFlags,
    pub freshness: Freshness,
    pub sealed: SealedUsage,
}

/// Assembles the screen. Every inconsistency is refused, never truncated or
/// guessed: `counts` must stay the sum of the `by_project` it is shown with.
pub fn assemble(inputs: UsageInputs) -> Result<UsageScreen, UsageScreenError> {
    let (window, plan, credits) = match (inputs.window, inputs.plan) {
        (Some(window), Some(plan)) => (
            Some(UsageWindow::from_input(window)?),
            Some(UsagePlan::from_terms(plan)),
            window.credit.max(0),
        ),
        (None, None) => (None, None, 0),
        _ => return Err(UsageScreenError::WindowPlanMismatch),
    };
    let by_project = by_project(&inputs.project_rows, &inputs.labels)?;
    // Flags and `mirrored_at` belong to the current window's row only:
    // without a window the flags are all false and `updated_at` is the
    // newest heartbeat (OpenAPI `Usage.stop_state`, `Usage.updated_at`),
    // whatever row the caller read for the counters.
    let window_state = inputs.mirror_state.as_ref().filter(|_| window.is_some());
    let stop_state = match window_state {
        Some(state) => StopFlags::parse(&state.stop_state)?,
        None => StopFlags::default(),
    };
    let mirrored_at = window_state.map(|state| state.mirrored_at);
    Ok(UsageScreen {
        window,
        plan,
        counts: UsageCounts::total_of(by_project.iter().map(|row| row.counts)),
        credits,
        by_project,
        stop_state,
        freshness: Freshness::of(mirrored_at, inputs.latest_flush, inputs.now),
        sealed: SealedUsage {
            until: inputs.ledger.sealed_until,
            billable: inputs.ledger.billable_units.max(0),
        },
    })
}

/// Clamped project rows, ordered by `project_id` so the same snapshot always
/// gives the same answer.
fn by_project(
    rows: &[MirrorProjectRow],
    labels: &HashMap<Uuid, ProjectLabel>,
) -> Result<Vec<ProjectUsage>, UsageScreenError> {
    if rows.len() > BY_PROJECT_LIMIT {
        return Err(UsageScreenError::TooManyProjects);
    }
    let mut ordered = BTreeMap::new();
    for row in rows {
        let label = labels
            .get(&row.project_id)
            .ok_or(UsageScreenError::UnknownProject)?;
        let (name, deleted) = match label {
            ProjectLabel::Named(name) => (Some(name.clone()), false),
            ProjectLabel::Deleted => (None, true),
        };
        let usage = ProjectUsage {
            project_id: row.project_id,
            name,
            deleted,
            counts: row.counts.clamped(),
        };
        if ordered.insert(row.project_id, usage).is_some() {
            return Err(UsageScreenError::DuplicateProject);
        }
    }
    Ok(ordered.into_values().collect())
}
