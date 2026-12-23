//! Calendar parsing is step 1; source time windows run only after dedup lookups.
use crate::{Rejection, SourceClass};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;

pub fn parse_occurred_at(raw: &str) -> Result<DateTime<Utc>, Rejection> {
    static PATTERN: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
        std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"\A(?:20[2-9][0-9]|2[1-9][0-9]{2}|[3-9][0-9]{3})-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])T(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.[0-9]{1,9})?(?:Z|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])\z",
            )
        });
    if raw.ends_with("-00:00") || !PATTERN.as_ref().is_ok_and(|regex| regex.is_match(raw)) {
        return Err(Rejection::invalid());
    }
    let instant = DateTime::parse_from_rfc3339(raw).map_err(|_| Rejection::invalid())?;
    DateTime::from_timestamp_millis(instant.timestamp_millis()).ok_or_else(Rejection::invalid)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeFlags {
    pub clock_skew: bool,
    pub late: bool,
}
pub fn check_time(
    occurred_at: DateTime<Utc>,
    received_at: DateTime<Utc>,
    source: SourceClass,
) -> Result<TimeFlags, Rejection> {
    let future = occurred_at - received_at;
    let (future_limit, late_limit) = match source {
        SourceClass::PublicBrowser => (Duration::hours(24), Duration::hours(24)),
        SourceClass::TrustedServer => (Duration::minutes(15), Duration::hours(72)),
    };
    if future > future_limit {
        return Err(Rejection::new(400, "invalid_occurred_at"));
    }
    if -future > late_limit {
        return Err(Rejection::new(400, "event_too_old"));
    }
    Ok(TimeFlags {
        clock_skew: source == SourceClass::PublicBrowser && future > Duration::minutes(10),
        late: -future > Duration::minutes(10),
    })
}
/// Data rows of `config/timezones.allow`: the one place the file is read.
fn allow_list_rows() -> impl Iterator<Item = &'static str> {
    include_str!("../../../config/timezones.allow")
        .lines()
        .filter(|line| !line.starts_with('#'))
}
/// Whether `name` is a name or alias of the allow-list; a zone that left it
/// still parses for the projects that have it.
pub fn is_on_allow_list(name: &str) -> bool {
    allow_list_rows().any(|line| line.split_whitespace().next() == Some(name))
}
/// Canonicalize configured aliases. Existing projects may continue using tzdata zones.
pub fn project_timezone(name: &str) -> Result<Tz, Rejection> {
    let canonical = allow_list_rows()
        .find_map(|line| {
            let mut columns = line.split_whitespace();
            let alias = columns.next()?;
            (alias == name).then(|| columns.next().unwrap_or(alias))
        })
        .unwrap_or(name);
    canonical.parse().map_err(|_| Rejection::invalid())
}
pub fn analytic_date(
    received_at: DateTime<Utc>,
    timezone: Tz,
    floor: Option<NaiveDate>,
) -> NaiveDate {
    let local = received_at.with_timezone(&timezone).date_naive();
    floor.map_or(local, |floor| floor.max(local))
}
/// Earliest valid instant on a local date, including midnight gaps and folds.
pub fn local_day_start(date: NaiveDate, timezone: Tz) -> Option<DateTime<Utc>> {
    let midnight = date.and_hms_opt(0, 0, 0)?;
    (0..86400).find_map(|seconds| {
        timezone
            .from_local_datetime(&midnight.checked_add_signed(Duration::seconds(seconds))?)
            .earliest()
            .map(|time| time.with_timezone(&Utc))
    })
}

/// Timezone segments and nondecreasing analytic days (consilium 3-09 / ProjectClock).
///
/// `switches` are past `(old_zone, timezone_switch_at)` pairs in ascending order;
/// `current` is the zone after the last switch. Optional compact CP floor covers
/// dates whose old zone was overwritten after materialization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimezoneHistory {
    /// `(zone, exclusive until)`; the final segment has `until = None`.
    segments: Vec<(Tz, Option<DateTime<Utc>>)>,
    /// Accumulated `D_floor` from CP (`timezone_floor_date`), if any.
    floor_date: Option<NaiveDate>,
    /// Start of `floor_date` (`timezone_floor_day_start`).
    floor_day_start: Option<DateTime<Utc>>,
}

impl TimezoneHistory {
    /// History from explicit switches (fixture / unit tests).
    pub fn from_switches(
        current: Tz,
        switches: impl IntoIterator<Item = (Tz, DateTime<Utc>)>,
    ) -> Self {
        let mut segments = Vec::new();
        for (zone, until) in switches {
            segments.push((zone, Some(until)));
        }
        segments.push((current, None));
        Self {
            segments,
            floor_date: None,
            floor_day_start: None,
        }
    }

