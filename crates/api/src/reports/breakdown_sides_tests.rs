//! The breakdown's previous side is refused by its floors before any read
//! (S10c item 3). The ClickHouse client points at a closed port, so a read
//! answers 503: a refusal that arrives instead was decided without one.

use super::*;
use crate::reports::report_days;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, TimeZone};
use metrilark_query::{AggDayMarker, ReportQuery, SourceCursor, validate_report_query};
use metrilark_storage::clickhouse::AnalyticsHttp;
use metrilark_storage::report_ch::{RawTable, ReportEnvironment};
use std::collections::{BTreeMap, BTreeSet};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 20, 10, 0, 0)
        .single()
        .expect("valid instant")
}

fn date(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, day).expect("valid date")
}

fn context(agg_floor: Option<NaiveDate>, raw_floor: Option<NaiveDate>) -> ProjectReportContext {
    ProjectReportContext {
        agg_floor_date: agg_floor,
        raw_floor_date: raw_floor,
        generation: 1,
        first_analytic_date: Some(date(1)),
        timezone: "Etc/UTC".into(),
        timezone_next: None,
        timezone_switch_at: None,
        timezone_floor_date: None,
        timezone_floor_day_start: None,
    }
}

/// A closed week compared with the week before it (10.11–16.11 vs 3.11–9.11).
fn request(timezone: &str) -> ReportRequest {
    validate_report_query(ReportQuery {
        from: "2026-11-10",
        to: "2026-11-16",
        timezone: Some(timezone),
        compare: Some("previous_period"),
        project_timezone: "Etc/UTC",
        now: now(),
    })
    .expect("valid request")
}

/// A breakdown's reads against a ClickHouse that refuses connections.
struct Harness {
    client: AnalyticsHttp,
    hidden: BTreeSet<&'static str>,
    filter: ReportFilter,
    days: ReportDays,
}

impl Harness {
    fn new(ctx: &ProjectReportContext, req: &ReportRequest) -> Self {
        Self {
            client: AnalyticsHttp::default().with_url("http://127.0.0.1:9"),
            hidden: BTreeSet::new(),
            filter: ReportFilter::default(),
            days: report_days(ctx, req).expect("report days"),
        }
    }

    fn reads(&self) -> BreakdownReads<'_> {
        BreakdownReads {
            scope: RawScope {
                client: &self.client,
                project: uuid::Uuid::nil(),
                env_id: ReportEnvironment {
                    id: uuid::Uuid::nil(),
                    raw: RawTable::Production,
                },
                generation: 1,
                hidden: &self.hidden,
            },
            filter: &self.filter,
            dimension: "path",
            days: &self.days,
            checkpoint_stream: "api",
        }
    }
}

const NOTHING_READ: PreviousBudget = PreviousBudget {
    unavailable: false,
    current_rows: 0,
};

/// Plans the previous side; a read answers 503.
async fn plan(
    ctx: &ProjectReportContext,
    req: &ReportRequest,
) -> Result<PreviousBreakdown, StatusCode> {
    let harness = Harness::new(ctx, req);
    let previous =
        harness
            .days
            .bounds()
            .previous_period(req.period, req.now, ctx.first_analytic_date);
    harness
        .reads()
        .plan_previous(req, previous.as_ref(), ctx, NOTHING_READ)
        .await
        .map_err(|error| error.into_response().status())
}

fn refusal_code(planned: &PreviousBreakdown) -> Option<&str> {
    match planned {
        PreviousBreakdown::Refused(error) => error["code"].as_str(),
        _ => None,
    }
}

/// Aggregates gone before the previous week: refused, nothing read.
#[tokio::test]
async fn history_not_retained_refuses_the_previous_side_before_any_read() {
    let ctx = context(Some(date(5)), None);
    let planned = plan(&ctx, &request("Etc/UTC")).await.expect("no read");
    assert_eq!(refusal_code(&planned), Some("history_not_retained"));
}

/// The control: a side that needs its day markers reads them, and the
/// closed port answers 503.
#[tokio::test]
async fn a_side_within_its_floors_reads_its_markers() {
    let ctx = context(None, None);
    let error = plan(&ctx, &request("Etc/UTC")).await.err();
    assert_eq!(error, Some(StatusCode::SERVICE_UNAVAILABLE));
}

