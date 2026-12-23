//! The subscription timer in the API process (4-04 S10, D-15): every five
//! minutes one pass of `PgSubscriptionTimers`, then its metric and a log
//! line. Every API instance runs it; the pass's session lock lets one
//! instance work at a time.
use metrilark_billing::timers::TIMER_PERIOD;
use metrilark_server::service;
use metrilark_storage::billing::{PgSubscriptionTimers, TimerRun};
use metrilark_storage::tenancy::TenancyError;

/// Organizations due for auto-deletion that the pass's cap left for the
/// next one (ADR-0004 п. 2а, A2-15); the alert of 4-08 reads it.
pub const AUTODELETE_DEFERRED: &str = "metrilark_autodelete_deferred";

pub fn job(timers: PgSubscriptionTimers) -> service::Job {
    Box::new(move |shutdown| {
        Box::pin(async move {
            crate::every_until_shutdown(shutdown, TIMER_PERIOD, || async {
                report(timers.run().await);
            })
            .await;
            Ok(())
        })
    })
}

/// The gauge follows every pass that ran; a skipped or paused pass, or one
/// that failed before it counted, leaves the last value.
pub fn report(outcome: Result<TimerRun, TenancyError>) {
    let run = match outcome {
        Ok(run) => run,
        Err(_) => {
            tracing::warn!(target: "metrilark_api::billing", code = "subscription_timer_pass_failed", "subscription timer pass failed");
            return;
        }
    };
    if run.skipped || run.paused {
        return;
    }
    metrics::gauge!(AUTODELETE_DEFERRED).set(run.deferred as f64);
    if run.failed > 0 {
        tracing::warn!(target: "metrilark_api::billing", code = "subscription_timer_organizations_failed", failed = run.failed, "subscription timer pass left organizations for the next pass");
    }
    if run.deferred > 0 {
        tracing::warn!(target: "metrilark_api::billing", code = "autodelete_deferred", deferred = run.deferred, "auto-deletions deferred to the next pass");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The gauge after `runs`, each built afresh (`TenancyError` is not `Clone`).
    fn rendered(runs: &[fn() -> Result<TimerRun, TenancyError>]) -> String {
        let recorder = metrilark_server::metrics::recorder_builder()
            .expect("recorder")
            .build_recorder();
        let handle = recorder.handle();
        let _local = metrics::set_default_local_recorder(&recorder);
        for run in runs {
            report(run());
        }
        handle.render()
    }

    fn sample(text: &str) -> Option<String> {
        text.lines()
            .find(|line| line.starts_with(AUTODELETE_DEFERRED))
            .map(str::to_owned)
    }

    #[test]
    fn deferred_gauge_follows_the_last_pass_that_ran() {
        fn deferred(count: u64) -> Result<TimerRun, TenancyError> {
            Ok(TimerRun {
                deferred: count,
                ..TimerRun::default()
            })
        }
        let one = || deferred(1);
        let three = || deferred(3);
        let none = || deferred(0);
        let skipped = || {
            Ok(TimerRun {
                skipped: true,
                ..TimerRun::default()
            })
        };
        let paused = || {
            Ok(TimerRun {
                paused: true,
                ..TimerRun::default()
            })
        };
        let failed = || Err(TenancyError::Unavailable);
        let gauge = |text: String| sample(&text);
        assert_eq!(
            gauge(rendered(&[one])).as_deref(),
            Some("metrilark_autodelete_deferred 1")
        );
        assert_eq!(
            gauge(rendered(&[three, skipped, paused, failed])).as_deref(),
            Some("metrilark_autodelete_deferred 3")
        );
        assert_eq!(
            gauge(rendered(&[three, none])).as_deref(),
            Some("metrilark_autodelete_deferred 0")
        );
    }
}
