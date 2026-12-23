//! Bounded, drainable auth writes. Login retains inline overflow; recovery
//! and registration reject overflow uniformly, each in its own pool. Tasks hold only their own queue permit.
use metrilark_storage::auth::AuthError;
use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Semaphore;

pub(crate) const FAILURE_WRITE_LIMIT: u32 = 32;
// Below the service's eight-second drain; includes scheduling and pool acquisition.
pub(crate) const FAILURE_WRITE_DEADLINE: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(6);
/// Failed login-miss persistence or drain, labelled only by a closed diagnostic code.
const FAILURE_WRITES_TOTAL: &str = "auth_login_failure_write_failures_total";
const RECOVERY_WRITES_TOTAL: &str = "auth_recovery_write_failures_total";
const REGISTRATION_WRITES_TOTAL: &str = "auth_registration_write_failures_total";
/// The closed `code` labels of the recovery and registration counters. The
/// increments and the zeroing at start both read them from here, so every
/// series the alert can see exists from the start at 0.
const BACKGROUND_WRITE_CODES: [&str; 3] = ["error", "deadline", "overflow"];

#[derive(Clone, Copy, Debug)]
enum WriteKind {
    Login,
    Recovery,
    Registration,
}
#[derive(Clone, Copy)]
enum Failure {
    Error,
    Deadline,
    Overflow,
    ShutdownDeadline,
}
impl Failure {
    /// Label of the recovery and registration counters; a shutdown deadline is a deadline.
    fn background_code(self) -> &'static str {
        let [error, deadline, overflow] = BACKGROUND_WRITE_CODES;
        match self {
            Failure::Error => error,
            Failure::Deadline | Failure::ShutdownDeadline => deadline,
            Failure::Overflow => overflow,
        }
    }
}

/// Creates every recovery and registration failure series at 0 (called at
/// start with the other alert counters): a failure soon after a restart is
/// then an increase, and the alert's born terms are only a backstop.
pub(crate) fn zero_background_write_counters() {
    for code in BACKGROUND_WRITE_CODES {
        metrics::counter!(RECOVERY_WRITES_TOTAL, "code" => code).increment(0);
        metrics::counter!(REGISTRATION_WRITES_TOTAL, "code" => code).increment(0);
    }
}

