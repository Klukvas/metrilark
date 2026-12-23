//! The 3-01 floors trial retention cuts by (4-06 D-7): one source of truth,
//! so the runner never reads subscription state.
use super::RunnerDbError;
use chrono::NaiveDate;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectFloors {
    pub project_id: Uuid,
    pub raw_floor_date: Option<NaiveDate>,
    pub agg_floor_date: Option<NaiveDate>,
}

/// Every project with a raw or aggregate floor set.
pub async fn floors(pool: &sqlx::PgPool) -> Result<Vec<ProjectFloors>, RunnerDbError> {
    let rows = sqlx::query!("/*cp:runner_floors*/ SELECT id,raw_floor_date,agg_floor_date FROM public.project WHERE raw_floor_date IS NOT NULL OR agg_floor_date IS NOT NULL").fetch_all(pool).await.map_err(RunnerDbError::Database)?;
    Ok(rows
        .into_iter()
        .map(|row| ProjectFloors {
            project_id: row.id,
            raw_floor_date: row.raw_floor_date,
            agg_floor_date: row.agg_floor_date,
        })
        .collect())
}
