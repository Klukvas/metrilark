//! The half of step 12 after the worker's replay (ADR-0006 §10 steps 7, 8
//! and 11): the days closed before the copy's cut are rebuilt, their raw
//! partitions optimized, and `agg_day` compared with a recompute from raw.
//! The worker is stopped again: the rebuild leads under `worker_reader`, the
//! same key.
use super::{Context, JournalFacts, Report, copy_details, settle, take_lead};
use crate::ch_restore::{self, code};
use crate::settings;
use chrono::{DateTime, Utc};
use metrilark_core::config::{ClickHouseSettings, PostgresSettings};
use metrilark_ops::restore::clickhouse::ChRestoreError;
use metrilark_ops::restore::clickhouse::load::CopyDetails;
use metrilark_ops::restore::clickhouse::rebuild::{
    closed_before_cut, optimize_raw, rebuild_days, rebuild_set, verify_rebuilt,
};
use metrilark_ops::restore::journal::rollback::CursorLead;
use metrilark_processing::LeaderSession;
use metrilark_processing::builder::{DayBuilder, ProjectDay};
use metrilark_processing::registry::RegistrySnapshot;
use metrilark_storage::{clickhouse, postgres};
use serde_json::json;

pub(super) struct Settings {
    maint: ClickHouseSettings,
    admin: ClickHouseSettings,
    builder: ClickHouseSettings,
    collector: PostgresSettings,
    journal_worker: PostgresSettings,
    journal: PostgresSettings,
    stream: String,
}

impl Settings {
    pub(super) fn load() -> Result<Self, &'static str> {
        Ok(Self {
            maint: settings::load_clickhouse_maint()?,
            admin: settings::load_clickhouse()?,
            builder: settings::load_clickhouse_builder()?,
            collector: settings::load_collector()?,
            journal_worker: settings::load_journal_worker()?,
            journal: settings::load_journal_failover()?,
            stream: settings::load_checkpoint_stream()?,
        })
    }
}

pub(super) async fn run(
    context: &Context<'_>,
    settings: &Settings,
    report: &mut Report,
    active: &mut super::Active,
) -> Result<(), &'static str> {
    let (details, identity) = settle(report, "copy", copy_details(context).await)?;
    report.done("copy", identity);
    // Serialize the evidence read and registry mutations with before-replay
    // and the worker, even when there are zero days for the builder.
    let mut lead = settle(report, "leader", take_lead(&settings.journal).await)?;
    let Some(initial) = replay_caught_up(context, &mut lead, &details, report, "replay").await?
    else {
        return Ok(());
    };
    let pending = context
        .writer
        .begin_mutation("12", report.pending(context.args))
        .await;
    active.mutation = Some(settle(
        report,
        "pending",
        pending.map_err(|_| "restore_step_record_failed"),
    )?);
    let registry = settle(
        report,
        "registry",
        context.failover.registry_snapshot().await,
    )?;
    let key_days = registry_key_days(settings, &registry, report).await?;
    let days = closed_days(settings, details.freeze_at, &key_days, report).await?;
    if days.is_empty() {
        // Keep the key continuously when the builder has nothing to do.
        report.done("rebuild", json!({"days": 0}));
    } else {
        // The builder acquires the same key on a worker_reader connection.
        // Never hold the failover key across this call.
        lead.release().await;
        if !rebuild(settings, &days, report).await? {
            return Ok(());
        }
        lead = settle(
            report,
            "leader_after_build",
            take_lead(&settings.journal).await,
        )?;
    }
    let lead = active.lead.insert(lead);
    let proof = ReplayProof {
        context,
        details: &details,
        facts: &initial,
        registry: &registry,
    };
    if !proof.check(lead, report, "replay_after_build").await? {
        return Ok(());
    }
    optimize(settings, &days, report).await?;
    verify(settings, &days, &registry, report).await?;
    // The final read also detects a lost database session during the
    // potentially long optimization, before we certify the run.
    proof.check(lead, report, "replay_before_audit").await?;
    Ok(())
}

struct ReplayProof<'a> {
    context: &'a Context<'a>,
    details: &'a CopyDetails,
    facts: &'a JournalFacts,
    registry: &'a RegistrySnapshot,
}

