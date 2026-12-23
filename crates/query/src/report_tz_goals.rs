//! Goal cells of a report in a foreign timezone (3-05 S6 review).
//!
//! metrics.md «Периоды и timezone»: when the report timezone differs from the
//! project's, events are grouped by the local date of `accepted_at` in the
//! report timezone, not by the stored `analytic_date`. Goal cells are
//! dimension rows, so they are read from `events_raw FINAL` over the actual
//! interval (ADR-0006 §7, «разбивки в чужой timezone»), already grouped by
//! that date. The per-event rules are F's `path` / `name` cells
//! (`metrilark_metrics::build_day`): bots and diagnostic events are left
//! out, a browser `pageview` counts as a pageview, anything else as an event.

use crate::goals::GoalDimCell;
use crate::period::Period;
use chrono::{Duration, NaiveDate};
use metrilark_metrics::{BillClass, DeviceType, SourceClass};
use std::collections::{BTreeMap, BTreeSet};

/// Days on each side of the period an analytic date can lie from the
/// report's local date of the same instant (two zones differ by under 26 h).
const ANALYTIC_DATE_SLACK_DAYS: i64 = 2;

/// Analytic dates that can carry an instant of `period`'s report-local days.
pub fn report_tz_analytic_dates(period: Period) -> Period {
    let slack = Duration::days(ANALYTIC_DATE_SLACK_DAYS);
    Period {
        from: period.from.checked_sub_signed(slack).unwrap_or(period.from),
        to: period.to.checked_add_signed(slack).unwrap_or(period.to),
    }
}

/// Events of one report-local date sharing every field a goal cell reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportDayEvents {
    pub report_date: NaiveDate,
    pub source_class: SourceClass,
    pub name: String,
    pub path: String,
    pub visitor_id: Option<u64>,
    pub device_type: DeviceType,
    pub bill_class: BillClass,
    pub events: u64,
}

impl ReportDayEvents {
    fn counts_in_metrics(&self) -> bool {
        self.device_type != DeviceType::Bot && self.bill_class != BillClass::Diagnostic
    }

    fn value(&self, dimension: &str) -> Option<&str> {
        match dimension {
            "path" => Some(&self.path),
            "name" => Some(&self.name),
            _ => None,
        }
    }

    fn is_pageview(&self) -> bool {
        self.source_class == SourceClass::PublicBrowser && self.name == "pageview"
    }
}

#[derive(Default)]
struct CellAcc {
    events: u64,
    pageviews: u64,
    visitors: BTreeSet<u64>,
    pageview_visitors: BTreeSet<u64>,
}

/// `path` or `name` cells per report date, keyed like `agg_dim_daily` goal
/// cells (`analytic_date` holds the report date). `visitor_days` counts the
/// browser visitors of the cell; in a foreign timezone the conversion is null
/// anyway (`timezone_differs_from_project`).
pub fn report_tz_goal_cells(groups: &[ReportDayEvents], dimension: &str) -> Vec<GoalDimCell> {
    let mut cells: BTreeMap<(NaiveDate, &'static str, &str), CellAcc> = BTreeMap::new();
    for group in groups.iter().filter(|g| g.counts_in_metrics()) {
        let Some(value) = group.value(dimension) else {
            continue;
        };
        let cell = cells
            .entry((group.report_date, group.source_class.as_str(), value))
            .or_default();
        if group.is_pageview() {
            cell.pageviews = cell.pageviews.saturating_add(group.events);
        } else {
            cell.events = cell.events.saturating_add(group.events);
        }
        if group.source_class == SourceClass::PublicBrowser
            && let Some(visitor) = group.visitor_id
        {
            cell.visitors.insert(visitor);
            if group.is_pageview() {
                cell.pageview_visitors.insert(visitor);
            }
        }
    }
    cells
        .into_iter()
        .map(|((report_date, source_class, value), acc)| GoalDimCell {
            analytic_date: report_date,
            source_class: source_class.to_owned(),
            value: value.to_owned(),
            events: acc.events,
            pageviews: acc.pageviews,
            visitor_days: acc.visitors.len() as u64,
            pageview_visitor_days: acc.pageview_visitors.len() as u64,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, day).expect("date")
    }

    fn group(day: u32, class: SourceClass, name: &str, visitor: Option<u64>) -> ReportDayEvents {
        ReportDayEvents {
            report_date: date(day),
            source_class: class,
            name: name.into(),
            path: "/".into(),
            visitor_id: visitor,
            device_type: DeviceType::Desktop,
            bill_class: BillClass::Billable,
            events: 1,
        }
    }

    #[test]
    fn cells_follow_report_dates_and_f_counting() {
        let groups = vec![
            group(11, SourceClass::PublicBrowser, "pageview", Some(1)),
            group(12, SourceClass::PublicBrowser, "pageview", Some(1)),
            group(12, SourceClass::PublicBrowser, "pageview", Some(2)),
            group(12, SourceClass::PublicBrowser, "signup", Some(2)),
            group(12, SourceClass::TrustedServer, "signup", None),
            ReportDayEvents {
                device_type: DeviceType::Bot,
                ..group(12, SourceClass::PublicBrowser, "pageview", Some(3))
            },
            ReportDayEvents {
                bill_class: BillClass::Diagnostic,
                ..group(12, SourceClass::PublicBrowser, "pageview", Some(4))
            },
        ];
        let paths = report_tz_goal_cells(&groups, "path");
        assert_eq!(
            paths,
            vec![
                GoalDimCell {
                    analytic_date: date(11),
                    source_class: "public_browser".into(),
                    value: "/".into(),
                    events: 0,
                    pageviews: 1,
                    visitor_days: 1,
                    pageview_visitor_days: 1,
                },
                GoalDimCell {
                    analytic_date: date(12),
                    source_class: "public_browser".into(),
                    value: "/".into(),
                    events: 1,
                    pageviews: 2,
                    visitor_days: 2,
                    pageview_visitor_days: 2,
                },
                GoalDimCell {
                    analytic_date: date(12),
                    source_class: "trusted_server".into(),
                    value: "/".into(),
                    events: 1,
                    pageviews: 0,
                    visitor_days: 0,
                    pageview_visitor_days: 0,
                },
            ]
        );
        let names = report_tz_goal_cells(&groups, "name");
        let signup: Vec<_> = names.iter().filter(|c| c.value == "signup").collect();
        assert_eq!(signup.len(), 2);
        assert!(signup.iter().all(|c| c.events == 1 && c.pageviews == 0));
        assert!(report_tz_goal_cells(&groups, "browser").is_empty());
    }
}
