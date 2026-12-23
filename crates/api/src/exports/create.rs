//! `createExport` (4-06 S9): the body is checked only after the object and
//! project-state checks (check order of the contract: a foreign project is
//! 404 whatever the body), inside the storage transaction that writes the
//! row, so the zone, the floors and the clock are the ones the row is
//! written under. The stored `request` is canonical: a timezone alias becomes its
//! zone and the datasets keep the contract's order, so a repeat of a
//! running job compares equal.
use super::{read::Call, views};
use crate::{
    dto,
    error::ApiError,
    reports::{first_disallowed_filter, reject_to_api, staging_raw_floor},
};
use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{Days, Months, NaiveDate};
use chrono_tz::Tz;
use metrilark_control::project::canonical_timezone;
use metrilark_query::{
    HiddenPropertyKeys, ReportFilter, ReportReject,
    period::{Period, check_agg_floor, check_raw_floor, local_today},
    prop_key_from_filter,
    slo::{filters_require_raw, foreign_breakdown},
    staging_report_raw_floor,
};
use metrilark_storage::export::ExportProject;
use serde::Deserialize;
use serde_json::{Value, json};

pub const OPERATION: &str = "createExport";
/// `to` must be earlier than `from` + 13 calendar months (4-06, S-6).
const MAX_MONTHS: u32 = 13;
/// `ExportRequest.filters.maxItems`.
const MAX_FILTERS: usize = 10;
/// `FilterExpression` length bounds.
const FILTER_CHARS: std::ops::RangeInclusive<usize> = 5..=600;
/// `ExportRequest.datasets` items, in the contract's order.
const DATASETS: [&str; 4] = ["overview", "timeseries_day", "breakdowns", "goals"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    environment: String,
    from: String,
    to: String,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    filters: Vec<String>,
    datasets: Vec<String>,
}

/// The body after the checks that need no project.
struct Draft {
    environment: &'static str,
    period: Period,
    /// Canonical; None takes the project's zone.
    timezone: Option<&'static str>,
    filters: Vec<String>,
    datasets: Vec<&'static str>,
}

pub(super) async fn create(call: &Call<'_>, path: &str, body: &[u8]) -> Result<Response, ApiError> {
    let project = path
        .split('/')
        .nth(6)
        .and_then(|raw| dto::parse_id("prj", raw))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found"))?;
    let draft = dto::parse(body).and_then(draft);
    let disallowed = match &draft {
        Ok(draft) => disallowed_filter(call, project, &draft.filters).await?,
        Err(_) => None,
    };
    // A staging export's raw floor includes the staging floor, read from
    // ClickHouse before the job's transaction (4-07 S20). An API without a
    // report ClickHouse cannot run the job at all (it reads through the
    // reports, which apply the floor again), so only there the project's
    // floor alone is checked here. A failed read is 503, raised inside the
    // transaction after the project checks (404/409 whatever ClickHouse does)
    // and the body's shape errors, but before the period and filter 422s,
    // which need the floor.
    let staging = match &draft {
        Ok(draft) if draft.environment == "staging" && call.app.query_ch.is_some() => {
            staging_raw_floor(call.app, call.organization).await
        }
        _ => Ok(None),
    };
    let created = call
        .app
        .auth
        .exports()
        .create_export(
            &call.session.digest,
            call.rule,
            call.organization,
            project,
            move |facts| {
                let draft = draft?;
                let request = canonical(&draft, &with_staging_floor(facts, staging?))?;
                match disallowed {
                    Some(index) => Err(reject_to_api(ReportReject::filter_not_allowed(format!(
                        "/filters/{index}"
                    )))),
                    None => Ok(request),
                }
            },
        )
        .await?;
    let location = format!(
        "/api/v1/orgs/{}/exports/{}",
        dto::typeid("org", call.organization),
        dto::typeid("exp", created.view.id)
    );
    let mut response = (StatusCode::ACCEPTED, Json(views::job(&created.view))).into_response();
    let location = HeaderValue::from_str(&location)
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"))?;
    response.headers_mut().insert(header::LOCATION, location);
    Ok(response)
}