#[derive(Debug)]
pub(crate) struct FailureWrites {
    limit: u32,
    kind: WriteKind,
    slots: Arc<Semaphore>,
    stopping: Mutex<bool>,
    #[cfg(all(test, feature = "test-hooks"))]
    gate: Mutex<Option<Arc<WriteGate>>>,
}
#[cfg(all(test, feature = "test-hooks"))]
#[derive(Debug, Default)]
pub(super) struct WriteGate {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[cfg(all(test, feature = "test-hooks"))]
impl WriteGate {
    pub(super) async fn started(&self) {
        self.started.notified().await;
    }
    pub(super) fn release(&self) {
        self.release.notify_one();
    }
}
impl FailureWrites {
    pub(crate) fn new() -> Self {
        Self::with_limit(FAILURE_WRITE_LIMIT)
    }
    pub(crate) fn recovery() -> Self {
        Self::configured(FAILURE_WRITE_LIMIT, WriteKind::Recovery)
    }
    pub(crate) fn registration() -> Self {
        Self::configured(FAILURE_WRITE_LIMIT, WriteKind::Registration)
    }
    fn with_limit(limit: u32) -> Self {
        Self::configured(limit, WriteKind::Login)
    }
    fn configured(limit: u32, kind: WriteKind) -> Self {
        Self {
            limit,
            kind,
            slots: Arc::new(Semaphore::new(limit as usize)),
            stopping: Mutex::new(false),
            #[cfg(all(test, feature = "test-hooks"))]
            gate: Mutex::new(None),
        }
    }
    pub(crate) async fn submit(
        &self,
        write: impl Future<Output = Result<(), AuthError>> + Send + 'static,
    ) {
        let deadline = tokio::time::Instant::now() + FAILURE_WRITE_DEADLINE;
        if let Err(write) = self.enqueue(deadline, write) {
            // Login retains the attempt on saturation or shutdown.
            persist(self.kind, deadline, write).await;
        }
    }
    /// Recovery and registration never poll a rejected future, including during shutdown.
    pub(crate) fn try_submit(
        &self,
        write: impl Future<Output = Result<(), AuthError>> + Send + 'static,
    ) -> Result<(), ()> {
        let deadline = tokio::time::Instant::now() + FAILURE_WRITE_DEADLINE;
        self.enqueue(deadline, write).map_err(|_| {
            report_write(self.kind, Failure::Overflow);
        })
    }
    fn enqueue<F>(&self, deadline: tokio::time::Instant, write: F) -> Result<(), F>
    where
        F: Future<Output = Result<(), AuthError>> + Send + 'static,
    {
        // Closing admission and spawning share one lock: shutdown cannot
        // acquire all permits before a previously admitted task owns its permit.
        let stopping = self.stopping.lock().expect("write admission");
        if *stopping {
            return Err(write);
        }
        let Ok(permit) = self.slots.clone().try_acquire_owned() else {
            return Err(write);
        };
        #[cfg(all(test, feature = "test-hooks"))]
        let gate = self.gate.lock().expect("write gate").take();
        let kind = self.kind;
        tokio::spawn(async move {
            let _permit = permit;
            #[cfg(all(test, feature = "test-hooks"))]
            let write = async move {
                if let Some(gate) = gate {
                    gate.started.notify_one();
                    gate.release.notified().await;
                }
                write.await
            };
            persist(kind, deadline, write).await;
        });
        Ok(())
    }
    pub(crate) async fn shutdown(&self) {
        *self.stopping.lock().expect("failure admission") = true;
        self.drain().await;
    }
    async fn drain(&self) {
        // Tasks own their permits until persistence completes (including timeout).
        // Acquiring the whole capacity therefore waits for every admitted task.
        if tokio::time::timeout(
            SHUTDOWN_TIMEOUT,
            self.slots.clone().acquire_many_owned(self.limit),
        )
        .await
        .is_err()
        {
            report_write(self.kind, Failure::ShutdownDeadline);
        }
    }
    #[cfg(all(test, feature = "test-hooks"))]
    pub(super) async fn settle(&self) {
        self.drain().await;
    }
    #[cfg(all(test, feature = "test-hooks"))]
    pub(super) fn pause_next(&self) -> Arc<WriteGate> {
        let gate = Arc::new(WriteGate::default());
        *self.gate.lock().expect("write gate") = Some(gate.clone());
        gate
    }
}
async fn persist(
    kind: WriteKind,
    deadline: tokio::time::Instant,
    write: impl Future<Output = Result<(), AuthError>>,
) {
    let code = match tokio::time::timeout_at(deadline, write).await {
        Ok(Ok(())) => return,
        Ok(Err(_)) => Failure::Error,
        Err(_) => Failure::Deadline,
    };
    report_write(kind, code);
}

fn report_write(kind: WriteKind, failure: Failure) {
    // Literal metric names per arm keep the alert-metrics scan complete.
    let code = match kind {
        WriteKind::Login => {
            let code = match failure {
                Failure::Error => "auth_login_failure_write_failed",
                Failure::Deadline => "auth_login_failure_write_deadline",
                Failure::ShutdownDeadline => "auth_login_failure_shutdown_deadline",
                Failure::Overflow => "auth_login_failure_write_overflow",
            };
            metrics::counter!(FAILURE_WRITES_TOTAL, "code" => code).increment(1);
            code
        }
        WriteKind::Recovery => {
            let code = match failure {
                Failure::Error => "auth_recovery_write_failed",
                Failure::Deadline => "auth_recovery_write_deadline",
                Failure::Overflow => "auth_recovery_write_overflow",
                Failure::ShutdownDeadline => "auth_recovery_shutdown_deadline",
            };
            metrics::counter!(RECOVERY_WRITES_TOTAL, "code" => failure.background_code())
                .increment(1);
            code
        }
        WriteKind::Registration => {
            let code = match failure {
                Failure::Error => "auth_registration_write_failed",
                Failure::Deadline => "auth_registration_write_deadline",
                Failure::Overflow => "auth_registration_write_overflow",
                Failure::ShutdownDeadline => "auth_registration_shutdown_deadline",
            };
            metrics::counter!(REGISTRATION_WRITES_TOTAL, "code" => failure.background_code())
                .increment(1);
            code
        }
    };
    // Never format the candidate, database error or bound values.
    tracing::warn!(target: "metrilark_api::auth", code);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("logs").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn failure_counter_increments_with_only_closed_code_labels() {
        let recorder = metrilark_server::metrics::recorder_builder()
            .expect("buckets")
            .build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let writes = FailureWrites::new();
        writes.submit(async { Ok(()) }).await;
        writes.drain().await;
        assert!(
            handle.render().is_empty(),
            "success must not count as failure"
        );

        for count in 1..=2 {
            writes.submit(async { Err(AuthError::Unavailable) }).await;
            writes.drain().await;
            let text = handle.render();
            let samples: Vec<_> = text
                .lines()
                .filter(|line| !line.starts_with('#') && !line.is_empty())
                .collect();
            assert_eq!(
                samples,
                [format!(
                    r#"auth_login_failure_write_failures_total{{code="auth_login_failure_write_failed"}} {count}"#
                )],
                "{text}"
            );
        }

        persist(
            WriteKind::Login,
            tokio::time::Instant::now(),
            std::future::pending(),
        )
        .await;
        let text = handle.render();
        let mut samples: Vec<_> = text
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .collect();
        samples.sort_unstable();
        // Exact samples also exclude any additional labels or personal data.
        assert_eq!(
            samples,
            [
                r#"auth_login_failure_write_failures_total{code="auth_login_failure_write_deadline"} 1"#,
                r#"auth_login_failure_write_failures_total{code="auth_login_failure_write_failed"} 2"#,
            ],
            "{text}"
        );
    }

    #[tokio::test]
    async fn failures_and_deadlines_log_only_closed_codes() {
        use metrilark_core::telemetry::{self, LogFormat};
        use tracing::instrument::WithSubscriber;
        let logs = Captured::default();
        let sink = logs.clone();
        let subscriber = telemetry::subscriber(LogFormat::Json, Some("info"), move || sink.clone())
            .expect("subscriber");
        async {
            persist(
                WriteKind::Login,
                tokio::time::Instant::now() + FAILURE_WRITE_DEADLINE,
                async { Err(AuthError::Unavailable) },
            )
            .await;
            persist(
                WriteKind::Login,
                tokio::time::Instant::now(),
                std::future::pending(),
            )
            .await;
        }
        .with_subscriber(subscriber)
        .await;
        let output = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let events: Vec<serde_json::Value> = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.len(), 2, "{output}");
        for (event, expected) in events.iter().zip([
            "auth_login_failure_write_failed",
            "auth_login_failure_write_deadline",
        ]) {
            assert_eq!(event["code"], expected, "{output}");
            // The production formatter adds envelope fields; the payload is only a code.
            assert!(
                event.as_object().unwrap().keys().all(|key| [
                    "timestamp",
                    "level",
                    "target",
                    "service",
                    "version",
                    "code"
                ]
                .contains(&key.as_str())),
                "{output}"
            );
        }
    }

