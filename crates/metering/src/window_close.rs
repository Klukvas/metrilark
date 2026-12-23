//! `quota_window_close` snapshot after sealing the last hour of a paid window.
//!
//! `INSERT … ON CONFLICT DO NOTHING`: late adjustments after close do not rewrite
//! the snapshot. PITR backfill inserts only missing rows for already-closed windows.

use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use thiserror::Error;
use uuid::Uuid;

use crate::alerts::record_window_close_missing;
use crate::cp::CpError;
use crate::types::month_window_start;

/// Paid plans only — trial/internal never write `quota_window_close`.
pub fn is_paid_plan(plan_id: &str) -> bool {
    plan_id != "trial" && plan_id != "internal"
}

/// Inclusive last UTC hour key of a calendar-month paid window.
pub fn last_hour_of_window(window_start: DateTime<Utc>) -> DateTime<Utc> {
    let next = if window_start.month() == 12 {
        Utc.with_ymd_and_hms(window_start.year() + 1, 1, 1, 0, 0, 0)
            .unwrap()
    } else {
        Utc.with_ymd_and_hms(window_start.year(), window_start.month() + 1, 1, 0, 0, 0)
            .unwrap()
    };
    next - Duration::hours(1)
}

pub fn window_end_exclusive(window_start: DateTime<Utc>) -> DateTime<Utc> {
    if window_start.month() == 12 {
        Utc.with_ymd_and_hms(window_start.year() + 1, 1, 1, 0, 0, 0)
            .unwrap()
    } else {
        Utc.with_ymd_and_hms(window_start.year(), window_start.month() + 1, 1, 0, 0, 0)
            .unwrap()
    }
}

/// True when `sealed_hour` is the final hour key of its paid calendar window.
pub fn seals_window_close(sealed_hour: DateTime<Utc>) -> bool {
    let start = month_window_start(sealed_hour);
    sealed_hour == last_hour_of_window(start)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowCloseInput {
    pub organization_id: Uuid,
    pub window_start: DateTime<Utc>,
    pub window_end: DateTime<Utc>,
    pub plan_id: String,
    pub included_events: i64,
    /// Ledger + late + correction, excluding credits (metering.md).
    pub billable_units: i64,
}

impl WindowCloseInput {
    pub fn over_100(&self) -> bool {
        self.billable_units > self.included_events
    }
}

/// Alert when a paid window has been closed longer than 48h without a snapshot row.
pub const WINDOW_CLOSE_MISSING_ALERT: Duration = Duration::hours(48);

pub fn missing_snapshot_alert_due(
    window_end: DateTime<Utc>,
    now: DateTime<Utc>,
    row_present: bool,
) -> bool {
    !row_present && now >= window_end + WINDOW_CLOSE_MISSING_ALERT
}

#[derive(Debug, Error)]
pub enum WindowCloseError {
    #[error("trial/internal plans do not snapshot quota_window_close")]
    UnpaidPlan,
    #[error("included_events must be positive")]
    InvalidIncluded,
    #[error("control plane: {0}")]
    Cp(#[from] CpError),
}

/// Pure validation before INSERT ON CONFLICT DO NOTHING.
pub fn validate_snapshot(input: &WindowCloseInput) -> Result<(), WindowCloseError> {
    if !is_paid_plan(&input.plan_id) {
        return Err(WindowCloseError::UnpaidPlan);
    }
    if input.included_events <= 0 {
        return Err(WindowCloseError::InvalidIncluded);
    }
    Ok(())
}

/// Insert snapshot; existing PK leaves the prior row unchanged (late-safe).
pub async fn insert_window_close(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &WindowCloseInput,
) -> Result<bool, WindowCloseError> {
    validate_snapshot(input)?;
    let over_100 = input.over_100();
    let result = sqlx::query!(
        "/*cp:quota_window_close_insert*/ INSERT INTO public.quota_window_close (organization_id,window_start,window_end,plan_id,included_events,billable_units,over_100,closed_at) VALUES ($1,$2,$3,$4,$5,$6,$7,now()) ON CONFLICT (organization_id,window_start) DO NOTHING",
        input.organization_id,
        input.window_start,
        input.window_end,
        input.plan_id.as_str(),
        input.included_events,
        input.billable_units,
        over_100
    )
    .execute(&mut **tx)
    .await
    .map_err(CpError::Sql)?;
    Ok(result.rows_affected() == 1)
}

/// PITR / restart backfill: insert only when the closed-window row is absent.
pub async fn backfill_window_close_if_missing(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &WindowCloseInput,
) -> Result<bool, WindowCloseError> {
    insert_window_close(tx, input).await
}

/// One `usage_adjustment` row: units with the dimensions that decide
/// whether it is billable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowAdjustment<'a> {
    pub units: i64,
    pub kind: &'a str,
    pub env_kind: &'a str,
    pub bill_class: &'a str,
}

impl WindowAdjustment<'_> {
    /// `late` and `correction` of production billable events; never
    /// `credit`, staging, bot or diagnostic (metering.md «Usage ledger»:
    /// billable is the same sum at `env_kind = production`, `bill_class =
    /// billable`).
    pub fn billable(&self) -> bool {
        matches!(self.kind, "late" | "correction")
            && self.env_kind == "production"
            && self.bill_class == "billable"
    }
}

