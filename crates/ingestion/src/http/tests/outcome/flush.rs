//! Buffer and flush rules on a recording sink: settle, limits, cadence.
use super::{RecordingSink, last, row, trusted_scope};
use crate::{
    SourceClass,
    http::{
        outcome::{
            FlushKind, Flushed, HourlyRow, InstanceId, LastRow, MAX_REPORT_ROWS, Outcome,
            OutcomeCounters, OutcomeReport, OutcomeReporter, OutcomeScope, REPORT_TIMEOUT,
            ReportError, SHUTDOWN_DRAIN, SHUTDOWN_RETRY_PAUSE, Tally, Undelivered, run,
        },
        tests::{recorder::CounterLog, support::now},
    },
    journal::{EventOutcome, EventResult},
};
use chrono::{DateTime, Duration, Utc};
use std::sync::Arc;
use uuid::Uuid;

fn reporter(
    counters: &Arc<OutcomeCounters>,
    sink: &Arc<RecordingSink>,
) -> OutcomeReporter<Arc<RecordingSink>> {
    OutcomeReporter::new(counters.clone(), sink.clone(), "ingest-a").expect("instance")
}
fn record(counters: &OutcomeCounters, outcome: Outcome, events: usize, at: DateTime<Utc>) {
    counters.record(trusted_scope(), &Tally::request(outcome, events), at);
}
fn scope(project: u128) -> OutcomeScope {
    OutcomeScope {
        project_id: Uuid::from_u128(project),
        environment_id: Uuid::from_u128(3),
        source_class: SourceClass::PublicBrowser,
    }
}
fn dropped(recorder: &CounterLog, reason: &str) -> u64 {
    recorder.total("ingest_outcome_dropped_total", &[("reason", reason)])
}

#[test]
fn instance_id_has_the_sql_format() {
    for valid in ["a", "ingest-0", &"a".repeat(64)] {
        assert!(InstanceId::parse(valid).is_ok(), "{valid}");
    }
    for invalid in [
        "",
        "Ingest",
        "ingest_0",
        "ingest 0",
        &"a".repeat(65),
        "инстанс",
    ] {
        assert!(InstanceId::parse(invalid).is_err(), "{invalid}");
    }
    let counters = Arc::new(OutcomeCounters::new());
    let sink = Arc::new(RecordingSink::default());
    assert!(OutcomeReporter::new(counters, sink, "Bad").is_err());
}

#[tokio::test]
async fn success_clears_the_delta_and_sets_the_success_gauge() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = Arc::new(OutcomeCounters::new());
    let sink = Arc::new(RecordingSink::default());
    record(&counters, Outcome::Accepted, 2, now());
    let reporter = reporter(&counters, &sink);
    assert_eq!(
        reporter.flush(FlushKind::Full, now()).await,
        Flushed::Reported
    );
    assert_eq!(
        recorder.gauge("ingest_report_last_success_timestamp"),
        Some(now().timestamp() as f64)
    );
    // An empty flush still calls the sink: it refreshes the instance's flush mark.
    assert_eq!(
        reporter.flush(FlushKind::Full, now()).await,
        Flushed::Reported
    );
    let calls = sink.calls.lock().expect("calls").clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "ingest-a");
    assert_eq!(calls[0].1.hourly, vec![row(Outcome::Accepted, 2)]);
    assert_eq!(calls[0].1.last, vec![last(Some(now()), None)]);
    assert_eq!(calls[1].1, OutcomeReport::default());
    let text = recorder.text();
    assert!(!text.contains(&trusted_scope().project_id.to_string()));
}

