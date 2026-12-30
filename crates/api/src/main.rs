//! Dashboard auth composition: one primary pool for handlers, one constrained
//! API-owned outbox pool, and the same primary handler pool for readiness.
mod authz;
mod bearer;
mod billing;
mod bounce;
mod dto;
mod error;
mod exports;
mod google;
mod http;
mod operations;
mod passwords;
mod projects;
mod reports;
mod tenancy;

/// 3-07: the golden end-to-end harness lives beside its fixture runner.
/// A plain `cfg(test)` marks it test-only for the tracing inventory.
#[cfg(test)]
#[cfg(feature = "test-hooks")]
#[path = "../../../tests/e2e-golden/mod.rs"]
mod e2e_golden;

use metrilark_core::{
    config::{AuthSecret, AuthSettings, ConfigError, Settings},
    deploy::DeployEnv,
    health::Probe,
};
use metrilark_identity::{
    AuthRateLimiter, DeviceLabels, PasswordEngine, PasswordPepper, PreviousMasterKey, SessionKeys,
};
use metrilark_server::service::{self, CheckedComponents, Components, Spec};
use metrilark_storage::{
    auth::PgAuth,
    billing::{PgProviderOutbox, PgReconcile, PgSubscriptionTimers},
    clickhouse::{self, ClickHouseProbe},
    export::PgExportJobs,
    export_store::{S3ExportSettings, S3ExportStore},
    lifecycle_copy::S3Copy,
    mail::{MailAlert, MailConfig, MailPoll, PgMail},
    quota_notices::PgQuotaNotices,
    sdk_deprecation::PgSdkDeprecation,
};
use std::{process::ExitCode, sync::Arc, time::Duration};

