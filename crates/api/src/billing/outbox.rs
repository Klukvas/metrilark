//! The provider outbox sender in the API process (4-04 S11): every
//! [`OUTBOX_PERIOD`] one pass of `PgProviderOutbox` with the configured
//! providers. Every API instance runs it; the pass's session lock lets one
//! instance send at a time.
use super::Providers;
use metrilark_billing::outbox::OUTBOX_PERIOD;
use metrilark_server::service;
use metrilark_storage::billing::PgProviderOutbox;

pub fn job(outbox: PgProviderOutbox, providers: Providers) -> service::Job {
    Box::new(move |shutdown| {
        Box::pin(async move {
            crate::every_until_shutdown(shutdown, OUTBOX_PERIOD, || async {
                let outcome = outbox.run(&providers.handles()).await;
                if outcome.is_ok_and(|run| run.errors == 0) {
                    return;
                }
                tracing::warn!(target: "metrilark_api::billing", code = "provider_outbox_pass_failed", "provider outbox pass failed");
            })
            .await;
            Ok(())
        })
    })
}
