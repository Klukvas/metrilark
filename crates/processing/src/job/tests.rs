use super::metric_capture::Captured;
use super::*;
use crate::journal::barrier::BarrierError;
use crate::journal::cas::CasError;
use crate::journal::leader::LeaderError;
use crate::write::AnalyticsWriteError;

fn stop_series(reason: StopReason) -> String {
    format!("{STOP_REASON_GAUGE}{{reason={}}}", reason.label())
}

fn regress() -> CycleError {
    RegistryError::Regress {
        cursor: 2,
        snapshot: 1,
    }
    .into()
}

fn safeguard() -> CycleError {
    ResilienceError::Safeguard {
        quarantined: 1,
        packet: 1,
        hour_total: 1,
    }
    .into()
}

/// Every `CycleError` shape the loop can see, with what it must do.
fn all_cycle_errors() -> Vec<(CycleError, Option<StopReason>)> {
    vec![
        (CycleError::TemporaryRetry, None),
        (CycleError::Backpressure, None),
        (CycleError::Checkpoint("x".into()), None),
        (CycleError::Mapping("x".into()), None),
        (CycleError::Leader(LeaderError::Contended), None),
        (CycleError::Cas(CasError::Refused), None),
        (CycleError::Barrier(BarrierError::Timeout), None),
        (
            CycleError::Write(AnalyticsWriteError::Mapping("x".into())),
            None,
        ),
        (
            ResilienceError::BisectUnlocalized.into(),
            Some(StopReason::ClickhouseBisectUnlocalized),
        ),
        (safeguard(), Some(StopReason::Safeguard)),
        (
            ResilienceError::SystemInvariant("x").into(),
            Some(StopReason::SystemInvariant),
        ),
        (regress(), Some(StopReason::RegistrySeqRegress)),
        (
            RegistryError::Db("db_timeout").into(),
            Some(StopReason::RegistryUnavailable),
        ),
        (
            RegistryError::Timeout.into(),
            Some(StopReason::RegistryUnavailable),
        ),
    ]
}

#[test]
fn stop_reason_labels_are_the_closed_set() {
    let labels: Vec<_> = StopReason::ALL
        .iter()
        .map(|reason| reason.label())
        .collect();
    assert_eq!(
        labels,
        [
            "registry_seq_regress",
            "registry_unavailable",
            "system_invariant",
            "safeguard",
            "clickhouse_bisect_unlocalized",
        ]
    );
    for (error, reason) in all_cycle_errors() {
        assert_eq!(StopReason::of(&error), reason, "{error:?}");
        if let Some(reason) = reason
            && reason != StopReason::RegistryUnavailable
        {
            // The label is the log's error class for the same error.
            assert_eq!(reason.label(), cycle_error_class(&error), "{error:?}");
        }
    }
}

#[test]
fn stopping_errors_are_the_ones_the_loop_returns() {
    // The loop returns on `Resilience(_)` and `Registry(_)` only.
    for (error, reason) in all_cycle_errors() {
        let stops = matches!(error, CycleError::Resilience(_) | CycleError::Registry(_));
        assert_eq!(reason.is_some(), stops, "{error:?}");
    }
}

#[test]
fn run_start_publishes_every_series_at_zero() {
    let captured = Captured::run(publish_start_series);
    assert_eq!(captured.gauge(REGISTRY_SNAPSHOT_GAUGE), Some(0.0));
    assert_eq!(captured.gauge(SINGLE_ROW_MODE_GAUGE), Some(0.0));
    for reason in StopReason::ALL {
        assert_eq!(captured.gauge(&stop_series(reason)), Some(0.0));
    }
    for name in [
        BREAKER_SINGLE_PROJECT_COUNTER,
        UNKNOWN_PROJECT_ROWS_COUNTER,
        QUARANTINED_ROWS_COUNTER,
        SINGLE_ROW_ENTERED_COUNTER,
    ] {
        assert_eq!(captured.gauge(name), Some(0.0), "{name}");
    }
}

