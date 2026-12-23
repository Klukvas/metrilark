//! The three readbacks of ADR-0001 §5 and the retro business partner.
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{HookPoint, LifecycleTimings, RoundOutcome};
use sqlx::Row;
use std::sync::{Arc, Mutex};

type InventoryRow = (String, String, String, i64, i64);

/// Before DROP: complete non-empty inventory of both leaves, main forks > 0 B
/// per leaf, every index main >= one block, native pre-DROP receipt passes.
#[tokio::test]
#[ignore]
async fn inventory_nonempty_with_main_bytes_before_drop() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 300, 300).await;
    let (lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let seen: Arc<Mutex<Vec<InventoryRow>>> = Arc::default();
    let (admin2, op, sink) = (admin.clone(), pair.operation_id, seen.clone());
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDrop, move || {
        let (admin2, sink) = (admin2.clone(), sink.clone());
        // The round waits for the probe before its DROP transaction.
        Box::pin(async move {
            let rows = inventory(&admin2, op).await;
            *sink.lock().expect("seen") = rows;
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {:?}",
        codes(&events)
    );
    let items = seen.lock().expect("seen").clone();
    assert!(!items.is_empty());
    for kind in ["heap", "index", "toast", "toast_index"] {
        assert_eq!(
            items
                .iter()
                .filter(|i| i.1 == kind && i.2 == "main" && i.3 == 0)
                .count(),
            2,
            "{kind} main seg0 of both leaves"
        );
    }
    let heap_main: i64 = items
        .iter()
        .filter(|i| i.1 == "heap" && i.2 == "main")
        .map(|i| i.4)
        .sum();
    assert!(heap_main > 0, "main fork > 0 B before DROP");
    assert!(
        items
            .iter()
            .filter(|i| i.1.ends_with("index") && i.2 == "main" && i.3 == 0)
            .all(|i| i.4 >= 8192)
    );
    let records = phases(&admin, pair.operation_id).await;
    let pre = records
        .iter()
        .filter(|r| r.0 == "captured" && r.3.is_some())
        .collect::<Vec<_>>();
    assert_eq!(pre.len(), 1, "one native pre-DROP receipt");
    assert_eq!(pre[0].2, "pass");
}

/// After COMMIT: catalog readback 1 and the primary paths (readback 2).
#[tokio::test]
#[ignore]
async fn catalog_empty_and_primary_tombstone_or_enoent_after_commit() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 300, 300).await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    assert!(
        matches!(
            lifecycle.drive(pair.event_hour).await.expect("drive"),
            RoundOutcome::Complete { .. }
        ),
        "{:?}",
        codes(&events)
    );
    let row = sqlx::query("SELECT (SELECT count(*) FROM journal.readback_inventory i JOIN pg_class c ON c.oid = i.relation_oid WHERE i.operation_id = $1), \
        (SELECT count(*) FROM journal.readback_inventory i JOIN pg_inherits h ON h.inhrelid = i.relation_oid OR h.inhparent = i.relation_oid WHERE i.operation_id = $1), \
        (SELECT count(*) FROM journal.readback_inventory i WHERE i.operation_id = $1 AND pg_filenode_relation(0, i.relfilenode) IS NOT NULL)")
        .bind(pair.operation_id)
        .fetch_one(&admin)
        .await
        .expect("catalog");
    let (classes, inherits, filenodes): (i64, i64, i64) = (row.get(0), row.get(1), row.get(2));
    assert_eq!((classes, inherits, filenodes), (0, 0, 0));
    for (path, _, fork, segment, _) in inventory(&admin, pair.operation_id).await {
        match stat(&primary_container(), &path) {
            None => {}
            Some((size, blocks)) => {
                assert!(fork == "main" && segment == 0, "{path} must be ENOENT");
                assert_eq!(
                    (size, blocks),
                    (0, 0),
                    "{path}: tombstone only with size 0 and blocks 0"
                );
            }
        }
    }
}

/// Readback 3: after replay of the post-COMMIT fence every path is ENOENT on
/// the standby, confirmed within 1 min of the round.
#[tokio::test]
#[ignore]
async fn standby_enoent_after_replay_of_the_fence() {
    let admin = admin().await;
    let standby = standby_admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 100, 100).await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let RoundOutcome::Complete { standby_ms, .. } =
        lifecycle.drive(pair.event_hour).await.expect("drive")
    else {
        panic!("{:?}", codes(&events));
    };
    assert!(standby_ms <= 60_000);
    let records = phases(&admin, pair.operation_id).await;
    let fence = records
        .iter()
        .find(|r| r.0 == "drop_committed")
        .and_then(|r| r.4.clone())
        .expect("fence");
    let replay = records
        .iter()
        .find(|r| r.0 == "standby_readback")
        .and_then(|r| r.5.clone())
        .expect("replay");
    let reached: bool =
        sqlx::query("SELECT $1::pg_lsn >= $2::pg_lsn AND pg_last_wal_replay_lsn() >= $2::pg_lsn")
            .bind(&replay)
            .bind(&fence)
            .fetch_one(&standby)
            .await
            .expect("lsn")
            .get(0);
    assert!(reached, "replay {replay} >= fence {fence}");
    assert!(
        records
            .iter()
            .any(|r| r.0 == "standby_readback" && r.1 == "slot_b" && r.2 == "pass")
    );
    for (path, ..) in inventory(&admin, pair.operation_id).await {
        assert_eq!(
            stat(&standby_container(), &path),
            None,
            "{path} on the standby"
        );
    }
}

/// The business partner of an event hour before the bootstrap hour is
/// created by the lifecycle (no manifest yet), is empty, and the pair completes.
#[tokio::test]
#[ignore]
async fn retro_business_leaf_is_empty_and_paired() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair_with(&admin, &maint, 50, 0, false, 1).await;
    let bootstrap: chrono::DateTime<chrono::Utc> =
        sqlx::query("SELECT created_at FROM journal.dataset_bootstrap_receipt")
            .fetch_one(&admin)
            .await
            .expect("bootstrap")
            .get(0);
    assert!(
        pair.business_hour < bootstrap,
        "partner hour precedes the bootstrap hour"
    );
    let counted: Arc<Mutex<Option<i64>>> = Arc::default();
    let (admin2, sink) = (admin.clone(), counted.clone());
    let (lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDrop, move || {
        let (admin2, sink) = (admin2.clone(), sink.clone());
        Box::pin(async move {
            let rows: i64 =
                sqlx::query("SELECT count(*) FROM journal_part.dedup_business_key_detaching")
                    .fetch_one(&admin2)
                    .await
                    .expect("rows")
                    .get(0);
            *sink.lock().expect("count") = Some(rows);
        })
    }));
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {:?}",
        codes(&events)
    );
    assert_eq!(
        *counted.lock().expect("count"),
        Some(0),
        "the retro leaf holds no row"
    );
    assert!(codes(&events).contains(&"journal_lifecycle_leaf_created"));
}
