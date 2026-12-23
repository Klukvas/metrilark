use super::*;
use axum::routing::get;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

#[test]
fn bootstrap_child() {
    if std::env::var("METRILARK_BOOTSTRAP_CANARY").as_deref() != Ok("child") {
        return;
    }
    assert!(bootstrap("canary", "1.0.0").is_err());
}

/// A journal section that the registry does not know is reported as the
/// bare `invalid_configuration`, and the operator has to guess the key.
#[test]
fn journal_database_settings_are_reported_by_their_key() {
    use metrilark_core::config::EnvSource;
    use std::collections::HashMap;

    for section in [
        "journal_sampler_db",
        "journal_maint_db",
        "journal_maint_standby_db",
        "journal_worker_db",
        "journal_ledger_db",
        "ledger_db",
        "deletion_runner_db",
    ] {
        for (key, pairs) in [
            ("host", vec![("HOST", "")]),
            ("port", vec![("PORT", "0")]),
            ("user", vec![("USER", "")]),
            ("database", vec![("DATABASE", "")]),
            ("max_connections", vec![("MAX_CONNECTIONS", "0")]),
            ("acquire_timeout_ms", vec![("ACQUIRE_TIMEOUT_MS", "99")]),
            (
                "password",
                vec![("PASSWORD", "inline"), ("PASSWORD_FILE", "/also/a/file")],
            ),
        ] {
            let environment: HashMap<String, String> = pairs
                .into_iter()
                .map(|(name, value)| {
                    (
                        format!("METRILARK__{}__{name}", section.to_ascii_uppercase()),
                        value.to_owned(),
                    )
                })
                .collect();
            let error = Settings::load_from(EnvSource::Map(environment)).expect_err("invalid");
            assert_eq!(
                configuration_diagnostic_codes(&error),
                vec![format!("{section}.{key}")]
            );
        }
    }
}

#[test]
fn bootstrap_stderr_never_echoes_opaque_unknown_configuration_keys() {
    for key in [
        "METRILARK__CONTROL_DB__CANARY_OPAQUE_PROPERTY",
        "METRILARK__CANARY_OPAQUE_SECTION__HOST",
        "METRILARK__API__LISTEN_ADDR",
    ] {
        let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .env_clear()
            .env("METRILARK_BOOTSTRAP_CANARY", "child")
            .env(key, "canary_opaque_value")
            .args([
                "--exact",
                "service::tests::bootstrap_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .output()
            .expect("child");
        let stdout = String::from_utf8(output.stdout).expect("stdout");
        let stderr = String::from_utf8(output.stderr).expect("stderr");
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(!stderr.is_empty(), "the diagnostic ran");
        assert!(
            !stdout.contains("canary_opaque") && !stderr.contains("canary_opaque"),
            "{stdout}\n{stderr}"
        );
    }
}

#[test]
fn bootstrap_keeps_known_static_diagnostic_controls() {
    for (key, value, expected) in [
        (
            "METRILARK__CONTROL_DB__MAX_CONNECTIONS",
            "0",
            "control_db.max_connections",
        ),
        ("RUST_LOG", "canary_opaque_bad_filter", "RUST_LOG"),
    ] {
        let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .env_clear()
            .env("METRILARK_BOOTSTRAP_CANARY", "child")
            .env("METRILARK__ENV", "test")
            .env(key, value)
            .args([
                "--exact",
                "service::tests::bootstrap_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .output()
            .expect("child");
        let stdout = String::from_utf8(output.stdout).expect("stdout");
        let stderr = String::from_utf8(output.stderr).expect("stderr");
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stderr.contains(expected), "{stderr}");
        assert!(
            !stdout.contains("canary_opaque") && !stderr.contains("canary_opaque"),
            "{stdout}\n{stderr}"
        );
    }
    for field in [
        "control_db.password",
        "journal_db.password",
        "clickhouse.password",
    ] {
        let error = SecretError::Missing {
            field: field.to_owned(),
        };
        let safe = super::secret_log_error(&error);
        assert!(safe.as_str().contains(&format!("{field}_file")));
    }
}

#[test]
fn fatal_startup_child() {
    if std::env::var("METRILARK_FATAL_STARTUP_CHILD").as_deref() != Ok("child") {
        return;
    }
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let result = runtime.block_on(main(Spec {
        name: "startup-test",
        version: "test",
        build: |_| {
            Ok(CheckedComponents {
                components: Components {
                    probes: vec![],
                    public: None,
                    routes: vec![],
                    jobs: vec![],
                    post_drain_jobs: vec![],
                },
                startup: Box::pin(async { Err("startup_refused") }),
            })
        },
        ops_addr: |settings| settings.ingest.ops_listen_addr,
    }));
    assert_eq!(result, ExitCode::from(EXIT_CONFIG));
}

#[test]
fn fatal_startup_returns_config_exit_before_binding() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("occupied port");
    let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
        .env_clear()
        .env("METRILARK_FATAL_STARTUP_CHILD", "child")
        .env("METRILARK__ENV", "test")
        .env(
            "METRILARK__INGEST__OPS_LISTEN_ADDR",
            taken.local_addr().unwrap().to_string(),
        )
        .args([
            "--exact",
            "service::tests::fatal_startup_child",
            "--nocapture",
        ])
        .output()
        .expect("child");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stdout} {stderr}");
    assert!(stderr.contains("startup_refused"), "{stderr}");
    assert!(stdout.contains("\"code\":\"startup_refused\""), "{stdout}");
    assert!(!stdout.contains("\"message\":\"listening\""), "{stdout}");
}

#[derive(Clone, Default)]
struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn stuck_job_drain_logs_remaining_count_and_timeout() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = metrilark_core::telemetry::subscriber(
        metrilark_core::telemetry::LogFormat::Json,
        Some("warn"),
        move || writer.clone(),
    )
    .expect("subscriber");
    let _guard = tracing::subscriber::set_default(subscriber);
    let mut svc = service(None, Duration::from_millis(10));
    svc.jobs
        .push(Box::new(|_| Box::pin(std::future::pending())));
    svc.run(Shutdown::on(async {})).await.expect("shutdown");
    let output = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    let event: serde_json::Value = output
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|event| event["message"] == "background job drain timed out, aborting jobs")
        .expect("abort warning");
    assert_eq!(event["level"], "WARN");
    assert_eq!(event["reason"], "jobs_remaining_1");
    assert_eq!(event["timeout_ms"], 10);
}

