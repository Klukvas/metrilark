//! D7 (11): key accounting through `journal.key_stats()` only: the open and
//! previous hour counted on refresh (increment = key_stats), one closed hour
//! per sweep, a vanished leaf deletes its `key_usage` rows, rows older than 7
//! days go by TTL; `key_bytes` equals Σ `pg_total_relation_size` of the
//! leaves and `organization_key_bytes` = 225 × Σ keys.
use crate::fixture::{eventually, exec_ok, global, hour_start, organization, reset, snapshot};
use crate::sampler::{PRODUCT_AUDIT, Recorder, Sampler, configured};
use chrono::{DateTime, Duration as Span, Utc};
use metrilark_ingestion::budget_sampler::{
    CYCLE_BYTES, CYCLE_ROWS, SamplerEvent, SamplerTestHooks, SamplerTimings,
};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

const KEY: Uuid = organization(7);

async fn event_keys(admin: &PgPool, at: DateTime<Utc>, count: i64) {
    sqlx::query("INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) SELECT gen_random_uuid(), 1, 'e6-key-' || gen_random_uuid()::text, $1, $2, decode(md5(random()::text), 'hex'), 1, 1, 1 FROM generate_series(1, $3::bigint)")
        .bind(at)
        .bind(KEY)
        .bind(count)
        .execute(admin)
        .await
        .expect("event keys");
}

async fn business_keys(admin: &PgPool, at: DateTime<Utc>, count: i64) {
    sqlx::query("INSERT INTO journal.dedup_business_key (environment_id, name, bk_tag, kid, accepted_at, organization_id, original_event_id) SELECT gen_random_uuid(), 'e6', decode(md5(random()::text), 'hex'), 1, $1, $2, 'e6-original-' || g FROM generate_series(1, $3::bigint) g")
        .bind(at)
        .bind(KEY)
        .bind(count)
        .execute(admin)
        .await
        .expect("business keys");
}

async fn usage(admin: &PgPool, hour: DateTime<Utc>, kind: i16) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT keys FROM journal.key_usage WHERE organization_id = $1 AND hour = $2 AND kind = $3",
    )
    .bind(KEY)
    .bind(hour)
    .bind(kind)
    .fetch_optional(admin)
    .await
    .expect("key_usage")
}

async fn await_usage(admin: &PgPool, hour: DateTime<Utc>, kind: i16, keys: Option<i64>) {
    eventually("key_usage row", Duration::from_secs(15), || async {
        usage(admin, hour, kind).await == keys
    })
    .await;
}

/// Σ `pg_total_relation_size` of every leaf of both key parents, independently.
async fn leaf_bytes(admin: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT sum(pg_total_relation_size(t.relid))::bigint FROM (SELECT relid FROM pg_partition_tree('journal.dedup_event_key') WHERE isleaf UNION ALL SELECT relid FROM pg_partition_tree('journal.dedup_business_key') WHERE isleaf) t")
        .fetch_one(admin)
        .await
        .expect("leaf sizes")
}