#[tokio::test]
async fn refused_returns_the_delta_and_the_next_flush_sends_the_sum() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = Arc::new(OutcomeCounters::new());
    let sink = Arc::new(RecordingSink::scripted(vec![Err(ReportError::Refused)]));
    let reporter = reporter(&counters, &sink);
    record(&counters, Outcome::Accepted, 2, now());
    assert_eq!(
        reporter.flush(FlushKind::Full, now()).await,
        Flushed::Refused
    );
    assert_eq!(recorder.gauge("ingest_report_last_success_timestamp"), None);
    let later = now() + Duration::seconds(30);
    record(&counters, Outcome::Accepted, 3, later);
    record(&counters, Outcome::RateLimited, 1, later);
    assert_eq!(
        reporter.flush(FlushKind::Full, later).await,
        Flushed::Reported
    );
    let report = sink.reports().pop().expect("report");
    assert_eq!(
        report.hourly,
        vec![row(Outcome::Accepted, 5), row(Outcome::RateLimited, 1)]
    );
    let marks = LastRow {
        scope: trusted_scope(),
        last_accepted_at: Some(later),
        last_rejected_at: Some(later),
        last_reject_code: Some(Outcome::RateLimited),
    };
    assert_eq!(report.last, vec![marks]);
}

#[tokio::test]
async fn ambiguous_drops_the_counters_but_keeps_the_last_marks() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = Arc::new(OutcomeCounters::new());
    let sink = Arc::new(RecordingSink::scripted(vec![Err(ReportError::Ambiguous)]));
    let reporter = reporter(&counters, &sink);
    record(&counters, Outcome::Accepted, 4, now());
    assert_eq!(
        reporter.flush(FlushKind::Full, now()).await,
        Flushed::Ambiguous
    );
    assert_eq!(dropped(&recorder, "ambiguous"), 4);
    assert_eq!(
        reporter.flush(FlushKind::Full, now()).await,
        Flushed::Reported
    );
    let report = sink.reports().pop().expect("report");
    assert!(report.hourly.is_empty());
    assert_eq!(report.last, vec![last(Some(now()), None)]);
}

#[tokio::test(start_paused = true)]
async fn a_sink_past_the_timeout_is_ambiguous() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = Arc::new(OutcomeCounters::new());
    let sink = Arc::new(RecordingSink {
        hang: true,
        ..RecordingSink::default()
    });
    record(&counters, Outcome::Accepted, 1, now());
    let started = tokio::time::Instant::now();
    let flushed = reporter(&counters, &sink)
        .flush(FlushKind::Full, now())
        .await;
    assert_eq!(flushed, Flushed::Ambiguous);
    assert_eq!(started.elapsed(), crate::http::outcome::REPORT_TIMEOUT);
    assert_eq!(dropped(&recorder, "ambiguous"), 1);
}

#[tokio::test]
async fn report_holds_at_most_the_limit_sorted_by_key() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = Arc::new(OutcomeCounters::new());
    let extra = 5_u128;
    for project in (0..MAX_REPORT_ROWS as u128 + extra).rev() {
        counters.record(
            scope(project),
            &Tally::request(Outcome::RateLimited, 2),
            now(),
        );
    }
    record(&counters, Outcome::TemporarilyUnavailable, 1, now());
    record(&counters, Outcome::Accepted, 1, now());
    record(&counters, Outcome::QuotaExceeded, 1, now());
    let sink = Arc::new(RecordingSink::default());
    reporter(&counters, &sink)
        .flush(FlushKind::Full, now())
        .await;
    let report = sink.reports().pop().expect("report");
    assert_eq!(report.hourly.len(), MAX_REPORT_ROWS);
    let key = |row: &HourlyRow| (row.scope, row.hour_utc, row.outcome);
    assert!(
        report
            .hourly
            .windows(2)
            .all(|pair| key(&pair[0]) < key(&pair[1]))
    );
    assert_eq!(report.hourly[0].scope, scope(0));
    // Within one scope and hour the outcome sorts as text, like the SQL column.
    let trusted: Vec<_> = report
        .hourly
        .iter()
        .filter(|row| row.scope == trusted_scope())
        .map(|row| row.outcome.as_str())
        .collect();
    assert_eq!(
        trusted,
        ["accepted", "quota_exceeded", "temporarily_unavailable"]
    );
    // 1008 rows: the trusted scope (project 2) sorts among the first ones, so
    // the 8 highest public projects are past the limit. They are not dropped:
    // they wait in the buffer for the next flush.
    assert_eq!(dropped(&recorder, "report_limit"), 0);
    let deferred: Vec<_> = (MAX_REPORT_ROWS as u128 - 3..MAX_REPORT_ROWS as u128 + extra)
        .map(scope)
        .collect();
    assert!(
        report
            .hourly
            .iter()
            .all(|row| !deferred.contains(&row.scope))
    );
    reporter(&counters, &sink)
        .flush(FlushKind::Full, now())
        .await;
    let rest = sink.reports().pop().expect("second report");
    let scopes: Vec<_> = rest.hourly.iter().map(|row| row.scope).collect();
    assert_eq!(scopes, deferred);
    assert!(rest.hourly.iter().all(|row| row.events == 2));

    // The limit is on the whole call: the `ingest_last` marks of the 1006
    // scopes share it with the counters and follow in the next flushes.
    assert!(report.last.is_empty(), "the counters filled the first call");
    assert_eq!(rest.hourly.len() + rest.last.len(), MAX_REPORT_ROWS);
    reporter(&counters, &sink)
        .flush(FlushKind::LastOnly, now())
        .await;
    let tail = sink.reports().pop().expect("third report");
    let mut marked: Vec<_> = rest
        .last
        .iter()
        .chain(&tail.last)
        .map(|row| row.scope)
        .collect();
    marked.sort();
    marked.dedup();
    assert_eq!(marked.len(), MAX_REPORT_ROWS + extra as usize + 1);
    assert_eq!(dropped(&recorder, "overflow"), 0);
}

