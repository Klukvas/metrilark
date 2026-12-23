use chrono::{DateTime, Utc};
use metrilark_ingestion::journal_lifecycle::{business_hour, operation_id};
use sqlx::PgPool;
use std::time::Duration;

pub async fn due_leaves(admin: &PgPool, hour: DateTime<Utc>) -> Vec<(i64, String, i64)> {
    sqlx::query_as("SELECT c.oid::bigint, n.nspname::text || '.' || c.relname::text, h.inhparent::bigint FROM pg_inherits h JOIN pg_class c ON c.oid = h.inhrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE NOT h.inhdetachpending AND ((h.inhparent = 'journal.dedup_event_key'::regclass AND substring(pg_get_expr(c.relpartbound, c.oid), '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz = $1) OR (h.inhparent = 'journal.dedup_business_key'::regclass AND substring(pg_get_expr(c.relpartbound, c.oid), '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz = $2)) ORDER BY h.inhparent")
        .bind(hour).bind(business_hour(hour)).fetch_all(admin).await.expect("due leaf identities")
}

pub async fn pair_records(
    admin: &PgPool,
    hour: DateTime<Utc>,
    leaves: &[(i64, String, i64)],
) -> i64 {
    let dataset = sqlx::query_scalar("SELECT dataset_id FROM journal.journal_meta")
        .fetch_one(admin)
        .await
        .expect("dataset");
    sqlx::query_scalar("WITH pair_operations AS (SELECT operation_id FROM journal.readback_manifest WHERE operation_id = $1 OR event_key_leaf_oid::bigint = ANY($2) OR business_key_leaf_oid::bigint = ANY($2)) SELECT (SELECT count(*) FROM pair_operations) + (SELECT count(*) FROM journal.readback_inventory WHERE operation_id = $1 OR operation_id IN (SELECT operation_id FROM pair_operations) OR leaf_oid::bigint = ANY($2)) + (SELECT count(*) FROM journal.readback_phase WHERE operation_id = $1 OR operation_id IN (SELECT operation_id FROM pair_operations))")
        .bind(operation_id(dataset, hour)).bind(leaves.iter().map(|leaf| leaf.0).collect::<Vec<_>>()).fetch_one(admin).await.expect("pair records")
}

/// A pass is blocked when the leader session has run one statement for seconds:
/// discovery waits on a leaf lock (`pg_get_expr`), not on the parent the test locked.
pub async fn wait_blocked(admin: &PgPool, name: &str) -> Result<bool, sqlx::Error> {
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_stat_activity a WHERE a.application_name = $1 AND a.usename = 'journal_maint' AND a.state = 'active' AND pg_catalog.clock_timestamp() - a.query_start > interval '3 seconds' AND EXISTS (SELECT FROM pg_locks leader WHERE leader.pid = a.pid AND leader.locktype = 'advisory' AND leader.classid = 10601 AND leader.objid = 3 AND leader.objsubid = 2 AND leader.granted))")
                .bind(name).fetch_one(admin).await?;
            if waiting {
                return Ok::<(), sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await;
    match result {
        Ok(result) => result.map(|()| true),
        Err(_) => Ok(false),
    }
}

pub async fn wait_released(admin: &PgPool, name: &str) -> Result<bool, sqlx::Error> {
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let released: bool = sqlx::query_scalar("SELECT NOT EXISTS (SELECT FROM pg_stat_activity WHERE usename = 'journal_maint' AND application_name = $1) AND NOT EXISTS (SELECT FROM pg_locks WHERE locktype = 'advisory' AND classid = 10601 AND objid IN (3, 4) AND objsubid = 2 AND granted)")
                .bind(name).fetch_one(admin).await?;
            if released {
                return Ok::<(), sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await;
    match result {
        Ok(result) => result.map(|()| true),
        Err(_) => Ok(false),
    }
}