/// The registry check of the reports (`filter_not_allowed`): a `prop:` key
/// that is deleted, held, excluded by cardinality, denied or a probable
/// identifier. Read before the job's transaction with the reports' own
/// queries, and refused inside it after the period checks, the order of
/// `ReportError`; the job re-checks the keys when it starts (S11).
async fn disallowed_filter(
    call: &Call<'_>,
    project: uuid::Uuid,
    filters: &[String],
) -> Result<Option<usize>, ApiError> {
    if filters
        .iter()
        .all(|filter| prop_key_from_filter(filter).is_none())
    {
        return Ok(None);
    }
    let repository = call.app.auth.projects();
    let digest = &call.session.digest;
    let hidden: HiddenPropertyKeys = repository
        .hidden_property_keys(digest, call.rule, call.organization, project)
        .await
        .map_err(ApiError::from)?
        .into_iter()
        .collect();
    first_disallowed_filter(
        &repository,
        digest.into(),
        call.rule,
        call.organization,
        project,
        filters,
        &hidden,
    )
    .await
}

/// Shape, formats and the allow-list. An unsupported timezone is refused
/// without repeating it (decision 0-27).
fn draft(body: Body) -> Result<Draft, ApiError> {
    let environment = match body.environment.as_str() {
        "production" => "production",
        "staging" => "staging",
        _ => return Err(ApiError::field("/environment", "invalid_format")),
    };
    let from = date(&body.from, "/from")?;
    let to = date(&body.to, "/to")?;
    let timezone = body
        .timezone
        .as_deref()
        .map(|raw| {
            canonical_timezone(raw)
                .map_err(|_| ApiError::field("/timezone", "timezone_unsupported"))
        })
        .transpose()?;
    if body.filters.len() > MAX_FILTERS {
        return Err(ApiError::field("/filters", "too_long"));
    }
    if let Some(index) = body
        .filters
        .iter()
        .position(|filter| !FILTER_CHARS.contains(&filter.chars().count()))
    {
        return Err(ApiError::field_owned(
            format!("/filters/{index}"),
            "invalid_format",
        ));
    }
    ReportFilter::parse(&body.filters).map_err(|invalid| {
        ApiError::field_owned(format!("/filters/{}", invalid.index), "invalid_format")
    })?;
    Ok(Draft {
        environment,
        period: Period { from, to },
        timezone,
        filters: body.filters,
        datasets: datasets(&body.datasets)?,
    })
}

fn date(raw: &str, path: &'static str) -> Result<NaiveDate, ApiError> {
    // `format: date` is exactly `YYYY-MM-DD`.
    let parsed = NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok();
    parsed
        .filter(|date| date.format("%Y-%m-%d").to_string() == raw)
        .ok_or_else(|| ApiError::field(path, "invalid_format"))
}

/// At least one, no repeats, each from the enum; stored in the enum's order.
fn datasets(requested: &[String]) -> Result<Vec<&'static str>, ApiError> {
    let unique: std::collections::BTreeSet<&str> = requested.iter().map(String::as_str).collect();
    if requested.is_empty() || unique.len() != requested.len() {
        return Err(ApiError::field("/datasets", "invalid_format"));
    }
    if unique.iter().any(|name| !DATASETS.contains(name)) {
        return Err(ApiError::field("/datasets", "invalid_format"));
    }
    Ok(DATASETS
        .into_iter()
        .filter(|name| unique.contains(name))
        .collect())
}

/// The project as a staging export sees it: raw retained from the later
/// of its floor and the staging floor (`None` for production).
fn with_staging_floor(project: &ExportProject, staging: Option<NaiveDate>) -> ExportProject {
    ExportProject {
        raw_floor_date: staging_report_raw_floor(project.raw_floor_date, staging),
        ..project.clone()
    }
}