/// A fixed order would leave the same scopes past the limit on every flush,
/// until their counters expire unsent. The limited flush starts after the last
/// key the previous one sent.
#[tokio::test]
async fn a_limited_flush_starts_after_the_previous_one() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = Arc::new(OutcomeCounters::new());
    let total = MAX_REPORT_ROWS as u128 + 8;
    let fill = |counters: &OutcomeCounters| {
        for project in 0..total {
            counters.record(
                scope(project),
                &Tally::request(Outcome::RateLimited, 1),
                now(),
            );
        }
    };
    let sink = Arc::new(RecordingSink::default());
    let reporter = reporter(&counters, &sink);
    fill(&counters);
    reporter.flush(FlushKind::Full, now()).await;
    let first = sink.reports().pop().expect("first report");
    assert_eq!(first.hourly[0].scope, scope(0));
    assert!(first.hourly.iter().all(|row| row.scope != scope(total - 1)));

    // The task alternates: a tick for the marks alone comes between two full
    // ones and must not move the place in the counters.
    reporter.flush(FlushKind::LastOnly, now()).await;
    // Every scope counts again while the last eight still wait.
    fill(&counters);
    reporter.flush(FlushKind::Full, now()).await;
    let second = sink.reports().pop().expect("second report");
    assert_eq!(second.hourly.len(), MAX_REPORT_ROWS);
    let events = |project: u128| {
        second
            .hourly
            .iter()
            .find(|row| row.scope == scope(project))
            .map(|row| row.events)
    };
    // The eight that waited go first, with both rounds summed.
    for project in MAX_REPORT_ROWS as u128..total {
        assert_eq!(events(project), Some(2), "project {project}");
    }
    assert_eq!(events(0), Some(1));
    // The rows now past the limit are the ones just before the old cursor.
    assert_eq!(events(MAX_REPORT_ROWS as u128 - 1), None);
    let key = |row: &HourlyRow| (row.scope, row.hour_utc, row.outcome);
    assert!(
        second
            .hourly
            .windows(2)
            .all(|pair| key(&pair[0]) < key(&pair[1]))
    );
    assert_eq!(dropped(&recorder, "report_limit"), 0);
    assert_eq!(dropped(&recorder, "overflow"), 0);
}

