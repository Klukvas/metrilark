//! `restore run --step 12 --ch <id> --started-at <rfc3339>`: ClickHouse in the
//! order of ADR-0006 §10 (4-07 S23b), as a library of idempotent sub-steps.
//!
//! The worker's replay (§10 step 6) sits in the middle of that order, and
//! both halves need the worker stopped: the cursor rollback takes the
//! processing leader key under the journal `failover` login, the day
//! rebuild takes it under `worker_reader`. So the step runs twice:
//!
//! 1. `--phase before-replay` (default): load the copy when asked, apply the
//!    whole deletion registry, roll the processing cursor back to the
//!    checkpoint, clean the lost tail. The operator then starts the worker.
//! 2. `--phase after-replay`, once the worker caught up and stopped again:
//!    rebuild the days closed before the copy's cut, `OPTIMIZE`, compare
//!    `agg_day` with raw.
//!
//! Trial-retention never runs here (ADR-0008 п. 14 step 12). Each run writes
//! a final `restore.run` row (step 12) with every sub-step's outcome. The
//! before phase also records an incomplete row before the first mutation:
//! a crash must not expose a stale success to the after phase.
use crate::{failover, output, settings};
use args::{Args, Phase};
use metrilark_core::config::{LifecycleCopySettings, PostgresSettings};
use metrilark_core::deploy::DeployEnv;
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_ops::backup::manifest::{Store, done_key};
use metrilark_ops::restore::clickhouse::load::CopyDetails;
use metrilark_ops::restore::clickhouse::rollback::JournalFacts;
use metrilark_ops::restore::cp_failover::Failover;
use metrilark_ops::restore::journal::rollback::CursorLead;
use metrilark_storage::backup_store::{ManifestHistory, S3Bucket};
use metrilark_storage::clickhouse_migrations::head_version;
use metrilark_storage::postgres;
use report::Report;
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod after;
mod args;
mod before;
mod report;

/// One run's shared inputs.
struct Context<'a> {
    writer: &'a Failover,
    args: &'a Args,
    failover: &'a Failover,
    evidence: &'a LifecycleCopySettings,
    env: Option<DeployEnv>,
}

#[derive(Default)]
struct Active {
    lead: Option<CursorLead>,
    mutation: Option<metrilark_ops::restore::cp_failover::audit::Mutation>,
}

enum PhaseSettings {
    Before(Box<before::Settings>),
    After(Box<after::Settings>),
}

/// How a run ended: its document, whether the audit row landed, and the
/// code of a stop.
struct Finished {
    document: Value,
    recorded: Result<(), &'static str>,
    stopped: Option<&'static str>,
}

pub(super) fn command(flags: &BTreeMap<&str, &str>) -> Result<(), &'static str> {
    let args = args::parse(flags)?;
    telemetry::init(LogFormat::Json).map_err(|_| "telemetry_initialization_failed")?;
    let failover_settings = settings::load_failover()?;
    let (evidence, _source, env) = settings::load_backup_buckets()?;
    let phase = match args.phase {
        Phase::BeforeReplay => PhaseSettings::Before(Box::new(before::Settings::load()?)),
        Phase::AfterReplay => PhaseSettings::After(Box::new(after::Settings::load()?)),
    };
    let finished = failover::block_on(async {
        let pool = postgres::lazy_pool(&failover_settings, "failover_db")
            .map_err(|_| "failover_credentials_invalid")?;
        let failover = Failover::new(pool);
        // The audit connection can be busy through the entire replay.
        // Keep registry reads independent even for a one-connection pool.
        let writer = Failover::new(
            postgres::lazy_pool(&failover_settings, "failover_db")
                .map_err(|_| "failover_credentials_invalid")?,
        );
        let context = Context {
            writer: &writer,
            args: &args,
            failover: &failover,
            evidence: &evidence,
            env,
        };
        let mut report = Report::default();
        // Hold the leader through the final audit write in both phases.
        // A new attempt cannot insert a pending row ahead of this result.
        let mut active = Active::default();
        let result = match &phase {
            PhaseSettings::Before(settings) => {
                before::run(&context, settings, &mut report, &mut active).await
            }
            PhaseSettings::After(settings) => {
                after::run(&context, settings, &mut report, &mut active).await
            }
        };
        // Sub-steps record their own failure; this is a stop nobody named.
        if let Err(code) = result
            && report.incomplete().is_none()
        {
            report.failed("step", code);
        }
        let mut document = report.to_json(&args, active.mutation.is_some());
        let recorded = match active.mutation {
            Some(guard) => guard.finish_report(&mut document).await,
            None => writer.record_step("12", document.clone()).await,
        };
        if let Some(lead) = active.lead {
            lead.release().await;
        }
        writer.close().await;
        failover.close().await;
        Ok(Finished {
            document,
            recorded: recorded
                .map_err(|error| failover::failed(&error, "restore_step_record_failed")),
            stopped: report.incomplete(),
        })
    })?;
    finished.recorded?;
    output(&format!("{}\n", finished.document))?;
    finished.stopped.map_or(Ok(()), Err)
}

