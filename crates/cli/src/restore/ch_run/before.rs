//! The half of step 12 before the worker's replay (ADR-0006 §10 steps 2–5).
use super::{Context, Report, copy_details, settle, take_lead};
use crate::ch_restore::{self, code};
use crate::settings;
use metrilark_core::config::{ClickHouseSettings, PostgresSettings};
use metrilark_ops::restore::clickhouse::ChRestoreError;
use metrilark_ops::restore::clickhouse::checkpoint::select_checkpoint;
use metrilark_ops::restore::clickhouse::load::{CopyDetails, load_copy};
use metrilark_ops::restore::clickhouse::rollback::{
    JournalFacts, Lineage, Rollback, ledger_consumer, lineage, refuse_after_replay,
};
use metrilark_ops::restore::clickhouse::rollback_run::decide_and_write;
use metrilark_ops::restore::cp_restore::RestoreReader;
use metrilark_ops::restore::journal::rollback::CursorLead;
use metrilark_processing::checkpoint::CheckpointRow;
use metrilark_processing::{ConsumerCursor, JournalPos, RestoreOrigin, UncleanRollbackPlan};
use metrilark_storage::clickhouse_migrations::head_version;
use metrilark_storage::{clickhouse, postgres};
use serde_json::{Value, json};

const ROLLBACK: &str = "cursor_rollback";

pub(super) struct Settings {
    maint: ClickHouseSettings,
    admin: ClickHouseSettings,
    restore: PostgresSettings,
    journal: PostgresSettings,
    stream: String,
}

impl Settings {
    pub(super) fn load() -> Result<Self, &'static str> {
        Ok(Self {
            maint: settings::load_clickhouse_maint()?,
            admin: settings::load_clickhouse()?,
            restore: settings::load_restore()?,
            journal: settings::load_journal_failover()?,
            stream: settings::load_checkpoint_stream()?,
        })
    }
}

/// Ends the run on a failure; a refusal leaves the other sub-steps to run.
pub(super) async fn run(
    context: &Context<'_>,
    settings: &Settings,
    report: &mut Report,
    active: &mut super::Active,
) -> Result<(), &'static str> {
    let (details, identity) = settle(report, "copy", copy_details(context).await)?;
    report.done("copy", identity);
    let mut lead = settle(report, "leader", take_lead(&settings.journal).await)?;
    let facts = settle(
        report,
        "leader",
        lead.facts().await.map_err(|error| error.code()),
    )?;
    if !super::matches_copy(&facts, &details) {
        report.refused(ROLLBACK, "restore_cut_unavailable");
        lost_tail(Some(Lineage::Forked), report);
        return Ok(());
    }
    // Under the leader key, so no other step 12 run can complete meanwhile.
    // A rerun with another --started-at still meets the first run's row.
    let done = context
        .failover
        .ch_replay_already_done(
            &context.args.backup_id,
            context.args.started_at,
            report.copy()?,
        )
        .await
        .map_err(|error| error.0);
    if let Err(error) = refuse_after_replay(settle(report, ROLLBACK, done)?) {
        report.refused(ROLLBACK, error.code());
        return Ok(());
    }

    // Without the loader, bind the actual target to the manifest before
    // invalidating a prior success or applying any deletion.
    if context.args.load.is_none() {
        let matches = settle(
            report,
            "resume_checkpoint",
            resume_checkpoint(settings, &details).await,
        )?;
        if !matches {
            report.refused("resume_checkpoint", "restore_copy_checkpoint_mismatch");
            return Ok(());
        }
        report.done("resume_checkpoint", json!({"matched":true}));
    }

    // Only the session that locked the cursor can invalidate the previous
    // result. Persist a stop first, even if the loader never returns.
    let pending = context
        .writer
        .begin_mutation("12", report.pending(context.args))
        .await;
    active.mutation = Some(settle(
        report,
        "pending",
        pending.map_err(|_| "restore_step_record_failed"),
    )?);
    let lead = active.lead.insert(lead);
    load(context, &details, report)?;
    registry(context, settings, report).await?;
    let lineage = cursor_rollback(context, settings, report, lead, &facts).await?;
    lost_tail(lineage, report);
    Ok(())
}