#[tokio::test]
async fn rows_older_than_two_hours_are_not_sent() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = Arc::new(OutcomeCounters::new());
    let edge = now() - Duration::hours(2);
    counters.record(scope(10), &Tally::request(Outcome::Accepted, 1), edge);
    counters.record(
        scope(11),
        &Tally::request(Outcome::Accepted, 7),
        edge - Duration::seconds(1),
    );
    let sink = Arc::new(RecordingSink::default());
    reporter(&counters, &sink)
        .flush(FlushKind::Full, now())
        .await;
    let report = sink.reports().pop().expect("report");
    let scopes: Vec<_> = report.hourly.iter().map(|row| row.scope).collect();
    assert_eq!(scopes, vec![scope(10)]);
    assert_eq!(report.hourly[0].hour_utc, edge);
    assert_eq!(dropped(&recorder, "expired"), 7);
}

#[tokio::test]
async fn memory_ceiling_drops_new_keys_into_the_overflow_metric() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = Arc::new(OutcomeCounters::with_limits(1, 1));
    counters.record(scope(1), &Tally::request(Outcome::Accepted, 1), now());
    counters.record(scope(2), &Tally::request(Outcome::Accepted, 3), now());
    // An existing key still grows at the ceiling.
    counters.record(scope(1), &Tally::request(Outcome::Accepted, 1), now());
    assert_eq!(dropped(&recorder, "overflow"), 3);
    let last_dropped = &[("reason", "overflow")];
    assert_eq!(
        recorder.total("ingest_outcome_last_dropped_total", last_dropped),
        1
    );
    // A refused delta merges back and occupies the same ceiling.
    let sink = Arc::new(RecordingSink::scripted(vec![Err(ReportError::Refused)]));
    let reporter = reporter(&counters, &sink);
    assert_eq!(
        reporter.flush(FlushKind::Full, now()).await,
        Flushed::Refused
    );
    counters.record(scope(5), &Tally::request(Outcome::RateLimited, 4), now());
    assert_eq!(dropped(&recorder, "overflow"), 3 + 4);
    reporter.flush(FlushKind::Full, now()).await;
    let report = sink.reports().pop().expect("report");
    let rows: Vec<_> = report
        .hourly
        .iter()
        .map(|row| (row.scope, row.events))
        .collect();
    assert_eq!(rows, vec![(scope(1), 2)]);
}

#[tokio::test]
async fn unknown_reject_codes_are_not_counted() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let rejected = |code| EventResult {
        index: 0,
        event_id: None,
        outcome: EventOutcome::Rejected(crate::Rejection::new(400, code)),
    };
    let tally = Tally::of_events(&[rejected("not_in_the_list"), rejected("invalid_payload")]);
    assert_eq!(tally.unknown(), 1);
    assert_eq!(Outcome::rejection("accepted"), None);
    let counters = Arc::new(OutcomeCounters::new());
    counters.record(trusted_scope(), &tally, now());
    assert_eq!(dropped(&recorder, "unknown_code"), 1);
    let sink = Arc::new(RecordingSink::default());
    reporter(&counters, &sink)
        .flush(FlushKind::Full, now())
        .await;
    let report = sink.reports().pop().expect("report");
    assert_eq!(report.hourly, vec![row(Outcome::InvalidPayload, 1)]);
}

#[tokio::test(start_paused = true)]
async fn task_sends_last_every_30_s_and_counters_every_60_s() {
    let counters = Arc::new(OutcomeCounters::new());
    let (notify, mut reports) = tokio::sync::mpsc::unbounded_channel();
    let sink = Arc::new(RecordingSink {
        notify: Some(notify),
        ..RecordingSink::default()
    });
    let started = tokio::time::Instant::now();
    counters.record(scope(1), &Tally::request(Outcome::Accepted, 1), Utc::now());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(run(reporter(&counters, &sink), async move {
        stopped.await.ok();
    }));
    let first = reports.recv().await.expect("first");
    assert_eq!(started.elapsed().as_secs(), 30);
    assert!(first.hourly.is_empty());
    assert_eq!(
        first.last.iter().map(|row| row.scope).collect::<Vec<_>>(),
        [scope(1)]
    );
    counters.record(
        scope(2),
        &Tally::request(Outcome::RateLimited, 2),
        Utc::now(),
    );
    let second = reports.recv().await.expect("second");
    assert_eq!(started.elapsed().as_secs(), 60);
    let hourly: Vec<_> = second
        .hourly
        .iter()
        .map(|row| (row.scope, row.events))
        .collect();
    assert_eq!(hourly, [(scope(1), 1), (scope(2), 2)]);
    // Only the scope that changed since the previous flush.
    assert_eq!(
        second.last.iter().map(|row| row.scope).collect::<Vec<_>>(),
        [scope(2)]
    );
    let third = reports.recv().await.expect("third");
    assert_eq!(started.elapsed().as_secs(), 90);
    assert_eq!(third, OutcomeReport::default());
    stop.send(()).expect("stop");
    // Shutdown: one more report even for an empty buffer, it refreshes the
    // flush mark of the instance.
    let last = reports.recv().await.expect("shutdown");
    assert_eq!(last, OutcomeReport::default());
    assert_eq!(task.await.expect("task"), Undelivered::default());
    assert_eq!(sink.reports().len(), 4);
}

