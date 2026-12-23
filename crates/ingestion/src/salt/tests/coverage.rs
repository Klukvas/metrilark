//! The readiness gauge of tomorrow's salt: when the stored salts stop covering.
use super::super::{CycleOutcome, Rotator};
use super::recorder::Recorded;
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::PgPool;

const SERIES: &str = "salt_rotator_next_salt_ready_timestamp_seconds";

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("date")
}

fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("instant")
        .with_timezone(&Utc)
}

/// A rotator that has read `rows` at `now`, and counts that cycle.
fn counted(rows: Vec<(String, NaiveDate)>, now: &str) -> Rotator {
    let mut rotator = Rotator::new(PgPool::connect_lazy("postgres://unused/unused").expect("pool"));
    rotator.memory.read(rows, utc(now));
    let outcome = Ok(CycleOutcome::Standby);
    rotator.count(&outcome, utc(now));
    rotator
}

#[tokio::test]
async fn the_gauge_moves_when_tomorrows_salt_is_created() {
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    // Asia/Tokyo is UTC+9: local 2027-01-11 starts at 2027-01-10T15:00Z,
    // local 2027-01-12 at 2027-01-11T15:00Z.
    let today = vec![("Asia/Tokyo".to_owned(), day(2027, 1, 10))];
    counted(today.clone(), "2027-01-10T14:00:00Z");
    assert_eq!(
        recorded.gauge(SERIES),
        Some(utc("2027-01-10T15:00:00Z").timestamp() as f64)
    );
    let both = [today, vec![("Asia/Tokyo".to_owned(), day(2027, 1, 11))]].concat();
    counted(both, "2027-01-10T14:30:00Z");
    assert_eq!(
        recorded.gauge(SERIES),
        Some(utc("2027-01-11T15:00:00Z").timestamp() as f64)
    );
}

#[tokio::test]
async fn the_earliest_zone_decides_and_an_empty_table_reads_zero() {
    let recorded = Recorded::default();
    let _metrics = metrics::set_default_local_recorder(&recorded);
    let rows = vec![
        ("Asia/Tokyo".to_owned(), day(2027, 1, 11)),
        ("UTC".to_owned(), day(2027, 1, 10)),
        ("Not/AZone".to_owned(), day(2027, 1, 1)),
    ];
    counted(rows, "2027-01-10T20:00:00Z");
    assert_eq!(
        recorded.gauge(SERIES),
        Some(utc("2027-01-11T00:00:00Z").timestamp() as f64)
    );
    counted(Vec::new(), "2027-01-10T20:00:00Z");
    assert_eq!(recorded.gauge(SERIES), Some(0.0));
}
