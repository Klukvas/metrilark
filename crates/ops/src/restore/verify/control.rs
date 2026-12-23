//! Checks 2 and 3, both under `cp_failover`.
//!
//! Salt: after step 3a the table was proven empty, so any salt older than
//! that moment survived the restore; the moment is the step-3a row's own
//! `at` (database clock), not step 11's: the rotator creates salts ahead of
//! time (N3-07). Export keys: step 5a again right before the count, because
//! exports keep expiring during replay while the nightly cleanup is paused.
use super::Outcome;
use crate::restore::cp_failover::{Failover, SaltStep};
use chrono::{DateTime, Utc};
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaltEvidence {
    pub step: Option<SaltStep>,
    /// `salt_restore_check(opened_at => step.at)` passed; `false` when the
    /// step is missing or refused, so the function was not called.
    pub check_passed: bool,
}

pub fn salt(evidence: &SaltEvidence) -> Outcome {
    let Some(step) = evidence.step else {
        return Outcome::Failed {
            code: "salt_step_missing",
            details: json!({}),
        };
    };
    let details = json!({"step_3a_at": step.at});
    if !step.passed {
        return Outcome::Failed {
            code: "salt_step_failed",
            details,
        };
    }
    if !evidence.check_passed {
        return Outcome::Failed {
            code: "salt_check_failed",
            details,
        };
    }
    Outcome::Passed(details)
}

/// Check 2 end to end; a database failure makes it unavailable.
pub async fn run_salt(failover: &Failover, since: DateTime<Utc>) -> Outcome {
    let step = match failover.salt_step(since).await {
        Ok(step) => step,
        Err(error) => return Outcome::Unavailable { code: error.0 },
    };
    let check_passed = match step {
        Some(step) if step.passed => match failover.salt_check_since(step.at).await {
            Ok(passed) => passed,
            Err(error) => return Outcome::Unavailable { code: error.0 },
        },
        _ => false,
    };
    salt(&SaltEvidence { step, check_passed })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportKeysEvidence {
    /// What the repeated step 5a shredded.
    pub shredded: i64,
    /// `export_keys_shred(dry_run => true)` right after it.
    pub remaining: i64,
}

pub fn export_keys(evidence: &ExportKeysEvidence) -> Outcome {
    let details = json!({"shredded": evidence.shredded, "remaining": evidence.remaining});
    if evidence.remaining == 0 {
        Outcome::Passed(details)
    } else {
        Outcome::Failed {
            code: "export_keys_remaining",
            details,
        }
    }
}

/// Check 3 end to end: step 5a (its own `restore.run` row), then the count.
pub async fn run_export_keys(failover: &Failover) -> Outcome {
    let shredded = match failover.shred_keys().await {
        Ok(shredded) => shredded,
        Err(error) => return Outcome::Unavailable { code: error.0 },
    };
    match failover.export_keys_left().await {
        Ok(remaining) => export_keys(&ExportKeysEvidence {
            shredded,
            remaining,
        }),
        Err(error) => Outcome::Unavailable { code: error.0 },
    }
}