/// A full report has no room for the `ingest_last` marks. At shutdown there is
/// no next tick to carry them, so the task sends them in a call of their own.
#[tokio::test]
async fn shutdown_sends_the_marks_a_full_report_left_behind() {
    let counters = Arc::new(OutcomeCounters::new());
    for project in 0..MAX_REPORT_ROWS as u128 {
        counters.record(
            scope(project),
            &Tally::request(Outcome::Accepted, 1),
            Utc::now(),
        );
    }
    let sink = Arc::new(RecordingSink::default());
    let lost = run(reporter(&counters, &sink), std::future::ready(())).await;
    assert_eq!(lost, Undelivered::default());
    let reports = sink.reports();
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].hourly.len(), MAX_REPORT_ROWS);
    assert!(reports[0].last.is_empty());
    assert!(reports[1].hourly.is_empty());
    assert_eq!(reports[1].last.len(), MAX_REPORT_ROWS);
}

fn last_dropped(recorder: &CounterLog, reason: &str) -> u64 {
    recorder.total("ingest_outcome_last_dropped_total", &[("reason", reason)])
}
/// One accepted event in each of `scopes` scopes: as many counter rows and
/// as many `ingest_last` marks.
fn filled(scopes: usize) -> Arc<OutcomeCounters> {
    let counters = Arc::new(OutcomeCounters::new());
    for project in 0..scopes as u128 {
        let tally = Tally::request(Outcome::Accepted, 1);
        counters.record(scope(project), &tally, Utc::now());
    }
    counters
}

/// Before the fix the shutdown sent one report with counters and one with
/// marks: a buffer above 1000 rows lost the rest, and no metric said so.
#[tokio::test]
async fn shutdown_reports_a_buffer_of_several_calls_to_the_end() {
    const SCOPES: usize = 2 * MAX_REPORT_ROWS + 500;
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = filled(SCOPES);
    let sink = Arc::new(RecordingSink::default());
    let lost = run(reporter(&counters, &sink), std::future::ready(())).await;
    assert_eq!(lost, Undelivered::default());
    let reports = sink.reports();
    assert!(
        reports
            .iter()
            .all(|report| { report.hourly.len() + report.last.len() <= MAX_REPORT_ROWS })
    );
    let sent = |rows: fn(&OutcomeReport) -> usize| reports.iter().map(rows).sum::<usize>();
    assert_eq!(sent(|report| report.hourly.len()), SCOPES, "every counter");
    assert_eq!(sent(|report| report.last.len()), SCOPES, "every mark");
    assert_eq!(reports.len(), 5, "2500 + 2500 rows by 1000");
    assert_eq!(dropped(&recorder, "shutdown"), 0);
    assert_eq!(last_dropped(&recorder, "shutdown"), 0);
}

