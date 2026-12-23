//! Checks 5 and 6: the numbers the restored stores must agree on.
//!
//! `registry_seq`: the control plane spent at least every number the registry
//! copy holds; a lower maximum means a copied deletion never came back.
//! Epochs: the journal (meta, consumer cursor, ledger mirror), the newest
//! ClickHouse checkpoint of the worker's stream and the control plane's
//! ledger cursor name one epoch. The checkpoint is the newest row, as the
//! builder reads its source, not the overlap row of restore step 4.
use super::Outcome;
use crate::restore::cp_failover::Failover;
use crate::restore::cp_failover::reconcile::{VoidKey, applied_max, read_copy};
use crate::restore::cp_restore::RestoreReader;
use crate::restore::journal::cursors;
use clickhouse::Client;
use metrilark_processing::builder::newest_checkpoint_source;
use metrilark_storage::lifecycle_copy::CopyHistory;
use serde_json::json;
use sqlx::PgPool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegistrySeqEvidence {
    /// `None`: the registry is empty.
    pub control_plane: Option<i64>,
    /// `None`: the copy has no registry entry.
    pub copy: Option<i64>,
}

pub fn registry_seq(evidence: &RegistrySeqEvidence) -> Outcome {
    let details = json!({"control_plane": evidence.control_plane, "copy": evidence.copy});
    if evidence.control_plane.unwrap_or(0) >= evidence.copy.unwrap_or(0) {
        Outcome::Passed(details)
    } else {
        Outcome::Failed {
            code: "registry_seq_behind_copy",
            details,
        }
    }
}

/// Check 5 end to end: the copy as `registry reconcile` reads it (first
/// versions, voids verified), counting only the entries reconcile writes
/// (neither voided nor held, [`applied_max`]); the maximum as the backup
/// manifest reads it.
pub async fn run_registry_seq(
    restore: &RestoreReader,
    failover: &Failover,
    history: &dyn CopyHistory,
    void_key: &VoidKey,
) -> Outcome {
    let control_plane = match restore.registry_maximums().await {
        Ok(maximums) => maximums.registry_seq,
        Err(error) => return Outcome::Unavailable { code: error.0 },
    };
    let held = match failover.open_holds().await {
        Ok(held) => held,
        Err(error) => return Outcome::Unavailable { code: error.0 },
    };
    let copy = match read_copy(history, void_key).await {
        // A skipped object can conceal the highest sequence. Reconcile
        // reports skips for triage, but verification needs complete evidence.
        Ok(copy) if copy.skipped != 0 => {
            return Outcome::Unavailable {
                code: "registry_copy_incomplete",
            };
        }
        Ok(copy) => applied_max(&copy, &held),
        Err(error) => return Outcome::Unavailable { code: error.0 },
    };
    registry_seq(&RegistrySeqEvidence {
        control_plane,
        copy,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpochEvidence {
    pub journal_meta: i32,
    pub journal_cursor: i32,
    /// `None` before the ledger mirror has a row: not compared.
    pub journal_ledger_position: Option<i32>,
    /// `None` before the control plane has a ledger cursor.
    pub ledger_cursor: Option<i32>,
    /// The newest checkpoint of the stream; `None` without one.
    pub clickhouse: Option<u32>,
}

pub fn epochs(evidence: &EpochEvidence) -> Outcome {
    let details = json!({
        "journal_meta": evidence.journal_meta,
        "journal_cursor": evidence.journal_cursor,
        "journal_ledger_position": evidence.journal_ledger_position,
        "ledger_cursor": evidence.ledger_cursor,
        "clickhouse": evidence.clickhouse,
    });
    let Some(ledger) = evidence.ledger_cursor else {
        return Outcome::Failed {
            code: "ledger_cursor_missing",
            details,
        };
    };
    let Some(clickhouse) = evidence.clickhouse else {
        return Outcome::Failed {
            code: "clickhouse_checkpoint_missing",
            details,
        };
    };
    let others = [
        Some(i64::from(evidence.journal_meta)),
        Some(i64::from(evidence.journal_cursor)),
        evidence.journal_ledger_position.map(i64::from),
        Some(i64::from(clickhouse)),
    ];
    if others
        .into_iter()
        .flatten()
        .all(|epoch| epoch == i64::from(ledger))
    {
        Outcome::Passed(details)
    } else {
        Outcome::Failed {
            code: "epochs_disagree",
            details,
        }
    }
}

/// Check 6 end to end: one REPEATABLE READ snapshot of the journal under
/// its `failover` login, the ledger cursor under `cp_restore`, the newest
/// checkpoint of `stream` under the ClickHouse `builder` login.
pub async fn run_epochs(
    journal: &PgPool,
    restore: &RestoreReader,
    builder: &Client,
    stream: &str,
) -> Outcome {
    let ledger_cursor = restore
        .ledger_cursor()
        .await
        .map(|cursor| cursor.map(|cursor| cursor.epoch))
        .map_err(|error| error.0);
    run_epochs_with(journal, ledger_cursor, builder, stream).await
}

/// Check 6 once the ledger cursor's epoch is read: the journal and
/// ClickHouse reads, so a test can run them without a control plane.
pub async fn run_epochs_with(
    journal: &PgPool,
    ledger_cursor: Result<Option<i32>, &'static str>,
    builder: &Client,
    stream: &str,
) -> Outcome {
    let clickhouse = match newest_checkpoint_source(builder, stream).await {
        Ok(source) => source.map(|source| source.epoch),
        Err(_) => {
            return Outcome::Unavailable {
                code: "epochs_clickhouse_read",
            };
        }
    };
    let snapshot = match cursors::snapshot(journal).await {
        Ok(snapshot) => snapshot,
        Err(error) => return Outcome::Unavailable { code: error.0 },
    };
    let ledger_cursor = match ledger_cursor {
        Ok(epoch) => epoch,
        Err(code) => return Outcome::Unavailable { code },
    };
    epochs(&EpochEvidence {
        journal_meta: snapshot.meta.epoch,
        journal_cursor: snapshot.cursor.epoch,
        journal_ledger_position: snapshot.ledger_position.map(|position| position.epoch),
        ledger_cursor,
        clickhouse,
    })
}