fn at(day: u32, hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, day, hour, 0, 0)
        .single()
        .expect("valid instant")
}

/// S10c item 4: a Kyiv breakdown over a UTC project reads the analytic days
/// that hold an instant of each side's report interval — Kyiv 12.11 up to
/// `now` is [11.11 22:00Z, 12.11 10:00Z), analytic 11.11 and 12.11; the
/// previous Kyiv 11.11 up to `until` is analytic 10.11 and 11.11 — not the
/// analytic day of the same date.
#[test]
fn a_foreign_side_reads_the_analytic_days_of_its_report_interval() {
    let ctx = context(None, None);
    let req = validate_report_query(ReportQuery {
        from: "2026-11-12",
        to: "2026-11-12",
        timezone: Some("Europe/Kyiv"),
        compare: Some("previous_period"),
        project_timezone: "Etc/UTC",
        now: at(12, 10),
    })
    .expect("valid request");
    let harness = Harness::new(&ctx, &req);
    let reads = harness.reads();
    let bounds = harness.days.bounds();
    let no_facts = BTreeMap::new();

    let current = bounds
        .actual_interval(req.period, None, req.now)
        .expect("current interval");
    assert_eq!((current.start, current.end), (at(11, 22), at(12, 10)));
    let plan = side_plan(&harness.days, req.period, None, &no_facts);
    let dates = reads.foreign_dates(&plan, current).expect("dates");
    assert_eq!(dates, vec![date(11), date(12)]);

    let previous = bounds
        .previous_period(req.period, req.now, ctx.first_analytic_date)
        .expect("previous period");
    let span = bounds
        .comparison_interval(Some(&previous), req.now)
        .expect("previous interval");
    assert_eq!((span.start, span.end), (at(10, 22), at(11, 10)));
    let plan = side_plan(&harness.days, previous.period, None, &no_facts);
    let dates = reads.foreign_dates(&plan, span).expect("dates");
    assert_eq!(dates, vec![date(10), date(11)]);
}

/// Kyiv 12.11 compared with Kyiv 11.11 over a UTC project, `now` 12.11
/// 10:00Z: the current side reads analytic 11.11 and 12.11, the previous
/// one 10.11 and 11.11.
fn kyiv_request() -> ReportRequest {
    validate_report_query(ReportQuery {
        from: "2026-11-12",
        to: "2026-11-12",
        timezone: Some("Europe/Kyiv"),
        compare: Some("previous_period"),
        project_timezone: "Etc/UTC",
        now: at(12, 10),
    })
    .expect("valid request")
}

/// Day markers holding `events` raw rows each.
fn facts_of(days: &[(u32, u64)]) -> BTreeMap<NaiveDate, DayFacts> {
    days.iter()
        .map(|&(day, events)| {
            let marker = AggDayMarker {
                metrics_v: 1,
                source: SourceCursor {
                    epoch: 1,
                    txid: 1,
                    seq: 1,
                },
                events,
            };
            let facts = DayFacts {
                marker: Some(marker),
                max_dirty: None,
            };
            (date(day), facts)
        })
        .collect()
}

/// Review A: the period's own day (12M rows) is within the 20M budget,
/// the analytic days a Kyiv side reads (24M) are not — 422.
#[test]
fn a_foreign_current_side_is_budgeted_over_the_days_it_reads() {
    let ctx = context(None, None);
    let req = kyiv_request();
    let harness = Harness::new(&ctx, &req);
    let facts = facts_of(&[(11, 12_000_000), (12, 12_000_000)]);
    let span = harness
        .days
        .bounds()
        .actual_interval(req.period, None, req.now)
        .expect("current interval");
    let plan = side_plan(&harness.days, req.period, None, &facts);
    let rows = harness
        .reads()
        .foreign_raw_rows(&plan, span, &facts)
        .expect("rows");
    assert_eq!(rows, 24_000_000);
    assert!(check_raw_budget(req.period, 12_000_000).is_ok());
    let refused = check_raw_budget(req.period, rows).map_err(|reject| reject.code());
    assert_eq!(refused, Err("range_too_large"));
}

