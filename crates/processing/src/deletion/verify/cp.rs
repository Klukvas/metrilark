//! The control-plane list of ADR-0007 п. 12: the child rows
//! `control_plane_purge` removes are gone. A project job reads its project's
//! tables; an organization job adds its own tables and every project of it.
use metrilark_storage::deletion_runner::RunnerDbError;
use metrilark_storage::deletion_runner::verify::{CpTable, backend_key_metadata_cleared, has_rows};
use uuid::Uuid;

/// The tables checked, and those still holding rows of the entity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpRows {
    pub checked: Vec<&'static str>,
    pub with_rows: Vec<&'static str>,
}

pub async fn entity_rows(
    pool: &sqlx::PgPool,
    job: Uuid,
    projects: &[Uuid],
    organization: Option<Uuid>,
) -> Result<CpRows, RunnerDbError> {
    let mut rows = CpRows::default();
    for table in CpTable::PROJECT {
        check(pool, table, projects, &mut rows).await?;
    }
    if let Some(organization) = organization {
        for table in CpTable::ORGANIZATION {
            check(pool, table, &[organization], &mut rows).await?;
        }
    }
    // A project may have no remaining child rows and still have a
    // revoked backend key carrying the former user's metadata.
    let clean = backend_key_metadata_cleared(pool, job).await?;
    rows.checked.push("backend_key");
    if !clean {
        rows.with_rows.push("backend_key");
    }
    Ok(rows)
}

async fn check(
    pool: &sqlx::PgPool,
    table: CpTable,
    ids: &[Uuid],
    rows: &mut CpRows,
) -> Result<(), RunnerDbError> {
    let name = table.name();
    if !rows.checked.contains(&name) {
        rows.checked.push(name);
    }
    if !ids.is_empty() && has_rows(pool, table, ids).await? && !rows.with_rows.contains(&name) {
        rows.with_rows.push(name);
    }
    Ok(())
}
