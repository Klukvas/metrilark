//! Ordered disposable E5 fixture acceptance; run --ignored --test-threads=1.
mod inspection;
mod support;
mod task_log;

use inspection::{due_leaves, pair_records, wait_blocked, wait_released};
use metrilark_ingestion::journal_lifecycle::operation_id;
use metrilark_ingestion::journal_pg::{BudgetSnapshotReader, Observation};
use metrilark_ingestion::journal_runtime::Rounds;
use sqlx::postgres::PgPoolOptions;
use support::{
    admin, clear_forward_leaves, count, create_pair, enabled, forward_pass, has_event, instant,
    maintenance, now, options, poll, sampler,
};

#[tokio::test]
#[ignore]
async fn a_sampler_and_lifecycle_lead_at_the_same_time() {
    let admin = admin().await;
    let sampled = sampler();
    let maintained = maintenance(Rounds::ForwardOnly, vec![]);
    poll(|| async { count(&admin, "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid WHERE l.locktype = 'advisory' AND l.classid = 10601 AND l.objsubid = 2 AND l.granted AND ((l.objid = 5 AND a.usename = 'budget_sampler') OR (l.objid = 3 AND a.usename = 'journal_maint'))").await == 2 }).await;
    sampled.stop().await;
    maintained.stop().await;
    admin.close().await;
}

#[tokio::test]
#[ignore]
async fn b_forward_leaves_appear_for_every_parent() {
    let admin = admin().await;
    clear_forward_leaves(&admin).await;
    let maintained = maintenance(Rounds::ForwardOnly, vec![]);
    poll(|| async { count(&admin, "SELECT count(DISTINCT h.inhparent) FROM pg_inherits h JOIN pg_class c ON c.oid = h.inhrelid WHERE h.inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass) AND pg_get_expr(c.relpartbound, c.oid) LIKE '%' || to_char(date_trunc('hour', clock_timestamp()) + interval '1 hour', 'YYYY-MM-DD HH24') || ':%'").await == 3 }).await;
    let before = count(&admin, "SELECT count(*) FROM pg_inherits WHERE inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass)").await;
    poll(|| async { count(&admin, "SELECT count(*) FROM pg_inherits WHERE inhparent IN ('journal.event'::regclass, 'journal.dedup_event_key'::regclass, 'journal.dedup_business_key'::regclass)").await > before }).await;
    assert_eq!(
        count(
            &admin,
            "SELECT count(*) FROM pg_class WHERE oid = to_regclass('journal_part.event_detaching')"
        )
        .await,
        0
    );
    maintained.stop().await;
    admin.close().await;
}

#[tokio::test]
#[ignore]
async fn c_snapshot_appears_and_refreshes() {
    let admin = admin().await;
    let sampled = sampler();
    poll(|| async {
        count(
            &admin,
            "SELECT count(*) FROM journal.budget_snapshot WHERE scope = 'global'",
        )
        .await
            == 1
    })
    .await;
    let first: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT written_at FROM journal.budget_snapshot WHERE scope = 'global'")
            .fetch_one(&admin)
            .await
            .expect("snapshot");
    poll(|| async {
        sqlx::query_scalar::<_, bool>(
            "SELECT written_at > $1 FROM journal.budget_snapshot WHERE scope = 'global'",
        )
        .bind(first)
        .fetch_one(&admin)
        .await
        .expect("advanced")
    })
    .await;
    let ingest = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options("METRILARK_E5_INGEST_URL"))
        .await
        .expect("ingest");
    let mut reader = BudgetSnapshotReader::new(ingest.clone());
    reader.refresh().await.expect("refresh");
    assert!(matches!(
        reader.observe(instant()),
        Observation::Fresh { .. }
    ));
    sampled.stop().await;
    ingest.close().await;
    admin.close().await;
}

#[tokio::test]
#[ignore]
async fn d_cleanup_ticks_and_reports_an_aged_pause() {
    let admin = admin().await;
    let maintained = maintenance(Rounds::ForwardOnly, vec![]);
    poll(|| async { has_event(&maintained.events, "journal_cleanup_forward_partition") }).await;
    sqlx::query("UPDATE journal.journal_meta SET maint_paused_at = clock_timestamp() - interval '7 hours', maint_pause_reason = 'runtime_test'").execute(&admin).await.expect("pause");
    let observed = tokio::time::timeout(std::time::Duration::from_secs(80), async {
        let mut ticks = tokio::time::interval(std::time::Duration::from_millis(100));
        while !has_event(&maintained.events, "journal_cleanup_pause_aged") {
            ticks.tick().await;
        }
        forward_pass(&admin, &maintained.events).await;
    })
    .await;
    maintained.stop().await;
    sqlx::query(
        "UPDATE journal.journal_meta SET maint_paused_at = NULL, maint_pause_reason = NULL",
    )
    .execute(&admin)
    .await
    .expect("resume fixture");
    observed.expect("aged pause and forward work within bound");
    admin.close().await;
}