/// Billable units of a window: sealed production billable ledger rows plus
/// the billable `late` and `correction` adjustments (metering.md). One rule
/// for the `quota_window_close` snapshot and the usage screen's `sealed`;
/// signed and saturating, the screen clamps it for display.
pub fn window_billable_units<'a>(
    ledger_units: impl IntoIterator<Item = i64>,
    adjustments: impl IntoIterator<Item = WindowAdjustment<'a>>,
) -> i64 {
    let counted = adjustments
        .into_iter()
        .filter(WindowAdjustment::billable)
        .map(|adjustment| adjustment.units);
    ledger_units
        .into_iter()
        .chain(counted)
        .fold(0_i64, i64::saturating_add)
}

/// Build the paid-window snapshot from ledger + late/correction (no credits).
pub async fn build_window_close_input(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organization_id: Uuid,
    window_start: DateTime<Utc>,
) -> Result<Option<WindowCloseInput>, WindowCloseError> {
    let window_end = window_end_exclusive(window_start);
    let Some((plan_id, included)) = crate::cp::load_window_plan(tx, organization_id, window_end)
        .await
        .map_err(WindowCloseError::Cp)?
    else {
        return Ok(None);
    };
    if !is_paid_plan(&plan_id) {
        return Ok(None);
    }
    let included_events = included.ok_or(WindowCloseError::InvalidIncluded)?;
    if included_events <= 0 {
        return Err(WindowCloseError::InvalidIncluded);
    }
    let ledger = crate::cp::list_window_ledger_units(tx, organization_id, window_start, window_end)
        .await
        .map_err(WindowCloseError::Cp)?;
    let adjustments = crate::cp::list_window_adjustment_units(tx, organization_id, window_start)
        .await
        .map_err(WindowCloseError::Cp)?;
    let billable_units = window_billable_units(
        ledger,
        adjustments
            .iter()
            .map(crate::cp::StoredAdjustment::as_window),
    );
    Ok(Some(WindowCloseInput {
        organization_id,
        window_start,
        window_end,
        plan_id,
        included_events,
        billable_units,
    }))
}

/// After sealing the last hour of a calendar window, snapshot each active paid org.
pub async fn snapshot_closed_windows_after_seal(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    sealed_hour: DateTime<Utc>,
) -> Result<usize, WindowCloseError> {
    if !seals_window_close(sealed_hour) {
        return Ok(0);
    }
    let window_start = month_window_start(sealed_hour);
    let window_end = window_end_exclusive(window_start);
    let mut orgs = crate::cp::list_orgs_in_ledger_window(tx, window_start, window_end)
        .await
        .map_err(WindowCloseError::Cp)?;
    for org in crate::cp::list_orgs_in_adjustment_window(tx, window_start)
        .await
        .map_err(WindowCloseError::Cp)?
    {
        if !orgs.contains(&org) {
            orgs.push(org);
        }
    }
    let mut written = 0;
    for organization_id in orgs {
        let Some(input) = build_window_close_input(tx, organization_id, window_start).await? else {
            continue;
        };
        if insert_window_close(tx, &input).await? {
            written += 1;
        }
    }
    Ok(written)
}

