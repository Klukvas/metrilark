//! When a project-day must be (re)built (ADR-0006 §6).

use chrono::{DateTime, NaiveDate, Utc};
use metrilark_ingestion::time::TimezoneHistory;
use uuid::Uuid;

pub use metrilark_metrics::{CURRENT_METRICS_V, SourceCursor};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProjectDay {
    pub project_id: Uuid,
    pub environment_id: Uuid,
    pub analytic_date: NaiveDate,
}

/// Marker row already present in `agg_day` for (P, D).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AggDayMarker {
    pub metrics_v: u16,
    pub source: SourceCursor,
}

/// Exclusive end of analytic day `D` for a project timezone history
/// (ADR-0006 §6 «Когда»; reuses [`TimezoneHistory`] / `local_day_start`).
pub fn day_end_exclusive(day: NaiveDate, history: &TimezoneHistory) -> Option<DateTime<Utc>> {
    history.day_end_exclusive(day)
}

/// Day D is closed when checkpoint `processed_until` ≥ end of interval D.
pub fn day_is_closed(
    processed_until: DateTime<Utc>,
    day: NaiveDate,
    history: &TimezoneHistory,
) -> bool {
    match day_end_exclusive(day, history) {
        Some(end) => processed_until >= end,
        // Unknown bound (pre-floor without old zone) → fail-closed: do not build.
        None => false,
    }
}

/// Hours after midnight UTC of `D` before which no analytic day `D` can end:
/// UTC+14 is the easternmost offset.
const EARLIEST_DAY_END_HOURS: i64 = 10;

/// The latest analytic date any project could have closed by
/// `processed_until`, whatever its timezone history; `None` before any
/// checkpoint. A coarse bound for candidate selection: [`day_is_closed`]
/// still decides per project.
pub fn latest_closable_date(processed_until: DateTime<Utc>) -> Option<NaiveDate> {
    let date = processed_until
        .checked_sub_signed(chrono::TimeDelta::hours(EARLIEST_DAY_END_HOURS))?
        .date_naive();
    (date >= DateTime::<Utc>::UNIX_EPOCH.date_naive()).then_some(date)
}

/// Rebuild when marker missing / wrong metrics_v / source behind dirty / explicit.
pub fn needs_rebuild(
    marker: Option<AggDayMarker>,
    max_dirty: Option<SourceCursor>,
    explicit: bool,
) -> bool {
    if explicit {
        return true;
    }
    match marker {
        None => true,
        Some(m) if m.metrics_v != CURRENT_METRICS_V => true,
        Some(m) => matches!(max_dirty, Some(dirty) if m.source < dirty),
    }
}

/// `maintenance_pause` jobs that stop the day builder.
///
/// Restore umbrella `all` (same as registry jobs). `deletion_runner` shares the
/// maintenance mutual-exclusion story with the builder (ADR-0006 §6); when the
/// row is present the builder no-ops instead of racing REPLACE with mutations.
pub fn builder_paused<'a>(jobs: impl IntoIterator<Item = &'a str>) -> bool {
    jobs.into_iter()
        .any(|job| job == "all" || job == "deletion_runner")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::Tz;

    fn utc_history() -> TimezoneHistory {
        TimezoneHistory::from_switches("UTC".parse::<Tz>().unwrap(), [])
    }

    #[test]
    fn closed_day_uses_project_interval_end() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
        let history = utc_history();
        let end = day_end_exclusive(day, &history).unwrap();
        assert_eq!(end, Utc.with_ymd_and_hms(2026, 12, 7, 0, 0, 0).unwrap());
        assert!(!day_is_closed(
            end - chrono::Duration::seconds(1),
            day,
            &history
        ));
        assert!(day_is_closed(end, day, &history));
    }

    #[test]
    fn utc_to_ny_closure_matches_adr() {
        let utc = "UTC".parse::<Tz>().unwrap();
        let ny = "America/New_York".parse::<Tz>().unwrap();
        let switch = Utc.with_ymd_and_hms(2026, 11, 12, 0, 0, 0).unwrap();
        let history = TimezoneHistory::from_switches(ny, [(utc, switch)]);
        let d11 = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
        let d12 = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        assert!(day_is_closed(switch, d11, &history));
        assert!(!day_is_closed(
            switch - chrono::Duration::seconds(1),
            d11,
            &history
        ));
        assert!(!day_is_closed(switch, d12, &history));
        let end12 = Utc.with_ymd_and_hms(2026, 11, 13, 5, 0, 0).unwrap();
        assert!(day_is_closed(end12, d12, &history));
        assert!(!day_is_closed(
            end12 - chrono::Duration::seconds(1),
            d12,
            &history
        ));
    }

    #[test]
    fn kyiv_unclosed_before_local_midnight() {
        let kyiv = "Europe/Kyiv".parse::<Tz>().unwrap();
        let history = TimezoneHistory::from_switches(kyiv, []);
        let day = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
        // 21:59 UTC is still 23:59 Kyiv on the 11th.
        let before = Utc.with_ymd_and_hms(2026, 11, 11, 21, 59, 59).unwrap();
        let end = Utc.with_ymd_and_hms(2026, 11, 11, 22, 0, 0).unwrap();
        assert!(!day_is_closed(before, day, &history));
        assert!(day_is_closed(end, day, &history));
    }

    #[test]
    fn latest_closable_date_never_excludes_a_closed_day() {
        let kiritimati =
            TimezoneHistory::from_switches("Pacific/Kiritimati".parse::<Tz>().unwrap(), []);
        let day = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
        let end = day_end_exclusive(day, &kiritimati).unwrap();
        assert_eq!(end, Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap());
        assert_eq!(latest_closable_date(end), Some(day));
        assert_eq!(
            latest_closable_date(end - chrono::Duration::seconds(1)),
            day.pred_opt()
        );
        assert_eq!(latest_closable_date(DateTime::<Utc>::MIN_UTC), None);
        assert_eq!(latest_closable_date(DateTime::<Utc>::UNIX_EPOCH), None);
    }

    #[test]
    fn rebuild_when_dirty_ahead_of_marker() {
        let marker = AggDayMarker {
            metrics_v: CURRENT_METRICS_V,
            source: SourceCursor {
                epoch: 1,
                txid: 10,
                seq: 10,
            },
        };
        let dirty = SourceCursor {
            epoch: 1,
            txid: 20,
            seq: 20,
        };
        assert!(needs_rebuild(Some(marker), Some(dirty), false));
        assert!(!needs_rebuild(Some(marker), Some(marker.source), false));
        assert!(needs_rebuild(None, None, false));
        assert!(needs_rebuild(Some(marker), None, true));
    }

    #[test]
    fn pause_all_and_deletion_runner() {
        assert!(builder_paused(["all"]));
        assert!(builder_paused(["deletion_runner"]));
        assert!(builder_paused(["retention", "all"]));
        assert!(!builder_paused(["retention"]));
        assert!(!builder_paused(["reports"]));
        assert!(!builder_paused([]));
    }
}
