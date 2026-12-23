//! Ledger alert codes (late, epoch mismatch, lag, hourly coverage, reconcile).

use chrono::{DateTime, Duration, Utc};
use std::collections::HashMap;
use tracing::warn;
use uuid::Uuid;

use crate::hourly::{HOURLY_UNAVAILABLE_COOLDOWN, HourlyEvidenceRequest, UnavailableReason};
use crate::series::{self, StopReason};
use crate::types::{LAG_ALERT_THRESHOLD, LAG_PAGE_THRESHOLD};

/// Shared re-alert gate for coverage + reconcile operational alerts.
///
/// Norm chosen: `HOURLY_UNAVAILABLE_COOLDOWN` (15 min) from metering.md:617
/// «anomaly cooldown прежний» + S4 foundation. The «до 7 сут» clause in
/// metering.md:333–334 is anomaly-*detector* silence without genuine hourly
/// history, not the re-alert interval for coverage/reconcile warnings.
#[derive(Debug, Default, Clone)]
pub struct AlertCooldownGate {
    last: HashMap<String, DateTime<Utc>>,
    cooldown: Duration,
}

impl AlertCooldownGate {
    pub fn new(cooldown: Duration) -> Self {
        Self {
            last: HashMap::new(),
            cooldown,
        }
    }

    /// Default gate: coverage/reconcile share the 15-minute cooldown.
    pub fn coverage_reconcile() -> Self {
        Self::new(HOURLY_UNAVAILABLE_COOLDOWN)
    }

    /// Returns `true` when a new alert may be emitted (and records the time).
    pub fn try_emit(&mut self, key: impl Into<String>, now: DateTime<Utc>) -> bool {
        let key = key.into();
        if let Some(prev) = self.last.get(&key)
            && now < *prev + self.cooldown
        {
            return false;
        }
        self.last.insert(key, now);
        true
    }

    pub fn cooldown(&self) -> Duration {
        self.cooldown
    }
}

pub fn record_late(organization_id: Uuid, hour: DateTime<Utc>, env_kind: &str, bill_class: &str) {
    series::count_late_event();
    warn!(
        target: "metrilark_metering::ledger",
        code = "ledger_late_adjustment",
        organization_id = %organization_id,
        hour_utc = %hour,
        env_kind,
        bill_class,
        "event landed in a sealed hour"
    );
}

pub fn record_epoch_mismatch(ledger_epoch: i32, journal_epoch: i32) {
    series::set_stopped(StopReason::EpochMismatch, true);
    warn!(
        target: "metrilark_metering::ledger",
        code = "ledger_epoch_mismatch",
        ledger_epoch,
        journal_epoch,
        "ledger stopped: journal epoch differs from control-plane cursor"
    );
}

pub fn record_lag(lag: Duration) {
    if lag >= LAG_PAGE_THRESHOLD {
        warn!(
            target: "metrilark_metering::ledger",
            code = "ledger_lag_paging",
            lag_secs = lag.num_seconds(),
            "ledger lag exceeds paging threshold"
        );
    } else if lag >= LAG_ALERT_THRESHOLD {
        warn!(
            target: "metrilark_metering::ledger",
            code = "ledger_lag_alert",
            lag_secs = lag.num_seconds(),
            "ledger lag exceeds alert threshold"
        );
    }
}

/// Emits `ledger_hourly_unavailable` when the shared cooldown allows it.
pub fn record_hourly_unavailable(
    request: &HourlyEvidenceRequest,
    reason: &UnavailableReason,
    now: DateTime<Utc>,
    gate: &mut AlertCooldownGate,
) -> bool {
    let key = format!(
        "hourly_unavailable:{}:{}:{}",
        request.operation_id, request.from_hour, request.to_hour
    );
    if !gate.try_emit(key, now) {
        return false;
    }
    warn!(
        target: "metrilark_metering::ledger",
        code = "ledger_hourly_unavailable",
        operation_id = %request.operation_id,
        from_hour = %request.from_hour,
        to_hour = %request.to_hour,
        reason = ?reason,
        "hourly evidence unavailable"
    );
    true
}

/// Emits `ledger_reconcile_breach` when the shared cooldown allows it.
#[allow(clippy::too_many_arguments)]
pub fn record_reconcile_breach(
    organization_id: Uuid,
    hour: DateTime<Utc>,
    ledger_units: i64,
    evidence_units: i64,
    difference: i64,
    threshold: i64,
    now: DateTime<Utc>,
    gate: &mut AlertCooldownGate,
) -> bool {
    let key = format!("reconcile_breach:{organization_id}:{hour}");
    if !gate.try_emit(key, now) {
        return false;
    }
    warn!(
        target: "metrilark_metering::ledger",
        code = "ledger_reconcile_breach",
        organization_id = %organization_id,
        hour_utc = %hour,
        ledger_units,
        evidence_units,
        difference,
        threshold,
        "daily reconcile threshold exceeded"
    );
    true
}

pub fn record_window_close_missing(
    organization_id: Uuid,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
) {
    series::count_window_close_missing();
    warn!(
        target: "metrilark_metering::ledger",
        code = "quota_window_close_missing",
        organization_id = %organization_id,
        window_start = %window_start,
        window_end = %window_end,
        "paid window closed >48h without quota_window_close snapshot"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hourly::{HourlyEvidenceRequest, OrganizationScope, UnavailableReason};
    use chrono::TimeZone;

    fn request() -> HourlyEvidenceRequest {
        HourlyEvidenceRequest {
            operation_id: Uuid::from_u128(1),
            dataset_id: Uuid::from_u128(2),
            activation_id: Uuid::from_u128(3),
            epoch: 1,
            from_hour: Utc.with_ymd_and_hms(2026, 3, 1, 10, 0, 0).unwrap(),
            to_hour: Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap(),
            organization_scope: OrganizationScope::All,
        }
    }

    #[test]
    fn cooldown_suppresses_second_coverage_alert_within_window() {
        let mut gate = AlertCooldownGate::coverage_reconcile();
        let req = request();
        let t0 = Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap();
        assert!(record_hourly_unavailable(
            &req,
            &UnavailableReason::FoldedOnly,
            t0,
            &mut gate
        ));
        assert!(!record_hourly_unavailable(
            &req,
            &UnavailableReason::FoldedOnly,
            t0 + Duration::minutes(5),
            &mut gate
        ));
        assert!(record_hourly_unavailable(
            &req,
            &UnavailableReason::FoldedOnly,
            t0 + Duration::minutes(15),
            &mut gate
        ));
    }

    #[test]
    fn cooldown_is_shared_across_coverage_and_reconcile_keys_independently() {
        let mut gate = AlertCooldownGate::coverage_reconcile();
        assert_eq!(gate.cooldown(), HOURLY_UNAVAILABLE_COOLDOWN);
        let t0 = Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap();
        assert!(record_reconcile_breach(
            Uuid::from_u128(9),
            t0,
            5_000,
            0,
            5_000,
            1_000,
            t0,
            &mut gate
        ));
        assert!(!record_reconcile_breach(
            Uuid::from_u128(9),
            t0,
            5_000,
            0,
            5_000,
            1_000,
            t0 + Duration::minutes(1),
            &mut gate
        ));
    }
}
