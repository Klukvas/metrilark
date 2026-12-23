//! Day boundaries of a report (metrics.md «Периоды и timezone», «Разрывы
//! данных», «Сравнение периодов»).
//!
//! In the project timezone a day D runs from the start of D in the zone in
//! force on D, by the timezone history, to the start of D + 1; a day before
//! `timezone_floor_date` is read by its stored `analytic_date`, its instants
//! being estimates (coordinator decision 2026-12-09). These are the
//! boundaries a series lays its points on ([`DayBounds`], [`ProjectDays`]),
//! so overview, breakdown and goals take their actual intervals, the cut of
//! a partial day, the previous period and freshness from the same place.
//! In a foreign report timezone a day is a local day of that zone.

use crate::compare::PreviousPeriod;
use crate::comparison::comparison_error;
use crate::freshness::{Freshness, freshness_with_history};
use crate::gaps::Interval;
use crate::period::{Period, shift_days};
use crate::request::ReportRequest;
use crate::routing::MatchingDayCut;
use crate::timeseries::{DayBounds, ProjectDays};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use metrilark_ingestion::time::{TimezoneHistory, local_day_start};
use serde_json::Value;

/// The project's timezone history and compact floor, owned, with the
/// report's zone when it differs from the project's.
#[derive(Debug, Clone)]
pub struct ReportDays {
    history: TimezoneHistory,
    /// `(timezone_floor_date, timezone_floor_day_start)`.
    floor: Option<(NaiveDate, DateTime<Utc>)>,
    /// `None` in the project timezone.
    foreign: Option<Tz>,
}

impl ReportDays {
    pub fn new(
        req: &ReportRequest,
        history: TimezoneHistory,
        floor: Option<(NaiveDate, DateTime<Utc>)>,
    ) -> Self {
        Self {
            history,
            floor,
            foreign: (!req.matches_project_timezone).then_some(req.report_tz),
        }
    }

    /// The report's zone differs from the project's.
    pub fn is_foreign(&self) -> bool {
        self.foreign.is_some()
    }

    /// The project's analytic days, whatever the report's zone: raw and
    /// aggregates are stored by them.
    pub fn project_days(&self) -> ProjectDays<'_> {
        ProjectDays::new(&self.history, self.floor)
    }

    /// `raw_floor_date` in report dates: the first report date whose day
    /// lies wholly in retained raw. In the project timezone the floor
    /// itself; in a foreign zone a report day that starts before the
    /// floor's analytic day takes events of the analytic day before it,
    /// whose raw is gone, so the floor moves to the next report date unless
    /// the analytic day starts exactly at a local midnight (review S10b).
    /// The report and `getRangeEstimate` refuse by it alike.
    pub fn report_raw_floor(&self, raw_floor: Option<NaiveDate>) -> Option<NaiveDate> {
        let (Some(zone), Some(floor)) = (self.foreign, raw_floor) else {
            return raw_floor;
        };
        let Some(start) = self.project_days().day_start(floor) else {
            return raw_floor;
        };
        let local = start.with_timezone(&zone).date_naive();
        if local_day_start(local, zone) == Some(start) {
            Some(local)
        } else {
            local.succ_opt().or(raw_floor)
        }
    }

    /// The report's days.
    pub fn bounds(&self) -> DayBounds<'_> {
        match self.foreign {
            Some(zone) => DayBounds::Local(zone),
            None => DayBounds::Project(self.project_days()),
        }
    }
}

impl DayBounds<'_> {
    /// Actual interval of a period: from the start of its first day to
    /// min(end of its last day, `until`, `now`). `None` when a boundary does
    /// not exist.
    pub fn actual_interval(
        &self,
        period: Period,
        until: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Option<Interval> {
        let start = self.day_start(period.from)?;
        let end = self.day_end(period.to)?;
        let end = until.map_or(end, |cut| cut.min(end)).min(now);
        Some(Interval { start, end })
    }

    /// Actual interval of the previous period; none without a comparison
    /// or with an incomplete baseline (nothing of it is read).
    pub fn comparison_interval(
        &self,
        previous: Option<&PreviousPeriod>,
        now: DateTime<Utc>,
    ) -> Option<Interval> {
        previous
            .filter(|p| !p.incomplete_baseline)
            .and_then(|p| self.actual_interval(p.period, p.until, now))
    }

    /// Whether `until` or «today» makes `day` partial, and its exclusive
    /// cut on `accepted_at`: `until` on the day that holds it, `now` on
    /// today when there is no `until`.
    pub fn day_cut(
        &self,
        day: NaiveDate,
        until: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> MatchingDayCut {
        let until_cuts = until.is_some_and(|cut| self.date_at(cut) == day);
        let today_cuts = until.is_none() && self.date_at(now) == day;
        MatchingDayCut {
            partial: until_cuts || today_cuts,
            cut: if until_cuts {
                until
            } else {
                today_cuts.then_some(now)
            },
        }
    }

    /// The date `until` falls on, if any.
    pub fn until_day(&self, until: Option<DateTime<Utc>>) -> Option<NaiveDate> {
        until.map(|cut| self.date_at(cut))
    }

    /// The period includes «today».
    pub fn includes_today(&self, period: Period, now: DateTime<Utc>) -> bool {
        let today = self.date_at(now);
        period.from <= today && today <= period.to
    }

    /// `freshness`: the period is closed when the watermark passed the end
    /// of its day `to` (before the timezone floor, the widest window of
    /// that day) and today is not in it.
    pub fn freshness(
        &self,
        processed_until: DateTime<Utc>,
        period: Period,
        now: DateTime<Utc>,
    ) -> Freshness {
        let days = match self {
            Self::Local(zone) => {
                return freshness_with_history(processed_until, period, *zone, now, None);
            }
            Self::Project(days) => days,
        };
        let incomplete = self.includes_today(period, now);
        let closed = days
            .day_window(period.to)
            .is_some_and(|(_, end)| processed_until >= end);
        Freshness {
            processed_until,
            is_complete: closed && !incomplete,
            current_interval_incomplete: incomplete,
        }
    }

    /// Why the previous side is not read, known before any read: its
    /// aggregates are gone, or its paired «today» lies before the timezone
    /// floor — the comparison block of `errors[]` (`history_not_retained`).
    pub fn previous_history_refusal(
        &self,
        previous: &PreviousPeriod,
        period: Period,
        now: DateTime<Utc>,
        agg_floor: Option<NaiveDate>,
    ) -> Option<Value> {
        if previous.incomplete_baseline {
            return None;
        }
        if agg_floor.is_some_and(|floor| previous.period.from < floor) {
            return Some(comparison_error(
                "history_not_retained",
                "Previous period starts before retained aggregates",
            ));
        }
        self.paired_today_estimated(previous, period, now).then(|| {
            comparison_error(
                "history_not_retained",
                "Paired day is before the retained timezone history",
            )
        })
    }

    /// The previous period's paired «today» lies before the timezone floor:
    /// its cut `until` needs that day's start in a zone the control plane no
    /// longer keeps, so the comparison is refused (`history_not_retained`)
    /// rather than cut at a guess.
    pub fn paired_today_estimated(
        &self,
        previous: &PreviousPeriod,
        period: Period,
        now: DateTime<Utc>,
    ) -> bool {
        previous.until.is_some()
            && shift_days(self.date_at(now), -period.day_count())
                .is_some_and(|day| self.is_estimated(day))
    }
}
