//! Process-owned sampler and serial cleanup/lifecycle tasks.
// Both tasks end only on shutdown and say everything else through events;
// `Result<(), ()>` is the shape a process job has.
#![allow(clippy::result_unit_err)]
mod events;
mod maintenance;
mod shutdown;
mod state;
mod task_event;

use crate::budget_sampler::{self, QuotaRows, SamplerConfig, SamplerEvent, SessionRefusal};
use sqlx::Connection;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use events::RuntimeEvent;
pub use maintenance::{Maintenance, Rounds};
pub use task_event::TaskEvent;

type Callback = Box<dyn FnMut(TaskEvent<'_>) + Send>;
type Sink = Arc<Mutex<Callback>>;

/// Each maintenance role owns a distinct lazy single-session pool.
pub fn dedicated_pool(options: PgConnectOptions, acquire_timeout: Duration) -> PgPool {
    let options = options.options([("client_connection_check_interval", "1000")]);
    PgPoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .acquire_timeout(acquire_timeout)
        .after_release(|connection, _| {
            Box::pin(async move {
                match tokio::time::timeout(Duration::from_secs(1), connection.ping()).await {
                    Ok(result) => result.map(|()| true),
                    Err(_) => {
                        RuntimeEvent::ConnectionReleaseTimedOut.emit(&log_sink());
                        Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into())
                    }
                }
            })
        })
        .connect_lazy_with(options)
}