/// The checks against the project, in the order of `ReportError`: period
/// rules, 13 months, `history_not_retained`, then `raw_not_retained` for an
/// export whose files read raw (ADR-0006 п. 7: filters beyond aggregates,
/// goal conversions, breakdowns in a foreign zone).
fn canonical(draft: &Draft, project: &ExportProject) -> Result<Value, ApiError> {
    let project_zone = canonical_timezone(&project.timezone).unwrap_or(project.timezone.as_str());
    let zone_name = draft.timezone.unwrap_or(project_zone);
    let zone: Tz = zone_name
        .parse()
        .map_err(|_| ApiError::field("/timezone", "timezone_unsupported"))?;
    let Period { from, to } = draft.period;
    if from > to {
        return Err(ApiError::field("/from", "from_after_to"));
    }
    if from > local_today(project.now, zone) {
        return Err(ApiError::field("/from", "period_in_future"));
    }
    if let Some(allowed_from) = longest_from(from, to) {
        return Err(reject_to_api(ReportReject::range_too_large(
            allowed_from,
            to,
        )));
    }
    check_agg_floor(draft.period, project.agg_floor_date).map_err(reject_to_api)?;
    let breakdowns = draft.datasets.contains(&"breakdowns");
    let reads_raw = filters_require_raw(&draft.filters)
        || draft.datasets.contains(&"goals")
        || foreign_breakdown(breakdowns, zone_name == project_zone);
    if reads_raw {
        check_raw_floor(draft.period, project.raw_floor_date).map_err(reject_to_api)?;
    }
    let mut request = json!({
        "environment": draft.environment,
        "from": from.to_string(),
        "to": to.to_string(),
        "timezone": zone_name,
        "datasets": draft.datasets,
    });
    if !draft.filters.is_empty() {
        request["filters"] = json!(draft.filters);
    }
    Ok(request)
}

/// None when `to` is earlier than `from` + 13 months; otherwise the first
/// day of the longest allowed period that ends on `to`.
fn longest_from(from: NaiveDate, to: NaiveDate) -> Option<NaiveDate> {
    if to < plus_months(from)? {
        return None;
    }
    // Adding months clamps to the month's end (Jan 29 + 13 months is the
    // next Feb 28), so a start right after `to` − 13 months may still be
    // too long; at most three more days settle it.
    let mut start = to
        .checked_sub_months(Months::new(MAX_MONTHS))?
        .checked_add_days(Days::new(1))?;
    while plus_months(start)? <= to {
        start = start.succ_opt()?;
    }
    Some(start)
}

