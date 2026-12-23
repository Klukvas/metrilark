//! Timezone changes in the project row against what the loader reads.
use super::super::super::source::RecordLoader;
use super::{Live, ManualClock, admin_exec, primary, public, salt};
use crate::http::tests::support::{Writer, call, ring};
use crate::http::{EVENTS_PATH, ingest_router};
use crate::journal::TimezoneState;
use crate::pg_control::rows::parse_zone;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use chrono::{DateTime, NaiveDate, Utc};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::time::Instant;

/// The timezone columns of the project row.
#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Columns {
    timezone: String,
    timezone_next: Option<String>,
    timezone_switch_at: Option<DateTime<Utc>>,
    timezone_floor_date: Option<NaiveDate>,
    timezone_floor_day_start: Option<DateTime<Utc>>,
    timezone_effective_at: Option<DateTime<Utc>>,
}

async fn columns(live: &Live) -> Columns {
    sqlx::query_as("SELECT timezone, timezone_next, timezone_switch_at, timezone_floor_date, timezone_floor_day_start, timezone_effective_at FROM public.project WHERE id = $1")
        .bind(live.seed.project)
        .fetch_one(live.admin())
        .await
        .expect("project row")
}

async fn change(live: &Live, next: Option<&str>, switch_at: &str) {
    let next = next.map_or("NULL".to_owned(), |zone| format!("'{zone}'"));
    let sql = format!(
        "UPDATE public.project SET timezone_next = {next}, timezone_switch_at = {switch_at} WHERE id = '{}'",
        live.seed.project
    );
    admin_exec(live.admin(), &sql).await;
}

async fn state(live: &Live) -> TimezoneState {
    let record = primary(&live.core(&ManualClock::real()), &public()).await;
    record.context.timezone.clone()
}

/// The loader's state is the row, field by field.
fn assert_matches(state: &TimezoneState, row: &Columns) {
    assert_eq!(Ok(state.timezone), parse_zone(&row.timezone));
    let pending = state.pending.as_ref();
    let next = row.timezone_next.as_deref().map(parse_zone);
    assert_eq!(pending.map(|switch| Ok(switch.timezone)), next);
    assert_eq!(
        pending.map(|switch| switch.effective_at),
        row.timezone_switch_at
    );
    assert_eq!(state.floor_date, row.timezone_floor_date);
    assert_eq!(state.floor_day_start, row.timezone_floor_day_start);
    assert_eq!(state.effective_at, row.timezone_effective_at);
}

/// Loads in a loop until `done`; every snapshot must be whole.
async fn keep_loading(live: &Live, done: &AtomicBool) -> usize {
    let (loader, loads) = (live.loader(), AtomicUsize::new(0));
    while !done.load(Ordering::SeqCst) {
        let record = loader
            .load(
                &public(),
                Instant::now(),
                Utc::now(),
                &crate::pg_control::source::LoadProgress::default(),
            )
            .await;
        let timezone = &record.expect("record").context.timezone;
        assert_eq!(
            timezone.floor_date.is_some(),
            timezone.floor_day_start.is_some(),
            "{timezone:?}"
        );
        loads.fetch_add(1, Ordering::SeqCst);
    }
    loads.into_inner()
}

