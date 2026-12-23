//! Only a fresh registered comparison can supply a positive ledger row.
//! The digest links an immutable operator log prefix to this reservation
//! and all ten results. It is not a signature against a database owner.
use super::super::{Failover, ledger_gap::RegisteredArchive};
use super::{Attempt, Check, FailoverError, Outcome, Value};
use crate::restore::verify::{Report, ledger::replay_window::Observation, pending};
use metrilark_storage::backup_store::{ManifestHistory, ManifestSink};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const INVALID: FailoverError = FailoverError("ledger_hourly_evidence_unavailable");

#[derive(Debug)]
pub struct Compared {
    attempt: Uuid,
    details: Value,
}

impl Attempt {
    pub async fn measure(
        &self,
        cp: &Failover,
        sources: &RegisteredArchive<'_, impl ManifestHistory + ManifestSink>,
    ) -> Result<Compared, FailoverError> {
        let details = Box::pin(cp.compare_verify_archive(self, sources)).await?;
        Ok(Compared {
            attempt: self.id,
            details,
        })
    }

    pub fn finish_ledger(
        &mut self,
        before: Result<Observation, &'static str>,
        after: Result<Observation, &'static str>,
        result: Result<Compared, &'static str>,
        mut checks: Vec<(Check, Outcome)>,
    ) -> Report {
        self.attested = None;
        let observed = self
            .replay_window()
            .ok_or(INVALID.0)
            .and_then(|w| w.confirm(before, after));
        let outcome = if let Err(code) = observed {
            Outcome::Unavailable { code }
        } else {
            match result {
                Ok(c) if c.attempt == self.id && self.export_check.is_some() => {
                    Outcome::Passed(c.details)
                }
                Ok(_) | Err("ledger_readers_unavailable") => pending::ledger(),
                Err("ledger_clickhouse_mismatch") => Outcome::Failed {
                    code: "ledger_clickhouse_mismatch",
                    details: json!({}),
                },
                Err(code) => Outcome::Unavailable { code },
            }
        };
        let success = outcome.passed();
        checks.retain(|(kind, _)| *kind != Check::Ledger);
        checks.push((Check::Ledger, outcome));
        let report = Report::new(checks);
        if success && report.verified() {
            self.attested = Some(report.to_json()["checks"].take());
        }
        report
    }

    pub(super) async fn attach_ledger_binding(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        report: &mut Value,
    ) -> Result<(), FailoverError> {
        if self.attested.as_ref() != Some(&report["checks"]) || report["verified"] != true {
            return Err(INVALID);
        }
        self.registered_anchor()
            .ok_or(INVALID)?
            .check_members(tx)
            .await?;
        let prefix = self.history.as_ref().ok_or(INVALID)?.digest;
        let pending = self.pending();
        report["attempt"] = json!(self.id);
        report["ledger_binding"] = binding(&prefix, &pending, &report["checks"])?;
        if !matches_binding(&prefix, &pending, report) {
            return Err(INVALID);
        }
        Ok(())
    }
}

fn binding(prefix: &[u8; 32], pending: &Value, checks: &Value) -> Result<Value, FailoverError> {
    let mut hash = Sha256::new()
        .chain_update(b"metrilark-restore-verify-v1\0")
        .chain_update(prefix);
    serde_json::to_writer(&mut hash, &(pending, checks)).map_err(|_| INVALID)?;
    Ok(json!(format!("{:x}", hash.finalize())))
}

pub(in crate::restore::cp_failover) fn matches_binding(
    prefix: &[u8; 32],
    pending: &Value,
    report: &Value,
) -> bool {
    let Some(checks) = report["checks"].as_array() else {
        return false;
    };
    pending["pending"] == true
        && pending["verified"] == false
        && pending.get("export_keys").is_some()
        && report["verified"] == true
        && report.get("pending").is_none()
        && pending["attempt"] == report["attempt"]
        && pending["started_at"] == report["started_at"]
        && checks.len() == Check::ALL.len()
        && checks[2] == pending["export_keys"]
        && checks
            .iter()
            .zip(Check::ALL)
            .all(|(c, kind)| c["check"] == kind.as_str() && c["outcome"] == "passed")
        && binding(prefix, pending, &report["checks"]).is_ok_and(|b| b == report["ledger_binding"])
}
