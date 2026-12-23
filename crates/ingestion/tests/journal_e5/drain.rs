//! Last-READ/drain before the first DETACH. A real reader of a due leaf is
//! older than the hour-aligned threshold `t+1h+W` by at least the 5 min
//! guard, so E5 checks the exact product predicate
//! (`journal.readback_reader_state`, used by capture) with a present
//! threshold, and that a reader younger than the guard never blocks a round.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{LifecycleTimings, RoundOutcome};
use sqlx::{Connection, Row};
use std::time::Duration;

async fn reader_state(
    admin: &sqlx::PgPool,
    threshold: chrono::DateTime<chrono::Utc>,
    privilege: &str,
) -> String {
    sqlx::query("SELECT journal.readback_reader_state($1, $2)")
        .bind(threshold)
        .bind(privilege)
        .fetch_one(admin)
        .await
        .expect("reader state")
        .get(0)
}

async fn ingest() -> sqlx::PgConnection {
    use std::str::FromStr;
    let options = sqlx::postgres::PgConnectOptions::from_str(&env("METRILARK_E5_INGEST_URL"))
        .expect("ingest url")
        .ssl_mode(sqlx::postgres::PgSslMode::Disable);
    sqlx::PgConnection::connect_with(&options)
        .await
        .expect("ingest_writer LOGIN")
}

#[tokio::test]
#[ignore]
async fn reader_before_the_threshold_is_not_drained() {
    let admin = admin().await;
    // Only the owner executes the predicate; journal_maint gets its verdict through capture.
    let maint = maint().await;
    let denied = sqlx::query("SELECT journal.readback_reader_state(now(), 'SELECT')")
        .execute(&maint)
        .await
        .expect_err("internal");
    assert!(denied.to_string().contains("permission denied"));
    let mut reader = ingest().await;
    sqlx::query("BEGIN")
        .execute(&mut reader)
        .await
        .expect("begin");
    sqlx::query("SELECT count(*) FROM journal.dedup_event_key WHERE false")
        .execute(&mut reader)
        .await
        .expect("read");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let threshold = now(&admin).await;
    assert_eq!(
        reader_state(&admin, threshold, "SELECT").await,
        "not_drained"
    );
    // A reader that began after the threshold cannot reach the leaf.
    let earlier = threshold - chrono::Duration::seconds(30);
    assert_eq!(reader_state(&admin, earlier, "SELECT").await, "drained");
    sqlx::query("COMMIT")
        .execute(&mut reader)
        .await
        .expect("commit");
    assert_eq!(
        reader_state(&admin, now(&admin).await, "SELECT").await,
        "drained",
        "an idle session holds no snapshot"
    );
    reader.close().await.expect("close");
    // The same predicate is the writers' in-flight cut (INSERT holders).
    assert_eq!(
        reader_state(&admin, now(&admin).await, "INSERT").await,
        "drained"
    );
}

#[tokio::test]
#[ignore]
async fn eof_ack_and_client_timeout_are_not_a_drain_proof() {
    let admin = admin().await;
    let maint = maint().await;
    let lifecycle_leaf = floor_hour_now(&admin).await;
    create_leaf(&maint, "dedup_event_key", lifecycle_leaf).await;
    // Freeze the synchronous standby: the COMMIT of ingest_writer waits in SyncRep.
    assert!(docker(&["pause", &standby_container()]).status.success());
    let mut writer = ingest().await;
    sqlx::query("BEGIN")
        .execute(&mut writer)
        .await
        .expect("begin");
    sqlx::query("INSERT INTO journal.dedup_event_key (environment_id, source_class, event_id, accepted_at, organization_id, fp_tag, kid, fp_v, cleaner_version) \
                 VALUES (gen_random_uuid(), 1, 'e5-syncrep-0000001', clock_timestamp(), gen_random_uuid(), '\\x00112233445566778899aabbccddeeff', 1, 1, 1)")
        .execute(&mut writer)
        .await
        .expect("insert");
    let commit = tokio::time::timeout(
        Duration::from_millis(500),
        sqlx::query("COMMIT").execute(&mut writer),
    )
    .await;
    assert!(
        commit.is_err(),
        "no ACK while the standby is frozen (client timeout)"
    );
    drop(writer); // EOF of the client: the backend stays in SyncRep.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let waiting: i64 = sqlx::query("SELECT count(*) FROM pg_stat_activity WHERE usename = 'ingest_writer' AND wait_event = 'SyncRep'")
        .fetch_one(&admin)
        .await
        .expect("syncrep")
        .get(0);
    assert_eq!(waiting, 1, "the backend outlives client EOF/timeout");
    let threshold = now(&admin).await;
    assert_eq!(
        reader_state(&admin, threshold, "SELECT").await,
        "not_drained"
    );
    assert!(docker(&["unpause", &standby_container()]).status.success());
    for _ in 0..100 {
        if reader_state(&admin, threshold, "SELECT").await == "drained" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the SyncRep backend never ended after the standby returned");
}

async fn floor_hour_now(admin: &sqlx::PgPool) -> chrono::DateTime<chrono::Utc> {
    metrilark_ingestion::journal_lifecycle::floor_hour(now(admin).await)
}

/// A reader younger than the guard holds the parent: capture still proves
/// drain (it cannot reach the due leaf) and DETACH CONCURRENTLY waits for it.
#[tokio::test]
#[ignore]
async fn reader_younger_than_the_guard_never_blocks_the_round() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 40, 40).await;
    let mut reader = ingest().await;
    sqlx::query("BEGIN")
        .execute(&mut reader)
        .await
        .expect("begin");
    sqlx::query("SELECT count(*) FROM journal.dedup_event_key WHERE environment_id = gen_random_uuid() AND accepted_at >= now() - interval '1 hour'")
        .execute(&mut reader)
        .await
        .expect("lookup");
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let holder = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        sqlx::query("COMMIT")
            .execute(&mut reader)
            .await
            .expect("commit");
    });
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    holder.await.expect("holder");
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {:?}",
        codes(&events)
    );
    assert!(!codes(&events).contains(&"journal_lifecycle_drain_blocked"));
}