    /// Compact CP project row: current zone, optional floor, optional pending switch.
    pub fn from_control_plane(
        timezone: Tz,
        floor_date: Option<NaiveDate>,
        floor_day_start: Option<DateTime<Utc>>,
        pending: Option<(Tz, DateTime<Utc>)>,
    ) -> Self {
        let segments = match pending {
            Some((next, at)) => vec![(timezone, Some(at)), (next, None)],
            None => vec![(timezone, None)],
        };
        Self {
            segments,
            floor_date,
            floor_day_start,
        }
    }

    pub fn zone_at(&self, moment: DateTime<Utc>) -> Tz {
        self.segments
            .iter()
            .find_map(|(zone, until)| match until {
                Some(u) if moment < *u => Some(*zone),
                None => Some(*zone),
                _ => None,
            })
            .expect("final timezone segment has no upper bound")
    }

    /// Max-rule analytic date (ADR-0002 §4).
    pub fn analytic_date_at(&self, moment: DateTime<Utc>) -> NaiveDate {
        let mut floor = NaiveDate::MIN;
        for (zone, until) in &self.segments {
            let Some(at) = until else { break };
            if *at <= moment {
                let switched = at.with_timezone(zone).date_naive();
                if switched > floor {
                    floor = switched;
                }
            }
        }
        if let Some(cp_floor) = self.floor_date {
            floor = floor.max(cp_floor);
        }
        let local = moment.with_timezone(&self.zone_at(moment)).date_naive();
        floor.max(local)
    }

    /// First instant with analytic date ≥ `day` (Python `ProjectClock.day_start`).
    pub fn day_start(&self, day: NaiveDate) -> Option<DateTime<Utc>> {
        // Compact CP floor: the materialized switch overwrote older zone names, but
        // `timezone_floor_day_start` is exactly day_start(floor_date).
        if self.floor_date == Some(day) {
            return self.floor_day_start;
        }
        let mut lower: Option<DateTime<Utc>> = None;
        let mut floor = NaiveDate::MIN;
        if let (Some(cp_floor), Some(cp_start)) = (self.floor_date, self.floor_day_start) {
            if day < cp_floor {
                // Need the forgotten old zone for a true local midnight. Callers that
                // only need day_end(floor − 1) go through day_start(floor) above.
                return None;
            }
            // Seed the post-floor walk so long days after the last switch stay correct.
            if day > cp_floor {
                floor = cp_floor;
                lower = Some(cp_start);
            }
        }
        for (zone, upper) in &self.segments {
            let local = if lower.is_some() && day <= floor {
                lower
            } else {
                local_day_start(day, *zone)
            }?;
            let candidate = match lower {
                Some(bound) => local.max(bound),
                None => local,
            };
            match upper {
                Some(u) if candidate > *u => {
                    lower = Some(*u);
                    let switched = u.with_timezone(zone).date_naive();
                    if switched > floor {
                        floor = switched;
                    }
                }
                _ => return Some(candidate),
            }
        }
        None
    }

    /// Exclusive end of analytic day `day` (= `day_start(day + 1)`).
    pub fn day_end_exclusive(&self, day: NaiveDate) -> Option<DateTime<Utc>> {
        day.succ_opt().and_then(|next| self.day_start(next))
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn utc_to_ny_closes_per_adr_example() {
        let utc = "UTC".parse::<Tz>().unwrap();
        let ny = "America/New_York".parse::<Tz>().unwrap();
        let switch = Utc.with_ymd_and_hms(2026, 11, 12, 0, 0, 0).unwrap();
        let history = TimezoneHistory::from_switches(ny, [(utc, switch)]);
        let d11 = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
        let d12 = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        assert_eq!(history.day_end_exclusive(d11), Some(switch));
        let end12 = Utc.with_ymd_and_hms(2026, 11, 13, 5, 0, 0).unwrap();
        assert_eq!(history.day_end_exclusive(d12), Some(end12));
    }

    #[test]
    fn compact_floor_matches_utc_to_ny_after_materialization() {
        let ny = "America/New_York".parse::<Tz>().unwrap();
        let switch = Utc.with_ymd_and_hms(2026, 11, 12, 0, 0, 0).unwrap();
        let d11 = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
        let d12 = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap();
        let history = TimezoneHistory::from_control_plane(ny, Some(d12), Some(switch), None);
        assert_eq!(history.day_end_exclusive(d11), Some(switch));
        let end12 = Utc.with_ymd_and_hms(2026, 11, 13, 5, 0, 0).unwrap();
        assert_eq!(history.day_end_exclusive(d12), Some(end12));
    }

    #[test]
    fn kyiv_plain_midnight() {
        let kyiv = "Europe/Kyiv".parse::<Tz>().unwrap();
        let history = TimezoneHistory::from_switches(kyiv, []);
        let day = NaiveDate::from_ymd_opt(2026, 11, 11).unwrap();
        // Kyiv is UTC+2 in November.
        let end = Utc.with_ymd_and_hms(2026, 11, 11, 22, 0, 0).unwrap();
        assert_eq!(history.day_end_exclusive(day), Some(end));
    }
}
