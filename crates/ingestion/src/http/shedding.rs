//! Load shedding of engagement signals (ADR-0011, «Сброс при заполнении пула»).
//!
//! A signal is free and counted in the side pool, the 5 % of the journal that
//! staging lives on, while a production request is admitted against the main
//! pool: the budgets are checked before the body is parsed. Without this step
//! production signals could fill the side pool and refuse staging of everybody.
use crate::{
    SourceClass,
    admission::AdmissionSnapshot,
    journal::{Candidate, EventOutcome, EventResult},
    time,
};
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Candidates to write and the outcomes of the signals that are not written.
/// Only signals are ever taken out, and only under pressure.
pub(super) fn split(
    candidates: Vec<Candidate>,
    snapshot: Option<&AdmissionSnapshot>,
    organization: Uuid,
    source: SourceClass,
    now: DateTime<Utc>,
) -> (Vec<Candidate>, Vec<EventResult>) {
    if !snapshot.is_some_and(|cut| cut.budget.side_pool_pressed(organization)) {
        return (candidates, Vec::new());
    }
    let (signals, kept): (Vec<_>, Vec<_>) = candidates.into_iter().partition(Candidate::is_signal);
    let shed = signals
        .into_iter()
        .filter_map(|candidate| {
            let event = candidate.prepared.ok()?;
            // A report the journal would refuse stays refused: pressure must
            // not hide a broken clock of the tracker.
            let outcome = match time::check_time(event.occurred_at, now, source) {
                Ok(_) => EventOutcome::Shed,
                Err(rejection) => EventOutcome::Rejected(rejection),
            };
            Some(EventResult {
                index: candidate.index,
                event_id: candidate.event_id,
                outcome,
            })
        })
        .collect();
    (kept, shed)
}