impl ReplayProof<'_> {
    async fn check(
        &self,
        lead: &mut CursorLead,
        report: &mut Report,
        step: &str,
    ) -> Result<bool, &'static str> {
        let Some(facts) = replay_caught_up(self.context, lead, self.details, report, step).await?
        else {
            return Ok(false);
        };
        let latest = settle(
            report,
            "registry_recheck",
            self.context.failover.registry_snapshot().await,
        )?;
        if self.facts != &facts || !same_registry(self.registry, &latest) {
            report.refused("replay_proof", "restore_replay_inputs_changed");
            return Ok(false);
        }
        Ok(true)
    }
}

/// Ignore only the time at which the snapshot was fetched.
fn same_registry(a: &RegistrySnapshot, b: &RegistrySnapshot) -> bool {
    a.registry_seq == b.registry_seq
        && a.projects == b.projects
        && a.organizations == b.organizations
        && a.deleted_keys == b.deleted_keys
        && a.known_projects == b.known_projects
        && a.project_organizations == b.project_organizations
}

/// Events accepted before the restore began are all replayed once the
/// cursor's watermark passed that moment, provided `before-replay` rolled the
/// cursor back first: a cursor nobody rolled back passes that moment too. A
/// refusal, not a failure: the operator runs what is missing and tries again.
async fn replay_caught_up(
    context: &Context<'_>,
    lead: &mut CursorLead,
    details: &CopyDetails,
    report: &mut Report,
    step: &str,
) -> Result<Option<JournalFacts>, &'static str> {
    let before = context
        .failover
        .ch_before_replay_done(
            &context.args.backup_id,
            context.args.started_at,
            report.copy()?,
        )
        .await
        .map_err(|error| error.0);
    let before_done = settle(report, step, before)?;
    if !before_done {
        report.refused(step, BEFORE_REPLAY_MISSING);
        return Ok(None);
    }
    let facts = settle(
        report,
        step,
        lead.facts().await.map_err(|error| error.code()),
    )?;
    if !super::matches_copy(&facts, details) {
        report.refused(step, "restore_cut_unavailable");
        return Ok(None);
    }
    let until = facts.cursor_processed_until;
    match replay_gate(before_done, until, context.args.started_at) {
        Ok(()) => {
            report.done(
                step,
                json!({"processed_until": until.map(|at| at.to_rfc3339())}),
            );
            Ok(Some(facts))
        }
        Err(code) => {
            report.refused(step, code);
            Ok(None)
        }
    }
}

const BEFORE_REPLAY_MISSING: &str = "before_replay_not_done";

/// The replay counts only after a complete `before-replay` of this copy and
/// once the cursor's watermark reached the restore's start.
fn replay_gate(
    before_done: bool,
    processed_until: Option<DateTime<Utc>>,
    started_at: DateTime<Utc>,
) -> Result<(), &'static str> {
    if !before_done {
        return Err(BEFORE_REPLAY_MISSING);
    }
    if processed_until.is_some_and(|until| until >= started_at) {
        Ok(())
    } else {
        Err("replay_not_caught_up")
    }
}

/// A second pass over the registry: clean after replay, and the days whose
/// aggregates still carry a deleted key come out of it again.
async fn registry_key_days(
    settings: &Settings,
    registry: &RegistrySnapshot,
    report: &mut Report,
) -> Result<Vec<ProjectDay>, &'static str> {
    let outcome = ch_restore::registry_pass(&settings.maint, registry).await;
    let outcome = settle(report, "registry", outcome)?;
    report.done(
        "registry",
        json!({
            "mutations": outcome.mutations,
            "rounds": outcome.rounds,
            "key_days_to_rebuild": outcome.rebuild.len(),
        }),
    );
    Ok(outcome.rebuild)
}

async fn closed_days(
    settings: &Settings,
    freeze_at: chrono::DateTime<chrono::Utc>,
    key_days: &[ProjectDay],
    report: &mut Report,
) -> Result<Vec<ProjectDay>, &'static str> {
    let client = settle(report, "closed_days", admin_client(settings))?;
    let closed = closed_before_cut(&client, freeze_at).await.map_err(code);
    let closed = settle(report, "closed_days", closed)?;
    let days = rebuild_set(&closed, key_days);
    report.done(
        "closed_days",
        json!({"closed_before_cut": closed.len(), "to_rebuild": days.len()}),
    );
    Ok(days)
}