#[tokio::test]
#[ignore]
async fn e_forward_only_leaves_a_due_pair_alone() {
    let admin = admin().await;
    let hour = create_pair(&admin, 100).await;
    let leaves = due_leaves(&admin, hour).await;
    assert_eq!(leaves.len(), 2, "both original leaves");
    let incidents = count(&admin, "SELECT count(*) FROM journal.privacy_incident").await;
    let maintained = maintenance(Rounds::ForwardOnly, vec![]);
    poll(|| async {
        maintained
            .events
            .lock()
            .expect("events")
            .iter()
            .any(|event| {
                event["event"] == "journal_lifecycle_rounds_disabled"
                    && event["due_pairs"].as_i64().is_some_and(|due| due >= 1)
            })
    })
    .await;
    for _ in 0..3 {
        forward_pass(&admin, &maintained.events).await;
    }
    let after = due_leaves(&admin, hour).await;
    let records = pair_records(&admin, hour, &leaves).await;
    let incidents_after = count(&admin, "SELECT count(*) FROM journal.privacy_incident").await;
    let closed = count(
        &admin,
        "SELECT count(*) FROM journal.journal_meta WHERE privacy_closed_at IS NOT NULL",
    )
    .await;
    let events = maintained.events.clone();
    maintained.stop().await;
    assert_eq!(
        after, leaves,
        "same OIDs, names and attached parents after multiple ticks"
    );
    assert_eq!(
        records, 0,
        "no manifest, inventory, phase or lifecycle incident for pair"
    );
    assert_eq!(incidents_after, incidents, "no privacy incident");
    assert_eq!(closed, 0);
    assert!(!has_event(&events, "journal_lifecycle_incident"));
    // This due pair is intentionally retained; f anchors and completes it too.
    admin.close().await;
}

#[tokio::test]
#[ignore]
async fn f_rounds_enabled_complete_a_due_pair_next_to_cleanup() {
    let admin = admin().await;
    let hour = create_pair(&admin, 102).await;
    let dataset: uuid::Uuid = sqlx::query_scalar("SELECT dataset_id FROM journal.journal_meta")
        .fetch_one(&admin)
        .await
        .expect("dataset");
    let at = now(&admin).await;
    let hours: Vec<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar("SELECT substring(pg_get_expr(c.relpartbound, c.oid), '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz FROM pg_inherits h JOIN pg_class c ON c.oid = h.inhrelid WHERE h.inhparent = 'journal.dedup_event_key'::regclass AND substring(pg_get_expr(c.relpartbound, c.oid), '^FOR VALUES FROM [(]''([^'']+)''[)] TO [(]''[^'']+''[)]$')::timestamptz + interval '97 hours 5 minutes' <= clock_timestamp()")
        .fetch_all(&admin).await.expect("all due fixture hours");
    let completed: Vec<String> = hours
        .iter()
        .map(|hour| operation_id(dataset, *hour).to_string())
        .collect();
    assert!(completed.contains(&operation_id(dataset, hour).to_string()));
    let maintained = maintenance(
        enabled(),
        hours.into_iter().map(|hour| (hour, at)).collect(),
    );
    poll(|| async {
        let events = maintained.events.lock().expect("events");
        completed.iter().all(|operation| {
            events.iter().any(|event| {
                event["event"] == "journal_lifecycle_round_complete"
                    && event["operation_id"] == *operation
            })
        }) && events
            .iter()
            .any(|event| event["code"] == "journal_cleanup_forward_partition")
    })
    .await;
    let events = maintained.events.clone();
    maintained.stop().await;
    assert_eq!(
        count(
            &admin,
            "SELECT count(*) FROM journal.journal_meta WHERE privacy_closed_at IS NOT NULL"
        )
        .await,
        0
    );
    assert!(!has_event(&events, "journal_lifecycle_incident"));
    assert!(!has_event(&events, "journal_runtime_step_failed"));
    {
        let events = events.lock().expect("final events");
        assert!(completed.iter().all(|operation| events.iter().any(|event| {
            event["event"] == "journal_lifecycle_round_complete"
                && event["operation_id"] == *operation
        })));
        assert!(
            events
                .iter()
                .any(|event| event["code"] == "journal_cleanup_forward_partition")
        );
    }
    admin.close().await;
}

#[tokio::test]
#[ignore]
async fn g_stop_releases_both_leader_locks() {
    let admin = admin().await;
    let sampled = sampler();
    let maintained = maintenance(Rounds::ForwardOnly, vec![]);
    poll(|| async { count(&admin, "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = 10601 AND objid IN (3,5) AND granted").await == 2 }).await;
    sampled.stop().await;
    maintained.stop().await;
    poll(|| async { count(&admin, "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND classid = 10601 AND objid IN (3,4,5) AND granted").await == 0 }).await;
    admin.close().await;
}

#[tokio::test]
#[ignore]
async fn h_stop_interrupts_a_blocked_pass() {
    let admin = admin().await;
    support::clear_next_hour(&admin).await;
    let mut blocker = admin.begin().await.expect("blocker transaction");
    sqlx::query("LOCK TABLE journal.event IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .expect("block forward DDL");
    sqlx::query("SELECT pg_advisory_lock(10601, 4)")
        .execute(&mut *blocker)
        .await
        .expect("skip cleanup pass");
    let maintained = support::blocked_maintenance();
    let name = maintained
        .application_name
        .as_ref()
        .expect("task sessions")
        .clone();
    let events = maintained.events.clone();
    let waiting = wait_blocked(&admin, &name).await;
    let observed = support::diagnose(&admin, &name, &events).await;
    // Release only the cleanup gate; the table blocker remains through shutdown.
    let unlocked = sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock(10601, 4)")
        .fetch_one(&mut *blocker)
        .await;
    let stopped = maintained
        .stop_with_bound(std::time::Duration::from_secs(15))
        .await;
    let released = wait_released(&admin, &name).await;
    let rollback = blocker.rollback().await;
    admin.close().await;
    assert!(
        waiting.expect("observe blocked session"),
        "the leader session of journal_maint must hang in one statement; {observed}"
    );
    assert!(unlocked.expect("release cleanup gate"));
    assert_eq!(stopped, Ok(()), "stop during blocked lifecycle pass");
    assert!(
        released.expect("observe released sessions"),
        "no task sessions or maintenance leader locks before blocker release"
    );
    rollback.expect("release fixture blocker");
    assert!(has_event(&events, "journal_runtime_stopping"));
}