#[test]
fn event_counters_exist_at_zero_after_start() {
    let captured = Captured::run(zero_event_counters);
    for name in [
        BREAKER_SINGLE_PROJECT_COUNTER,
        UNKNOWN_PROJECT_ROWS_COUNTER,
        QUARANTINED_ROWS_COUNTER,
        SINGLE_ROW_ENTERED_COUNTER,
    ] {
        assert_eq!(captured.gauge(name), Some(0.0), "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn startup_refusal_reports_system_invariant_and_holds() {
    let captured = Captured::new();
    let _guard = captured.install();
    let mut shutdown = std::pin::pin!(std::future::pending::<()>());
    let started = tokio::time::Instant::now();
    report_startup_refusal(STOP_REPORT_HOLD, &mut shutdown).await;
    assert_eq!(started.elapsed(), STOP_REPORT_HOLD);
    for reason in StopReason::ALL {
        let want = if reason == StopReason::SystemInvariant {
            1.0
        } else {
            0.0
        };
        assert_eq!(captured.gauge(&stop_series(reason)), Some(want));
    }
    let mut ready = std::future::ready(());
    let started = tokio::time::Instant::now();
    report_startup_refusal(STOP_REPORT_HOLD, &mut ready).await;
    assert_eq!(started.elapsed(), Duration::ZERO);
}

#[test]
fn clean_start_sets_every_reason_to_zero() {
    let captured = Captured::run(publish_stop_reasons_clear);
    for reason in StopReason::ALL {
        assert_eq!(captured.gauge(&stop_series(reason)), Some(0.0));
    }
}

#[tokio::test(start_paused = true)]
async fn stop_sets_only_its_reason_and_waits_the_hold() {
    let captured = Captured::new();
    let _guard = captured.install();
    publish_stop_reasons_clear();
    let mut shutdown = std::pin::pin!(std::future::pending::<()>());
    let started = tokio::time::Instant::now();
    let result = stop_with_report(safeguard(), STOP_REPORT_HOLD, &mut shutdown).await;
    assert!(matches!(
        result,
        Err(CycleError::Resilience(ResilienceError::Safeguard { .. }))
    ));
    assert_eq!(started.elapsed(), STOP_REPORT_HOLD);
    for reason in StopReason::ALL {
        let want = if reason == StopReason::Safeguard {
            1.0
        } else {
            0.0
        };
        assert_eq!(
            captured.gauge(&stop_series(reason)),
            Some(want),
            "{reason:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn stop_hold_is_skipped_on_shutdown() {
    let captured = Captured::new();
    let _guard = captured.install();
    let mut shutdown = std::future::ready(());
    let started = tokio::time::Instant::now();
    let result = stop_with_report(regress(), STOP_REPORT_HOLD, &mut shutdown).await;
    assert!(result.is_err());
    assert_eq!(started.elapsed(), Duration::ZERO);
    // The reason is set before the wait, so the stop is still reported.
    assert_eq!(
        captured.gauge(&stop_series(StopReason::RegistrySeqRegress)),
        Some(1.0)
    );
}

#[tokio::test(start_paused = true)]
async fn zero_hold_returns_at_once_and_a_retry_error_reports_nothing() {
    let captured = Captured::new();
    let _guard = captured.install();
    let mut shutdown = std::future::pending::<()>();
    let started = tokio::time::Instant::now();
    let stopped = stop_with_report(regress(), Duration::ZERO, &mut shutdown).await;
    assert!(stopped.is_err());
    let retried =
        stop_with_report(CycleError::TemporaryRetry, STOP_REPORT_HOLD, &mut shutdown).await;
    assert!(matches!(retried, Err(CycleError::TemporaryRetry)));
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(
        captured.gauge(&stop_series(StopReason::Safeguard)),
        None,
        "a retried error sets no stop reason"
    );
}

#[test]
fn quarantine_state_publishes_rows_and_oldest() {
    let captured = Captured::run(|| {
        publish_quarantine_state(QuarantineState {
            n: 4,
            oldest_unix: 1_700_000_000,
        });
    });
    assert_eq!(captured.gauge(QUARANTINE_ROWS_GAUGE), Some(4.0));
    assert_eq!(
        captured.gauge(QUARANTINE_OLDEST_GAUGE),
        Some(1_700_000_000.0)
    );
}

#[test]
fn empty_quarantine_publishes_zero_oldest() {
    // `min` of no rows is the epoch, which a rule must not read as 1970.
    let captured = Captured::run(|| {
        publish_quarantine_state(QuarantineState {
            n: 0,
            oldest_unix: 0,
        });
    });
    assert_eq!(captured.gauge(QUARANTINE_ROWS_GAUGE), Some(0.0));
    assert_eq!(captured.gauge(QUARANTINE_OLDEST_GAUGE), Some(0.0));
}

#[tokio::test]
async fn failed_quarantine_query_keeps_the_last_gauges() {
    let captured = Captured::new();
    let _guard = captured.install();
    publish_quarantine_state(QuarantineState {
        n: 2,
        oldest_unix: 1_700_000_000,
    });
    // Nothing listens on port 9: the query fails fast with a connection error.
    let client = Client::default().with_url("http://127.0.0.1:9");
    refresh_quarantine_state(&client, QUARANTINE_STATE_TIMEOUT).await;
    assert_eq!(captured.gauge(QUARANTINE_ROWS_GAUGE), Some(2.0));
    assert_eq!(
        captured.gauge(QUARANTINE_OLDEST_GAUGE),
        Some(1_700_000_000.0)
    );
}

#[tokio::test]
async fn hung_quarantine_query_times_out_and_keeps_the_last_gauges() {
    let captured = Captured::new();
    let _guard = captured.install();
    publish_quarantine_state(QuarantineState {
        n: 2,
        oldest_unix: 1_700_000_000,
    });
    // Accepts connections in the kernel backlog and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", silent.local_addr().expect("addr"));
    let client = Client::default().with_url(url);
    let started = std::time::Instant::now();
    refresh_quarantine_state(&client, Duration::from_millis(100)).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(captured.gauge(QUARANTINE_ROWS_GAUGE), Some(2.0));
}

#[tokio::test(start_paused = true)]
async fn stop_reason_is_set_before_the_wait_not_after() {
    let captured = Captured::new();
    let _guard = captured.install();
    let mut shutdown = std::pin::pin!(std::future::pending::<()>());
    let series = stop_series(StopReason::Safeguard);
    let (stopped, seen_mid_wait) = tokio::join!(
        stop_with_report(safeguard(), STOP_REPORT_HOLD, &mut shutdown),
        async {
            tokio::time::sleep(STOP_REPORT_HOLD / 2).await;
            captured.gauge(&series)
        }
    );
    assert!(stopped.is_err());
    assert_eq!(
        seen_mid_wait,
        Some(1.0),
        "a scrape during the hold must see it"
    );
}

#[test]
fn quarantine_state_query_is_a_bound_template() {
    assert!(QUARANTINE_STATE.contains("FROM quarantine"));
    assert!(!QUARANTINE_STATE.contains('\''), "no inline literal");
    assert!(!QUARANTINE_STATE.contains("FINAL"));
}
