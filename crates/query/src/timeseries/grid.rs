//! Point grid of a time series (metrics.md «Временные ряды»).
//!
//! `day` is one analytic day in the project timezone (its boundaries come
//! from the timezone history, so a day can last 23, 25 or 29 hours and a
//! skipped date gives a zero-length point) and one local day elsewhere;
//! `week` starts on Monday (ISO 8601), `month` on the 1st. The first and the
//! last point are clipped by the period, and the series ends with the point
//! that contains `now`.

use crate::compare::{PreviousPeriod, previous_period_by};
use crate::error::ReportReject;
use crate::period::{Period, shift_days};
use chrono::{DateTime, Datelike, Days, Duration, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::{TimezoneHistory, local_day_start};

/// `interval` of `getTimeseriesReport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeriesInterval {
    Hour,
    Day,
    Week,
    Month,
}

/// `interval=hour` is allowed for periods of up to 31 days (OpenAPI).
pub const HOUR_MAX_DAYS: i64 = 31;

impl SeriesInterval {
    /// Absent → `day` (OpenAPI default).
    pub fn parse(raw: Option<&str>) -> Result<Self, ReportReject> {
        match raw {
            None | Some("day") => Ok(Self::Day),
            Some("hour") => Ok(Self::Hour),
            Some("week") => Ok(Self::Week),
            Some("month") => Ok(Self::Month),
            Some(_) => Err(ReportReject::field("query.interval", "invalid_format")),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
        }
    }

    /// First date of the next point after `day` (unclipped).
    fn next_calendar(self, day: NaiveDate) -> Option<NaiveDate> {
        match self {
            Self::Hour | Self::Day => day.succ_opt(),
            Self::Week => {
                let to_monday = 7 - u64::from(day.weekday().num_days_from_monday());
                day.checked_add_days(Days::new(to_monday))
            }
            Self::Month => {
                let (year, month) = if day.month() == 12 {
                    (day.year() + 1, 1)
                } else {
                    (day.year(), day.month() + 1)
                };
                NaiveDate::from_ymd_opt(year, month, 1)
            }
        }
    }
}

/// The widest gap between two zones' offsets (UTC−12 … UTC+14).
const MAX_OFFSET_SPREAD_HOURS: i64 = 26;

/// Analytic days of the project: the timezone history, and before the
/// compact control-plane floor (`timezone_floor_date`) the stored
/// `analytic_date` alone. The old zones' boundaries are not kept there
/// (metrics.md «Границы аналитического дня»), so a pre-floor day is a
/// complete past day read by its date; its instants are estimates by the
/// old zone's offset at the floor, ending at `timezone_floor_day_start`.
#[derive(Debug, Clone, Copy)]
pub struct ProjectDays<'a> {
    history: &'a TimezoneHistory,
    /// `(timezone_floor_date, timezone_floor_day_start)`.
    floor: Option<(NaiveDate, DateTime<Utc>)>,
}

impl<'a> ProjectDays<'a> {
    pub fn new(history: &'a TimezoneHistory, floor: Option<(NaiveDate, DateTime<Utc>)>) -> Self {
        Self { history, floor }
    }

    pub fn history(&self) -> &'a TimezoneHistory {
        self.history
    }

    /// The day is before the floor: no exact boundaries exist for it.
    pub fn is_pre_floor(&self, day: NaiveDate) -> bool {
        self.floor.is_some_and(|(floor, _)| day < floor)
    }

    /// A fixed-offset day by the old zone's offset at the floor: `day`
    /// starts as many whole days before `timezone_floor_day_start` as it
    /// lies before `timezone_floor_date` (metrics.md «Границы
    /// аналитического дня», решение координатора 2026-12-09, S10b). So the
    /// day before the floor ends exactly at the floor's start, and a day of
    /// the old zone's last offset is exact.
    fn estimated_start(
        &self,
        day: NaiveDate,
        (floor, floor_start): (NaiveDate, DateTime<Utc>),
    ) -> Option<DateTime<Utc>> {
        floor_start.checked_sub_signed(Duration::days((floor - day).num_days()))
    }

    /// First instant of `day`: exact from the floor on, estimated before it.
    pub fn day_start(&self, day: NaiveDate) -> Option<DateTime<Utc>> {
        match self.floor {
            Some(floor) if day < floor.0 => self.estimated_start(day, floor),
            _ => self.history.day_start(day),
        }
    }

    /// Instants that surely hold the whole day: exact from the floor on;
    /// before it, the estimate widened by the largest offset spread and
    /// capped at the floor's start (for pruning and margins only).
    pub fn day_window(&self, day: NaiveDate) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        match self.floor {
            Some(floor) if day < floor.0 => {
                let spread = Duration::hours(MAX_OFFSET_SPREAD_HOURS);
                let start = self.estimated_start(day, floor)? - spread;
                let end = (self.estimated_start(day.succ_opt()?, floor)? + spread).min(floor.1);
                Some((start, end))
            }
            _ => Some((self.day_start(day)?, self.day_start(day.succ_opt()?)?)),
        }
    }
}

/// Day boundaries a series is laid on.
#[derive(Debug, Clone, Copy)]
pub enum DayBounds<'a> {
    /// The project timezone: analytic days by the history of switches.
    Project(ProjectDays<'a>),
    /// A foreign report timezone: local midnights.
    Local(Tz),
}