fn plus_months(day: NaiveDate) -> Option<NaiveDate> {
    day.checked_add_months(Months::new(MAX_MONTHS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("date")
    }

    fn body(value: Value) -> Result<Draft, ApiError> {
        draft(serde_json::from_value(value).expect("body"))
    }

    fn project() -> ExportProject {
        ExportProject {
            timezone: "Europe/Kiev".into(),
            agg_floor_date: None,
            raw_floor_date: None,
            now: Utc.with_ymd_and_hms(2027, 6, 1, 12, 0, 0).unwrap(),
        }
    }

    #[test]
    fn thirteen_months_end_before_the_same_day() {
        assert_eq!(longest_from(day("2026-01-15"), day("2027-02-14")), None);
        assert_eq!(
            longest_from(day("2026-01-15"), day("2027-02-15")),
            Some(day("2026-01-16"))
        );
        // The allowed start itself always passes.
        for to in ["2027-03-31", "2027-02-28", "2028-02-29", "2027-01-31"] {
            let allowed = longest_from(day("2020-01-01"), day(to)).expect("too long");
            assert_eq!(longest_from(allowed, day(to)), None, "{to}");
            let before = allowed.pred_opt().expect("day");
            assert!(longest_from(before, day(to)).is_some(), "{to}");
        }
    }

    #[test]
    fn the_request_is_canonical() {
        let draft = body(json!({
            "environment": "production", "from": "2027-05-01", "to": "2027-05-31",
            "datasets": ["goals", "overview"]
        }))
        .expect("draft");
        let request = canonical(&draft, &project()).expect("request");
        assert_eq!(
            request["timezone"], "Europe/Kyiv",
            "the project zone, canonical"
        );
        assert_eq!(request["datasets"], json!(["overview", "goals"]));
        assert!(request.get("filters").is_none());
    }

    #[test]
    fn body_shape_errors_name_the_field() {
        let base = json!({"environment": "production", "from": "2027-05-01", "to": "2027-05-31", "datasets": ["overview"]});
        let cases = [
            ("environment", json!("prod"), "/environment"),
            ("from", json!("2027-5-1"), "/from"),
            ("datasets", json!([]), "/datasets"),
            ("datasets", json!(["overview", "overview"]), "/datasets"),
            ("datasets", json!(["events"]), "/datasets"),
            ("filters", json!(["path:is:"]), "/filters/0"),
        ];
        for (key, value, path) in cases {
            let mut wrong = base.clone();
            wrong[key] = value;
            let error = body(wrong).err().expect("refused");
            assert_eq!(error.code, "validation_failed", "{key}");
            assert_eq!(error.details.expect("details")["fields"][0]["path"], path);
        }
    }

    #[test]
    fn the_history_floor_is_inclusive_and_absent_for_a_new_project() {
        let request = |from: &str, to: &str| {
            body(json!({"environment": "production", "from": from, "to": to, "datasets": ["overview"]})).expect("draft")
        };
        let mut facts = project();
        facts.agg_floor_date = Some(day("2027-01-01"));
        assert!(
            canonical(&request("2027-01-01", "2027-05-31"), &facts).is_ok(),
            "exactly at the floor"
        );
        let refused = canonical(&request("2026-12-31", "2027-05-31"), &facts)
            .expect_err("a day before the floor");
        assert_eq!(refused.code, "history_not_retained");
        // A new project has no aggregates yet: the contract has no check (NULL).
        facts.agg_floor_date = None;
        assert!(canonical(&request("2000-01-01", "2000-02-01"), &facts).is_ok());
    }

    #[test]
    fn floors_and_period_refusals() {
        let mut facts = project();
        facts.agg_floor_date = Some(day("2027-01-01"));
        facts.raw_floor_date = Some(day("2027-04-01"));
        let refuse = |value: Value, facts: &ExportProject| {
            canonical(&body(value).expect("draft"), facts).expect_err("refused")
        };
        let early = json!({"environment": "staging", "from": "2026-12-01", "to": "2027-05-31", "datasets": ["overview"]});
        let error = refuse(early, &facts);
        assert_eq!(error.code, "history_not_retained");
        let goals = json!({"environment": "staging", "from": "2027-03-01", "to": "2027-05-31", "datasets": ["goals"]});
        assert_eq!(refuse(goals, &facts).code, "raw_not_retained");
        let aggregates = json!({"environment": "staging", "from": "2027-03-01", "to": "2027-05-31", "datasets": ["overview", "breakdowns"]});
        assert!(canonical(&body(aggregates).expect("draft"), &facts).is_ok());
        let foreign = json!({"environment": "staging", "from": "2027-03-01", "to": "2027-05-31", "timezone": "Etc/UTC", "datasets": ["breakdowns"]});
        assert_eq!(refuse(foreign, &facts).code, "raw_not_retained");
        let future = json!({"environment": "staging", "from": "2027-06-02", "to": "2027-06-03", "datasets": ["overview"]});
        let error = refuse(future, &facts);
        assert_eq!(
            error.details.expect("details")["fields"][0]["code"],
            "period_in_future"
        );
        let reversed = json!({"environment": "staging", "from": "2027-05-02", "to": "2027-05-01", "datasets": ["overview"]});
        let error = refuse(reversed, &facts);
        assert_eq!(
            error.details.expect("details")["fields"][0]["code"],
            "from_after_to"
        );
    }
}