fn main() -> ExitCode {
    // The restore-step-10 command runs before any server part is built.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args
        .first()
        .is_some_and(|first| first == billing::reconcile::COMMAND)
    {
        return billing::reconcile::command(&args);
    }
    service::run(Spec {
        name: "api",
        version: env!("CARGO_PKG_VERSION"),
        build,
        ops_addr: |s| s.api.ops_listen_addr,
    })
}
fn build(settings: &Settings) -> Result<CheckedComponents, &'static str> {
    settings
        .auth
        .validate_api(settings.env)
        .map_err(|error| auth_configuration_field(&settings.auth, error))?;
    let config = &settings.auth;
    let previous = config
        .previous_master_kid
        .map(|kid| {
            Ok::<_, &'static str>(PreviousMasterKey {
                kid,
                secret: auth_key(
                    &config.previous_master,
                    "auth.previous_master",
                    settings.env,
                )?,
                rotated_at: config.master_rotated_at.ok_or("auth.master_rotated_at")?,
            })
        })
        .transpose()?;
    let keys = Arc::new(
        SessionKeys::new(
            config.master_kid,
            auth_key(&config.master, "auth.master", settings.env)?,
            previous,
            auth_key(
                &config.suppression_key,
                "auth.suppression_key",
                settings.env,
            )?,
        )
        .map_err(|_| "auth.master")?,
    );
    let current = PasswordPepper {
        kid: config.pepper_kid,
        secret: auth_key(&config.pepper, "auth.pepper", settings.env)?,
    };
    let previous = config
        .previous_peppers
        .iter()
        .map(|p| {
            Ok(PasswordPepper {
                kid: p.kid,
                secret: auth_key(&p.secret, "auth.previous_peppers", settings.env)?,
            })
        })
        .collect::<Result<Vec<_>, &'static str>>()?;
    let passwords = PasswordEngine::new(current, previous).map_err(|_| "auth.pepper")?;
    let auth = PgAuth::new(&settings.control_db).map_err(|error| match error {
        metrilark_storage::auth::AuthError::InvalidInput => "control_db.user",
        _ => "control_db.password_file",
    })?;
    let probes: Vec<Arc<dyn Probe>> = vec![
        Arc::new(auth.probe()),
        Arc::new(ClickHouseProbe::new(
            clickhouse::client(&settings.clickhouse).map_err(|_| "clickhouse")?,
        )),
    ];
    let credentials = if metrilark_core::secret::given_secret(config.smtp.username.value.as_ref())
        .is_some()
        || metrilark_core::secret::given_path(config.smtp.username.file.as_deref()).is_some()
    {
        Some((
            config
                .smtp
                .username
                .resolve("auth.smtp.username", settings.env)
                .map_err(|_| "auth.smtp.username")?,
            config
                .smtp
                .password
                .resolve("auth.smtp.password", settings.env)
                .map_err(|_| "auth.smtp.password")?,
        ))
    } else {
        None
    };
    let mail = PgMail::new(
        &settings.control_db,
        MailConfig {
            host: config.smtp.host.clone(),
            port: config.smtp.port,
            from: config.smtp.from.clone(),
            origin: config.origin.clone(),
            starttls: config.smtp.starttls,
            env: settings.env,
            credentials,
            google: config.google.is_enabled(),
        },
        keys.clone(),
    )
    .map_err(|_| "auth.smtp")?;
    let bounce = bounce::job(config, settings.env, mail.bounce_worker())?;
    let notices =
        PgQuotaNotices::new(&settings.control_db, keys.clone()).map_err(|_| "control_db.user")?;
    let deprecations =
        PgSdkDeprecation::new(&settings.control_db, keys.clone()).map_err(|_| "control_db.user")?;
    let timers = PgSubscriptionTimers::new(&settings.control_db, keys.clone())
        .map_err(|_| "control_db.user")?;
    let outbox = PgProviderOutbox::new(&settings.control_db).map_err(|_| "control_db.user")?;
    let reconcile = PgReconcile::new(&settings.control_db).map_err(|_| "control_db.user")?;
    let query_ch = clickhouse::client_with_timeouts_named(
        &settings.clickhouse_query,
        "clickhouse_query",
        None,
    )
    .map_err(|_| "clickhouse_query")?;
    let bucket = export_bucket(settings)?;
    let app = http::App {
        tenancy: auth.tenancy(keys.clone()),
        plan: Arc::new(metrilark_control::plan::RealPlan),
        copy: Arc::new(S3Copy::from_config(&settings.lifecycle_copy, settings.env)?),
        auth,
        keys,
        passwords,
        rates: Arc::new(AuthRateLimiter::new().map_err(|_| "auth_randomness")?),
        login_failures: Arc::new(passwords::failures::FailureWrites::new()),
        recovery_writes: Arc::new(passwords::failures::FailureWrites::recovery()),
        registration_writes: Arc::new(passwords::failures::FailureWrites::registration()),
        devices: Arc::new(DeviceLabels::new().map_err(|_| "auth_device_rules")?),
        google: google::GoogleClient::from_settings(&config.google, &config.origin, settings.env)?,
        origin: config.origin.clone(),
        trusted_proxies: config.trusted_proxies.clone(),
        query_ch: Some(query_ch),
        checkpoint_stream: settings.processing.stream.clone(),
        report_queue: Arc::new(reports::ReportQueue::new()),
        billing: billing::Providers::from_settings(&settings.billing, settings.env)?,
        downloads: exports::download::Downloads::new(Arc::new(bucket.clone())),
    };
    let exports = Arc::new(export_runner(settings, &app, bucket)?);
    let providers = app.billing.clone();
    let failures = app.login_failures.clone();
    let recovery = app.recovery_writes.clone();
    let registration = app.registration_writes.clone();
    let (router, routes) = http::router(app);
    let job: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    biased;
                    ()=shutdown.clone().requested()=>return Ok(()),
                    _ = interval.tick() => report_mail(mail.poll().await),
                }
            }
        })
    });
    let mut jobs = background_jobs(job, failures, recovery, registration);
    jobs.push(bounce);
    jobs.push(quota_notice_job(notices));
    jobs.push(sdk_deprecation_job(deprecations));
    jobs.push(billing::timer::job(timers));
    jobs.push(billing::outbox::job(outbox, providers.clone()));
    jobs.push(billing::reconcile::job(reconcile, providers));
    jobs.extend(exports::runner::jobs(&exports));
    Ok(CheckedComponents {
        components: Components {
            probes,
            public: Some((settings.api.listen_addr, router)),
            routes,
            jobs,
            post_drain_jobs: Vec::new(),
        },
        startup: Box::pin(async move { exports.check_at_start().await }),
    })
}

/// The `exports` bucket: the export job writes to it, downloads read it.
fn export_bucket(settings: &Settings) -> Result<S3ExportStore, &'static str> {
    let config = &settings.exports;
    config
        .validate(settings.env)
        .map_err(|_| "exports_configuration_invalid")?;
    S3ExportStore::new(S3ExportSettings {
        endpoint: config.endpoint.clone(),
        bucket: config.bucket.clone(),
        region: config.region.clone(),
        path_style: config.path_style,
        access_key_id: config
            .access_key_id
            .resolve("exports.access_key_id", settings.env)
            .map_err(|_| "exports_access_key_id")?,
        secret_access_key: config
            .secret_access_key
            .resolve("exports.secret_access_key", settings.env)
            .map_err(|_| "exports_secret_access_key")?,
        env: settings.env,
    })
    .map_err(|_| "exports_client")
}