impl<'a> DayBounds<'a> {
    /// Project days of a history without a compact floor.
    pub fn project(history: &'a TimezoneHistory) -> Self {
        Self::Project(ProjectDays::new(history, None))
    }

    pub fn day_start(&self, day: NaiveDate) -> Option<DateTime<Utc>> {
        match self {
            Self::Project(days) => days.day_start(day),
            Self::Local(zone) => local_day_start(day, *zone),
        }
    }

    pub fn day_end(&self, day: NaiveDate) -> Option<DateTime<Utc>> {
        self.day_start(day.succ_opt()?)
    }

    /// The day's boundaries are estimates (a project day before the floor).
    pub fn is_estimated(&self, day: NaiveDate) -> bool {
        matches!(self, Self::Project(days) if days.is_pre_floor(day))
    }

    /// The date that contains `moment` («today» at `now`).
    pub fn date_at(&self, moment: DateTime<Utc>) -> NaiveDate {
        match self {
            Self::Project(days) => days.history().analytic_date_at(moment),
            Self::Local(zone) => moment.with_timezone(zone).date_naive(),
        }
    }

    /// The previous period on these boundaries (`compare=previous_period`).
    pub fn previous_period(
        &self,
        current: Period,
        now: DateTime<Utc>,
        first_analytic_date: Option<NaiveDate>,
    ) -> Option<PreviousPeriod> {
        previous_period_by(
            current,
            self.date_at(now),
            |day| self.day_start(day),
            now,
            first_analytic_date,
        )
    }
}

/// Where an hourly point lies in its day (pairing by elapsed time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HourSlot {
    /// Start of the point's day.
    pub day_start: DateTime<Utc>,
    /// The point ends at its day's end (it may be shorter than an hour).
    pub last_of_day: bool,
}

/// One point: `[start, end)` and the dates `[first_day, next_day)` it covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridPoint {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// The point contains `now` and is not closed yet.
    pub incomplete: bool,
    pub first_day: NaiveDate,
    /// Exclusive.
    pub next_day: NaiveDate,
    /// `Some` for an `hour` point.
    pub hour: Option<HourSlot>,
}

impl GridPoint {
    /// The paired point `days` earlier. `day`/`week`/`month`: dates shifted,
    /// with their own boundaries (a paired day can be longer or shorter).
    /// `hour`: by elapsed time from the paired day's start, capped at its
    /// end; the day's last point runs to the paired day's end (metrics.md
    /// «Временные ряды», консилиум 3-14).
    pub fn paired(&self, days: i64, bounds: DayBounds<'_>) -> Option<PairedPoint> {
        let first_day = shift_days(self.first_day, -days)?;
        let next_day = shift_days(self.next_day, -days)?;
        let paired_start = bounds.day_start(first_day)?;
        let paired_end = bounds.day_start(next_day)?;
        let (start, end) = match self.hour {
            None => (paired_start, paired_end),
            Some(slot) => {
                let elapsed = self.start - slot.day_start;
                let start = (paired_start + elapsed).min(paired_end);
                let end = if slot.last_of_day {
                    paired_end
                } else {
                    (paired_start + elapsed + Duration::hours(1)).min(paired_end)
                };
                (start, end)
            }
        };
        Some(PairedPoint {
            start,
            end,
            first_day,
            next_day,
        })
    }
}

/// The paired point of the previous period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairedPoint {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub first_day: NaiveDate,
    pub next_day: NaiveDate,
}

/// Points of a series over `period` up to the point that contains `now`.
/// `hour`: 60 minutes from the day's start, the last one cut by the day's
/// end, a skipped date one zero-length point. `None` when a boundary does
/// not exist.
pub fn series_grid(
    period: Period,
    interval: SeriesInterval,
    bounds: DayBounds<'_>,
    now: DateTime<Utc>,
) -> Option<Vec<GridPoint>> {
    if interval == SeriesInterval::Hour {
        return hour_grid(period, bounds, now);
    }
    let after_period = period.to.succ_opt()?;
    let mut points = Vec::new();
    let mut day = period.from;
    let mut cursor = bounds.day_start(day)?;
    while day <= period.to && cursor <= now {
        let next_day = interval.next_calendar(day)?.min(after_period);
        let following = bounds.day_start(next_day)?;
        points.push(GridPoint {
            start: cursor,
            end: following,
            incomplete: cursor <= now && now < following,
            first_day: day,
            next_day,
            hour: None,
        });
        cursor = following;
        day = next_day;
    }
    Some(points)
}

fn hour_grid(period: Period, bounds: DayBounds<'_>, now: DateTime<Utc>) -> Option<Vec<GridPoint>> {
    let mut points = Vec::new();
    let mut day = period.from;
    let mut day_start = bounds.day_start(day)?;
    let mut cursor = day_start;
    while day <= period.to && cursor <= now {
        let next_day = day.succ_opt()?;
        let day_end = bounds.day_start(next_day)?;
        let following = (cursor + Duration::hours(1)).min(day_end);
        let last_of_day = following == day_end;
        points.push(GridPoint {
            start: cursor,
            end: following,
            incomplete: cursor <= now && now < following,
            first_day: day,
            next_day,
            hour: Some(HourSlot {
                day_start,
                last_of_day,
            }),
        });
        cursor = following;
        if last_of_day {
            day = next_day;
            day_start = day_end;
        }
    }
    Some(points)
}