/// A refused report wrote nothing, so the shutdown tries it again: one
/// refusal of the control plane does not cost the buffer.
#[tokio::test(start_paused = true)]
async fn shutdown_tries_a_refused_report_again() {
    const SCOPES: usize = MAX_REPORT_ROWS + 200;
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let sink = Arc::new(RecordingSink::scripted(vec![Err(ReportError::Refused)]));
    let started = tokio::time::Instant::now();
    let lost = run(reporter(&filled(SCOPES), &sink), std::future::ready(())).await;
    assert_eq!(lost, Undelivered::default());
    assert_eq!(started.elapsed(), SHUTDOWN_RETRY_PAUSE, "one pause");
    let reports = sink.reports();
    let delivered = &reports[1..];
    let sent = |rows: fn(&OutcomeReport) -> usize| delivered.iter().map(rows).sum::<usize>();
    assert_eq!(sent(|report| report.hourly.len()), SCOPES);
    assert_eq!(sent(|report| report.last.len()), SCOPES);
    assert_eq!(dropped(&recorder, "shutdown"), 0);
    assert_eq!(last_dropped(&recorder, "shutdown"), 0);
}

/// Nothing flushes after the shutdown, so what it could not deliver is
/// dropped, counted and returned: everything when the control plane refuses
/// to the end, and the counters of a report that ended ambiguous.
#[tokio::test(start_paused = true)]
async fn shutdown_counts_what_its_reports_could_not_deliver() {
    const SCOPES: usize = MAX_REPORT_ROWS + 200;
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let all = SCOPES as u64;
    let refusing = Arc::new(RecordingSink::scripted(vec![
        Err(ReportError::Refused);
        100
    ]));
    let started = tokio::time::Instant::now();
    let lost = run(reporter(&filled(SCOPES), &refusing), std::future::ready(())).await;
    assert_eq!(refusing.reports().len(), 16, "one try every 250 ms for 4 s");
    // No pause after the last try: no retry could follow it.
    assert_eq!(started.elapsed(), SHUTDOWN_DRAIN - SHUTDOWN_RETRY_PAUSE);
    let everything = Undelivered {
        events: all,
        last_rows: all,
    };
    assert_eq!(lost, everything);
    assert_eq!(dropped(&recorder, "shutdown"), all);
    assert_eq!(last_dropped(&recorder, "shutdown"), all);

    // The first report goes through, the second one is ambiguous: its 200
    // counters are gone, its marks are sent again and arrive.
    let script = vec![Ok(()), Err(ReportError::Ambiguous)];
    let ambiguous = Arc::new(RecordingSink::scripted(script));
    let lost = run(
        reporter(&filled(SCOPES), &ambiguous),
        std::future::ready(()),
    )
    .await;
    assert_eq!(dropped(&recorder, "ambiguous"), 200, "counted by the flush");
    let counters_only = Undelivered {
        events: 200,
        last_rows: 0,
    };
    assert_eq!(lost, counters_only, "and named in what the shutdown lost");
    assert_eq!(dropped(&recorder, "shutdown"), all, "nothing new");
    assert_eq!(last_dropped(&recorder, "shutdown"), all, "nothing new");
    let marks: usize = ambiguous.reports()[2..]
        .iter()
        .map(|report| report.last.len())
        .sum();
    assert_eq!(marks, SCOPES, "every mark after the ambiguous report");
}

/// A slow control plane cannot hold the shutdown: no report starts later
/// than `SHUTDOWN_DRAIN` after the signal.
#[tokio::test(start_paused = true)]
async fn shutdown_stops_reporting_at_its_deadline() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = filled(20 * MAX_REPORT_ROWS);
    let sink = Arc::new(RecordingSink {
        delay: Some(std::time::Duration::from_secs(1)),
        ..RecordingSink::default()
    });
    let started = tokio::time::Instant::now();
    let lost = run(reporter(&counters, &sink), std::future::ready(())).await;
    assert_eq!(started.elapsed(), SHUTDOWN_DRAIN);
    assert_eq!(sink.reports().len(), 4, "one report a second");
    let left = 16 * MAX_REPORT_ROWS as u64;
    assert_eq!(lost.events, left);
    assert_eq!(lost.last_rows, 20 * MAX_REPORT_ROWS as u64);
    assert_eq!(dropped(&recorder, "shutdown"), left);
}

