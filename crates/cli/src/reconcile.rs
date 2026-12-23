//! `metrilark registry reconcile` and `metrilark registry orphan` (4-07 S11;
//! ADR-0007 п. 11, ADR-0008 п. 7). Reconcile reads the copy through
//! `METRILARK__LIFECYCLE_COPY__*`, the journal cursor as journal `failover`
//! and changes the control plane only as `cp_failover`.
use crate::{explicit_uuid, output, settings};
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_ops::restore::cp_failover::reconcile::{
    Mode, ReconcileError, ReconcileOptions, ReconcileSummary, VoidKey,
};
use metrilark_ops::restore::journal::cursors;
use metrilark_storage::lifecycle_copy::S3Copy;

/// `registry reconcile --mode promote|pitr [--confirm] [--deferred]`.
pub fn reconcile(args: &[&str]) -> Result<(), &'static str> {
    let (mode, flags) = match args {
        ["--mode", mode, flags @ ..] => (Mode::parse(mode).ok_or("invalid_arguments")?, flags),
        _ => return Err("invalid_arguments"),
    };
    let mut confirm = false;
    let mut deferred = false;
    for flag in flags {
        match *flag {
            "--confirm" if !confirm => confirm = true,
            "--deferred" if !deferred => deferred = true,
            _ => return Err("invalid_arguments"),
        }
    }
    let (copy_settings, env) = settings::load_lifecycle_copy()?;
    let journal = settings::load_journal_failover()?;
    let summary = with_failover(|failover| async move {
        let copy = S3Copy::from_config(&copy_settings, env)?;
        let journal = metrilark_storage::postgres::lazy_pool(&journal, "journal_failover_db")
            .map_err(|_| "journal_failover_credentials_invalid")?;
        let cursor = cursors::snapshot(&journal).await;
        journal.close().await;
        let options = ReconcileOptions {
            mode,
            confirm,
            deferred,
            journal_registry_seq: cursor.map_err(|error| error.0)?.cursor.registry_seq,
        };
        failover
            .reconcile(&copy, &VoidKey::compiled(), options)
            .await
            .map_err(|error| failed(&error, "registry_reconcile_failed"))
    })?;
    output(&report(&summary))
}

/// `registry orphan --project <uuid> --organization <uuid>`.
pub fn orphan(project: &str, organization: &str) -> Result<(), &'static str> {
    let project = explicit_uuid(project)?;
    let organization = explicit_uuid(organization)?;
    let registry_seq = with_failover(|failover| async move {
        failover
            .orphan(project, organization)
            .await
            .map_err(|error| failed(&error, "registry_orphan_failed"))
    })?;
    output(&format!("orphan registered: registry_seq={registry_seq}\n"))
}

/// The held list goes to the operator: each needs `--confirm` or a void.
fn report(summary: &ReconcileSummary) -> String {
    let mut text = format!(
        "registry reconciled: copy_entries={} copy_events={} events_applied={} present={} restored={} held={} voided={} conflicts={} skipped={} purge_after_moved={} lower_bound={}\n",
        summary.copy_entries,
        summary.copy_events,
        summary.events_applied,
        summary.present,
        summary.restored,
        summary.held.len(),
        summary.voided,
        summary.conflicts.len(),
        summary.skipped,
        summary.purge_after_moved,
        summary.lower_bound,
    );
    if let Some(shredded) = summary.shredded {
        text.push_str(&format!("export keys shredded: {shredded}\n"));
    }
    for (seq, kind) in &summary.held {
        text.push_str(&format!("held: registry_seq={seq} kind={kind}\n"));
    }
    for seq in &summary.conflicts {
        text.push_str(&format!("conflict: registry_seq={seq}\n"));
    }
    text
}

/// Codes that tell the operator what to do; anything else is the step's.
fn failed(error: &ReconcileError, code: &'static str) -> &'static str {
    match error.0 {
        "db_permission_denied" => "failover_permission_denied",
        known @ ("reconcile_requires_runner_pause" | "not_an_orphan" | "orphan_not_due") => known,
        copy if copy.starts_with("lifecycle_copy_") => copy,
        _ => code,
    }
}

fn with_failover<T, F, Fut>(call: F) -> Result<T, &'static str>
where
    F: FnOnce(Failover) -> Fut,
    Fut: std::future::Future<Output = Result<T, &'static str>>,
{
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let settings = settings::load_failover()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime_initialization_failed")?;
    runtime.block_on(async {
        let pool = metrilark_storage::postgres::lazy_pool(&settings, "failover_db")
            .map_err(|_| "failover_credentials_invalid")?;
        let failover = Failover::new(pool);
        let result = call(failover.clone()).await;
        failover.close().await;
        result
    })
}
