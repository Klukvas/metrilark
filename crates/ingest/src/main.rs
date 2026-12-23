//! Event ingestion endpoint (`ingest.` host).
//!
//! Before binding, independently checks the journal epoch and UNLOGGED salt
//! storage with bounded reads; unavailable dependencies may recover after start.
//! Readiness also requires confirmed salt storage and a verified journal epoch;
//! the control database may be away while cached records are still servable.
//! Runtime monitors retry startup outages and stop on sticky invariant refusals.
//! Every instance also runs the budget sampler (ADR-0001 §9) on its own
//! `budget_sampler` session; the leader among them writes the budget snapshot.

use metrilark_core::config::Settings;
use metrilark_core::health::Probe;
use metrilark_ingest::control_readiness::ControlPlaneProbe;
use metrilark_ingest::startup;
use metrilark_ingestion::budget_sampler::{SESSION_USER, SamplerConfig, UnpublishedOrganizations};
use metrilark_ingestion::fingerprint::Keyring;
use metrilark_ingestion::http::outcome::{
    OutcomeCounters, OutcomeReporter, PgOutcomeSink, REPORT_TIMEOUT as OUTCOME_REPORT_TIMEOUT,
    SHUTDOWN_DRAIN as OUTCOME_SHUTDOWN_DRAIN, run as run_outcome,
};
use metrilark_ingestion::http::sdk_seen::{
    PgSdkSeenSink, REPORT_TIMEOUT as SDK_REPORT_TIMEOUT, SHUTDOWN_DRAIN as SDK_SHUTDOWN_DRAIN,
    SdkReleaseAllowlist, SdkSeenReporter, SdkSeenSet, run as run_sdk_seen,
};
use metrilark_ingestion::http::{HttpConfig, ingest_router_with_config};
use metrilark_ingestion::journal_pg::PgJournalEngine;
use metrilark_ingestion::journal_runtime;
use metrilark_ingestion::pg_control::PgControl;
use metrilark_ingestion::pg_writer::PgJournalWriter;
use metrilark_server::service::{self, CheckedComponents, Components, POST_DRAIN_TIMEOUT, Spec};
use metrilark_storage::postgres::{self, PostgresProbe};
use std::process::ExitCode;
use std::sync::Arc;

fn main() -> ExitCode {
    // Outcome and sdk_seen drains start within SHUTDOWN_DRAIN of their stop
    // signal and may take REPORT_TIMEOUT; together they must fit inside the
    // host's POST_DRAIN_TIMEOUT after listeners finish (3-06 / 2-32).
    const _: () = assert!(
        OUTCOME_SHUTDOWN_DRAIN.as_secs() + OUTCOME_REPORT_TIMEOUT.as_secs()
            <= POST_DRAIN_TIMEOUT.as_secs()
    );
    const _: () = assert!(
        SDK_SHUTDOWN_DRAIN.as_secs() + SDK_REPORT_TIMEOUT.as_secs() <= POST_DRAIN_TIMEOUT.as_secs()
    );
    debug_assert!(OUTCOME_SHUTDOWN_DRAIN + OUTCOME_REPORT_TIMEOUT <= POST_DRAIN_TIMEOUT);
    debug_assert!(SDK_SHUTDOWN_DRAIN + SDK_REPORT_TIMEOUT <= POST_DRAIN_TIMEOUT);

    service::run(Spec {
        name: "ingest",
        version: env!("CARGO_PKG_VERSION"),
        build,
        ops_addr: |settings| settings.ingest.ops_listen_addr,
    })
}

