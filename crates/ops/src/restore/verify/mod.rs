//! `metrilark restore verify`, the blocking step 15 of ADR-0008 п. 14
//! (4-07 S23a). Ten checks, all must pass: a failed or unavailable check
//! makes the restore INCOMPLETE, so step 16 never opens reports on a restore
//! nobody proved.
//!
//! Each check is a pure comparison over its own evidence and a separate
//! read that gathers the evidence; a read that fails makes its check
//! unavailable, never passed. Check 10 needs the dedicated diagnostic
//! project. Check 7 also requires a consistent snapshot from the worker.

mod agg_days;
mod canary;
mod control;
mod copies;
mod frozen_days;
mod frozen_sample;
pub mod ledger;
pub mod pending;
mod positions;
mod registry_rows;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_data;

pub use agg_days::{
    AGG_DAYS, AggDayEvidence, DayVerdict, agg_day, closed_for_every_project, run_agg_day,
    run_agg_day_on, sample_days,
};
pub use canary::{Canary, run_canary};
pub use control::{ExportKeysEvidence, SaltEvidence, export_keys, run_export_keys, run_salt, salt};
pub use copies::{
    CopyEvidence, CopyRead, ObjectRead, ReplayCopy, copies_not_given, copy_sha256, read_copy,
    run_copy_sha256, run_copy_sha256_by_store, run_copy_sha256_pinned,
};
pub use frozen_days::{
    DigestCheck, FROZEN_DAYS, FrozenDigestEvidence, RecomputedDigest, check_frozen_days,
    choose_frozen_days, frozen_day_digest, run_frozen_day_digest,
};
pub use frozen_sample::{FrozenExclusions, FrozenSample, FrozenSkips};
pub use positions::{
    EpochEvidence, RegistrySeqEvidence, epochs, registry_seq, run_epochs, run_epochs_with,
    run_registry_seq,
};

pub use registry_rows::{
    EntryCount, EntrySkipped, RegistryRowsEvidence, RegistryTarget, RowSources, RowStore,
    read_registry_rows, registry_rows, run_registry_rows,
};

use serde_json::{Map, Value, json};

/// The checks of ADR-0008 п. 14 "Проверки `restore verify`", in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Check {
    CopySha256,
    Salt,
    ExportKeys,
    RegistryRows,
    RegistrySeq,
    Epochs,
    Ledger,
    AggDay,
    FrozenDayDigest,
    Canary,
}

impl Check {
    pub const ALL: [Check; 10] = [
        Check::CopySha256,
        Check::Salt,
        Check::ExportKeys,
        Check::RegistryRows,
        Check::RegistrySeq,
        Check::Epochs,
        Check::Ledger,
        Check::AggDay,
        Check::FrozenDayDigest,
        Check::Canary,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Check::CopySha256 => "copy_sha256",
            Check::Salt => "salt",
            Check::ExportKeys => "export_keys",
            Check::RegistryRows => "registry_rows",
            Check::RegistrySeq => "registry_seq",
            Check::Epochs => "epochs",
            Check::Ledger => "ledger",
            Check::AggDay => "agg_day",
            Check::FrozenDayDigest => "frozen_day_digest",
            Check::Canary => "canary",
        }
    }
}

/// One check's result. Only `Passed` counts toward a verified restore.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Passed(Value),
    Failed {
        code: &'static str,
        details: Value,
    },
    /// The evidence could not be read or does not exist yet.
    Unavailable {
        code: &'static str,
    },
    /// Unavailable, naming the evidence that is missing.
    Missing {
        code: &'static str,
        details: Value,
    },
}

impl Outcome {
    pub fn passed(&self) -> bool {
        matches!(self, Outcome::Passed(_))
    }

    pub(crate) fn to_json(&self, check: Check) -> Value {
        let mut entry = Map::new();
        entry.insert("check".into(), check.as_str().into());
        let (outcome, code, details) = match self {
            Outcome::Passed(details) => ("passed", None, Some(details)),
            Outcome::Failed { code, details } => ("failed", Some(*code), Some(details)),
            Outcome::Unavailable { code } => ("unavailable", Some(*code), None),
            Outcome::Missing { code, details } => ("unavailable", Some(*code), Some(details)),
        };
        entry.insert("outcome".into(), outcome.into());
        if let Some(code) = code {
            entry.insert("code".into(), code.into());
        }
        if let Some(details) = details {
            entry.insert("details".into(), details.clone());
        }
        Value::Object(entry)
    }
}

/// A check nobody ran is unavailable: a forgotten check never passes.
const NOT_RUN: &str = "check_not_run";

/// The ten outcomes in [`Check::ALL`] order.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub checks: Vec<(Check, Outcome)>,
}

impl Report {
    /// Orders the outcomes; the first outcome of a check wins and a missing
    /// check is unavailable (`check_not_run`).
    pub fn new(outcomes: Vec<(Check, Outcome)>) -> Self {
        let checks = Check::ALL
            .iter()
            .map(|&check| {
                let outcome = outcomes
                    .iter()
                    .find(|(given, _)| *given == check)
                    .map(|(_, outcome)| outcome.clone())
                    .unwrap_or(Outcome::Unavailable { code: NOT_RUN });
                (check, outcome)
            })
            .collect();
        Self { checks }
    }

    pub fn verified(&self) -> bool {
        Check::ALL.iter().all(|check| {
            self.checks
                .iter()
                .any(|(given, outcome)| given == check && outcome.passed())
        })
    }

    /// `{verified, checks: [{check, outcome, code?, details?}]}`: stdout and
    /// the `restore.run` row of step 15 carry the same document.
    pub fn to_json(&self) -> Value {
        let checks: Vec<Value> = self
            .checks
            .iter()
            .map(|(check, outcome)| outcome.to_json(*check))
            .collect();
        json!({"verified": self.verified(), "checks": checks})
    }
}
