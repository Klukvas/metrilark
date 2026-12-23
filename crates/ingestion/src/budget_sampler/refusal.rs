//! Whether the sampler session of this process is refused now (4-08 D-9).
//!
//! A refused session (`budget_sampler_exit`) is retried every 30 s for as
//! long as the role stays wrong. Every refusal still counts in
//! `journal_task_events_total`, the signal alerts are built on; the log
//! hears of a refusal once per change of state, so a wrong role does not
//! write a line every 30 s, and `budget_sampler_session_refused` says
//! whether the session is refused now.
use std::sync::{Mutex, PoisonError};

/// The code of a refusal and the session setting it names, if any.
type Refusal = (&'static str, Option<&'static str>);

#[derive(Debug, Default)]
pub struct SessionRefusal {
    /// The refusal logged last, while no session was accepted since.
    logged: Mutex<Option<Refusal>>,
}

impl SessionRefusal {
    /// The tracker of a sampler task, with its gauge at 0 from the start: an
    /// alert on the gauge sees the series before the first refusal (as D-6).
    pub fn start() -> Self {
        metrics::gauge!("budget_sampler_session_refused").set(0.0);
        Self::default()
    }

    /// The sampler has a session that passed every check: the next refusal
    /// is a change of state again.
    pub(crate) fn accepted(&self) {
        metrics::gauge!("budget_sampler_session_refused").set(0.0);
        *self.logged.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Records a refusal. True when it is a change of state worth a log
    /// line: the first refusal since a session was accepted, or one with
    /// another code or setting than the refusal logged last.
    pub fn refused(&self, code: &'static str, invariant: Option<&'static str>) -> bool {
        metrics::gauge!("budget_sampler_session_refused").set(1.0);
        let refusal = Some((code, invariant));
        let mut logged = self.logged.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = *logged != refusal;
        *logged = refusal;
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::SessionRefusal;
    use crate::http::tests::recorder::CounterLog;

    const INVARIANT: &str = "budget_sampler_session_invariant";

    #[test]
    fn a_refusal_is_new_once_per_state_and_the_gauge_follows_it() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        let gauge = || recorder.gauge("budget_sampler_session_refused");
        let refusal = SessionRefusal::start();
        assert_eq!(gauge(), Some(0.0), "zero from the start");
        assert!(refusal.refused(INVARIANT, Some("TimeZone")));
        assert_eq!(gauge(), Some(1.0));
        for _ in 0..3 {
            assert!(!refusal.refused(INVARIANT, Some("TimeZone")));
            assert_eq!(gauge(), Some(1.0));
        }
        assert!(
            refusal.refused(INVARIANT, Some("lock_timeout")),
            "another setting"
        );
        assert!(
            refusal.refused("budget_sampler_config", None),
            "another code"
        );
        assert!(!refusal.refused("budget_sampler_config", None));
        refusal.accepted();
        assert_eq!(gauge(), Some(0.0));
        assert!(
            refusal.refused("budget_sampler_config", None),
            "recovered, then refused again"
        );
        assert_eq!(gauge(), Some(1.0));
    }
}
