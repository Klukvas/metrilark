//! Reconciliation with the provider in the API binary (4-04 S12): the
//! command `api billing-reconcile --since <RFC 3339>` of restore step 10
//! (ADR-0008 п. 13), which serves no HTTP and prints exactly one JSON line,
//! and the daily pass every API instance runs (D-17).
use super::Providers;
use chrono::{DateTime, Utc};
use metrilark_billing::reconcile::{DAILY_RECONCILE_PERIOD, Ending};
use metrilark_core::config::Settings;
use metrilark_server::service;
use metrilark_storage::billing::{PgReconcile, ReconcileReport};
use std::io::Write;
use std::process::ExitCode;

/// The first argument that turns the binary into the command.
pub const COMMAND: &str = "billing-reconcile";
/// `EX_USAGE`: the arguments are not `--since <RFC 3339>`.
const EXIT_USAGE: u8 = 64;

/// Runs the command; `args` excludes the program name.
pub fn command(args: &[String]) -> ExitCode {
    let since = match args {
        [command, flag, value] if command == COMMAND && flag == "--since" => {
            DateTime::parse_from_rfc3339(value).map(|since| since.with_timezone(&Utc))
        }
        _ => {
            eprintln!("metrilark-api: usage: api {COMMAND} --since <RFC 3339>");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let Ok(since) = since else {
        eprintln!("metrilark-api: {COMMAND}: --since is not an RFC 3339 time");
        return ExitCode::from(EXIT_USAGE);
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        eprintln!("metrilark-api: {COMMAND}: runtime initialization failed");
        return ExitCode::FAILURE;
    };
    // The lazy pool starts its maintenance task on the current runtime.
    let entered = runtime.enter();
    let (reconcile, providers) = match prepare() {
        Ok(prepared) => prepared,
        Err(field) => {
            eprintln!("metrilark-api: {COMMAND}: configuration: {field}");
            return ExitCode::from(service::EXIT_CONFIG);
        }
    };
    drop(entered);
    let report = runtime.block_on(reconcile.reconcile(&providers.handles(), since));
    let printed = std::io::stdout()
        .lock()
        .write_all(format!("{}\n", line(&report)).as_bytes());
    if printed.is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::from(report.ending.exit_code())
}

/// Settings, logging to stderr (stdout carries only the result line), the
/// same build refusals as the server, the pool and the providers.
fn prepare() -> Result<(PgReconcile, Providers), &'static str> {
    metrilark_core::telemetry::install_panic_hook();
    let settings = Settings::load().map_err(|_| "invalid_configuration")?;
    metrilark_core::deploy::check_test_hooks(settings.env).map_err(|error| error.code())?;
    settings
        .billing
        .check_fake_build(settings.env)
        .map_err(|error| error.code())?;
    let directives = std::env::var("RUST_LOG").ok();
    let subscriber = metrilark_core::telemetry::subscriber(
        settings.log.format,
        directives.as_deref(),
        std::io::stderr,
    )
    .map_err(|_| "RUST_LOG")?;
    tracing::subscriber::set_global_default(subscriber).map_err(|_| "logging")?;
    let reconcile = PgReconcile::new(&settings.control_db).map_err(|_| "control_db.user")?;
    let providers = Providers::from_settings(&settings.billing, settings.env)?;
    Ok((reconcile, providers))
}

/// The one stdout line: the ending and every counter.
pub fn line(report: &ReconcileReport) -> String {
    let counts = report.counts;
    serde_json::json!({
        "result": report.ending.as_str(),
        "checked": counts.checked,
        "changed": counts.changed,
        "unchanged": counts.unchanged,
        "missing": counts.missing,
        "skipped": counts.skipped,
        "raced": counts.raced,
        "checkouts": counts.checkouts,
    })
    .to_string()
}

/// Rows the provider disagreed about (`changed`) or no longer knows
/// (`missing`) in one daily pass, for the `subscription_provider_mismatch` alert.
fn record_mismatches(report: &ReconcileReport) {
    let counts = report.counts;
    if counts.changed > 0 {
        metrics::counter!("billing_reconcile_mismatches_total", "kind" => "changed")
            .increment(counts.changed);
    }
    if counts.missing > 0 {
        metrics::counter!("billing_reconcile_mismatches_total", "kind" => "missing")
            .increment(counts.missing);
    }
}

/// A pass that ran: the stamp moves only on success, so a job that never
/// succeeds leaves the gauge absent, and a failure counts. An unreachable
/// provider is a failed pass, not "no mismatch".
fn record_pass(reconciled: bool) {
    if reconciled {
        metrics::gauge!("billing_reconcile_last_success_timestamp_seconds")
            .set(chrono::Utc::now().timestamp() as f64);
    } else {
        metrics::counter!("billing_reconcile_failed_passes_total").increment(1);
    }
}

/// The daily pass (D-17); a pause or another instance's lock skips it.
pub fn job(reconcile: PgReconcile, providers: Providers) -> service::Job {
    Box::new(move |shutdown| {
        Box::pin(async move {
            crate::every_until_shutdown(shutdown, DAILY_RECONCILE_PERIOD, || async {
                let outcome = reconcile.daily(&providers.handles()).await;
                let reconciled = match outcome {
                    Ok(Some(report)) => {
                        record_mismatches(&report);
                        let reconciled = report.ending == Ending::Reconciled;
                        record_pass(reconciled);
                        reconciled
                    }
                    // A pause or another instance's lock: no pass happened here.
                    Ok(None) => true,
                    Err(_) => {
                        record_pass(false);
                        false
                    }
                };
                if !reconciled {
                    tracing::warn!(target: "metrilark_api::billing", code = "billing_reconcile_pass_failed", "daily billing reconciliation failed");
                }
            })
            .await;
            Ok(())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_storage::billing::ReconcileCounts;
    use metrilark_testkit::recorder::Recorded;

    fn report(changed: u64, missing: u64, unchanged: u64) -> ReconcileReport {
        ReconcileReport {
            ending: Ending::Reconciled,
            counts: ReconcileCounts {
                checked: changed + missing + unchanged,
                changed,
                missing,
                unchanged,
                skipped: 3,
                raced: 2,
                checkouts: 1,
            },
        }
    }

    #[test]
    fn a_good_pass_stamps_the_gauge_and_a_failed_one_only_counts() {
        let recorded = Recorded::default();
        let stamp = "billing_reconcile_last_success_timestamp_seconds";
        let failed = "billing_reconcile_failed_passes_total";
        metrics::with_local_recorder(&recorded, || record_pass(false));
        assert_eq!((recorded.gauge(stamp), recorded.counter(failed)), (None, 1));
        metrics::with_local_recorder(&recorded, || record_pass(true));
        assert!(recorded.gauge(stamp).is_some_and(|at| at > 1.0e9));
        assert_eq!(recorded.counter(failed), 1);
    }

    #[test]
    fn only_changed_and_missing_rows_count_as_mismatches() {
        let recorded = Recorded::default();
        let changed = r#"billing_reconcile_mismatches_total{kind="changed"}"#;
        let missing = r#"billing_reconcile_mismatches_total{kind="missing"}"#;
        metrics::with_local_recorder(&recorded, || record_mismatches(&report(0, 0, 9)));
        assert_eq!(
            (recorded.counter(changed), recorded.counter(missing)),
            (0, 0)
        );
        metrics::with_local_recorder(&recorded, || record_mismatches(&report(2, 1, 9)));
        metrics::with_local_recorder(&recorded, || record_mismatches(&report(1, 0, 0)));
        assert_eq!(recorded.counter(changed), 3);
        assert_eq!(recorded.counter(missing), 1);
    }
}
