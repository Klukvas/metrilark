//! 3-10 S10c: a series reads its data gaps around the period, widened to a
//! fixed point, as realtime does (S6-8).
//!
//! Project in UTC, `now` = 12.11 10:00Z, the built days 10.11 and 11.11
//! (two pageviews each). Gaps of production:
//!
//! * A `journal_new_epoch` [9.11 00:00, 9.11 06:00) — touches only B;
//! * B `journal_new_epoch` [9.11 06:00, 10.11 12:00) — reaches the period;
//! * C `restore_backup_older_than_replay` [10.11 12:00, 11.11 00:00);
//! * D `journal_new_epoch` [1.11, 2.11) — far from the period.
//!
//! A and B merge into one gap from 9.11 00:00 although A does not touch
//! the period; B and C cover 10.11 together but stay two rows; D is not
//! listed; 11.11 is counted.
//!
//! Review S10c: a gap run reaching only the far edge (start) of the previous
//! period is read and listed with `in_comparison`; a reason this build does
//! not know refuses every report that reads gaps with 500 and no data.
use super::timeseries::write_three_days;
use super::{
    Fixture, app_with_optional_live_ch, breakdown_path, create_funnel, funnel_report_path,
    goals_path, json_response, overview_path, psql_scalar, seed,
};
use crate::{dto, http};
use axum::http::{Method, StatusCode};
use chrono::{TimeZone, Utc};
use metrilark_query::set_clock;
use serde_json::{Value, json};

fn series(fixture: &Fixture, query: &str) -> String {
    format!(
        "/api/v1/orgs/{}/projects/{}/reports/timeseries?environment=production&{query}",
        fixture.home_org, fixture.project
    )
}

fn seed_gap(fixture: &Fixture, from: &str, to: &str, reason: &str) {
    let project = dto::parse_id("prj", &fixture.project).expect("project");
    psql_scalar(
        &format!(
            "INSERT INTO public.data_gaps (project_id, environment_id, from_ts, to_ts, reason) \
             SELECT '{project}', e.id, '{from}', '{to}', '{reason}' FROM public.environment e \
             WHERE e.project_id = '{project}' AND e.kind = 'production' RETURNING id"
        ),
        "postgres",
    );
}

#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn timeseries_gaps_are_read_around_the_period() {
    let (app, live) = app_with_optional_live_ch();
    assert!(
        live,
        "live CH required: METRILARK__CLICKHOUSE_QUERY__* must point at compose query_ro"
    );
    let fixture = seed(&app);
    write_three_days(&fixture).await;
    seed_gap(
        &fixture,
        "2026-11-09T00:00:00Z",
        "2026-11-09T06:00:00Z",
        "journal_new_epoch",
    );
    seed_gap(
        &fixture,
        "2026-11-09T06:00:00Z",
        "2026-11-10T12:00:00Z",
        "journal_new_epoch",
    );
    seed_gap(
        &fixture,
        "2026-11-10T12:00:00Z",
        "2026-11-11T00:00:00Z",
        "restore_backup_older_than_replay",
    );
    seed_gap(
        &fixture,
        "2026-11-01T00:00:00Z",
        "2026-11-02T00:00:00Z",
        "journal_new_epoch",
    );
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 12, 10, 0, 0).unwrap()));

    let path = format!(
        "/api/v1/orgs/{}/projects/{}/reports/timeseries?environment=production\
         &from=2026-11-10&to=2026-11-11&metric=pageviews",
        fixture.home_org, fixture.project
    );
    let (status, body, _) = json_response(&router, Method::GET, &path, &fixture.viewer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data_gaps"],
        json!([
            {"from": "2026-11-09T00:00:00Z", "to": "2026-11-10T12:00:00Z", "reason": "journal_new_epoch"},
            {"from": "2026-11-10T12:00:00Z", "to": "2026-11-11T00:00:00Z", "reason": "restore_backup_older_than_replay"},
        ]),
        "{body}"
    );
    let points = body["data"]["timeseries"]["points"]
        .as_array()
        .expect("points");
    let first: &Value = &points[0];
    assert!(first["value"].is_null(), "10.11 is covered: {body}");
    assert_eq!(first["reason"], "data_unavailable", "{body}");
    assert_eq!(points[1]["value"], 2, "11.11 is counted: {body}");
    set_clock(None);
}