/// The previous Kyiv side and its plan, over `facts`.
fn kyiv_previous(
    harness: &Harness,
    req: &ReportRequest,
    facts: &BTreeMap<NaiveDate, DayFacts>,
) -> (PeriodPlan, Option<Interval>) {
    let bounds = harness.days.bounds();
    let previous = bounds
        .previous_period(req.period, req.now, Some(date(1)))
        .expect("previous period");
    let plan = side_plan(&harness.days, previous.period, None, facts);
    (plan, bounds.comparison_interval(Some(&previous), req.now))
}

fn refused_code(refusal: Option<Value>) -> Option<String> {
    refusal.and_then(|error| error["code"].as_str().map(str::to_owned))
}

/// Review A: each side alone (13M) is within the budget, both (26M) are
/// not — the comparison is refused, the current side stays.
#[test]
fn a_foreign_previous_side_is_budgeted_with_the_current_one() {
    let ctx = context(None, None);
    let req = kyiv_request();
    let harness = Harness::new(&ctx, &req);
    let reads = harness.reads();
    let facts = facts_of(&[(10, 9_000_000), (11, 4_000_000), (12, 9_000_000)]);
    let (plan, span) = kyiv_previous(&harness, &req, &facts);
    let side = |span| ForeignPrevious {
        plan: &plan,
        facts: &facts,
        span,
        raw_floor: None,
    };
    let verdict = |current_rows, unavailable| {
        let budget = PreviousBudget {
            unavailable,
            current_rows,
        };
        reads
            .foreign_previous_refusal(&req, side(span), budget)
            .map(refused_code)
            .expect("no read")
    };
    assert_eq!(verdict(0, false), None, "13M alone");
    assert_eq!(
        verdict(13_000_000, false).as_deref(),
        Some("range_too_large")
    );
    assert_eq!(
        verdict(13_000_000, true),
        None,
        "a side under gaps is not read"
    );
}

/// Review C: a foreign previous side without an actual interval refuses
/// the comparison instead of failing the report; under gaps it is not read.
#[test]
fn a_foreign_previous_side_without_an_interval_refuses_the_comparison() {
    let ctx = context(None, None);
    let req = kyiv_request();
    let harness = Harness::new(&ctx, &req);
    let reads = harness.reads();
    let facts = facts_of(&[(10, 1), (11, 1)]);
    let (plan, _) = kyiv_previous(&harness, &req, &facts);
    let side = ForeignPrevious {
        plan: &plan,
        facts: &facts,
        span: None,
        raw_floor: None,
    };
    let refusal = reads
        .foreign_previous_refusal(&req, side, NOTHING_READ)
        .expect("not a 500")
        .expect("refused");
    assert_eq!(refusal["code"], "internal_error");
    assert_eq!(refusal["block"], "comparison");
    let covered = PreviousBudget {
        unavailable: true,
        current_rows: 0,
    };
    let unread = reads
        .foreign_previous_refusal(&req, side, covered)
        .expect("not a 500");
    assert!(unread.is_none(), "empty read under gaps");
}

/// Both reads of a day hand a cell over here: engaged time must reach the
/// fold, and a server cell only ranks its value.
#[test]
fn a_cell_keeps_its_engaged_time_and_a_server_cell_has_none() {
    let cell = |source_class| metrilark_storage::report_ch::AggDimCell {
        analytic_date: date(11),
        source_class,
        value: "/".into(),
        events: 2,
        pageviews: 3,
        visits: 1,
        visit_pageviews: 3,
        bounces: 0,
        duration_us: 0,
        visitor_days: 1,
        engaged_ms: 45_000,
        engaged_pageviews: 2,
    };
    let browser = dim_totals(&cell(metrilark_metrics::SourceClass::PublicBrowser));
    assert_eq!((browser.engaged_ms, browser.engaged_pageviews), (45_000, 2));
    let server = dim_totals(&cell(metrilark_metrics::SourceClass::TrustedServer));
    assert!(!server.has_shown_counters());
    assert_eq!(server.rank_only_events, 2);
}