fn free_port() -> SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("addr")
}

async fn connect(addr: SocketAddr) -> tokio::net::TcpStream {
    for _ in 0..100 {
        if let Ok(stream) = tokio::net::TcpStream::connect(addr).await {
            return stream;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("service never listened on {addr}");
}

fn service(public: Option<(SocketAddr, Router)>, drain_timeout: Duration) -> Service {
    Service {
        name: "test",
        public,
        routes: Vec::new(),
        jobs: Vec::new(),
        post_drain_jobs: Vec::new(),
        ops_addr: free_port(),
        readiness: Readiness::new(Vec::new(), Duration::from_millis(500)),
        metrics: None,
        drain_timeout,
        drain_notice: Duration::from_millis(500),
        post_drain_timeout: drain_timeout,
    }
}

#[tokio::test]
async fn ops_only_service_stops_when_shutdown_fires() {
    let (stop, stopped) = oneshot::channel::<()>();
    let svc = service(None, Duration::from_secs(5));
    let ops_addr = svc.ops_addr;
    let running = tokio::spawn(svc.run(Shutdown::on(async {
        let _ = stopped.await;
    })));

    let mut stream = connect(ops_addr).await;
    stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
        .await
        .expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("read");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");

    stop.send(()).expect("service is running");
    let result = tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("stops promptly")
        .expect("task did not panic");
    assert!(result.is_ok());
}

async fn status_line(addr: SocketAddr, path: &str) -> String {
    let mut stream = connect(addr).await;
    let request = format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("read");
    response.lines().next().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn readyz_answers_503_while_the_listener_is_still_up_after_shutdown() {
    let (stop, stopped) = oneshot::channel::<()>();
    let mut svc = service(None, Duration::from_secs(5));
    svc.drain_notice = Duration::from_secs(2);
    let ops_addr = svc.ops_addr;
    let running = tokio::spawn(svc.run(Shutdown::on(async {
        let _ = stopped.await;
    })));

    assert_eq!(status_line(ops_addr, "/readyz").await, "HTTP/1.1 200 OK");
    stop.send(()).expect("service is running");
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert_eq!(
        status_line(ops_addr, "/readyz").await,
        "HTTP/1.1 503 Service Unavailable"
    );
    assert_eq!(status_line(ops_addr, "/healthz").await, "HTTP/1.1 200 OK");
    let result = tokio::time::timeout(Duration::from_secs(8), running)
        .await
        .expect("stops after the notice")
        .expect("task did not panic");
    assert!(result.is_ok());
}

#[tokio::test]
async fn stuck_request_is_cut_off_after_the_drain_timeout() {
    let public_addr = free_port();
    let router = Router::new().route(
        "/slow",
        get(|| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            "late"
        }),
    );
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn(
        service(Some((public_addr, router)), Duration::from_millis(200)).run(Shutdown::on(async {
            let _ = stopped.await;
        })),
    );

    let mut stream = connect(public_addr).await;
    stream
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .expect("write");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let started = Instant::now();
    stop.send(()).expect("service is running");
    let result = tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("drain deadline ends the run")
        .expect("task did not panic");
    assert!(result.is_ok());
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn background_jobs_start_only_after_all_listeners_bind() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let ran = Arc::new(AtomicBool::new(false));
    let seen = ran.clone();
    let mut svc = service(
        Some((taken.local_addr().expect("address"), Router::new())),
        Duration::from_millis(100),
    );
    svc.jobs.push(Box::new(move |_| {
        Box::pin(async move {
            seen.store(true, Ordering::SeqCst);
            Ok(())
        })
    }));
    assert!(svc.run(Shutdown::on(std::future::pending())).await.is_err());
    assert!(!ran.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_failed_job_stops_service_and_cancels_sibling_jobs() {
    let (stopped, stopped_rx) = oneshot::channel();
    let mut svc = service(None, Duration::from_secs(1));
    svc.jobs.push(Box::new(move |shutdown| {
        Box::pin(async move {
            shutdown.requested().await;
            let _ = stopped.send(());
            Ok(())
        })
    }));
    svc.jobs.push(Box::new(|_| Box::pin(async { Err(()) })));
    let result = svc.run(Shutdown::on(std::future::pending())).await;
    assert!(result.is_err());
    assert!(stopped_rx.await.is_ok());
}

/// The interleaving itself needs two runtime threads to line up, so the
/// verdict is checked here and the process tests cover the rest: a job that
/// ended cleanly while shutdown was requested is the stop; before it, a
/// failure.
#[tokio::test]
async fn a_job_that_ends_on_the_shutdown_request_is_not_a_failure() {
    let (request, requested) = oneshot::channel::<()>();
    let shutdown = Shutdown::on(async {
        let _ = requested.await;
    });
    assert!(!shutdown.is_requested());
    assert!(matches!(
        Stop::JobEnded(Some(Ok(Ok(())))).or_requested(shutdown.is_requested()),
        Stop::JobEnded(_)
    ));
    request.send(()).expect("trigger is waiting");
    shutdown.clone().requested().await;
    assert!(shutdown.is_requested());
    assert!(matches!(
        Stop::JobEnded(Some(Ok(Ok(())))).or_requested(shutdown.is_requested()),
        Stop::Requested
    ));
    assert!(matches!(
        Stop::Served(Err(std::io::Error::other("x"))).or_requested(true),
        Stop::Served(Err(_))
    ));
}

#[tokio::test]
async fn a_job_that_failed_stays_a_failure_when_shutdown_is_requested() {
    assert!(matches!(
        Stop::JobEnded(Some(Ok(Err(())))).or_requested(true),
        Stop::JobEnded(Some(Ok(Err(()))))
    ));
}

#[tokio::test]
async fn a_job_that_panicked_stays_a_failure_when_shutdown_is_requested() {
    let panicked = tokio::spawn(async { panic!("job panicked") })
        .await
        .expect_err("the task panicked");
    assert!(matches!(
        Stop::JobEnded(Some(Err(panicked))).or_requested(true),
        Stop::JobEnded(Some(Err(_)))
    ));
}

#[tokio::test]
async fn a_job_that_ends_cleanly_without_a_request_is_still_a_failure() {
    assert!(matches!(
        Stop::JobEnded(Some(Ok(Ok(())))).or_requested(false),
        Stop::JobEnded(Some(Ok(Ok(()))))
    ));
}

#[tokio::test]
async fn taken_port_fails_start_up() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let mut svc = service(None, Duration::from_secs(1));
    svc.ops_addr = taken.local_addr().expect("addr");
    let result = svc.run(Shutdown::on(std::future::pending())).await;
    assert!(result.is_err());
}

/// A full listener drain must not eat the post-drain join budget: the
/// outcome flush still has time after listeners finish (3-06 review).
#[tokio::test]
async fn post_drain_jobs_keep_a_budget_after_a_full_listener_drain() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let public_addr = free_port();
    let release = Arc::new(tokio::sync::Notify::new());
    let hold = release.clone();
    let router = Router::new().route(
        "/hold",
        get(move || {
            let hold = hold.clone();
            async move {
                hold.notified().await;
                "done"
            }
        }),
    );
    let finished = Arc::new(AtomicBool::new(false));
    let done = finished.clone();
    let (stop, stop_rx) = oneshot::channel::<()>();
    // Listener drain is short; post-drain join is long enough for the job.
    let mut svc = service(Some((public_addr, router)), Duration::from_millis(80));
    svc.post_drain_timeout = Duration::from_millis(500);
    svc.post_drain_jobs.push(Box::new(move |shutdown| {
        Box::pin(async move {
            shutdown.requested().await;
            // Needs wall time after the listener drain budget is already gone.
            tokio::time::sleep(Duration::from_millis(120)).await;
            done.store(true, Ordering::SeqCst);
            Ok(())
        })
    }));
    let running = tokio::spawn(svc.run(Shutdown::on(async {
        let _ = stop_rx.await;
    })));
    let mut stream = connect(public_addr).await;
    stream
        .write_all(b"GET /hold HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .expect("write");
    tokio::time::sleep(Duration::from_millis(30)).await;
    stop.send(()).expect("service is running");
    // Hold the request through the whole listener drain window.
    tokio::time::sleep(Duration::from_millis(100)).await;
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(3), running)
        .await
        .expect("stops after post-drain")
        .expect("task did not panic");
    assert!(result.is_ok());
    assert!(
        finished.load(Ordering::SeqCst),
        "post-drain job must finish on its own budget after a full listener drain"
    );
}

/// A post-drain job keeps running through the listener drain and only
/// stops once in-flight requests have finished (3-06 outcome flush).
#[tokio::test]
async fn post_drain_jobs_stop_after_listeners_finish() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let public_addr = free_port();
    let release = Arc::new(tokio::sync::Notify::new());
    let hold = release.clone();
    let request_done = Arc::new(AtomicBool::new(false));
    let done = request_done.clone();
    let router = Router::new().route(
        "/hold",
        get(move || {
            let hold = hold.clone();
            let done = done.clone();
            async move {
                hold.notified().await;
                done.store(true, Ordering::SeqCst);
                "done"
            }
        }),
    );
    let job_stopped = Arc::new(AtomicBool::new(false));
    let stopped = job_stopped.clone();
    let seen_done = request_done.clone();
    let stopped_before_request = Arc::new(AtomicBool::new(false));
    let early = stopped_before_request.clone();
    let (stop, stop_rx) = oneshot::channel::<()>();
    let mut svc = service(Some((public_addr, router)), Duration::from_secs(2));
    svc.post_drain_jobs.push(Box::new(move |shutdown| {
        Box::pin(async move {
            shutdown.requested().await;
            early.store(!seen_done.load(Ordering::SeqCst), Ordering::SeqCst);
            stopped.store(true, Ordering::SeqCst);
            Ok(())
        })
    }));
    let running = tokio::spawn(svc.run(Shutdown::on(async {
        let _ = stop_rx.await;
    })));

    let mut stream = connect(public_addr).await;
    stream
        .write_all(b"GET /hold HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .expect("write");
    tokio::time::sleep(Duration::from_millis(50)).await;
    stop.send(()).expect("service is running");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !job_stopped.load(Ordering::SeqCst),
        "post-drain job must wait for the listener drain"
    );
    release.notify_one();
    let result = tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("stops after drain")
        .expect("task did not panic");
    assert!(result.is_ok());
    assert!(job_stopped.load(Ordering::SeqCst));
    assert!(
        !stopped_before_request.load(Ordering::SeqCst),
        "post-drain shutdown must come after the held request finished"
    );
}