/// The previous period of 11.11 is 10.11; the run [9.11 00:00, 9.11 12:00)
/// + [9.11 12:00, 10.11 02:00) touches only its start.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn timeseries_gaps_reach_the_far_edge_of_the_previous_period() {
    let (app, live) = app_with_optional_live_ch();
    assert!(live, "live CH required");
    let fixture = seed(&app);
    write_three_days(&fixture).await;
    seed_gap(
        &fixture,
        "2026-11-09T00:00:00Z",
        "2026-11-09T12:00:00Z",
        "journal_new_epoch",
    );
    seed_gap(
        &fixture,
        "2026-11-09T12:00:00Z",
        "2026-11-10T02:00:00Z",
        "journal_new_epoch",
    );
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 12, 10, 0, 0).unwrap()));
    let path = series(
        &fixture,
        "from=2026-11-11&to=2026-11-11&metric=pageviews&compare=previous_period",
    );
    let (status, body, _) = json_response(&router, Method::GET, &path, &fixture.viewer).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data_gaps"],
        json!([{
            "from": "2026-11-09T00:00:00Z",
            "to": "2026-11-10T02:00:00Z",
            "reason": "journal_new_epoch",
            "in_comparison": true,
        }]),
        "{body}"
    );
    let point = &body["data"]["timeseries"]["points"][0];
    assert_eq!(point["value"], 2, "{body}");
    assert_eq!(
        point["previous"], 2,
        "10.11 is only partly in the gap: {body}"
    );
    set_clock(None);
}

/// Restores `data_gaps`' reason check after the unknown-reason case, even
/// when an assertion fails.
struct ReasonCheckRelaxed;

const REASONS: &str = "'restore_backup_older_than_replay','journal_new_epoch'";

impl ReasonCheckRelaxed {
    /// A newer schema's reason, as an N-1 binary would see it (compat):
    /// the check is widened for one row of this fixture.
    fn insert(fixture: &Fixture) -> Self {
        let project = dto::parse_id("prj", &fixture.project).expect("project");
        psql_scalar(
            &format!(
                "BEGIN; \
                 ALTER TABLE public.data_gaps DROP CONSTRAINT data_gaps_reason_check; \
                 ALTER TABLE public.data_gaps ADD CONSTRAINT data_gaps_reason_check \
                   CHECK (reason IN ({REASONS},'from_a_newer_build')) NOT VALID; \
                 INSERT INTO public.data_gaps (project_id, environment_id, from_ts, to_ts, reason) \
                   SELECT '{project}', e.id, '2026-11-11T01:00:00Z', '2026-11-11T02:00:00Z', \
                   'from_a_newer_build' FROM public.environment e \
                   WHERE e.project_id = '{project}' AND e.kind = 'production'; \
                 COMMIT;"
            ),
            "postgres",
        );
        Self
    }
}

impl Drop for ReasonCheckRelaxed {
    fn drop(&mut self) {
        psql_scalar(
            &format!(
                "BEGIN; \
                 DELETE FROM public.data_gaps WHERE reason = 'from_a_newer_build'; \
                 ALTER TABLE public.data_gaps DROP CONSTRAINT data_gaps_reason_check; \
                 ALTER TABLE public.data_gaps ADD CONSTRAINT data_gaps_reason_check \
                   CHECK (reason IN ({REASONS})); \
                 COMMIT;"
            ),
            "postgres",
        );
    }
}

/// Every report that reads gaps refuses one it cannot read (S10c): the
/// series, overview, breakdown, goals and funnel.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles, psql, and live ClickHouse"]
async fn reports_with_an_unknown_gap_reason_are_refused() {
    let (app, live) = app_with_optional_live_ch();
    assert!(live, "live CH required");
    let fixture = seed(&app);
    write_three_days(&fixture).await;
    let (router, _) = http::router(app);
    set_clock(Some(Utc.with_ymd_and_hms(2026, 11, 12, 10, 0, 0).unwrap()));
    let funnel = create_funnel(&router, &fixture).await;
    let (org, project) = (&fixture.home_org, &fixture.project);
    let query = "environment=production&from=2026-11-10&to=2026-11-11";
    let reports = [
        series(&fixture, "from=2026-11-10&to=2026-11-11&metric=pageviews"),
        overview_path(org, project, query),
        breakdown_path(org, project, "path", query),
        goals_path(org, project, query),
        funnel_report_path(org, project, &funnel, query),
    ];
    let relaxed = ReasonCheckRelaxed::insert(&fixture);
    let mut answers = Vec::new();
    for path in &reports {
        let (status, body, _) = json_response(&router, Method::GET, path, &fixture.viewer).await;
        answers.push((path, status, body));
    }
    drop(relaxed);
    set_clock(None);
    for (path, status, body) in answers {
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{path}: {body}");
        assert_eq!(body["code"], "internal_error", "{path}: {body}");
        assert!(body.get("data").is_none(), "{path}: no data: {body}");
    }
}
