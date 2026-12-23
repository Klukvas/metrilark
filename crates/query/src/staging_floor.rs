//! The staging raw floor by the fact of deletion (ADR-0006, «Дополнение 3-10
//! S10c»; 4-07 S20). `events_raw_staging` keeps raw 7 days; a staging report
//! for a day TTL already dropped must refuse with `raw_not_retained`, not
//! answer zeros. The floor comes from what ClickHouse actually dropped, never
//! from the report's clock: the day after the newest staging partition a TTL
//! merge dropped (`system.part_log`), or the newest floor `maint` kept in
//! `staging_raw_floor` once `part_log` forgot it. The only clock read is the
//! restore case below.

use chrono::{DateTime, Days, NaiveDate, Utc};

/// The newest TTL drop of a staging partition, or the newest floor kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FloorObservation {
    /// The first day not dropped: the dropped partition's date plus one for
    /// a `part_log` event, `floor_date` for a kept row.
    pub floor: NaiveDate,
    /// When ClickHouse dropped it (`part_log.event_time`, `observed_at`).
    pub observed_at: DateTime<Utc>,
}

/// What ClickHouse knows about deleted staging raw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StagingFloorFacts {
    /// Newest TTL drop in `system.part_log`.
    pub dropped: Option<FloorObservation>,
    /// Newest floor `maint` moved into `staging_raw_floor`.
    pub kept: Option<FloorObservation>,
    /// Newest `unknown_since` mark: restore step 13 writes it because
    /// `part_log` is not restored and the kept floor is as old as the copy.
    pub unknown_since: Option<DateTime<Utc>>,
}

/// Staging raw lives this many days (`events_raw_staging` TTL).
pub const STAGING_RAW_TTL_DAYS: u64 = 7;

/// The first day a staging report may read raw for, `None` when nothing was
/// dropped yet.
///
/// After a restore (`unknown_since`) and until a drop observed later than
/// it, days TTL may already have dropped are refused too: the first day TTL
/// cannot have touched by `today` is `today − 6`. A spare refusal on a
/// restored stand is better than a false zero (decision D-8 4-12).
pub fn staging_floor(facts: &StagingFloorFacts, today: NaiveDate) -> Option<NaiveDate> {
    let observations = [facts.dropped, facts.kept];
    let observed = observations.iter().flatten().map(|seen| seen.floor).max();
    let last_seen = observations
        .iter()
        .flatten()
        .map(|seen| seen.observed_at)
        .max();
    let unknown = match (facts.unknown_since, last_seen) {
        (Some(since), Some(seen)) => seen <= since,
        (Some(_), None) => true,
        (None, _) => false,
    };
    if !unknown {
        return observed;
    }
    let untouched = today.checked_sub_days(Days::new(STAGING_RAW_TTL_DAYS - 1))?;
    Some(observed.map_or(untouched, |floor| floor.max(untouched)))
}

/// The raw floor of a staging report: the later of the project's floor and
/// the staging floor, so `raw_not_retained`, `allowed_period` and the
/// comparison block all start there (OpenAPI `ReportError`).
pub fn staging_report_raw_floor(
    project_floor: Option<NaiveDate>,
    staging: Option<NaiveDate>,
) -> Option<NaiveDate> {
    project_floor.max(staging)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn at(d: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2027, 3, d, h, 0, 0).unwrap()
    }

    fn seen(floor: &str, observed_at: DateTime<Utc>) -> Option<FloorObservation> {
        Some(FloorObservation {
            floor: day(floor),
            observed_at,
        })
    }

    const TODAY: &str = "2027-03-20";

    #[test]
    fn nothing_dropped_means_no_floor_whatever_the_clock() {
        // Golden stands keep TTL merges off: no drop, no floor, no new 422.
        assert_eq!(
            staging_floor(&StagingFloorFacts::default(), day("2030-01-01")),
            None
        );
    }

    #[test]
    fn the_newest_drop_or_kept_floor_wins() {
        let facts = StagingFloorFacts {
            dropped: seen("2027-03-12", at(12, 1)),
            kept: seen("2027-03-10", at(10, 1)),
            unknown_since: None,
        };
        assert_eq!(staging_floor(&facts, day(TODAY)), Some(day("2027-03-12")));
        let only_kept = StagingFloorFacts {
            dropped: None,
            ..facts
        };
        assert_eq!(
            staging_floor(&only_kept, day(TODAY)),
            Some(day("2027-03-10"))
        );
    }

    #[test]
    fn staging_floor_kept_without_part_log_events() {
        // part_log forgot every drop; the kept floor still refuses below it.
        let facts = StagingFloorFacts {
            kept: seen("2027-01-05", at(1, 2)),
            ..StagingFloorFacts::default()
        };
        assert_eq!(staging_floor(&facts, day(TODAY)), Some(day("2027-01-05")));
    }

    #[test]
    fn staging_floor_unknown_after_restore() {
        let restored = StagingFloorFacts {
            dropped: None,
            kept: seen("2027-03-01", at(2, 1)),
            unknown_since: Some(at(15, 9)),
        };
        assert_eq!(
            staging_floor(&restored, day(TODAY)),
            Some(day("2027-03-14"))
        );
        let empty = StagingFloorFacts {
            kept: None,
            ..restored
        };
        assert_eq!(staging_floor(&empty, day(TODAY)), Some(day("2027-03-14")));
        let observed = StagingFloorFacts {
            dropped: seen("2027-03-13", at(16, 1)),
            ..restored
        };
        assert_eq!(
            staging_floor(&observed, day(TODAY)),
            Some(day("2027-03-13"))
        );
        let stale = StagingFloorFacts {
            dropped: seen("2027-03-13", at(15, 9)),
            ..restored
        };
        assert_eq!(staging_floor(&stale, day(TODAY)), Some(day("2027-03-14")));
    }

    #[test]
    fn the_report_floor_is_the_later_of_project_and_staging() {
        let project = Some(day("2027-03-01"));
        assert_eq!(staging_report_raw_floor(project, None), project);
        assert_eq!(
            staging_report_raw_floor(None, Some(day("2027-03-05"))),
            Some(day("2027-03-05"))
        );
        assert_eq!(
            staging_report_raw_floor(project, Some(day("2027-02-01"))),
            project
        );
        assert_eq!(staging_report_raw_floor(None, None), None);
    }
}