/// The manifest names the last checkpoint sampled just before FREEZE.
/// The overlap row used for rollback is intentionally older. On a manual
/// resume, accept only an unambiguous exact match of the latest row.
/// A busy source may have advanced during FREEZE: in that case use the
/// verified loader on a clean target rather than guessing which copy it is.
async fn resume_checkpoint(
    settings: &Settings,
    details: &CopyDetails,
) -> Result<bool, &'static str> {
    let client = clickhouse::client(&settings.admin)
        .map_err(|_| "clickhouse_migration_credentials_invalid")?;
    let latest = client
        // ch-lint: allow-no-project: ingest_checkpoint is the global pipeline watermark, no tenant column
        .query("SELECT ?fields FROM ingest_checkpoint WHERE stream = {stream:String} ORDER BY written_at DESC LIMIT 2")
        .param("stream", settings.stream.as_str())
        .fetch_all::<CheckpointRow>()
        .await
        .map_err(|_| "restore_copy_checkpoint_unreadable")?;
    Ok(matches_checkpoint(
        details.ingest_checkpoint.as_ref(),
        &latest,
    ))
}

fn matches_checkpoint(manifest: Option<&Value>, latest: &[CheckpointRow]) -> bool {
    let (Some(expected), Some(row)) = (manifest, latest.first()) else {
        return false;
    };
    if latest
        .get(1)
        .is_some_and(|other| other.written_at == row.written_at && other != row)
    {
        return false;
    }
    // ch_backup.sh stores toString(DateTime64(6, 'UTC')) with numeric
    // journal coordinates, including explicit nulls at bootstrap.
    let watermark = expected
        .get("processed_until")
        .and_then(Value::as_str)
        .and_then(|value| chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.f").ok())
        .map(|at| at.and_utc());
    expected.get("dataset_id") == Some(&json!(row.dataset_id))
        && expected.get("activation_id") == Some(&json!(row.activation_id))
        && expected.get("journal_epoch") == Some(&json!(row.journal_epoch))
        && expected.get("journal_txid") == Some(&json!(row.journal_txid))
        && expected.get("journal_seq") == Some(&json!(row.journal_seq))
        && watermark == Some(row.processed_until)
}

/// Not idempotent: the loader needs a clean ClickHouse. A rerun after a crash
/// leaves `--load-target` out and continues from the loaded copy.
fn load(
    context: &Context<'_>,
    details: &CopyDetails,
    report: &mut Report,
) -> Result<(), &'static str> {
    let Some(target) = &context.args.load else {
        report.skipped("load", "not_requested");
        return Ok(());
    };
    let loaded = load_copy(details, target, head_version()).map_err(code);
    settle(report, "load", loaded)?;
    report.done("load", json!({"container": target.container}));
    Ok(())
}

async fn registry(
    context: &Context<'_>,
    settings: &Settings,
    report: &mut Report,
) -> Result<(), &'static str> {
    let snapshot = settle(
        report,
        "registry",
        context.failover.registry_snapshot().await,
    )?;
    let outcome = ch_restore::registry_pass(&settings.maint, &snapshot).await;
    let outcome = settle(report, "registry", outcome)?;
    report.done(
        "registry",
        json!({
            "mutations": outcome.mutations,
            "rounds": outcome.rounds,
            "key_days_to_rebuild": outcome.rebuild.len(),
        }),
    );
    Ok(())
}

/// The cursor goes down to the checkpoint under the failover leader key, or
/// stays; `None` when the decision had no lineage.
async fn cursor_rollback(
    context: &Context<'_>,
    settings: &Settings,
    report: &mut Report,
    lead: &mut CursorLead,
    initial: &JournalFacts,
) -> Result<Option<Lineage>, &'static str> {
    let inputs = settle(report, ROLLBACK, rollback_inputs(settings).await)?;
    let (plan, ledger) = match inputs {
        Inputs::Ready(plan, ledger) => (plan, ledger),
        Inputs::Refused(code) => {
            report.refused(ROLLBACK, code);
            return Ok(None);
        }
    };
    // Loading can take hours. The selected row must belong to both the
    // manifest's original journal and the fresh facts read by decide_and_write.
    if lineage(&plan, initial) == Lineage::Forked {
        report.refused(ROLLBACK, "restore_cut_unavailable");
        return Ok(Some(Lineage::Forked));
    }
    let run = decide_and_write(lead, &plan, &ledger, context.args.started_at).await;
    match run.outcome {
        Ok(rollback) => report.done(ROLLBACK, rollback_json(&rollback)),
        Err(ChRestoreError::Refused(code)) => report.refused(ROLLBACK, code),
        Err(error) => return Err(report.failed(ROLLBACK, code(error))),
    }
    Ok(run.lineage)
}

