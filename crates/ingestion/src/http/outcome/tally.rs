//! What one resolved request counts: per-event outcomes or one request-level
//! code for every event the refusal covers.
use super::{Outcome, OutcomeCounters, OutcomeScope};
use crate::{
    http::response::HttpError,
    journal::{EventOutcome, EventResult},
};
use axum::response::Response;
use chrono::{DateTime, Utc};

/// Events of one request by outcome. Duplicates and conflicts are not counted:
/// such an event was not rejected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    counts: [u64; Outcome::ALL.len()],
    /// Code of the last rejected event by index, for `ingest_last`.
    last_reject: Option<Outcome>,
    /// Rejected events whose code is outside the closed list.
    unknown: u64,
}
impl Tally {
    pub(crate) fn of_events(events: &[EventResult]) -> Self {
        events.iter().fold(Self::default(), |tally, event| {
            tally.with_event(&event.outcome)
        })
    }
    /// A request-level refusal: every event of the request counts this code.
    pub(crate) fn request(outcome: Outcome, events: usize) -> Self {
        Self::default().with(outcome, u64::try_from(events).unwrap_or(u64::MAX))
    }
    pub fn events(&self, outcome: Outcome) -> u64 {
        self.counts[outcome.slot()]
    }
    pub fn last_reject(&self) -> Option<Outcome> {
        self.last_reject
    }
    pub fn unknown(&self) -> u64 {
        self.unknown
    }
    pub(super) fn counted(&self) -> impl Iterator<Item = (Outcome, u64)> + '_ {
        Outcome::ALL
            .into_iter()
            .map(|outcome| (outcome, self.events(outcome)))
            .filter(|(_, events)| *events > 0)
    }
    pub(super) fn has_rejected(&self) -> bool {
        self.counted()
            .any(|(outcome, _)| outcome != Outcome::Accepted)
    }
    fn with_event(self, outcome: &EventOutcome) -> Self {
        match outcome {
            EventOutcome::Accepted { .. } => self.with(Outcome::Accepted, 1),
            EventOutcome::Duplicate { .. } | EventOutcome::Conflict => self,
            EventOutcome::Rejected(rejection) => match Outcome::rejection(rejection.code) {
                Some(code) => self.with(code, 1),
                None => Self {
                    unknown: self.unknown.saturating_add(1),
                    ..self
                },
            },
        }
    }
    fn with(self, outcome: Outcome, events: u64) -> Self {
        let mut counts = self.counts;
        counts[outcome.slot()] = counts[outcome.slot()].saturating_add(events);
        let last_reject = if outcome == Outcome::Accepted || events == 0 {
            self.last_reject
        } else {
            Some(outcome)
        };
        Self {
            counts,
            last_reject,
            ..self
        }
    }
}

/// A rendered response of a resolved request and what it counts.
pub(in crate::http) struct Answered {
    pub response: Response,
    pub tally: Tally,
}
/// A request-level refusal after the credential resolved. `events` is how many
/// events it covers: the parsed request size, or one before the body is parsed.
pub(in crate::http) struct Refused {
    pub error: HttpError,
    pub events: usize,
}
impl From<HttpError> for Refused {
    fn from(error: HttpError) -> Self {
        Self { error, events: 1 }
    }
}
impl Refused {
    /// No verified token belongs to this project yet (3-06). This also keeps
    /// enumeration-related 429/503 out of the project's closed outcome list.
    pub fn unverified_token(error: HttpError) -> Self {
        Self { error, events: 0 }
    }
    pub fn covering(events: usize) -> impl FnOnce(HttpError) -> Self {
        move |error| Self { error, events }
    }
}

/// The single counting point of the router. Without counters nothing is
/// tallied: until 3-06 enables the flush there is nobody to report to.
pub(in crate::http) fn count(
    counters: Option<&OutcomeCounters>,
    scope: OutcomeScope,
    answer: &Result<Answered, Refused>,
    now: DateTime<Utc>,
) {
    let Some(counters) = counters else {
        return;
    };
    let tally = match answer {
        Ok(answered) => answered.tally.clone(),
        // 401/410/408 and other codes outside the closed list are not counted.
        Err(refused) if refused.events == 0 => return,
        Err(refused) => match Outcome::rejection(refused.error.code()) {
            // No token is verified before 3-06, and token failures stay
            // out of the project's counters:
            // a stranger with the public `pid` must not put refusals on a
            // project (data-model, «Перебор»). 3-06 counts the project's own
            // tokens. A refusal that is not about the token (the pause, no
            // right to ingest) is counted as for any request: the same
            // caller gets the same count without a token.
            Some(Outcome::DiagnosticTokenInvalid) | None => return,
            Some(outcome) => Tally::request(outcome, refused.events),
        },
    };
    counters.record(scope, &tally, now);
}
