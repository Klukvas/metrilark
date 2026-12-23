//! Nightly `agg_day` verification (ADR-0006 §6).

use chrono::NaiveDate;
use uuid::Uuid;

/// One side of a day comparison (stored marker vs recomputed from raw).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggDaySnapshot {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub analytic_date: NaiveDate,
    pub metrics_v: u16,
    pub visitors: u64,
    pub visits: u64,
    pub pageviews: u64,
    pub events: u64,
    pub server_events: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyOutcome {
    Match,
    Mismatch {
        stored: AggDaySnapshot,
        recomputed: AggDaySnapshot,
    },
    MissingStored {
        recomputed: AggDaySnapshot,
    },
    MissingBoth,
}

/// Compare stored `agg_day` totals with a fresh raw recompute.
pub fn compare_day(
    stored: Option<&AggDaySnapshot>,
    recomputed: Option<&AggDaySnapshot>,
) -> VerifyOutcome {
    match (stored, recomputed) {
        (None, None) => VerifyOutcome::MissingBoth,
        (None, Some(r)) => VerifyOutcome::MissingStored {
            recomputed: r.clone(),
        },
        (Some(s), Some(r)) if totals_eq(s, r) && s.metrics_v == r.metrics_v => VerifyOutcome::Match,
        (Some(s), Some(r)) => VerifyOutcome::Mismatch {
            stored: s.clone(),
            recomputed: r.clone(),
        },
        (Some(s), None) => VerifyOutcome::Mismatch {
            stored: s.clone(),
            recomputed: AggDaySnapshot {
                project_id: s.project_id,
                environment_id: s.environment_id,
                analytic_date: s.analytic_date,
                metrics_v: s.metrics_v,
                visitors: 0,
                visits: 0,
                pageviews: 0,
                events: 0,
                server_events: 0,
            },
        },
    }
}

/// Night verify compares raw-derived counters including visits (same F as builder).
fn totals_eq(a: &AggDaySnapshot, b: &AggDaySnapshot) -> bool {
    a.project_id == b.project_id
        && a.environment_id == b.environment_id
        && a.analytic_date == b.analytic_date
        && a.visitors == b.visitors
        && a.visits == b.visits
        && a.pageviews == b.pageviews
        && a.events == b.events
        && a.server_events == b.server_events
}

/// Nights verify D−1 and one random day from the window [D−30, D−2] when available.
pub fn night_verify_dates(today: NaiveDate) -> (NaiveDate, Option<NaiveDate>) {
    let d1 = today
        .pred_opt()
        .expect("today has a predecessor for night verify");
    let oldest = today
        .checked_sub_signed(chrono::Duration::days(30))
        .unwrap_or(d1);
    let newest_random = today
        .checked_sub_signed(chrono::Duration::days(2))
        .unwrap_or(d1);
    if oldest >= newest_random {
        return (d1, None);
    }
    // Deterministic pick from the closed interval — tests inject the seed day.
    let span = (newest_random - oldest).num_days().max(1) as u64;
    let offset = (today.to_string().bytes().map(u64::from).sum::<u64>()) % span;
    let random = oldest
        .checked_add_signed(chrono::Duration::days(offset as i64))
        .unwrap_or(oldest);
    (d1, Some(random))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_and_mismatch() {
        let base = AggDaySnapshot {
            project_id: Uuid::from_u128(1),
            environment_id: Uuid::from_u128(2),
            analytic_date: NaiveDate::from_ymd_opt(2026, 12, 6).unwrap(),
            metrics_v: 1,
            visitors: 3,
            visits: 4,
            pageviews: 10,
            events: 1,
            server_events: 0,
        };
        assert_eq!(compare_day(Some(&base), Some(&base)), VerifyOutcome::Match);
        let mut other = base.clone();
        other.pageviews = 99;
        assert!(matches!(
            compare_day(Some(&base), Some(&other)),
            VerifyOutcome::Mismatch { .. }
        ));
    }

    #[test]
    fn night_dates_include_yesterday() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let (d1, random) = night_verify_dates(today);
        assert_eq!(d1, NaiveDate::from_ymd_opt(2026, 12, 6).unwrap());
        let random = random.expect("window has D-30");
        assert!(random <= NaiveDate::from_ymd_opt(2026, 12, 5).unwrap());
        assert!(random >= NaiveDate::from_ymd_opt(2026, 11, 7).unwrap());
    }
}
