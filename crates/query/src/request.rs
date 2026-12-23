//! Shared report query validation for overview / breakdown (S1).

use crate::compare::CompareMode;
use crate::error::ReportReject;
use crate::period::{Period, parse_date, parse_tz, validate_period};
use crate::timezone::{resolve_report_timezone, timezone_matches_project};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportRequest {
    pub period: Period,
    pub report_timezone: &'static str,
    pub report_tz: Tz,
    pub matches_project_timezone: bool,
    pub compare: CompareMode,
    pub now: DateTime<Utc>,
}

/// Inputs already extracted from the HTTP query string.
#[derive(Debug, Clone, Copy)]
pub struct ReportQuery<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub timezone: Option<&'a str>,
    pub compare: Option<&'a str>,
    pub project_timezone: &'a str,
    pub now: DateTime<Utc>,
}

pub fn validate_report_query(q: ReportQuery<'_>) -> Result<ReportRequest, ReportReject> {
    let report_timezone = resolve_report_timezone(q.timezone, q.project_timezone)?;
    let report_tz = parse_tz(report_timezone)?;
    let from = parse_date(q.from, "query.from")?;
    let to = parse_date(q.to, "query.to")?;
    let period = validate_period(from, to, report_tz, q.now)?;
    let compare = CompareMode::parse(q.compare)?;
    Ok(ReportRequest {
        period,
        report_timezone,
        report_tz,
        matches_project_timezone: timezone_matches_project(report_timezone, q.project_timezone),
        compare,
        now: q.now,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn happy_path_canonicalizes_tz() {
        let req = validate_report_query(ReportQuery {
            from: "2026-11-01",
            to: "2026-11-10",
            timezone: Some("Europe/Kiev"),
            compare: Some("previous_period"),
            project_timezone: "Europe/Kyiv",
            now: Utc.with_ymd_and_hms(2026, 11, 11, 10, 0, 0).unwrap(),
        })
        .expect("ok");
        assert_eq!(req.report_timezone, "Europe/Kyiv");
        assert!(req.matches_project_timezone);
        assert_eq!(req.compare, CompareMode::PreviousPeriod);
    }
}
