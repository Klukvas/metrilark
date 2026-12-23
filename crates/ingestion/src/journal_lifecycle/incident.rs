//! Privacy incidents of a captured round: reported (event, then seal) and
//! recorded once per reason. An `incident` record carries no actor receipt;
//! its receipt fields bind the reason instead, so a restarted process (or
//! another leader) knows which reasons were already reported and sealed and
//! still reports any other one.
use super::round::{Observed, STANDBY_UNCONFIRMED, decode_hex};
use super::runner::{Lifecycle, LifecycleError};
use super::sql::{self, Append};
use crate::journal_readback::{Manifest, derived_uuid};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use uuid::Uuid;

const REASON_DOMAIN: &str = "metrilark-journal-incident-reason-v1";

/// The reason an incident is recorded under. `standby_budget` (the machine
/// saw the standby budget run out) and `standby_unconfirmed` (the readback
/// waited it out) are one lapse of the same standby, seen by whichever
/// check comes first; neither closes admission, so a second record of it
/// would only repeat the first.
fn recorded_reason(reason: &'static str) -> &'static str {
    match reason {
        "standby_budget" => STANDBY_UNCONFIRMED,
        other => other,
    }
}

/// The receipt id and digest an incident record of `reason` carries.
pub(super) fn reason_mark(operation_id: Uuid, reason: &str) -> (Uuid, [u8; 32]) {
    let operation = operation_id.to_string();
    let id = derived_uuid(REASON_DOMAIN, &[&operation, reason]);
    let mut hasher = Sha256::new();
    for part in [REASON_DOMAIN, &operation, reason] {
        hasher.update(part.as_bytes());
        hasher.update(b"|");
    }
    (id, hasher.finalize().into())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// An incident of `reason` is among the operation's records. A record
/// without a reason digest names no reason.
pub(super) fn reason_recorded(manifest: &Manifest, reason: &str) -> bool {
    let digest = hex(&reason_mark(manifest.operation_id, reason).1);
    manifest.phases.iter().any(|record| {
        record.phase == "incident"
            && record
                .receipt_sha256
                .as_deref()
                .is_some_and(|recorded| recorded.eq_ignore_ascii_case(&digest))
    })
}

impl Lifecycle {
    /// Records the incident once per reason where a manifest exists; before
    /// capture an event only (S5 council В-1, interim variant C). Admission
    /// is sealed before the record is appended, so a recorded reason always
    /// means that its seal happened: a reason already recorded (before a
    /// restart, or by another leader) is not reported again, which would
    /// close admission anew after `privacy_reopen`; every other reason is.
    pub(super) async fn incident(
        &mut self,
        operation_id: Uuid,
        observed: &Observed,
        reason: &'static str,
    ) -> Result<(), LifecycleError> {
        let Some(manifest) = &observed.manifest else {
            return self
                .report_incident(Some(operation_id), reason, false)
                .await;
        };
        let recorded_as = recorded_reason(reason);
        if reason_recorded(manifest, recorded_as)
            || self.incident_recorded_here(operation_id, recorded_as)
        {
            return Ok(());
        }
        self.report_incident(Some(operation_id), reason, true)
            .await?;
        let digest =
            decode_hex(&manifest.manifest_sha256).ok_or(LifecycleError::Export("digest"))?;
        sql::append(
            &self.pools.primary,
            Append {
                operation_id,
                manifest_sha256: &digest,
                phase: "incident",
                node_slot: &observed.bootstrap.active_slot,
                node_incarnation: observed.bootstrap.incarnation,
                result: "fail",
                receipt: Some(reason_mark(operation_id, recorded_as)),
                fence_lsn: None,
                replay_lsn: None,
            },
        )
        .await
        .map_err(LifecycleError::sql("append_incident"))?;
        self.note_incident_recorded(operation_id, recorded_as);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_reason_of_each_operation_has_its_own_mark() {
        let one = Uuid::from_u128(1);
        let two = Uuid::from_u128(2);
        let first = reason_mark(one, "dispatch_late");
        assert_eq!(first, reason_mark(one, "dispatch_late"));
        assert_ne!(first.1, reason_mark(one, "actor_unavailable").1);
        assert_ne!(first.1, reason_mark(two, "dispatch_late").1);
        assert_ne!(first.0, reason_mark(one, "actor_unavailable").0);
        assert_eq!(hex(&first.1).len(), 64);
    }

    #[test]
    fn both_views_of_a_standby_lapse_are_one_record() {
        assert_eq!(recorded_reason("standby_budget"), STANDBY_UNCONFIRMED);
        assert_eq!(recorded_reason(STANDBY_UNCONFIRMED), STANDBY_UNCONFIRMED);
        assert_eq!(recorded_reason("privacy_deadline"), "privacy_deadline");
    }
}