    #[tokio::test]
    async fn recovery_errors_deadlines_and_overflow_have_only_closed_codes() {
        use metrilark_core::telemetry::{self, LogFormat};
        use tracing::instrument::WithSubscriber;
        let recorder = metrilark_server::metrics::recorder_builder()
            .unwrap()
            .build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let logs = Captured::default();
        let sink = logs.clone();
        let subscriber =
            telemetry::subscriber(LogFormat::Json, Some("info"), move || sink.clone()).unwrap();
        async {
            persist(
                WriteKind::Recovery,
                tokio::time::Instant::now() + FAILURE_WRITE_DEADLINE,
                async { Err(AuthError::Unavailable) },
            )
            .await;
            persist(
                WriteKind::Recovery,
                tokio::time::Instant::now(),
                std::future::pending(),
            )
            .await;
            let writes = FailureWrites::configured(1, WriteKind::Recovery);
            let (release, blocked) = oneshot::channel();
            assert!(
                writes
                    .try_submit(async move {
                        blocked.await.unwrap();
                        Ok(())
                    })
                    .is_ok()
            );
            assert!(
                writes
                    .try_submit(async { panic!("overflow must never poll this future") })
                    .is_err()
            );
            release.send(()).unwrap();
            writes.shutdown().await;
        }
        .with_subscriber(subscriber)
        .await;
        let rendered = handle.render();
        let mut samples: Vec<_> = rendered
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        samples.sort_unstable();
        assert_eq!(
            samples,
            [
                r#"auth_recovery_write_failures_total{code="deadline"} 1"#,
                r#"auth_recovery_write_failures_total{code="error"} 1"#,
                r#"auth_recovery_write_failures_total{code="overflow"} 1"#,
            ]
        );
        let output = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let events: Vec<serde_json::Value> = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.len(), 3, "{output}");
        for (event, code) in events.iter().zip([
            "auth_recovery_write_failed",
            "auth_recovery_write_deadline",
            "auth_recovery_write_overflow",
        ]) {
            assert_eq!(event["code"], code);
            assert!(
                event.as_object().unwrap().keys().all(|key| [
                    "timestamp",
                    "level",
                    "target",
                    "service",
                    "version",
                    "code",
                ]
                .contains(&key.as_str())),
                "{output}"
            );
        }
    }

    #[tokio::test]
    async fn registration_pool_is_separate_and_reports_only_closed_codes() {
        let recorder = metrilark_server::metrics::recorder_builder()
            .unwrap()
            .build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let registration = FailureWrites::registration();
        let recovery = FailureWrites::recovery();
        let login = FailureWrites::new();
        let mut releases = Vec::new();
        for _ in 0..FAILURE_WRITE_LIMIT {
            let (release, blocked) = oneshot::channel();
            releases.push(release);
            assert!(
                registration
                    .try_submit(async move {
                        blocked.await.unwrap();
                        Ok(())
                    })
                    .is_ok()
            );
        }
        assert!(
            registration
                .try_submit(async { panic!("overflow must never poll this future") })
                .is_err()
        );
        // A full registration pool leaves recovery and login admission untouched.
        assert!(recovery.try_submit(async { Ok(()) }).is_ok());
        login.submit(async { Ok(()) }).await;
        recovery.drain().await;
        login.drain().await;
        persist(
            WriteKind::Registration,
            tokio::time::Instant::now(),
            std::future::pending(),
        )
        .await;
        persist(
            WriteKind::Registration,
            tokio::time::Instant::now() + FAILURE_WRITE_DEADLINE,
            async { Err(AuthError::Unavailable) },
        )
        .await;
        for release in releases {
            release.send(()).unwrap();
        }
        registration.shutdown().await;
        let rendered = handle.render();
        let mut samples: Vec<_> = rendered
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        samples.sort_unstable();
        assert_eq!(
            samples,
            [
                r#"auth_registration_write_failures_total{code="deadline"} 1"#,
                r#"auth_registration_write_failures_total{code="error"} 1"#,
                r#"auth_registration_write_failures_total{code="overflow"} 1"#,
            ],
            "{rendered}"
        );
    }

    #[test]
    fn zeroing_creates_every_series_a_failure_can_increment() {
        let recorder = metrilark_server::metrics::recorder_builder()
            .unwrap()
            .build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        let series = |rendered: &str| -> Vec<String> {
            let mut names: Vec<String> = rendered
                .lines()
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(|line| line.rsplit_once(' ').unwrap().0.to_owned())
                .collect();
            names.sort_unstable();
            names
        };
        zero_background_write_counters();
        let rendered = handle.render();
        let zeroed = series(&rendered);
        let mut expected: Vec<String> = ["recovery", "registration"]
            .into_iter()
            .flat_map(|kind| {
                ["deadline", "error", "overflow"]
                    .map(|code| format!(r#"auth_{kind}_write_failures_total{{code="{code}"}}"#))
            })
            .collect();
        expected.sort_unstable();
        assert_eq!(zeroed, expected, "{rendered}");
        assert!(
            rendered
                .lines()
                .filter(|l| !l.starts_with('#') && !l.is_empty())
                .all(|l| l.ends_with(" 0"))
        );
        for kind in [WriteKind::Recovery, WriteKind::Registration] {
            for failure in [
                Failure::Error,
                Failure::Deadline,
                Failure::Overflow,
                Failure::ShutdownDeadline,
            ] {
                report_write(kind, failure);
            }
        }
        // No failure creates a series that the zeroing at start missed.
        assert_eq!(series(&handle.render()), zeroed);
    }

    #[tokio::test]
    async fn recovery_drains_independently_of_blocked_mail_and_login() {
        use metrilark_core::shutdown::Shutdown;
        use metrilark_server::service;
        let login = Arc::new(FailureWrites::new());
        let recovery = Arc::new(FailureWrites::recovery());
        let (release_login, blocked_login) = oneshot::channel();
        login
            .submit(async move {
                blocked_login.await.unwrap();
                Ok(())
            })
            .await;
        let (release_recovery, blocked_recovery) = oneshot::channel();
        assert!(
            recovery
                .try_submit(async move {
                    blocked_recovery.await.unwrap();
                    Ok(())
                })
                .is_ok()
        );
        let mail: service::Job = Box::new(|_| Box::pin(std::future::pending()));
        let (signal, received) = oneshot::channel();
        let shutdown = Shutdown::on(async move {
            received.await.unwrap();
        });
        let mut jobs = crate::background_jobs(
            mail,
            login.clone(),
            recovery.clone(),
            Arc::new(FailureWrites::registration()),
        )
        .into_iter();
        let mail = tokio::spawn(jobs.next().unwrap()(shutdown.clone()));
        let mut drain = tokio::spawn(jobs.next().unwrap()(shutdown));
        signal.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut drain)
                .await
                .is_err()
        );
        assert!(*login.stopping.lock().unwrap());
        assert!(
            *recovery.stopping.lock().unwrap(),
            "login must not delay recovery admission closure"
        );
        assert!(
            recovery
                .try_submit(async { panic!("shutdown cannot run recovery inline") })
                .is_err()
        );
        release_login.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut drain)
                .await
                .is_err(),
            "recovery still owns its permit"
        );
        release_recovery.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), drain)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!mail.is_finished());
        mail.abort();
        assert!(mail.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn overflow_runs_inline_and_shutdown_drains_tracked_tasks() {
        let writes = Arc::new(FailureWrites::with_limit(1));
        let (release, blocked) = oneshot::channel();
        let (finished, done) = oneshot::channel();
        writes
            .submit(async move {
                blocked.await.expect("release tracked write");
                finished.send(()).expect("observe tracked completion");
                Ok(())
            })
            .await;
        assert_eq!(writes.slots.available_permits(), 0);
        let (release_inline, blocked_inline) = oneshot::channel();
        let inline = writes.submit(async move {
            blocked_inline.await.expect("release inline write");
            Ok(())
        });
        tokio::pin!(inline);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut inline)
                .await
                .is_err(),
            "overflow must await persistence"
        );
        assert_eq!(writes.slots.available_permits(), 0, "cap remains fixed");
        release_inline.send(()).unwrap();
        inline.await;
        let drain = writes.shutdown();
        tokio::pin!(drain);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut drain)
                .await
                .is_err(),
            "shutdown must await the tracked write"
        );
        release.send(()).unwrap();
        drain.await;
        done.await.expect("write completed before shutdown");
        assert_eq!(writes.slots.available_permits(), 1);
        // Late requests during listener drain cannot enqueue after the waiter exits.
        let (release_late, blocked_late) = oneshot::channel();
        let late = writes.submit(async move {
            blocked_late.await.expect("release late write");
            Ok(())
        });
        tokio::pin!(late);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut late)
                .await
                .is_err()
        );
        assert_eq!(writes.slots.available_permits(), 1);
        release_late.send(()).unwrap();
        late.await;
    }

    #[tokio::test]
    async fn writes_after_shutdown_begins_run_inline() {
        let writes = FailureWrites::with_limit(2);
        let (release, blocked) = oneshot::channel();
        writes
            .submit(async move {
                blocked.await.expect("release background write");
                Ok(())
            })
            .await;
        let drain = writes.shutdown();
        tokio::pin!(drain);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut drain)
                .await
                .is_err()
        );
        assert!(*writes.stopping.lock().unwrap());
        let (release_inline, blocked_inline) = oneshot::channel();
        let inline = writes.submit(async move {
            blocked_inline.await.expect("release new inline write");
            Ok(())
        });
        tokio::pin!(inline);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut inline)
                .await
                .is_err(),
            "new writes must await persistence once shutdown begins"
        );
        release.send(()).unwrap();
        drain.await;
        // Inline writes belong to their requests; background drain can finish first.
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut inline)
                .await
                .is_err()
        );
        release_inline.send(()).unwrap();
        inline.await;
        assert_eq!(writes.slots.available_permits(), 2);
    }

    #[tokio::test]
    async fn shutdown_drains_independently_of_blocked_mail_poll() {
        use metrilark_core::shutdown::Shutdown;
        use metrilark_server::service;
        let writes = Arc::new(FailureWrites::with_limit(2));
        let (release_write, blocked_write) = oneshot::channel();
        writes
            .submit(async move {
                blocked_write.await.expect("release background write");
                Ok(())
            })
            .await;
        let (mail_started, started) = oneshot::channel();
        let mail: service::Job = Box::new(move |_| {
            Box::pin(async move {
                mail_started.send(()).unwrap();
                std::future::pending().await
            })
        });
        let (signal, received) = oneshot::channel();
        let shutdown = Shutdown::on(async move {
            received.await.unwrap();
        });
        let mut jobs = crate::background_jobs(
            mail,
            writes.clone(),
            Arc::new(FailureWrites::recovery()),
            Arc::new(FailureWrites::registration()),
        )
        .into_iter();
        let mail = tokio::spawn(jobs.next().unwrap()(shutdown.clone()));
        let mut drain = tokio::spawn(jobs.next().unwrap()(shutdown));
        started.await.unwrap();
        signal.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut drain)
                .await
                .is_err()
        );
        assert!(
            *writes.stopping.lock().unwrap(),
            "mail must not delay closing admission"
        );
        let (release_inline, blocked_inline) = oneshot::channel();
        let inline = writes.submit(async move {
            blocked_inline.await.unwrap();
            Ok(())
        });
        tokio::pin!(inline);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut inline)
                .await
                .is_err()
        );
        release_write.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), drain)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            !mail.is_finished(),
            "mail is still blocked while failure drain completed"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut inline)
                .await
                .is_err()
        );
        release_inline.send(()).unwrap();
        inline.await;
        mail.abort();
        assert!(mail.await.unwrap_err().is_cancelled());
    }
}
