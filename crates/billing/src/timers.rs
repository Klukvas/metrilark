//! What the subscription timer (4-04 S10, D-15) does with one organization:
//! the `unpaid_since` it materializes and the auto-deletion step it owes
//! (ADR-0004 п. 2а, ADR-0007 п. 15). The labels it starts from —
//! `billing_state` and `ingest_stops_at` — are `organization_billing_state`'s
//! (2-03): the rule of who may ingest exists once, in SQL; this module only
//! names the moment the right ended.

use crate::dates::auto_deletion_at;
use chrono::{DateTime, TimeDelta, Utc};
use std::time::Duration;

/// The timer runs every five minutes in every API process; one passes at a
/// time under a session advisory lock.
pub const TIMER_PERIOD: Duration = Duration::from_secs(300);
/// One pass schedules at most this many auto-deletions; the rest wait for
/// the next pass and `metrilark_autodelete_deferred` counts them (A2-15).
pub const AUTO_DELETIONS_PER_PASS: usize = 20;
/// An organization without a project for this long loses its trial.
pub const TRIAL_START_WINDOW: TimeDelta = TimeDelta::days(30);
/// Length of a trial from `trial_started_at`.
pub const TRIAL_LENGTH: TimeDelta = TimeDelta::days(30);
/// The day-60 letter: this long after the base of the unpaid cycle, the
/// notice before day 90 (a test ties it to both).
pub const AUTO_DELETION_WARNING: TimeDelta = TimeDelta::days(60);

/// `organization_billing_state.billing_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BillingLabel {
    None,
    Trialing,
    Pending,
    Active,
    PastDue,
    Canceled,
    Internal,
}

impl BillingLabel {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "trialing" => Some(Self::Trialing),
            "pending" => Some(Self::Pending),
            "active" => Some(Self::Active),
            "past_due" => Some(Self::PastDue),
            "canceled" => Some(Self::Canceled),
            "internal" => Some(Self::Internal),
            _ => None,
        }
    }
}

/// One organization as the view and its own row show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnpaidFacts {
    pub billing_state: BillingLabel,
    pub ingest_stops_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub trial_eligible: bool,
    pub trial_started_at: Option<DateTime<Utc>>,
}

/// The moment since which the organization has neither a trial nor an
/// active subscription, or `None` while it has one (ADR-0004 п. 2а).
///
/// Where the view gives an end of the right (trial end, `past_due_since` +
/// 14 days, the period end of a cancelled renewal, the earlier of
/// `canceled_at` and the period end, or of `past_due_since` + 14 days and
/// `canceled_at`), that end is the moment once it has passed. Without one, an
/// organization that never had a trial is unpaid from its creation, and one
/// that never started its trial, 30 days after it. `internal` never is.
pub fn unpaid_since(facts: &UnpaidFacts, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if matches!(facts.billing_state, BillingLabel::Internal) {
        return None;
    }
    if let Some(stops_at) = facts.ingest_stops_at {
        return (stops_at <= now).then_some(stops_at);
    }
    match facts.billing_state {
        // An active subscription without an end, or a trial in progress.
        BillingLabel::Active | BillingLabel::PastDue | BillingLabel::Trialing => None,
        _ if !facts.trial_eligible => Some(facts.created_at),
        _ if facts.trial_started_at.is_none() => {
            let lost = facts.created_at + TRIAL_START_WINDOW;
            (lost <= now).then_some(lost)
        }
        // A started trial always has an end in the view.
        _ => None,
    }
}

/// What the timer owes an organization of the auto-deletion cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoDeletionStep {
    Nothing,
    /// The day-60 letter of this cycle to every owner.
    Warn,
    /// `lifecycle_schedule` from the system: day 90 of the base and 30 days
    /// after this cycle's letter have passed.
    Schedule,
}

/// The base of the cycle is `max(unpaid_since, data_kept_at)`; a letter
/// older than the base belongs to an earlier cycle and does not count, so a
/// missed day 60 still gets one letter and a new cycle gets a new one.
pub fn auto_deletion_step(
    unpaid_since: Option<DateTime<Utc>>,
    data_kept_at: Option<DateTime<Utc>>,
    autodelete_warned_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> AutoDeletionStep {
    let Some(unpaid) = unpaid_since else {
        return AutoDeletionStep::Nothing;
    };
    let base = data_kept_at.map_or(unpaid, |kept| kept.max(unpaid));
    let warned_this_cycle = autodelete_warned_at.is_some_and(|warned| warned >= base);
    if !warned_this_cycle {
        return if now >= base + AUTO_DELETION_WARNING {
            AutoDeletionStep::Warn
        } else {
            AutoDeletionStep::Nothing
        };
    }
    match auto_deletion_at(unpaid_since, data_kept_at, autodelete_warned_at) {
        Some(due) if due <= now => AutoDeletionStep::Schedule,
        _ => AutoDeletionStep::Nothing,
    }
}

#[cfg(test)]
mod tests;