fn admin_client(settings: &Settings) -> Result<clickhouse::AnalyticsHttp, &'static str> {
    clickhouse::client(&settings.admin).map_err(|_| "clickhouse_migration_credentials_invalid")
}

fn builder_client(settings: &Settings) -> Result<clickhouse::AnalyticsHttp, &'static str> {
    clickhouse::client_with_timeouts_named(&settings.builder, "clickhouse_builder", None)
        .map_err(|_| "clickhouse_builder_credentials_invalid")
}

/// `false` when the worker still holds the key: a refusal.
async fn rebuild(
    settings: &Settings,
    days: &[ProjectDay],
    report: &mut Report,
) -> Result<bool, &'static str> {
    let builder_ch = settle(report, "rebuild", builder_client(settings))?;
    let collector = postgres::lazy_pool(&settings.collector, "collector_db");
    let collector = settle(
        report,
        "rebuild",
        collector.map_err(|_| "collector_credentials_invalid"),
    )?;
    let worker = postgres::lazy_pool(&settings.journal_worker, "journal_worker_db");
    let worker = settle(
        report,
        "rebuild",
        worker.map_err(|_| "journal_worker_credentials_invalid"),
    )?;
    let builder = DayBuilder::new(
        builder_ch,
        collector.clone(),
        LeaderSession::new(worker.clone()),
        settings.stream.clone(),
    );
    let rebuilt = rebuild_days(&builder, days).await;
    // The builder owns its detached leader session, not the pool.
    drop(builder);
    collector.close().await;
    worker.close().await;
    match rebuilt {
        Ok(()) => {
            report.done("rebuild", json!({"days": days.len()}));
            Ok(true)
        }
        Err(ChRestoreError::Refused(code)) => {
            report.refused("rebuild", code);
            Ok(false)
        }
        Err(error) => Err(report.failed("rebuild", code(error))),
    }
}

async fn optimize(
    settings: &Settings,
    days: &[ProjectDay],
    report: &mut Report,
) -> Result<(), &'static str> {
    let client = settle(report, "optimize_raw", admin_client(settings))?;
    let optimized = optimize_raw(&client, days).await.map_err(code);
    settle(report, "optimize_raw", optimized)?;
    report.done("optimize_raw", json!({"days": days.len()}));
    Ok(())
}

async fn verify(
    settings: &Settings,
    days: &[ProjectDay],
    registry: &RegistrySnapshot,
    report: &mut Report,
) -> Result<(), &'static str> {
    let client = settle(report, "verify_rebuilt", builder_client(settings))?;
    let verified = verify_rebuilt(&client, days, registry).await.map_err(code);
    settle(report, "verify_rebuilt", verified)?;
    report.done("verify_rebuilt", json!({"days": days.len()}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn started_at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 18, 10, 0, 0)
            .single()
            .expect("time")
    }

    #[test]
    fn restore_after_replay_needs_a_complete_before_replay() {
        // The watermark alone passes the start when no rollback ever ran.
        let past = Some(started_at() + chrono::Duration::minutes(5));
        assert_eq!(
            replay_gate(false, past, started_at()),
            Err("before_replay_not_done")
        );
        assert_eq!(
            replay_gate(false, None, started_at()),
            Err("before_replay_not_done")
        );
    }

    #[test]
    fn restore_after_replay_waits_for_the_watermark() {
        let before = Some(started_at() - chrono::Duration::minutes(5));
        assert_eq!(
            replay_gate(true, before, started_at()),
            Err("replay_not_caught_up")
        );
        assert_eq!(
            replay_gate(true, None, started_at()),
            Err("replay_not_caught_up")
        );
        assert_eq!(replay_gate(true, Some(started_at()), started_at()), Ok(()));
    }

    #[test]
    fn replay_must_use_the_same_registry_across_the_builder_handoff() {
        let first = RegistrySnapshot::default();
        let mut later = first.clone();
        assert!(same_registry(&first, &later));
        later.registry_seq += 1;
        assert!(!same_registry(&first, &later));
        later.registry_seq = first.registry_seq;
        later.known_projects.insert(uuid::Uuid::from_u128(17));
        assert!(!same_registry(&first, &later));
    }
}
