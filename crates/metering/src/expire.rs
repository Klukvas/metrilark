//! Monthly `ledger_expire` call and overdue retention alert (K-12).
//!
//! The ledger worker calls `ledger_expire` once a day in its own task, off
//! the accounting tick. The body decides whether a run is due: it returns
//! without action while a `retention`/`all` maintenance pause is set or the
//! last audited `ledger.expire` is younger than 28 days, so a restart or
//! leader change cannot re-run it. The ten-year horizon is
//! computed by the database in the same statement, so app/DB clock skew and
//! the session `TimeZone` cannot push it past the body's own floor. The
//! alert fires when any row is older than the horizon by more than 30 days.

use chrono::{DateTime, Duration, Months, Utc};
use sqlx::PgPool;
use tracing::warn;

use crate::cp::CpError;
use crate::series::{self, FailedPart, OverdueCheck};

/// Ledger retention: 10 calendar years, the same `interval '10 years'` the
/// SQL body enforces (365-day years would fall short of it on leap days).
pub const LEDGER_RETENTION: Months = Months::new(120);

/// Rows past the retention horizon by more than this raise the alert.
pub const LEDGER_EXPIRE_OVERDUE_GRACE: Duration = Duration::days(30);

/// Cadence of the expire attempt and overdue check; the body keeps the
/// actual run monthly, so a failed or paused attempt is retried next day.
pub const LEDGER_EXPIRE_CHECK: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Rows older than this are overdue (retention horizon minus the grace).
pub fn expire_overdue_threshold(now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    now.checked_sub_months(LEDGER_RETENTION)?
        .checked_sub_signed(LEDGER_EXPIRE_OVERDUE_GRACE)
}

/// The ledger worker's expire task: one attempt and check a day, from start.
pub async fn run_expire_loop(pool: PgPool) {
    series::init_expire(Utc::now());
    let mut ticker = tokio::time::interval(LEDGER_EXPIRE_CHECK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        run_expire_step(&pool, Utc::now()).await;
    }
}

/// One expire step: call the body (a no-op unless due), then the overdue
/// check. Failures are logged; the next daily step retries.
pub async fn run_expire_step(pool: &PgPool, now: DateTime<Utc>) {
    let call_succeeded = match call_ledger_expire(pool).await {
        Ok(()) => true,
        Err(error) => {
            warn!(
                target: "metrilark_metering::ledger",
                code = "ledger_expire_failed",
                ?error,
                "ledger expire call failed"
            );
            false
        }
    };
    let check = overdue_check(pool, now).await;
    series::expire_step_finished(call_succeeded, check, now);
}

/// The overdue read of one step; a failure is logged and counted by the caller.
async fn overdue_check(pool: &PgPool, now: DateTime<Utc>) -> OverdueCheck {
    let Some(threshold) = expire_overdue_threshold(now) else {
        warn!(
            target: "metrilark_metering::ledger",
            code = "ledger_expire_check_failed",
            "ledger expire horizon out of range"
        );
        return OverdueCheck::Failed(FailedPart::ExpireHorizon);
    };
    match aged_rows_present(pool, threshold).await {
        Ok(true) => {
            warn!(
                target: "metrilark_metering::ledger",
                code = "ledger_expire_overdue",
                %threshold,
                "ledger rows outlived retention by more than 30 days"
            );
            OverdueCheck::Overdue
        }
        Ok(false) => OverdueCheck::Clear,
        Err(error) => {
            warn!(
                target: "metrilark_metering::ledger",
                code = "ledger_expire_check_failed",
                ?error,
                "ledger expire overdue check failed"
            );
            OverdueCheck::Failed(FailedPart::ExpireCheck)
        }
    }
}

/// Call the ready `ledger_expire` as `ledger_writer` (EXECUTE since 3-03 S7)
/// with the database's own ten-year horizon.
pub async fn call_ledger_expire(pool: &PgPool) -> Result<(), CpError> {
    sqlx::query!("/*cp:ledger_expire*/ SELECT public.ledger_expire(now() - interval '10 years')")
        .execute(pool)
        .await?;
    Ok(())
}

/// Whether any table `ledger_expire` cleans still holds a row older than
/// `threshold`, by the column the body deletes on.
pub async fn aged_rows_present(
    pool: &sqlx::PgPool,
    threshold: DateTime<Utc>,
) -> Result<bool, CpError> {
    let ledger = sqlx::query!(
        "/*cp:ledger_expire_aged_ledger*/ SELECT hour_utc FROM public.usage_ledger WHERE hour_utc<$1 LIMIT 1",
        threshold
    )
    .fetch_optional(pool)
    .await?;
    if ledger.is_some() {
        return Ok(true);
    }
    let adjustment = sqlx::query!(
        "/*cp:ledger_expire_aged_adjustment*/ SELECT created_at FROM public.usage_adjustment WHERE created_at<$1 LIMIT 1",
        threshold
    )
    .fetch_optional(pool)
    .await?;
    if adjustment.is_some() {
        return Ok(true);
    }
    let gap = sqlx::query!(
        "/*cp:ledger_expire_aged_gap*/ SELECT created_at FROM public.ledger_gap WHERE created_at<$1 LIMIT 1",
        threshold
    )
    .fetch_optional(pool)
    .await?;
    if gap.is_some() {
        return Ok(true);
    }
    let credit = sqlx::query!(
        "/*cp:ledger_expire_aged_credit*/ SELECT window_start FROM public.plan_window_credit WHERE window_start<$1 LIMIT 1",
        threshold
    )
    .fetch_optional(pool)
    .await?;
    Ok(credit.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, 0, 0, 0)
            .single()
            .expect("valid fixture date")
    }

    #[test]
    fn e7_overdue_threshold_is_ten_calendar_years_and_grace() {
        // 2016 and 2020/2024 are leap years: 3650 days would land after the
        // ten-year horizon and flag rows the body may not delete yet.
        let now = at(2026, 12, 8);
        assert_eq!(expire_overdue_threshold(now), Some(at(2016, 11, 8)));
        assert!(expire_overdue_threshold(now) < Some(now - Duration::days(3650 + 30)));
    }

    #[test]
    fn e7_overdue_threshold_on_leap_day_stays_behind_the_horizon() {
        // 2028-02-29 minus ten calendar years clamps to 2018-02-28; the grace
        // keeps the alert a full 30 days behind what the body deletes.
        let now = at(2028, 2, 29);
        assert_eq!(expire_overdue_threshold(now), Some(at(2018, 1, 29)));
    }

    #[test]
    fn e7_daily_attempt_is_well_inside_the_grace() {
        // A paused or failed attempt is retried daily, so a due run lands long
        // before rows become overdue.
        assert!(
            Duration::from_std(LEDGER_EXPIRE_CHECK).expect("fits") * 7
                < LEDGER_EXPIRE_OVERDUE_GRACE
        );
    }
}