/// Future pending zones come and go; one is reached and replaced.
async fn changes(live: &Live, done: &AtomicBool) {
    for (next, at) in [
        (Some("Asia/Tokyo"), "now() + interval '1 hour'"),
        (Some("America/New_York"), "now() + interval '2 hours'"),
        (None, "NULL"),
    ] {
        change(live, next, at).await;
        let row = columns(live).await;
        assert_eq!(
            (row.timezone_floor_date, row.timezone_floor_day_start),
            (None, None)
        );
        assert_matches(&state(live).await, &row);
    }
    change(live, Some("Asia/Tokyo"), "now() - interval '10 minutes'").await;
    // A new pending over a reached one materializes the reached one first.
    change(live, Some("America/New_York"), "now() + interval '1 hour'").await;
    let raised = columns(live).await;
    assert_eq!(raised.timezone, "Asia/Tokyo");
    assert!(raised.timezone_floor_date.is_some() && raised.timezone_floor_day_start.is_some());
    assert_matches(&state(live).await, &raised);
    for (next, at) in [
        (Some("Europe/Berlin"), "now() + interval '2 hours'"),
        (None, "NULL"),
    ] {
        change(live, next, at).await;
        let row = columns(live).await;
        assert_eq!(
            row.timezone_floor_date, raised.timezone_floor_date,
            "floor kept"
        );
        assert_eq!(
            row.timezone_floor_day_start,
            raised.timezone_floor_day_start
        );
        assert_matches(&state(live).await, &row);
    }
    done.store(true, Ordering::SeqCst);
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn replaced_and_withdrawn_changes_never_raise_the_floor_and_snapshots_stay_whole() {
    let live = Live::new("Europe/Berlin").await;
    let done = AtomicBool::new(false);
    let ((), loads) = tokio::join!(changes(&live, &done), keep_loading(&live, &done));
    assert!(loads > 0);
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/ci.sh --only integration"]
async fn a_westward_change_has_a_salt_for_the_floor_date_from_the_change_on() {
    let live = Live::new("Pacific/Kiritimati").await;
    change(
        &live,
        Some("Pacific/Pago_Pago"),
        "date_trunc('minute', now()) - interval '1 minute'",
    )
    .await;
    let switch_at = columns(&live).await.timezone_switch_at.expect("switch");
    let floor = switch_at
        .with_timezone(&chrono_tz::Pacific::Kiritimati)
        .date_naive();
    let clock = ManualClock::real();
    let reached = primary(&live.core(&clock), &public()).await;
    // What an instance holds right after the switch: reached, not yet
    // materialized in the row.
    let while_reached = browser_event(&live, &clock).await;
    assert_eq!(while_reached, (202, vec![floor]), "reached, pending");
    change(&live, None, "NULL").await;
    let materialized = primary(&live.core(&clock), &public()).await;
    assert_eq!(materialized.context.timezone.floor_date, Some(floor));
    for record in [&reached, &materialized] {
        let used = salt(record, chrono_tz::Pacific::Pago_Pago, floor).expect("floor salt");
        assert!(
            used.usage.from <= switch_at,
            "{:?} from {}",
            used.usage,
            switch_at
        );
        assert!(used.usage.contains(clock.now()), "covers an event now");
        let local = clock
            .now()
            .with_timezone(&chrono_tz::Pacific::Pago_Pago)
            .date_naive();
        assert!(
            local < floor,
            "westward: the local date is behind the floor"
        );
    }
    let (status, analytic_dates) = browser_event(&live, &clock).await;
    assert_eq!(status, 202, "accepted, not 503 for a missing salt");
    assert_eq!(analytic_dates, [floor], "written on the floor date");
}

/// One browser event with a client address through the router over a fresh
/// adapter instance and the writer's decision (`resolve_batch`), which needs
/// the visitor salt of the event's zone and date: the status and the
/// analytic date of every record written.
async fn browser_event(live: &Live, clock: &ManualClock) -> (u16, Vec<NaiveDate>) {
    let writer = Arc::new(Writer::new());
    writer.journal.clocks.set_utc(clock.now());
    let core = Arc::new(live.core(clock));
    let router = ingest_router(writer.clone(), core, ring()).expect("router");
    let event = serde_json::json!({
        "schema_version": 1,
        "event_id": "019a0015-0000-7000-8000-000000000001",
        "name": "purchase",
        "occurred_at": clock.now(),
    });
    let mut request = Request::builder()
        .method("POST")
        .uri(EVENTS_PATH)
        .header("content-type", "application/json")
        .header("x-metrilark-project", super::PUBLIC)
        .body(Body::from(event.to_string()))
        .expect("request");
    // Without an address the decision skips the visitor and its salt.
    let peer = SocketAddr::from(([203, 0, 113, 7], 4711));
    request.extensions_mut().insert(ConnectInfo(peer));
    let (status, _, _) = call(&router, request).await;
    let records = writer.journal.snapshot().records;
    let dates = records.iter().map(|record| record.analytic_date).collect();
    (status, dates)
}
