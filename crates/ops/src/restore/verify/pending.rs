//! The checks whose evidence has no reader yet. Each stays unavailable, so
//! verify stays INCOMPLETE, until its slice replaces the function.
use super::Outcome;

/// Check 7: sealed ledger hours against the `ledger/` archive and the Covered
/// true-hourly source; folded or missing hourly evidence blocks verify
/// (S23c).
pub fn ledger() -> Outcome {
    Outcome::Unavailable {
        code: "ledger_hourly_evidence_unavailable",
    }
}