enum Inputs {
    Ready(UncleanRollbackPlan, ConsumerCursor),
    /// An input that does not exist (yet): a refusal with its code.
    Refused(&'static str),
}

/// The CH checkpoint of the copy and the ledger's own position.
async fn rollback_inputs(settings: &Settings) -> Result<Inputs, &'static str> {
    let client = clickhouse::client(&settings.admin)
        .map_err(|_| "clickhouse_migration_credentials_invalid")?;
    let plan = select_checkpoint(&client, &settings.stream)
        .await
        .map_err(code)?;
    let reader = postgres::lazy_pool(&settings.restore, "restore_db")
        .map(RestoreReader::new)
        .map_err(|_| "restore_credentials_invalid")?;
    let cursor = reader.ledger_cursor().await;
    reader.close().await;
    let Some(cursor) = cursor.map_err(|error| error.0)? else {
        return Ok(Inputs::Refused("ledger_cursor_missing"));
    };
    if i64::from(cursor.epoch) != i64::from(plan.journal_epoch) {
        return Ok(Inputs::Refused("ledger_epoch_mismatch"));
    }
    let origin = RestoreOrigin {
        dataset_id: cursor.dataset_id,
        activation_id: cursor.activation_id,
    };
    match ledger_consumer(origin, cursor.txid, cursor.seq) {
        Ok(ledger) => Ok(Inputs::Ready(plan, ledger)),
        Err(ChRestoreError::Refused(code)) => Ok(Inputs::Refused(code)),
        Err(error) => Err(code(error)),
    }
}

fn position_json(position: Option<JournalPos>) -> Value {
    position.map_or(Value::Null, |p| json!({"txid": p.txid, "seq": p.seq}))
}

fn rollback_json(rollback: &Rollback) -> Value {
    match rollback {
        Rollback::Keep(reason) => json!({"action": "kept", "reason": reason.as_str()}),
        Rollback::Write(target) => json!({
            "action": "written",
            "position": position_json(target.position),
            "epoch": target.epoch,
            "certificate": target.certificate.kind(),
            "closed_h": target.certificate.closed_h(),
            "timestamp_state": target.timestamp_state.as_str(),
        }),
    }
}

/// ADR-0001 §4а: raw above C that the surviving journal lacks goes only with
/// the verified post-promotion cut. A journal nobody promoted lost nothing
/// the copy holds; a forked one needs S23c's cut, which nothing produces yet.
fn lost_tail(lineage: Option<Lineage>, report: &mut Report) {
    match lineage {
        Some(Lineage::Unchanged) => report.done(
            "lost_tail",
            json!({"status": "not_needed", "reason": "journal_unchanged"}),
        ),
        Some(Lineage::Forked) => report.refused("lost_tail", "lost_tail_proof_unavailable"),
        None => report.skipped("lost_tail", "cursor_rollback_did_not_run"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_processing::checkpoint::PositionKind;
    use uuid::Uuid;

    #[test]
    fn manual_resume_checks_the_latest_checkpoint_even_in_the_same_epoch() {
        let row = CheckpointRow {
            dataset_id: Uuid::from_u128(1),
            activation_id: Uuid::from_u128(2),
            stream: "main".to_owned(),
            journal_epoch: 1,
            position_kind: PositionKind::Known,
            journal_txid: Some(900),
            journal_seq: Some(41),
            accepted_at: Some("2026-12-16T03:20:00Z".parse().expect("accepted")),
            processed_until: "2026-12-16T03:29:59.123456Z".parse().expect("watermark"),
            written_at: "2026-12-16T03:30:00Z".parse().expect("write"),
        };
        let manifest = json!({
            "dataset_id":row.dataset_id, "activation_id":row.activation_id, "journal_epoch":1,
            "journal_txid":900, "journal_seq":41, "processed_until":"2026-12-16 03:29:59.123456",
        });
        let latest = std::slice::from_ref(&row);
        assert!(matches_checkpoint(Some(&manifest), latest));
        assert!(!matches_checkpoint(None, latest));
        assert!(!matches_checkpoint(Some(&manifest), &[]));
        for key in ["journal_txid", "journal_seq", "processed_until"] {
            let mut other = manifest.clone();
            other[key] = Value::Null;
            assert!(!matches_checkpoint(Some(&other), latest), "{key}");
        }
        let other = CheckpointRow {
            journal_seq: Some(40),
            ..row.clone()
        };
        assert!(!matches_checkpoint(Some(&manifest), &[row, other]));
    }
}