fn leaf(hour: DateTime<Utc>) -> String {
    format!("e3_dek_{}", hour.format("%Y%m%d%H"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn key_usage_follows_key_stats_leaves_and_ttl() {
    let admin = reset().await;
    let open = hour_start(&admin).await;
    let oldest: DateTime<Utc> =
        sqlx::query_scalar("SELECT min(hour_utc) FROM journal.key_stats() WHERE kind = 1")
            .fetch_one(&admin)
            .await
            .expect("oldest leaf");
    assert!(
        open - oldest > Span::days(7),
        "fixture leaves reach past 7 days"
    );
    let dropped = open - Span::hours(100);
    event_keys(&admin, open + Span::minutes(1), 7).await;
    business_keys(&admin, open - Span::minutes(30), 3).await;
    event_keys(&admin, oldest + Span::minutes(5), 4).await;
    sqlx::query(
        "INSERT INTO journal.key_usage (organization_id, hour, kind, keys) VALUES ($1, $2, 1, 5)",
    )
    .bind(KEY)
    .bind(dropped)
    .execute(&admin)
    .await
    .expect("earlier sweep row");
    let timings = SamplerTimings {
        key_refresh: Duration::from_secs(5),
        ..crate::sampler::fast()
    };
    let config = configured("e6-keys", timings, (CYCLE_ROWS, CYCLE_BYTES), PRODUCT_AUDIT);
    let sampler = Sampler::start(config, Recorder::default(), SamplerTestHooks::default());
    // First refresh: open hour (kind 1) and previous hour (kind 2); the first
    // closed-hour sweep counts the oldest leaf with one key_stats call.
    await_usage(&admin, open, 1, Some(7)).await;
    await_usage(&admin, open - Span::hours(1), 2, Some(3)).await;
    await_usage(&admin, oldest, 1, Some(4)).await;
    // Next refresh: older than 7 days goes although its leaf still exists.
    await_usage(&admin, oldest, 1, None).await;
    let still: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM journal.key_stats() WHERE kind = 1 AND hour_utc = $1",
    )
    .bind(oldest)
    .fetch_one(&admin)
    .await
    .expect("leaf");
    assert_eq!(still, 1, "TTL, not a vanished leaf");
    // Increment of the open hour equals what key_stats counts.
    event_keys(&admin, open + Span::minutes(2), 4).await;
    let counted: i64 = sqlx::query_scalar("SELECT keys FROM journal.key_stats($1, $2) WHERE kind = 1 AND organization_id = $3 AND hour_utc = $4")
        .bind(open - Span::hours(1))
        .bind(open + Span::hours(1))
        .bind(KEY)
        .bind(open)
        .fetch_one(&admin)
        .await
        .expect("key_stats count");
    assert_eq!(counted, 11);
    await_usage(&admin, open, 1, Some(counted)).await;
    // Sizes: key_bytes = Σ leaf sizes, organization = 225 × Σ keys (7+4, 3, 5).
    let sizes = leaf_bytes(&admin).await;
    eventually("published key sizes", Duration::from_secs(15), || async {
        let rows = snapshot(&admin).await;
        let own = rows
            .iter()
            .find(|r| r.organization == Some(KEY))
            .map(|r| r.values[5]);
        global(&admin).await.values[4] == sizes && own == Some(225 * (11 + 3 + 5))
    })
    .await;
    // A dropped leaf takes its key_usage rows with it.
    let name = leaf(dropped);
    exec_ok(&admin, &format!("DROP TABLE journal.\"{name}\"")).await;
    await_usage(&admin, dropped, 1, None).await;
    sampler.stop().await.expect("stop");
    exec_ok(
        &admin,
        &format!(
            "CREATE TABLE journal.\"{name}\" PARTITION OF journal.dedup_event_key FOR VALUES FROM ('{}') TO ('{}'); \
             ALTER TABLE journal.\"{name}\" OWNER TO journal_maint; \
             ALTER TABLE journal.\"{name}\" ALTER COLUMN event_id SET STATISTICS 0; \
             ALTER TABLE journal.\"{name}\" ALTER COLUMN fp_tag SET STATISTICS 0",
            dropped.to_rfc3339(),
            (dropped + Span::hours(1)).to_rfc3339()
        ),
    )
    .await;
}

/// What `journal_maint`, the owner of the key tables, could do to them: row
/// security with a policy whose expression takes the worker's leader key.
const ROW_POLICY: [&str; 3] = [
    "ALTER TABLE journal.dedup_event_key ENABLE ROW LEVEL SECURITY",
    "CREATE POLICY e6_all ON journal.dedup_event_key USING (true)",
    "CREATE POLICY e6_owner ON journal.dedup_event_key AS RESTRICTIVE FOR SELECT TO journal_owner USING (pg_catalog.pg_try_advisory_lock(10601, 1))",
];
const NO_ROW_POLICY: [&str; 3] = [
    "DROP POLICY e6_owner ON journal.dedup_event_key",
    "DROP POLICY e6_all ON journal.dedup_event_key",
    "ALTER TABLE journal.dedup_event_key DISABLE ROW LEVEL SECURITY",
];

/// The first failed step the sampler reports within `within`, if any.
async fn step_failure(sampler: &Sampler, within: Duration) -> Option<SamplerEvent> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        let failed = sampler
            .events()
            .into_iter()
            .find(|event| matches!(event, SamplerEvent::StepFailed { .. }));
        if failed.is_some() || tokio::time::Instant::now() >= deadline {
            return failed;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The definer reader `journal.key_stats` does not run a row policy of the
/// table owner as `journal_owner` (2-31): the key step of the sampler fails
/// with 42501 and is reported, the leader session takes no foreign key, the
/// keys already counted are not replaced by an empty read, and the step
/// works again once the policy is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn row_policy_on_a_key_table_fails_the_key_step_and_takes_no_key() {
    let admin = reset().await;
    let open = hour_start(&admin).await;
    event_keys(&admin, open + Span::minutes(1), 7).await;
    let config = configured(
        "e6-row-policy",
        crate::sampler::fast(),
        (CYCLE_ROWS, CYCLE_BYTES),
        PRODUCT_AUDIT,
    );
    let sampler = Sampler::start(config, Recorder::default(), SamplerTestHooks::default());
    await_usage(&admin, open, 1, Some(7)).await;
    for statement in ROW_POLICY {
        exec_ok(&admin, statement).await;
    }
    // Nothing may panic between the policy and its removal: the next tests
    // share the table (the fixture reset drops a policy left behind as well).
    let failed = step_failure(&sampler, Duration::from_secs(20)).await;
    let held: Result<Vec<i64>, sqlx::Error> = sqlx::query_scalar("SELECT l.objid::bigint FROM pg_catalog.pg_locks l JOIN pg_catalog.pg_stat_activity a ON a.pid = l.pid WHERE a.usename = 'budget_sampler' AND l.locktype = 'advisory' AND l.classid = 10601 AND l.granted ORDER BY 1")
        .fetch_all(&admin)
        .await;
    let kept: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT keys FROM journal.key_usage WHERE organization_id = $1 AND hour = $2 AND kind = 1",
    )
    .bind(KEY)
    .bind(open)
    .fetch_optional(&admin)
    .await;
    for statement in NO_ROW_POLICY {
        exec_ok(&admin, statement).await;
    }
    assert!(
        matches!(&failed, Some(SamplerEvent::StepFailed { sqlstate, .. }) if sqlstate.as_deref() == Some("42501")),
        "{failed:?} {:?}",
        sampler.lines()
    );
    assert_eq!(held.expect("sampler keys"), vec![5], "only the sampler key");
    assert_eq!(kept.expect("key_usage"), Some(7), "the counted keys stay");
    event_keys(&admin, open + Span::minutes(2), 1).await;
    await_usage(&admin, open, 1, Some(8)).await;
    sampler.stop().await.expect("stop");
}
