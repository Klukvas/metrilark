//! The pure round machine: from what the catalog and the append-only phase
//! records say (and the primary clock) to the next step. Every step is
//! idempotent, so a restart, a retry or an unknown COMMIT re-derives the same
//! position from the catalog; captured deadlines are never renewed.
use super::schedule::Deadlines;
use super::timings::LifecycleTimings;
use chrono::{DateTime, Duration as Span, Utc};

/// Catalog state of one leaf of the round (event = 0, business = 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeafState {
    Attached,
    /// Interrupted DETACH CONCURRENTLY (`inhdetachpending`): FINALIZE resumes it.
    Pending,
    Detached,
    Gone,
}

/// What the append-only phase records of the operation say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recorded {
    /// Native pre-DROP verification (second `captured` record): pass/fail.
    pub pre_drop: Option<bool>,
    pub drop_committed: bool,
    pub primary: Option<bool>,
    pub standby: Option<bool>,
    pub incident: bool,
    pub complete: bool,
}

impl Recorded {
    /// DROP committed and the primary readback recorded: the only step left is
    /// the standby confirmation, which takes no DDL and no primary lock, so the
    /// scheduler may defer it behind every other step of its pass.
    pub fn awaits_standby_only(&self) -> bool {
        self.drop_committed && self.primary.is_some() && self.standby.is_none() && !self.complete
    }

    /// A restart takes the round up again: a step is still left. Both
    /// readbacks passed without an incident leaves `complete` to write (a
    /// crash may come between the two records); a failed pre-DROP check
    /// with its incident is a stop no drive ever leaves. Any other round
    /// with a standby record is done, and so is a completed one.
    pub fn resumable(&self) -> bool {
        if self.complete || (self.incident && self.pre_drop == Some(false)) {
            return false;
        }
        match self.standby {
            None => true,
            Some(standby) => standby && self.primary == Some(true) && !self.incident,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub now: DateTime<Utc>,
    pub event_hour: DateTime<Utc>,
    /// `t+1h+96h+5min` (a `test-hooks` fixture may anchor it, see `Lifecycle`).
    pub due: DateTime<Utc>,
    /// `t+W+2h` of both leaves, on the same anchor as `due`.
    pub privacy: DateTime<Utc>,
    /// `journal_meta.maint_paused_at` is set: no DETACH and no DROP.
    pub paused: bool,
    pub captured: Option<(Deadlines, Recorded)>,
    pub leaves: [LeafState; 2],
    /// The primary readback finished after the round deadline.
    pub round_overrun: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Capture,
    Detach(usize),
    Finalize(usize),
    PreDropCheck,
    Drop,
    RecordDropCommitted,
    PrimaryReadback,
    StandbyReadback,
    Complete,
    Done,
    Paused,
    Stop(Stop),
}

/// Positions where no destructive step may follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    LeavesNotAttached,
    DetachBudget,
    PreDropFailed,
    InconsistentLeaves,
}

impl Stop {
    pub const fn code(self) -> &'static str {
        match self {
            Self::LeavesNotAttached => "leaves_not_attached",
            Self::DetachBudget => "detach_budget",
            Self::PreDropFailed => "pre_drop_failed",
            Self::InconsistentLeaves => "inconsistent_leaves",
        }
    }
}

/// Missed healthy bounds: each is a privacy incident, never a success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missed {
    DispatchLate,
    RoundBudget,
    StandbyBudget,
    PrivacyDeadline,
}

impl Missed {
    pub const fn code(self) -> &'static str {
        match self {
            Self::DispatchLate => "dispatch_late",
            Self::RoundBudget => "round_budget",
            Self::StandbyBudget => "standby_budget",
            Self::PrivacyDeadline => "privacy_deadline",
        }
    }
}

pub fn next(view: &View, timings: &LifecycleTimings) -> Step {
    let Some((deadlines, recorded)) = view.captured else {
        if view.paused {
            return Step::Paused;
        }
        return if view.leaves == [LeafState::Attached; 2] {
            Step::Capture
        } else {
            Step::Stop(Stop::LeavesNotAttached)
        };
    };
    if recorded.complete {
        return Step::Done;
    }
    if !recorded.drop_committed {
        return before_drop(view, &deadlines, recorded, timings);
    }
    match (recorded.primary, recorded.standby) {
        (None, _) => Step::PrimaryReadback,
        (Some(_), None) => Step::StandbyReadback,
        (Some(true), Some(true)) if !recorded.incident => Step::Complete,
        _ => Step::Done,
    }
}

fn before_drop(
    view: &View,
    deadlines: &Deadlines,
    recorded: Recorded,
    timings: &LifecycleTimings,
) -> Step {
    match view.leaves {
        [LeafState::Gone, LeafState::Gone] => return Step::RecordDropCommitted,
        [LeafState::Gone, _] | [_, LeafState::Gone] => return Step::Stop(Stop::InconsistentLeaves),
        _ => {}
    }
    if view.paused {
        return Step::Paused;
    }
    if recorded.pre_drop == Some(false) {
        return Step::Stop(Stop::PreDropFailed);
    }
    for (leaf, state) in view.leaves.iter().enumerate() {
        let step = match state {
            LeafState::Attached => Step::Detach(leaf),
            LeafState::Pending => Step::Finalize(leaf),
            LeafState::Detached | LeafState::Gone => continue,
        };
        return if deadlines.detach_timeout(leaf, view.now, timings).is_some() {
            step
        } else {
            Step::Stop(Stop::DetachBudget)
        };
    }
    if recorded.pre_drop.is_none() {
        Step::PreDropCheck
    } else {
        Step::Drop
    }
}

/// The first missed bound of the round, in the order they can happen.
pub fn missed(view: &View, timings: &LifecycleTimings) -> Option<Missed> {
    let dispatch_limit = view.due + Span::from_std(timings.dispatch).ok()?;
    if let Some((deadlines, recorded)) = view.captured {
        if deadlines.captured_at > dispatch_limit {
            return Some(Missed::DispatchLate);
        }
        if view.round_overrun || (recorded.primary.is_none() && view.now > deadlines.round_end) {
            return Some(Missed::RoundBudget);
        }
        if recorded.standby.is_none() && view.now > deadlines.standby_end {
            return Some(Missed::StandbyBudget);
        }
        if !recorded.complete && view.now > view.privacy {
            return Some(Missed::PrivacyDeadline);
        }
        return None;
    }
    if view.now > view.privacy {
        Some(Missed::PrivacyDeadline)
    } else if view.now > dispatch_limit {
        Some(Missed::DispatchLate)
    } else {
        None
    }
}

#[cfg(test)]
mod tests;
