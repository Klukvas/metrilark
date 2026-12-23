//! Report timezone resolution against `config/timezones.allow`.

use crate::error::ReportReject;
use metrilark_control::project::canonical_timezone;

/// Canonical IANA name for a report timezone query parameter.
///
/// Missing / empty → use the project's canonical zone. Alias → second column of
/// the allow-list. Unknown → 422 `timezone_unsupported` on `query.timezone`.
pub fn resolve_report_timezone(
    requested: Option<&str>,
    project_timezone: &str,
) -> Result<&'static str, ReportReject> {
    let project = canonical_timezone(project_timezone).map_err(|_| {
        // Project zone itself fell out of the allow-list after a tzdata bump.
        // Callers treat this as "project differs / raw path" in later slices;
        // for resolution of an explicit query param we still need a base name.
        ReportReject::field("query.timezone", "timezone_unsupported")
    })?;
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(project),
        Some(raw) => canonical_timezone(raw)
            .map_err(|_| ReportReject::field("query.timezone", "timezone_unsupported")),
    }
}

/// Whether report and project zones match after alias canonicalization.
pub fn timezone_matches_project(report_tz: &str, project_tz: &str) -> bool {
    match (
        canonical_timezone(report_tz),
        canonical_timezone(project_tz),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_project_canonical() {
        assert_eq!(
            resolve_report_timezone(None, "Europe/Kiev").expect("ok"),
            "Europe/Kyiv"
        );
    }

    #[test]
    fn alias_query_is_canonical() {
        assert_eq!(
            resolve_report_timezone(Some("UTC"), "Europe/Kyiv").expect("ok"),
            "Etc/UTC"
        );
    }

    #[test]
    fn unsupported_query_is_422_field() {
        let err = resolve_report_timezone(Some("CET"), "Europe/Kyiv").expect_err("cet");
        assert_eq!(
            err,
            ReportReject::field("query.timezone", "timezone_unsupported")
        );
    }

    #[test]
    fn match_after_alias() {
        assert!(timezone_matches_project("Europe/Kiev", "Europe/Kyiv"));
        assert!(!timezone_matches_project("Etc/UTC", "Europe/Kyiv"));
    }
}
