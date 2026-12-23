//! The admission-closure point of a privacy incident (owner Q1, 2026-11-17).
//!
//! A privacy incident sticks `journal_meta.privacy_closed_at` through
//! `journal.privacy_close`, which only `journal_maint` may execute. Standby
//! lag (Q2) is an incident without that close: the standby is rebuilt from a
//! fresh base backup before it returns to sync, and that hand-off is 4-08.
use super::events::LifecycleEvent;
use super::round::STANDBY_UNCONFIRMED;

/// Standby lag or an unconfirmed standby does not close admission (Q2).
pub fn closes_admission(reason: &str) -> bool {
    !matches!(reason, "standby_budget" | STANDBY_UNCONFIRMED)
}

/// The standby phase did not answer while the standby itself is in service
/// (2-31 → 4-07 S19, owner Q2): the round stays unfinished and is retried on
/// a later pass, with no incident and admission open. An answer that is
/// wrong — a conflicting receipt, another identity, a failed witness —
/// remains an incident that closes admission.
pub fn standby_retries(code: &str) -> bool {
    matches!(
        code,
        "actor_timeout"
            | "actor_spawn"
            | "actor_unavailable"
            | "sql_witness_unavailable"
            | STANDBY_ON_PEER
    )
}

/// The standby slot is not on this host: its worker runs the phase (S19b).
pub const STANDBY_ON_PEER: &str = "standby_on_peer";

pub fn closure_event(reason: &'static str) -> LifecycleEvent {
    if closes_admission(reason) {
        LifecycleEvent::AdmissionClosed { reason }
    } else {
        LifecycleEvent::AdmissionLeftOpen { reason }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standby_incidents_leave_admission_open() {
        assert!(!closes_admission("standby_budget"));
        assert!(!closes_admission("standby_unconfirmed"));
        assert!(closes_admission("privacy_deadline"));
        assert!(closes_admission("kid_cut_violated"));
    }

    #[test]
    fn a_silent_standby_is_retried_and_a_wrong_answer_is_an_incident() {
        for code in [
            "actor_timeout",
            "actor_spawn",
            "actor_unavailable",
            "sql_witness_unavailable",
            STANDBY_ON_PEER,
        ] {
            assert!(standby_retries(code), "{code}");
        }
        for code in [
            "receipt_conflict",
            "actor_identity",
            "actor_config",
            "native_witness_failed",
            "no_space",
        ] {
            assert!(!standby_retries(code), "{code}");
        }
    }
}
