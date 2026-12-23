use super::*;
use crate::job::metric_capture::Captured;
use chrono::TimeZone;

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap()
}

fn published(counts: BuilderCounts, ordinary: bool) -> Option<f64> {
    let captured = Captured::run(|| publish_caught_up(&counts, ordinary, at()));
    captured.gauge(CAUGHT_UP_GAUGE)
}

#[test]
fn caught_up_is_stamped_when_nothing_was_left() {
    let counts = BuilderCounts {
        days_built: 3,
        ..BuilderCounts::default()
    };
    assert_eq!(published(counts, true), Some(at().timestamp() as f64));
}

#[test]
fn caught_up_is_not_stamped_when_paused_contended_or_deferred() {
    for counts in [
        BuilderCounts {
            paused: true,
            ..BuilderCounts::default()
        },
        BuilderCounts {
            leader_contended: true,
            ..BuilderCounts::default()
        },
        BuilderCounts {
            days_deferred: 1,
            ..BuilderCounts::default()
        },
    ] {
        assert_eq!(published(counts, true), None, "{counts:?}");
    }
}

#[tokio::test]
async fn construction_publishes_nothing_and_the_first_pass_sets_the_gauge() {
    // `new` runs before the metrics recorder is installed (service `build()`
    // precedes `install_recorder()`): it must not set the gauge, the first
    // pass must.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");
    let builder = DayBuilder::new(
        Client::default(),
        pool.clone(),
        LeaderSession::new(pool),
        "stream".to_owned(),
    );
    let captured = Captured::new();
    let _guard = captured.install();
    assert_eq!(captured.gauge(CAUGHT_UP_GAUGE), None);
    builder.start_series(at());
    assert_eq!(
        captured.gauge(CAUGHT_UP_GAUGE),
        Some(at().timestamp() as f64)
    );
}

#[test]
fn lag_gauge_is_the_first_pass_time_and_a_real_stamp_is_not_moved() {
    let started = AtomicBool::new(false);
    let captured = Captured::run(|| {
        start_series_once(&started, at());
    });
    assert_eq!(
        captured.gauge(CAUGHT_UP_GAUGE),
        Some(at().timestamp() as f64)
    );
    // A real stamp is never moved by a later pass's start.
    let stamp = (at().timestamp() + 600) as f64;
    let captured = Captured::run(|| {
        metrics::gauge!(CAUGHT_UP_GAUGE).set(stamp);
        start_series_once(&started, at());
        start_series_once(&started, at() - chrono::Duration::hours(1));
    });
    assert_eq!(captured.gauge(CAUGHT_UP_GAUGE), Some(stamp));
}

#[test]
fn caught_up_is_not_stamped_by_an_explicit_rebuild() {
    assert_eq!(published(BuilderCounts::default(), false), None);
}