/// Refuse before loading or mutating the copy if a worker is still running.
/// The lead owns a detached connection so the temporary pool closes here.
async fn take_lead(settings: &PostgresSettings) -> Result<CursorLead, &'static str> {
    let journal = postgres::lazy_pool(settings, "journal_failover_db")
        .map_err(|_| "journal_failover_credentials_invalid")?;
    let lead = CursorLead::take(&journal).await;
    journal.close().await;
    lead.map_err(|error| error.code())
}

/// A sub-step that breaks is recorded as failed and ends the run.
fn settle<T>(
    report: &mut Report,
    name: &str,
    result: Result<T, &'static str>,
) -> Result<T, &'static str> {
    result.map_err(|code| report.failed(name, code))
}

/// The copy's `.done.json` as `restore verify` reads it, the first version
/// only: a later one can only be a substitution.
async fn copy_details(context: &Context<'_>) -> Result<(CopyDetails, Value), &'static str> {
    let evidence = S3Bucket::evidence(context.evidence, context.env)?;
    let key = done_key(Store::Ch, &context.args.backup_id);
    let body = evidence
        .first_version(&key)
        .await
        .map_err(|error| error.code())?
        .ok_or("done_manifest_missing")?;
    let done: Value = serde_json::from_slice(&body).map_err(|_| "done_manifest_invalid")?;
    if done.get("store") != Some(&json!(Store::Ch.as_str()))
        || done.get("backup_id") != Some(&json!(context.args.backup_id))
    {
        return Err("done_manifest_invalid");
    }
    let details = CopyDetails::from_done(&done).map_err(crate::ch_restore::code)?;
    // Resuming without --load-target must enforce the same version gate.
    details
        .check_version(head_version())
        .map_err(crate::ch_restore::code)?;
    let identity = details.audit_identity(&body);
    Ok((details, identity))
}

/// The first manifest binds both halves to the same journal origin. Until
/// promotion supplies a verified cut, even a caught-up cursor in a different
/// generation cannot authorize mutations against this copy.
fn matches_copy(facts: &JournalFacts, details: &CopyDetails) -> bool {
    let Some(checkpoint) = &details.ingest_checkpoint else {
        return false;
    };
    facts.origin == facts.cursor_origin
        && facts.epoch == facts.cursor_epoch
        && checkpoint.get("dataset_id") == Some(&json!(facts.origin.dataset_id))
        && checkpoint.get("activation_id") == Some(&json!(facts.origin.activation_id))
        && checkpoint.get("journal_epoch") == Some(&json!(facts.epoch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_processing::RestoreOrigin;
    use uuid::Uuid;

    #[test]
    fn step12_requires_the_copy_origin_before_and_after_replay() {
        let origin = RestoreOrigin {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
        };
        let mut facts = JournalFacts {
            origin,
            epoch: 1,
            cursor_origin: origin,
            cursor_epoch: 1,
            cursor_position: None,
            cursor_closed_h: None,
            cursor_processed_until: None,
            highwater_position: None,
            highwater_closed_h: None,
        };
        let mut details = CopyDetails {
            freeze_at: "2026-12-17T00:00:00Z".parse().expect("time"),
            migration_version: 1,
            schema_fingerprint: "ab".repeat(32),
            ingest_checkpoint: None,
        };
        assert!(!matches_copy(&facts, &details));
        details.ingest_checkpoint = Some(json!({
            "dataset_id":origin.dataset_id.to_string(),
            "activation_id":origin.activation_id.to_string(),
            "journal_epoch":1,
        }));
        assert!(matches_copy(&facts, &details));
        facts.cursor_epoch = 2;
        assert!(!matches_copy(&facts, &details));
        facts.epoch = 2;
        assert!(!matches_copy(&facts, &details));
        facts.epoch = 1;
        facts.cursor_epoch = 1;
        facts.origin.activation_id = Uuid::from_u128(3);
        facts.cursor_origin = facts.origin;
        assert!(!matches_copy(&facts, &details));
    }
}