/// The production sink: each event in its transport ([`TaskEvent::log`]).
fn log_sink() -> Sink {
    Arc::new(Mutex::new(Box::new(|event: TaskEvent<'_>| event.log())))
}

/// A closed JSON line on stderr, the transport left to lifecycle events.
fn report_line(writer: &mut impl std::io::Write, line: &str) {
    if write_line(writer, line).is_err() {
        // Reporting to the same failed stream would recurse or panic again.
        metrics::counter!("journal_runtime_stderr_write_failures_total").increment(1);
    }
}

fn write_line(writer: &mut impl std::io::Write, line: &str) -> std::io::Result<()> {
    let result = writer.write_all(format!("{line}\n").as_bytes());
    match result {
        // A log collector may close its pipe during shutdown; the journal job
        // must still release its sessions instead of panicking on that pipe.
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

fn emit(sink: &Sink, event: TaskEvent<'_>) {
    count(event);
    let mut sink = sink
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    sink(event);
}

fn count(event: TaskEvent<'_>) {
    metrics::counter!("journal_task_events_total", "task" => event.task(), "event" => event.code(), "level" => event.level()).increment(1);
}

/// Pause before a sampler that refused its session is started again: the age
/// at which a snapshot becomes stale, so a repaired role is picked up within
/// one more such period.
const SAMPLER_RESTART: Duration = budget_sampler::SNAPSHOT_MAX_AGE;

/// The budget sampler of this process. Like [`maintenance()`] it returns only
/// when `shutdown` resolves. `unpublished` is the set admission of the same
/// process fills (`PgControl::with_unpublished_organizations`).
pub async fn sampler<F>(
    options: PgConnectOptions,
    config: SamplerConfig,
    control: PgPool,
    unpublished: Arc<budget_sampler::UnpublishedOrganizations>,
    shutdown: F,
) -> Result<(), ()>
where
    F: Future<Output = &'static str> + Send,
{
    run_sampler(options, config, control, unpublished, shutdown, log_sink()).await
}

async fn run_sampler<F>(
    options: PgConnectOptions,
    config: SamplerConfig,
    control: PgPool,
    unpublished: Arc<budget_sampler::UnpublishedOrganizations>,
    shutdown: F,
    sink: Sink,
) -> Result<(), ()>
where
    F: Future<Output = &'static str> + Send,
{
    tokio::pin!(shutdown);
    let refusal = Arc::new(SessionRefusal::start());
    loop {
        let refused = budget_sampler::run(
            options.clone(),
            config.clone(),
            QuotaRows::new(control.clone()).with_unpublished(unpublished.clone()),
            Arc::clone(&refusal),
            async { safe_signal((&mut shutdown).await) },
            |event| report_sampler(&sink, &refusal, &event),
        )
        .await
        .is_err();
        // A refused session (`budget_sampler_exit`) wrote nothing. The process
        // still answers: 503 once the snapshot is stale, or normally while
        // another instance leads. Ending the task would end the process, and
        // with a role setting that differs every instance would leave at once.
        if !refused || stopped_in_pause(shutdown.as_mut(), &sink).await {
            return Ok(());
        }
    }
}

fn emit_sampler(sink: &Sink, event: &SamplerEvent) {
    emit(sink, TaskEvent::Sampler(event));
}

/// 4-08 D-9: every refusal counts, but while the session stays refused the
/// same refusal reaches the sink once, not on every restart.
fn report_sampler(sink: &Sink, refusal: &SessionRefusal, event: &SamplerEvent) {
    if let SamplerEvent::Exit { code, invariant } = event
        && !refusal.refused(code, *invariant)
    {
        count(TaskEvent::Sampler(event));
        return;
    }
    emit_sampler(sink, event);
}

/// Waits out the pause after a refused session; `true` when the stop came
/// first. No sampler runs then, so the stop is reported here: the task ends
/// with `budget_sampler_stopping` whether or not it had a session.
async fn stopped_in_pause<F>(shutdown: Pin<&mut F>, sink: &Sink) -> bool
where
    F: Future<Output = &'static str>,
{
    tokio::select! {
        biased;
        signal = shutdown => {
            let signal = safe_signal(signal);
            emit_sampler(sink, &SamplerEvent::Stopping { signal });
            true
        }
        () = tokio::time::sleep(SAMPLER_RESTART) => false,
    }
}

pub async fn maintenance<F>(parts: Maintenance, shutdown: F) -> Result<(), ()>
where
    F: Future<Output = &'static str> + Send,
{
    maintenance::run(parts, shutdown, log_sink()).await
}

#[cfg(feature = "test-hooks")]
pub async fn sampler_with_sink<F, S>(
    options: PgConnectOptions,
    config: SamplerConfig,
    control: PgPool,
    shutdown: F,
    sink: S,
) -> Result<(), ()>
where
    F: Future<Output = &'static str> + Send,
    S: FnMut(TaskEvent<'_>) + Send + 'static,
{
    run_sampler(
        options,
        config,
        control,
        Arc::default(),
        shutdown,
        Arc::new(Mutex::new(Box::new(sink))),
    )
    .await
}

#[cfg(feature = "test-hooks")]
pub async fn maintenance_with_sink<F, S>(parts: Maintenance, shutdown: F, sink: S) -> Result<(), ()>
where
    F: Future<Output = &'static str> + Send,
    S: FnMut(TaskEvent<'_>) + Send + 'static,
{
    maintenance::run(parts, shutdown, Arc::new(Mutex::new(Box::new(sink)))).await
}

/// Past-hour integration fixtures use the same explicit model shift as E5.
#[cfg(feature = "test-hooks")]
pub async fn maintenance_with_sink_and_due_anchors<F, S>(
    parts: Maintenance,
    shutdown: F,
    sink: S,
    anchors: Vec<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)>,
) -> Result<(), ()>
where
    F: Future<Output = &'static str> + Send,
    S: FnMut(TaskEvent<'_>) + Send + 'static,
{
    maintenance::run_with_anchors(
        parts,
        shutdown,
        Arc::new(Mutex::new(Box::new(sink))),
        anchors,
    )
    .await
}

fn safe_signal(signal: &'static str) -> &'static str {
    if !signal.is_empty()
        && signal.len() <= 48
        && signal
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        signal
    } else {
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Callback, RuntimeEvent, SAMPLER_RESTART, SamplerEvent, SessionRefusal, Sink, TaskEvent,
        emit, report_sampler, safe_signal, stopped_in_pause,
    };
    use crate::http::tests::recorder::CounterLog;
    use crate::test_log::logged;
    use serde_json::Value;
    use std::future::{pending, ready};
    use std::pin::pin;
    use std::sync::{Arc, Mutex};

    type Recorded = Arc<Mutex<Vec<(String, String, Value)>>>;

    /// A sink that keeps task, code and the logged line of every event.
    fn recording() -> (Sink, Recorded) {
        let values = Recorded::default();
        let recorded = values.clone();
        let callback: Callback = Box::new(move |event| {
            let (mut lines, text) = logged(|| event.log());
            assert_eq!(lines.len(), 1, "{text}");
            recorded.lock().expect("values").push((
                event.task().to_owned(),
                event.code().to_owned(),
                lines.remove(0),
            ));
        });
        (Arc::new(Mutex::new(callback)), values)
    }

    #[tokio::test]
    async fn a_stop_in_the_pause_is_reported_as_a_sampler_reports_it() {
        let (sink, values) = recording();
        assert!(stopped_in_pause(pin!(ready("shutdown")), &sink).await);
        let values = values.lock().expect("values");
        let [(task, code, line)] = values.as_slice() else {
            panic!("one event: {values:?}");
        };
        assert_eq!(
            (task.as_str(), code.as_str()),
            ("budget_sampler", "budget_sampler_stopping")
        );
        assert_eq!(line["code"], "budget_sampler_stopping", "{line}");
        assert_eq!(line["sampler_signal"], "shutdown", "{line}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_pause_lasts_a_snapshot_life_and_says_nothing() {
        let (sink, values) = recording();
        let started = tokio::time::Instant::now();
        assert!(!stopped_in_pause(pin!(pending()), &sink).await);
        assert_eq!(started.elapsed(), SAMPLER_RESTART);
        assert!(values.lock().expect("values").is_empty());
    }

    /// 4-08 D-9: a refused session restarts every 30 s; the counter grows
    /// on each refusal, the log hears of each change of state once.
    #[test]
    fn exit_counts_every_refusal_and_logs_each_change_once() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        let (sink, values) = recording();
        let refusal = SessionRefusal::start();
        let exit = |invariant| SamplerEvent::Exit {
            code: "budget_sampler_session_invariant",
            invariant: Some(invariant),
        };
        for _ in 0..3 {
            report_sampler(&sink, &refusal, &exit("TimeZone"));
        }
        report_sampler(&sink, &refusal, &exit("lock_timeout"));
        report_sampler(&sink, &refusal, &exit("lock_timeout"));
        refusal.accepted();
        report_sampler(&sink, &refusal, &exit("lock_timeout"));
        report_sampler(
            &sink,
            &refusal,
            &SamplerEvent::Stopping { signal: "shutdown" },
        );
        let exits = recorder.total(
            "journal_task_events_total",
            &[
                ("task", "budget_sampler"),
                ("event", "budget_sampler_exit"),
                ("level", "error"),
            ],
        );
        assert_eq!(exits, 6, "every refusal counts: {}", recorder.text());
        let logged: Vec<_> = values
            .lock()
            .expect("values")
            .iter()
            .map(|(_, code, line)| (code.clone(), line["sampler_invariant"].clone()))
            .collect();
        assert_eq!(
            logged,
            [
                ("budget_sampler_exit".to_owned(), Value::from("TimeZone")),
                (
                    "budget_sampler_exit".to_owned(),
                    Value::from("lock_timeout")
                ),
                (
                    "budget_sampler_exit".to_owned(),
                    Value::from("lock_timeout")
                ),
                ("budget_sampler_stopping".to_owned(), Value::Null),
            ]
        );
        assert_eq!(recorder.gauge("budget_sampler_session_refused"), Some(1.0));
    }

    #[test]
    fn emit_counts_the_event_and_hands_it_to_the_sink() {
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        let values = Arc::new(Mutex::new(Vec::new()));
        let recorded = values.clone();
        let callback: Callback = Box::new(move |event: TaskEvent<'_>| {
            recorded
                .lock()
                .expect("values")
                .push((event.task(), event.level(), event.code()));
        });
        emit(
            &Arc::new(Mutex::new(callback)),
            TaskEvent::Runtime(&RuntimeEvent::Stopping),
        );
        assert_eq!(
            values.lock().expect("values")[0],
            ("journal_runtime", "info", "journal_runtime_stopping")
        );
        assert_eq!(
            recorder.total(
                "journal_task_events_total",
                &[
                    ("task", "journal_runtime"),
                    ("event", "journal_runtime_stopping"),
                    ("level", "info")
                ]
            ),
            1
        );
        assert_eq!(safe_signal("shutdown"), "shutdown");
        assert_eq!(safe_signal("quote\"\nsecret"), "unknown");
    }
}

#[cfg(test)]
mod stderr_tests {
    use super::{report_line, write_line};
    use std::io::{self, Write};
    struct Broken(io::ErrorKind);
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(self.0.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn stderr_ignores_only_a_closed_pipe() {
        use crate::http::tests::recorder::CounterLog;
        let recorder = CounterLog::default();
        let _local = metrics::set_default_local_recorder(&recorder);
        assert!(write_line(&mut Broken(io::ErrorKind::BrokenPipe), "{}").is_ok());
        report_line(&mut Broken(io::ErrorKind::BrokenPipe), "{}");
        assert_eq!(
            recorder.total("journal_runtime_stderr_write_failures_total", &[]),
            0
        );
        report_line(&mut Broken(io::ErrorKind::PermissionDenied), "{}");
        assert_eq!(
            recorder.total("journal_runtime_stderr_write_failures_total", &[]),
            1
        );
        assert_eq!(
            write_line(&mut Broken(io::ErrorKind::PermissionDenied), "{}")
                .expect_err("must report")
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    #[test]
    fn stderr_writes_a_whole_json_line_even_with_partial_writes() {
        struct Partial(Vec<u8>);
        impl Write for Partial {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.push(b[0]);
                Ok(1)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut writer = Partial(Vec::new());
        write_line(&mut writer, "{\"event\":\"x\"}").expect("write");
        assert_eq!(writer.0, b"{\"event\":\"x\"}\n");
    }
}