/// PITR / catch-up: insert missing paid snapshots for windows whose last hour is sealed.
pub async fn backfill_missing_window_closes(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    sealed_until: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<usize, WindowCloseError> {
    let mut written = 0;
    // Walk back at most 13 months of calendar windows (retention of the table).
    let mut cursor = month_window_start(sealed_until);
    for _ in 0..14 {
        let last = last_hour_of_window(cursor);
        if last > sealed_until {
            cursor = month_window_start(cursor - Duration::hours(1));
            continue;
        }
        let window_end = window_end_exclusive(cursor);
        let mut orgs = crate::cp::list_orgs_in_ledger_window(tx, cursor, window_end)
            .await
            .map_err(WindowCloseError::Cp)?;
        for org in crate::cp::list_orgs_in_adjustment_window(tx, cursor)
            .await
            .map_err(WindowCloseError::Cp)?
        {
            if !orgs.contains(&org) {
                orgs.push(org);
            }
        }
        for organization_id in orgs {
            let present = crate::cp::window_close_exists(tx, organization_id, cursor)
                .await
                .map_err(WindowCloseError::Cp)?;
            note_missing_if_due(organization_id, cursor, window_end, now, present);
            if present {
                continue;
            }
            let Some(input) = build_window_close_input(tx, organization_id, cursor).await? else {
                continue;
            };
            if backfill_window_close_if_missing(tx, &input).await? {
                written += 1;
            }
        }
        if cursor.month() == 1 {
            cursor = Utc
                .with_ymd_and_hms(cursor.year() - 1, 12, 1, 0, 0, 0)
                .unwrap();
        } else {
            cursor = Utc
                .with_ymd_and_hms(cursor.year(), cursor.month() - 1, 1, 0, 0, 0)
                .unwrap();
        }
    }
    Ok(written)
}

pub fn note_missing_if_due(
    organization_id: Uuid,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
    now: DateTime<Utc>,
    row_present: bool,
) {
    if missing_snapshot_alert_due(window_end, now, row_present) {
        record_window_close_missing(organization_id, window_start, window_end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_hour_of_january_is_jan_31_23() {
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(
            last_hour_of_window(start),
            Utc.with_ymd_and_hms(2026, 1, 31, 23, 0, 0).unwrap()
        );
        assert!(seals_window_close(
            Utc.with_ymd_and_hms(2026, 1, 31, 23, 0, 0).unwrap()
        ));
        assert!(!seals_window_close(
            Utc.with_ymd_and_hms(2026, 1, 31, 22, 0, 0).unwrap()
        ));
    }

    #[test]
    fn window_billable_counts_production_billable_late_and_correction_only() {
        let adjustment = |units, kind, env_kind, bill_class| WindowAdjustment {
            units,
            kind,
            env_kind,
            bill_class,
        };
        let adjustments = [
            adjustment(7, "late", "production", "billable"),
            adjustment(-3, "correction", "production", "billable"),
            adjustment(1_000, "credit", "production", "billable"),
            adjustment(100, "late", "production", "bot"),
            adjustment(200, "late", "staging", "billable"),
            adjustment(300, "late", "production", "diagnostic"),
            adjustment(400, "correction", "staging", "billable"),
        ];
        assert_eq!(window_billable_units([10, 20], adjustments), 34);
        assert_eq!(
            window_billable_units([], [adjustment(-9, "correction", "production", "billable")]),
            -9
        );
        assert_eq!(
            window_billable_units([i64::MAX, 1], []),
            i64::MAX,
            "saturates instead of wrapping"
        );
    }

    #[test]
    fn unpaid_plans_rejected() {
        let input = WindowCloseInput {
            organization_id: Uuid::nil(),
            window_start: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            window_end: Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap(),
            plan_id: "trial".into(),
            included_events: 100_000,
            billable_units: 1,
        };
        assert!(matches!(
            validate_snapshot(&input),
            Err(WindowCloseError::UnpaidPlan)
        ));
    }

    #[test]
    fn late_after_close_leaves_snapshot_unchanged_contract() {
        // ON CONFLICT DO NOTHING: second insert with different billable is a no-op.
        // Behaviour is asserted in cp_behavior (postgres-schema); pure contract here.
        let first = WindowCloseInput {
            organization_id: Uuid::from_u128(1),
            window_start: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            window_end: Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap(),
            plan_id: "ci-window-close-e5".into(),
            included_events: 100_000,
            billable_units: 50_000,
        };
        assert!(!first.over_100());
        let late_recount = WindowCloseInput {
            billable_units: 120_000,
            ..first.clone()
        };
        assert!(late_recount.over_100());
        assert_eq!(first.window_start, late_recount.window_start);
    }

    #[test]
    fn missing_row_alerts_after_48h() {
        let start = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
        assert!(!missing_snapshot_alert_due(
            end,
            end + Duration::hours(47),
            false
        ));
        assert!(missing_snapshot_alert_due(
            end,
            end + Duration::hours(48),
            false
        ));
        assert!(!missing_snapshot_alert_due(
            end,
            end + Duration::hours(100),
            true
        ));
        note_missing_if_due(Uuid::nil(), start, end, end + Duration::hours(48), false);
        note_missing_if_due(Uuid::nil(), start, end, end + Duration::hours(48), true);
    }
}