/// The host aborts its jobs 8 s after the signal
/// (`metrilark_server::service::DRAIN_TIMEOUT`): the last report starts
/// inside `SHUTDOWN_DRAIN` and may take `REPORT_TIMEOUT`, and a flush in
/// flight at the signal must end before the drain's time is over.
#[test]
fn the_shutdown_fits_the_time_the_host_gives_its_jobs() {
    let worst = SHUTDOWN_DRAIN + REPORT_TIMEOUT;
    assert!(worst < std::time::Duration::from_secs(8), "{worst:?}");
    assert!(REPORT_TIMEOUT < SHUTDOWN_DRAIN);
    assert!(SHUTDOWN_RETRY_PAUSE < SHUTDOWN_DRAIN);
}

/// Before the fix the time of the drain ran from its own start: a signal
/// that came during a slow tick flush moved every later report by the rest
/// of that flush, and with a control plane that hangs the task ended past
/// the 8 s of the host.
#[tokio::test(start_paused = true)]
async fn a_signal_during_a_tick_flush_starts_the_time_of_the_drain() {
    let slow = std::time::Duration::from_millis(1_900);
    let counters = filled(20 * MAX_REPORT_ROWS);
    let sink = Arc::new(RecordingSink {
        delay: Some(slow),
        ..RecordingSink::default()
    });
    let started = tokio::time::Instant::now();
    // 0.5 s into the first tick flush, which began at 30 s.
    let signal = started + std::time::Duration::from_millis(30_500);
    let lost = run(reporter(&counters, &sink), tokio::time::sleep_until(signal)).await;
    // The tick flush ends at 31.9 s; reports of the drain start at 31.9 s
    // and 33.8 s; the next would start at 35.7 s, past the signal + 4 s.
    assert_eq!(sink.reports().len(), 3);
    let ended = tokio::time::Instant::now() - signal;
    assert_eq!(ended, std::time::Duration::from_millis(5_200));
    assert!(ended < SHUTDOWN_DRAIN + REPORT_TIMEOUT);
    assert!(lost.events > 0, "the rest is counted, not lost unseen");
}

/// A flush in flight at the signal belongs to the shutdown: the counters it
/// drops as ambiguous are in what the shutdown lost.
#[tokio::test(start_paused = true)]
async fn a_tick_flush_that_ends_ambiguous_after_the_signal_is_in_the_loss() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = filled(3);
    // The first report, the full tick at 60 s, hangs to its timeout.
    let sink = Arc::new(RecordingSink {
        delay: Some(std::time::Duration::from_secs(3)),
        ..RecordingSink::default()
    });
    let started = tokio::time::Instant::now();
    let signal = started + std::time::Duration::from_millis(60_500);
    let lost = run(reporter(&counters, &sink), tokio::time::sleep_until(signal)).await;
    assert_eq!(dropped(&recorder, "ambiguous"), 3, "the tick flush");
    assert_eq!(lost.events, 3, "named in what the shutdown lost");
}

/// After the shutdown nothing flushes: a request that ends later is not
/// kept in a buffer nobody reads, it is counted as dropped at once.
#[tokio::test]
async fn after_the_shutdown_a_late_request_is_counted_as_dropped() {
    let recorder = CounterLog::default();
    let _local = metrics::set_default_local_recorder(&recorder);
    let counters = filled(3);
    let sink = Arc::new(RecordingSink::default());
    let reporter = reporter(&counters, &sink);
    assert_eq!(reporter.drain().await, Undelivered::default());
    let reports = sink.reports().len();
    counters.record(
        scope(7),
        &Tally::request(Outcome::RateLimited, 5),
        Utc::now(),
    );
    assert_eq!(dropped(&recorder, "shutdown"), 5);
    assert_eq!(last_dropped(&recorder, "shutdown"), 1);
    // Nothing was kept: a flush after the close carries no rows.
    reporter.flush(FlushKind::Full, Utc::now()).await;
    assert_eq!(sink.reports()[reports], OutcomeReport::default());
}