fn build(settings: &Settings) -> Result<CheckedComponents, &'static str> {
    let expected = startup::expected_epoch(settings)?;
    if metrilark_core::deploy::is_deployed(settings.env) && settings.control_db.max_connections < 3
    {
        return Err("ingest_control_pool");
    }
    let journal =
        postgres::lazy_pool(&settings.journal_db, "journal_db").map_err(|_| "journal_db")?;
    let control =
        postgres::lazy_pool(&settings.control_db, "control_db").map_err(|_| "control_db")?;
    let engine = PgJournalEngine::new(journal.clone());
    let writer = Arc::new(PgJournalWriter::pending_checked(engine.clone(), expected));
    let keyring = keyring(settings)?;
    // A new organization's refusals reach this instance's sampler (ADR-0004 п. 6).
    let unpublished = Arc::new(UnpublishedOrganizations::default());
    let adapter = Arc::new(
        PgControl::new(control.clone(), journal.clone(), keyring.current_kid())
            .with_local_delta(writer.local_delta())
            .with_unpublished_organizations(unpublished.clone()),
    );
    let epoch = startup::EpochGuard::new(writer.clone(), expected);
    let salt = startup::SaltGuard::new(adapter.clone());
    let probes: Vec<Arc<dyn Probe>> = vec![
        Arc::new(PostgresProbe::new("journal_db", journal.clone())),
        // Ready on cached records inside the stale-if-error horizon (ADR-0001 §13).
        Arc::new(ControlPlaneProbe::new(
            Arc::new(PostgresProbe::new("control_db", control.clone())),
            adapter.last_load(),
        )),
        Arc::new(epoch.clone()),
        Arc::new(salt.clone()),
    ];
    let startup = startup::check(epoch.clone(), salt.clone());
    // Sampler config validates instance_id first so missing/invalid values keep
    // the existing `budget_sampler_instance_id_invalid` refusal code.
    let sampler = sampler_job(settings, control.clone(), unpublished)?;
    let outcomes = Arc::new(OutcomeCounters::new());
    let sdk_seen = Arc::new(SdkSeenSet::new());
    let sdk_releases = Arc::new(
        SdkReleaseAllowlist::parse(&settings.ingest.sdk_releases)
            .map_err(|_| "ingest_sdk_releases")?,
    );
    let outcome_job = outcome_job(settings, control.clone(), outcomes.clone())?;
    let sdk_seen_job = sdk_seen_job(settings, control.clone(), sdk_seen.clone())?;
    let config = HttpConfig {
        trusted_proxies: trusted_proxies(settings)?,
        max_in_flight: settings.ingest.max_in_flight,
        request_timeout: std::time::Duration::from_secs(settings.ingest.request_timeout_secs),
        outcomes: Some(outcomes),
        sdk_seen: Some(sdk_seen),
        sdk_releases,
        ..HttpConfig::default()
    };
    let router =
        ingest_router_with_config(writer, adapter, keyring, config).map_err(|_| "ingest_router")?;
    Ok(CheckedComponents {
        startup,
        components: Components {
            probes,
            public: Some((settings.ingest.listen_addr, router)),
            routes: metrilark_ingest::ROUTES.to_vec(),
            jobs: vec![sampler, epoch.job(), salt.job()],
            post_drain_jobs: vec![outcome_job, sdk_seen_job],
        },
    })
}

/// Flushes ingest outcome counters through `ingest_outcome_report` after the
/// listeners drain, so in-flight requests at SIGTERM still settle into the
/// report. Logs any remainder the shutdown could not deliver.
fn outcome_job(
    settings: &Settings,
    control: sqlx::PgPool,
    counters: Arc<OutcomeCounters>,
) -> Result<service::Job, &'static str> {
    let instance = settings
        .journal_sampler
        .instance_id
        .as_deref()
        .unwrap_or_default();
    let sink = PgOutcomeSink::new(control);
    let reporter =
        OutcomeReporter::new(counters, sink, instance).map_err(|_| "ingest_instance_id")?;
    Ok(Box::new(move |shutdown| {
        Box::pin(async move {
            let lost = run_outcome(reporter, shutdown.requested()).await;
            if lost.events > 0 || lost.last_rows > 0 {
                // `reason` is the closed-shape allowlist key (privacy.md); the
                // counts themselves are already in the drop metrics.
                let reason = format!("events_{}_last_{}", lost.events, lost.last_rows);
                tracing::warn!(
                    target: "metrilark_ingest::outcome",
                    code = "ingest_outcome_undelivered",
                    reason,
                    "ingest outcome counters left undelivered at shutdown"
                );
            }
            Ok(())
        })
    }))
}

