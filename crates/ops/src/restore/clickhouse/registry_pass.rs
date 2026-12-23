//! Step 3: apply the **whole** deletion registry of the restored control
//! plane to the loaded copy (ADR-0006 §10, ADR-0007 п. 10–11), under `maint`.
//!
//! `count()` per `project` and `organization` entry in every deletion table,
//! `mapContains` / `agg_dim_daily` per `property_key` entry; where not zero, a
//! mutation, then wait for `is_done`. A round repeats until a recount finds
//! nothing, so a copy taken before a deletion, or one where an old deletion's
//! cleanup never ran, comes out clean before replay. Unlike the nightly queue
//! there is no window, batch cap or journal gate: reads are closed and the
//! worker stands. Trial-retention is not run (§10 step 3).
use super::ChRestoreError;
use metrilark_processing::builder::ProjectDay;
use metrilark_processing::deletion::ch::MaintClient;
use metrilark_processing::deletion::ch::keys::{
    Key, KeyWork, delete_column_rows, drop_in_raw, purge_quarantine, work,
};
use metrilark_processing::deletion::ch::mutation::{
    MaintTable, Mutation, MutationStatus, delete_projects, status,
};
use metrilark_processing::deletion::ch::partitions::{organization_projects, with_rows};
use metrilark_processing::registry::RegistrySnapshot;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Debug, Clone, Copy)]
pub struct PassLimits {
    /// Pause between `system.mutations` polls.
    pub poll: Duration,
    /// Longest wait for one round's mutations.
    pub wait: Duration,
    /// Rounds before the pass gives up with rows left.
    pub max_rounds: usize,
}

impl Default for PassLimits {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(2),
            wait: Duration::from_secs(4 * 3600),
            max_rounds: 4,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassOutcome {
    pub mutations: usize,
    pub rounds: usize,
    /// Days whose aggregates still carry a deleted key: raw is clean, so
    /// step 7 rebuilds them after replay.
    pub rebuild: Vec<ProjectDay>,
}

/// Every project the registry deletes: its `project` entries and every
/// project of a deleted organization found in the copy (orphans included).
pub async fn registry_projects(
    client: &MaintClient,
    registry: &RegistrySnapshot,
) -> Result<Vec<Uuid>, ChRestoreError> {
    let mut projects: BTreeSet<Uuid> = registry.projects.keys().copied().collect();
    for organization in &registry.organizations {
        projects.extend(organization_projects(client, *organization).await?);
    }
    Ok(projects.into_iter().collect())
}

pub async fn full_registry_pass(
    client: &MaintClient,
    registry: &RegistrySnapshot,
    limits: PassLimits,
) -> Result<PassOutcome, ChRestoreError> {
    client.ensure_maint().await?;
    let mut outcome = PassOutcome::default();
    for round in 1..=limits.max_rounds {
        outcome.rounds = round;
        let projects = registry_projects(client, registry).await?;
        let mut issued = project_mutations(client, &projects).await?;
        let mut rebuild = Vec::new();
        for key in registry_keys(client, registry).await? {
            issued.extend(key_mutations(client, &key, &mut rebuild).await?);
        }
        if issued.is_empty() {
            outcome.rebuild = rebuild;
            return Ok(outcome);
        }
        outcome.mutations += issued.len();
        wait_all(client, &issued, limits).await?;
    }
    Err(ChRestoreError::RegistryNotClean {
        rounds: limits.max_rounds,
    })
}

async fn project_mutations(
    client: &MaintClient,
    projects: &[Uuid],
) -> Result<Vec<Mutation>, ChRestoreError> {
    let mut issued = Vec::new();
    for table in MaintTable::ALL {
        for rows in with_rows(client, table, projects).await? {
            issued.push(delete_projects(client, rows.table, rows.partition, &rows.projects).await?);
        }
    }
    Ok(issued)
}

async fn registry_keys(
    client: &MaintClient,
    registry: &RegistrySnapshot,
) -> Result<Vec<Key>, ChRestoreError> {
    let mut keys = Vec::new();
    for (project, names) in &registry.deleted_keys {
        for name in names {
            keys.push(Key::resolve(client, *project, name).await?);
        }
    }
    Ok(keys)
}

/// The key's first unfinished stage; `Rebuild` waits for step 7, so the key
/// counts as clean for this pass and its `Columns` stage comes after it.
async fn key_mutations(
    client: &MaintClient,
    key: &Key,
    rebuild: &mut Vec<ProjectDay>,
) -> Result<Vec<Mutation>, ChRestoreError> {
    let mut issued = Vec::new();
    match work(client, key).await? {
        KeyWork::Rows { raw, quarantine } => {
            for (table, partition) in raw {
                issued.push(drop_in_raw(client, table, partition, key).await?);
            }
            for rows in &quarantine {
                issued.push(purge_quarantine(client, key.project, rows).await?);
            }
        }
        KeyWork::Rebuild(days) => rebuild.extend(days),
        KeyWork::Columns(columns) => {
            for (table, partition) in columns {
                issued.push(delete_column_rows(client, table, partition, key).await?);
            }
        }
        KeyWork::Done => {}
    }
    Ok(issued)
}

/// Waits for every mutation's `is_done`. A vanished one (past
/// `finished_mutations_to_keep`) is settled by the next round's recount.
async fn wait_all(
    client: &MaintClient,
    mutations: &[Mutation],
    limits: PassLimits,
) -> Result<(), ChRestoreError> {
    let deadline = Instant::now() + limits.wait;
    for mutation in mutations {
        loop {
            match status(client, mutation).await? {
                MutationStatus::Done | MutationStatus::Gone => break,
                MutationStatus::Failed { .. } => {
                    return Err(ChRestoreError::MutationFailed {
                        table: mutation.table.as_str(),
                        id: mutation.id.clone(),
                    });
                }
                MutationStatus::Running { .. } if Instant::now() >= deadline => {
                    return Err(ChRestoreError::MutationTimeout);
                }
                MutationStatus::Running { .. } => tokio::time::sleep(limits.poll).await,
            }
        }
    }
    Ok(())
}