/// The export job: its slots' database pool, the `exports` bucket, and the
/// report answers of this process (4-06 S11b).
fn export_runner(
    settings: &Settings,
    app: &http::App,
    bucket: S3ExportStore,
) -> Result<exports::runner::ExportRunner, &'static str> {
    let jobs = PgExportJobs::new(&settings.control_db).map_err(|_| "control_db.user")?;
    Ok(exports::runner::ExportRunner::new(
        jobs,
        Arc::new(reports::ExportReports::new(app.clone())),
        bucket,
    ))
}

/// Quota and anomaly letters every five minutes (ADR-0004 п. 11). Every API
/// instance runs it; a session advisory lock lets one pass at a time.
fn quota_notice_job(notices: PgQuotaNotices) -> service::Job {
    Box::new(move |shutdown| {
        Box::pin(async move {
            // Zero until the first good pass: a task that never succeeds shows
            // as an old stamp, not as a missing series (4-08 D-6).
            metrics::gauge!(QUOTA_NOTICE_SUCCESS_GAUGE).set(0.0);
            zero_alert_counters();
            every_until_shutdown(shutdown, QUOTA_NOTICE_PERIOD, || async {
                let failed = !notices.run().await.is_ok_and(|run| run.failed == 0);
                record_quota_notice_pass(failed);
            })
            .await;
            Ok(())
        })
    })
}

/// Event counters of the alert rules exist from the start, so the first
/// event is an increase and not a series that appears already non-zero.
fn zero_alert_counters() {
    metrics::counter!("auth_login_failures_total").increment(0);
    metrics::counter!("auth_google_sign_in_closed_total").increment(0);
    metrics::counter!("email_cancel_window_letters_failed_total").increment(0);
    metrics::counter!("billing_reconcile_mismatches_total", "kind" => "changed").increment(0);
    metrics::counter!("billing_reconcile_mismatches_total", "kind" => "missing").increment(0);
    metrics::counter!("billing_reconcile_failed_passes_total").increment(0);
    passwords::failures::zero_background_write_counters();
}

const QUOTA_NOTICE_SUCCESS_GAUGE: &str = "quota_notice_pass_last_success_timestamp_seconds";

fn record_quota_notice_pass(failed: bool) {
    if failed {
        tracing::warn!(target: "metrilark_api::quota", code = "quota_notice_pass_failed", "quota notice pass failed");
    } else {
        metrics::gauge!(QUOTA_NOTICE_SUCCESS_GAUGE).set(chrono::Utc::now().timestamp() as f64);
    }
}

/// SDK deprecation letters every hour (4-08 S15); each stage stays owed for
/// a day, so an hourly pass has many chances. One instance passes at a time.
fn sdk_deprecation_job(deprecations: PgSdkDeprecation) -> service::Job {
    Box::new(move |shutdown| {
        Box::pin(async move {
            every_until_shutdown(shutdown, SDK_DEPRECATION_PERIOD, || async {
                if !deprecations.run().await.is_ok_and(|run| run.failed == 0) {
                    tracing::warn!(target: "metrilark_api::sdk", code = "sdk_deprecation_pass_failed", "sdk deprecation pass failed");
                }
            })
            .await;
            Ok(())
        })
    })
}

const SDK_DEPRECATION_PERIOD: Duration = Duration::from_secs(3600);

/// Runs `pass` every `period` until shutdown. Shutdown also drops a pass in
/// flight: one stuck on the database never holds up the stop, and dropping
/// it closes its session, which rolls back and releases the task lock.
async fn every_until_shutdown<F, Pass>(
    shutdown: metrilark_core::shutdown::Shutdown,
    period: Duration,
    mut pass: F,
) where
    F: FnMut() -> Pass,
    Pass: Future<Output = ()>,
{
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let stopping = shutdown.requested();
    tokio::pin!(stopping);
    loop {
        tokio::select! {
            biased;
            () = &mut stopping => return,
            _ = interval.tick() => {}
        }
        tokio::select! {
            biased;
            () = &mut stopping => return,
            () = pass() => {}
        }
    }
}

