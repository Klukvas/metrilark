//! Raw-path row budget (ADR-0006 §7, metrics.md).

use crate::error::ReportReject;
use crate::period::{Period, shift_days};
use chrono::NaiveDate;

/// Soft reject threshold estimated from `agg_day.events` (ADR-0006 §7).
pub const RAW_BUDGET_ROWS: u64 = 20_000_000;

/// ClickHouse `max_rows_to_read` hard cap (query_ro profile).
pub const MAX_ROWS_TO_READ: u64 = 30_000_000;

/// Settings every raw SELECT must set (ADR-0006 §7).
pub const RAW_FINAL_SETTINGS: &str = concat!(
    "SETTINGS ",
    "do_not_merge_across_partitions_select_final = 1, ",
    "optimize_move_to_prewhere_if_final = 1"
);

/// The budget in force: [`RAW_BUDGET_ROWS`], or a live test's own
/// (`test-hooks`), which cannot seed 20 million raw rows.
fn raw_budget_rows() -> u64 {
    #[cfg(feature = "test-hooks")]
    if let Some(rows) = *budget_override().lock().expect("raw budget override") {
        return rows;
    }
    RAW_BUDGET_ROWS
}

/// Pin (or clear) the raw budget. Compiled only with `test-hooks`.
#[cfg(feature = "test-hooks")]
pub fn set_raw_budget_rows(rows: Option<u64>) {
    *budget_override().lock().expect("raw budget override") = rows;
}

#[cfg(feature = "test-hooks")]
fn budget_override() -> &'static std::sync::Mutex<Option<u64>> {
    use std::sync::{Mutex, OnceLock};
    static BUDGET: OnceLock<Mutex<Option<u64>>> = OnceLock::new();
    BUDGET.get_or_init(|| Mutex::new(None))
}

/// Reject when the estimated raw read exceeds the raw budget
/// ([`RAW_BUDGET_ROWS`]).
pub fn check_raw_budget(period: Period, estimated_rows: u64) -> Result<(), ReportReject> {
    if estimated_rows <= raw_budget_rows() {
        return Ok(());
    }
    let allowed =
        longest_suffix_within_budget(period, estimated_rows_per_day(period, estimated_rows));
    match allowed {
        Some(from) => Err(ReportReject::range_too_large(from, period.to)),
        None => Err(ReportReject::range_too_large(period.to, period.to)),
    }
}

/// `raw_not_retained` with `allowed_period` clipped to floor and budget.
///
/// `estimated_rows_from_floor` is the row estimate for the portion of `period`
/// at/after `raw_floor` (0 if unknown).
pub fn reject_raw_not_retained(
    period: Period,
    raw_floor: NaiveDate,
    estimated_rows_from_floor: u64,
) -> ReportReject {
    if period.to < raw_floor {
        return ReportReject::raw_not_retained(None, period.to);
    }
    let clipped = Period {
        from: raw_floor,
        to: period.to,
    };
    if estimated_rows_from_floor <= raw_budget_rows() {
        return ReportReject::raw_not_retained(Some(raw_floor), period.to);
    }
    let per_day = estimated_rows_per_day(clipped, estimated_rows_from_floor);
    match longest_suffix_within_budget(clipped, per_day) {
        Some(from) => ReportReject::raw_not_retained(Some(from), period.to),
        None => ReportReject::raw_not_retained(None, period.to),
    }
}

fn estimated_rows_per_day(period: Period, total: u64) -> u64 {
    let days = period.day_count().max(1) as u64;
    total.div_ceil(days)
}

/// Longest inclusive suffix of `period` ending at `to` whose day-count × per_day ≤ budget.
fn longest_suffix_within_budget(period: Period, per_day: u64) -> Option<NaiveDate> {
    if per_day == 0 {
        return Some(period.from);
    }
    let max_days = (raw_budget_rows() / per_day).max(1) as i64;
    let span = period.day_count();
    if max_days >= span {
        return Some(period.from);
    }
    shift_days(period.to, -(max_days - 1))
}

/// Priority chain for limit rejects.
///
/// `raw_path` is true for requests that must read raw by form (multi-filter,
/// dropped timezone, funnel, …) — not for temporary today/dirty raw of an
/// aggregates report (ADR-0006 §7; metrics.md «Raw удалён»).
pub fn check_floors_and_budget(
    period: Period,
    agg_floor: Option<NaiveDate>,
    raw_floor: Option<NaiveDate>,
    raw_path: bool,
    estimated_raw_rows: u64,
) -> Result<(), ReportReject> {
    crate::period::check_agg_floor(period, agg_floor)?;
    if raw_path {
        if let Some(floor) = raw_floor
            && period.from < floor
        {
            return Err(reject_raw_not_retained(period, floor, estimated_raw_rows));
        }
        check_raw_budget(period, estimated_raw_rows)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(from: (i32, u32, u32), to: (i32, u32, u32)) -> Period {
        Period {
            from: NaiveDate::from_ymd_opt(from.0, from.1, from.2).unwrap(),
            to: NaiveDate::from_ymd_opt(to.0, to.1, to.2).unwrap(),
        }
    }

    #[test]
    fn history_before_raw_before_range() {
        let period = p((2024, 1, 1), (2024, 12, 31));
        let err = check_floors_and_budget(
            period,
            Some(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap()),
            Some(NaiveDate::from_ymd_opt(2025, 6, 1).unwrap()),
            true,
            RAW_BUDGET_ROWS + 1,
        )
        .expect_err("history first");
        assert_eq!(err.code(), "history_not_retained");
    }

    #[test]
    fn raw_before_range() {
        let period = p((2025, 1, 1), (2025, 12, 31));
        let floor = NaiveDate::from_ymd_opt(2025, 6, 1).unwrap();
        let err = check_floors_and_budget(period, None, Some(floor), true, 100).expect_err("raw");
        assert_eq!(err.code(), "raw_not_retained");
        assert!(err.details().is_some());
    }

    #[test]
    fn range_when_over_budget_after_floors() {
        let period = p((2026, 1, 1), (2026, 1, 31));
        let err = check_floors_and_budget(
            period,
            None,
            Some(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap()),
            true,
            RAW_BUDGET_ROWS + 1_000_000,
        )
        .expect_err("range");
        assert_eq!(err.code(), "range_too_large");
    }

    #[test]
    fn aggregates_report_skips_raw_floor_even_if_today_is_raw() {
        check_floors_and_budget(
            p((2024, 1, 1), (2024, 1, 10)),
            None,
            Some(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap()),
            false,
            RAW_BUDGET_ROWS * 2,
        )
        .expect("aggregates path → no raw/budget checks");
    }

    #[test]
    fn raw_not_retained_without_allowed_when_entirely_before() {
        let period = p((2024, 1, 1), (2024, 1, 31));
        let floor = NaiveDate::from_ymd_opt(2024, 2, 1).unwrap();
        let err = reject_raw_not_retained(period, floor, 0);
        assert_eq!(err, ReportReject::raw_not_retained(None, period.to));
    }
}