/// Hourly / SIGTERM flush of `sdk_seen_report` after listeners drain (3-06 S6).
fn sdk_seen_job(
    settings: &Settings,
    control: sqlx::PgPool,
    set: Arc<SdkSeenSet>,
) -> Result<service::Job, &'static str> {
    let instance = settings
        .journal_sampler
        .instance_id
        .as_deref()
        .unwrap_or_default();
    let sink = PgSdkSeenSink::new(control);
    let reporter = SdkSeenReporter::new(set, sink, instance).map_err(|_| "ingest_instance_id")?;
    Ok(Box::new(move |shutdown| {
        Box::pin(async move {
            run_sdk_seen(reporter, shutdown.requested()).await;
            Ok(())
        })
    }))
}

/// The budget sampler of this instance. Without one nobody writes
/// `journal.budget_snapshot` and every request is answered 503, so a missing
/// instance id or volume size stops the start instead of the first request.
fn sampler_job(
    settings: &Settings,
    control: sqlx::PgPool,
    unpublished: Arc<UnpublishedOrganizations>,
) -> Result<service::Job, &'static str> {
    let database = &settings.journal_sampler_db;
    // The sampler verifies its own session on every connect; another name
    // here could only fail there, after the process has started serving.
    if database.user != SESSION_USER {
        return Err("journal_sampler_db_user");
    }
    let options = postgres::connect_options(database, "journal_sampler_db")
        .map_err(|_| "journal_sampler_db")?;
    let instance = settings
        .journal_sampler
        .instance_id
        .as_deref()
        .unwrap_or_default();
    let config = SamplerConfig::new(instance, settings.journal_sampler.volume_bytes.as_deref())
        .map_err(|error| error.code())?;
    // A session the journal refuses does not end this job: the runtime starts
    // the sampler again, and requests are answered meanwhile.
    Ok(Box::new(move |shutdown| {
        Box::pin(journal_runtime::sampler(
            options,
            config,
            control,
            unpublished,
            async move {
                shutdown.requested().await;
                "shutdown"
            },
        ))
    }))
}

/// A deployed ingest always sits behind Caddy (ADR-0010). Without the proxy
/// list every visitor would be hashed from the proxy's address, and that cannot
/// be repaired afterwards: the address is never stored.
fn trusted_proxies(settings: &Settings) -> Result<Vec<std::net::IpAddr>, &'static str> {
    let proxies = settings.ingest.trusted_proxies.clone();
    let deployed = metrilark_core::deploy::is_deployed(settings.env);
    if deployed && proxies.is_empty() {
        return Err("ingest_trusted_proxies");
    }
    Ok(proxies)
}

fn keyring(settings: &Settings) -> Result<Keyring, &'static str> {
    let current = settings.ingest.fingerprint_current_kid;
    if let Some(dir) = settings.ingest.fingerprint_keys_dir.as_deref() {
        let mut live = Vec::new();
        for entry in std::fs::read_dir(dir).map_err(|_| "fingerprint_key")? {
            let entry = entry.map_err(|_| "fingerprint_key")?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(kid) = name
                .strip_suffix(".bin")
                .and_then(|kid| kid.parse::<u8>().ok())
            else {
                continue;
            };
            let bytes = std::fs::read(entry.path()).map_err(|_| "fingerprint_key")?;
            live.push((kid, bytes));
        }
        return Keyring::from_ring(current, live).map_err(|_| "fingerprint_key");
    }
    let path = settings
        .ingest
        .fingerprint_key_file
        .as_deref()
        .ok_or("fingerprint_key")?;
    let bytes = std::fs::read(path).map_err(|_| "fingerprint_key")?;
    Keyring::from_ring(current, vec![(current, bytes)]).map_err(|_| "fingerprint_key")
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_server::service::DRAIN_TIMEOUT;
    use std::time::Duration;

    #[test]
    fn outcome_and_sdk_seen_shutdown_fit_the_host_drain() {
        assert!(OUTCOME_SHUTDOWN_DRAIN + OUTCOME_REPORT_TIMEOUT <= POST_DRAIN_TIMEOUT);
        assert!(SDK_SHUTDOWN_DRAIN + SDK_REPORT_TIMEOUT <= POST_DRAIN_TIMEOUT);
        assert_eq!(POST_DRAIN_TIMEOUT, Duration::from_secs(6));
        assert_eq!(DRAIN_TIMEOUT, Duration::from_secs(8));
    }
}