/// ADR-0004 п. 11: the letter task runs every five minutes.
const QUOTA_NOTICE_PERIOD: Duration = Duration::from_secs(300);

/// Both admission pools must close even while the mail job is waiting on SMTP.
fn background_jobs(
    mail: service::Job,
    failures: Arc<passwords::failures::FailureWrites>,
    recovery: Arc<passwords::failures::FailureWrites>,
    registration: Arc<passwords::failures::FailureWrites>,
) -> Vec<service::Job> {
    let drain: service::Job = Box::new(move |shutdown| {
        Box::pin(async move {
            shutdown.requested().await;
            tokio::join!(
                failures.shutdown(),
                recovery.shutdown(),
                registration.shutdown()
            );
            Ok(())
        })
    });
    vec![mail, drain]
}

/// Return only known schema names, never configuration input or error formatting.
fn auth_configuration_field(config: &AuthSettings, error: ConfigError) -> &'static str {
    const FIELDS: &[&str] = &[
        "auth.origin",
        "auth.previous_master",
        "auth.previous_peppers",
        "auth.smtp.starttls",
        "auth.smtp",
        "auth.google.client_id",
        "auth.google.client_secret",
        "auth.google.fake_url",
    ];
    if let ConfigError::Invalid(messages) = error {
        for message in messages {
            if message.starts_with("auth:") {
                return if config.master_kid == 0 {
                    "auth.master_kid"
                } else {
                    "auth.pepper_kid"
                };
            }
            if let Some(field) = FIELDS.iter().copied().find(|field| {
                message
                    .strip_prefix(field)
                    .is_some_and(|tail| tail.starts_with(':'))
            }) {
                return field;
            }
        }
    }
    "auth"
}

fn auth_key(
    source: &AuthSecret,
    field: &'static str,
    env: Option<DeployEnv>,
) -> Result<metrilark_identity::SecretString, &'static str> {
    use metrilark_identity::ExposeSecret;
    let secret = source.resolve(field, env).map_err(|_| field)?;
    if secret.expose_secret().len() < 32 {
        return Err(field);
    }
    Ok(secret)
}

/// One code per alert, so a relay outage, a recipient rejection, the suppression
/// cap and a database failure are told apart in logs and alerts.
fn report_mail(result: Result<MailPoll, metrilark_storage::auth::AuthError>) {
    let (code, failure) = match result {
        Ok(MailPoll::Alert(MailAlert::SmtpSender(failure))) => {
            ("auth_mail_sender_rejected", Some(failure))
        }
        Ok(MailPoll::Alert(MailAlert::SmtpConfiguration(failure))) => {
            ("auth_mail_recipient_rejected", Some(failure))
        }
        Ok(MailPoll::Alert(MailAlert::SuppressionGuard)) => ("auth_mail_suppression_cap", None),
        Err(_) => ("auth_mail_failed", None),
        Ok(_) => return,
    };
    tracing::warn!(
        target: "metrilark_api::auth",
        code,
        reason = failure.map(|failure| failure.stage.as_str()),
        status = failure.and_then(|failure| failure.code),
        "auth mail delivery failed"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn a_good_quota_notice_pass_stamps_the_gauge_and_a_failed_one_does_not() {
        let recorded = metrilark_testkit::recorder::Recorded::default();
        metrics::with_local_recorder(&recorded, || record_quota_notice_pass(true));
        assert_eq!(recorded.gauge(QUOTA_NOTICE_SUCCESS_GAUGE), None);
        metrics::with_local_recorder(&recorded, || record_quota_notice_pass(false));
        assert!(
            recorded
                .gauge(QUOTA_NOTICE_SUCCESS_GAUGE)
                .is_some_and(|stamp| stamp > 1.0e9)
        );
    }

    #[tokio::test]
    async fn shutdown_cancels_a_pass_in_flight() {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let shutdown = metrilark_core::shutdown::Shutdown::on(async {
            let _ = stopped.await;
        });
        let started = Arc::new(AtomicU32::new(0));
        let seen = started.clone();
        let job = tokio::spawn(every_until_shutdown(
            shutdown,
            Duration::from_secs(300),
            move || {
                seen.fetch_add(1, Ordering::SeqCst);
                std::future::pending::<()>()
            },
        ));
        while started.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        stop.send(()).expect("shutdown trigger");
        tokio::time::timeout(Duration::from_secs(5), job)
            .await
            .expect("a stuck pass does not hold up the stop")
            .expect("job");
        assert_eq!(started.load(Ordering::SeqCst), 1);
    }
}
