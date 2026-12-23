//! Ordinary seal mint binding (R6/R7) for `ledger_record_ordinary_seal`.

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::cp::CpError;
use crate::types::{Origin, Position, floor_hour_utc};

/// Exclusive UTC hour boundary from processed_until P (`floor_UTC_hour(P)`).
pub fn ordinary_until_for_processed(processed_until: DateTime<Utc>) -> DateTime<Utc> {
    floor_hour_utc(processed_until)
}

/// R7 guard: ordinary_until ≤ sealed_until + 1h (sealed_until = inclusive last key).
pub fn ordinary_bound_supported(
    ordinary_until: DateTime<Utc>,
    sealed_until: Option<DateTime<Utc>>,
) -> bool {
    sealed_until
        .and_then(|last_key| last_key.checked_add_signed(Duration::hours(1)))
        .is_some_and(|bound| ordinary_until <= bound)
}

/// Evidence fields for the closed `ordinary_seal` branch (metering.md).
#[derive(Debug, Clone)]
pub struct OrdinarySealEvidence {
    pub origin: Origin,
    pub cursor: Position,
    pub journal_cycle_id: Uuid,
    pub anchor_t_k: DateTime<Utc>,
    pub anchor_x_k: u64,
    pub observed_h: u64,
    pub processed_until: DateTime<Utc>,
    pub ordinary_until: DateTime<Utc>,
    pub journal_exposure_cycle_id: Uuid,
    pub journal_exposure_floor_p: DateTime<Utc>,
    pub journal_exposure_continuity_id: Uuid,
    pub journal_exposure_sha256_hex: String,
}

impl OrdinarySealEvidence {
    pub fn to_json(&self) -> Value {
        json!({
            "kind": "ordinary_seal",
            "proof_version": "1",
            "dataset_id": self.origin.dataset_id,
            "activation_id": self.origin.activation_id,
            "epoch": self.origin.epoch,
            "cursor_txid": self.cursor.txid,
            "cursor_seq": self.cursor.seq,
            "journal_cycle_id": self.journal_cycle_id,
            "anchor_t_k": self.anchor_t_k,
            "anchor_x_k": self.anchor_x_k.to_string(),
            "observed_h": self.observed_h.to_string(),
            "processed_until": self.processed_until,
            "ordinary_until": self.ordinary_until,
            "journal_exposure_state": "known_clear",
            "journal_exposure_cycle_id": self.journal_exposure_cycle_id,
            "journal_exposure_floor_p": self.journal_exposure_floor_p,
            "journal_exposure_continuity_id": self.journal_exposure_continuity_id,
            "journal_exposure_sha256": self.journal_exposure_sha256_hex,
        })
    }
}

/// Call the ready SD helper. `None` is `no_certificate` (accounting must still COMMIT).
pub async fn record_ordinary_seal(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    evidence: &Value,
) -> Result<Option<Uuid>, CpError> {
    let row = sqlx::query!(
        "/*cp:ledger_record_ordinary_seal*/ SELECT public.ledger_record_ordinary_seal($1) AS certificate_id",
        evidence
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.certificate_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn hour(y: i32, m: u32, d: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap()
    }

    #[test]
    fn p_1234_or_1200_with_lastkey_11_allows_ordinary_12() {
        let last_key = hour(2026, 1, 1, 11);
        for processed in [
            Utc.with_ymd_and_hms(2026, 1, 1, 12, 34, 0).unwrap(),
            hour(2026, 1, 1, 12),
        ] {
            let ordinary = ordinary_until_for_processed(processed);
            assert_eq!(ordinary, hour(2026, 1, 1, 12));
            assert!(ordinary_bound_supported(ordinary, Some(last_key)));
        }
    }

    #[test]
    fn ordinary_13_with_lastkey_11_unsupported() {
        let last_key = hour(2026, 1, 1, 11);
        let ordinary = hour(2026, 1, 1, 13);
        assert!(!ordinary_bound_supported(ordinary, Some(last_key)));
    }

    #[test]
    fn overflowing_sealed_until_is_unsupported() {
        assert!(!ordinary_bound_supported(
            hour(2026, 1, 1, 12),
            Some(DateTime::<Utc>::MAX_UTC)
        ));
    }

    #[test]
    fn missing_sealed_until_is_unsupported() {
        assert!(!ordinary_bound_supported(hour(2026, 1, 1, 12), None));
    }
}
