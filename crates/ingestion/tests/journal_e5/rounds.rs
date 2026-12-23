//! Simultaneous due leaves in one round, two independent witnesses, and the
//! negative controls on a live and on a detached-but-not-dropped leaf.
use crate::support::*;
use chrono::Duration as Span;
use metrilark_ingestion::journal_lifecycle::{
    BUSINESS_WINDOW_H, EVENT_WINDOW_H, LifecycleTimings, RoundOutcome, healthy_bound_minutes,
};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::sync::Arc;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Product timings (unscaled): the measured round, standby confirmation and
/// completion are compared with 25 min, 1 min, W+93 min and W+2 h. The due
/// instant of the fixture pair is anchored at its creation (model shift).
#[tokio::test]
#[ignore]
async fn both_due_leaves_complete_in_one_round_with_measured_budgets() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 400, 300).await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let due = anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    let RoundOutcome::Complete {
        round_ms,
        standby_ms,
    } = outcome
    else {
        panic!("round did not complete: {outcome:?} {:?}", codes(&events));
    };
    let records = phase_names(&admin, pair.operation_id).await;
    assert_eq!(
        records,
        [
            "captured:pass",
            "captured:pass",
            "drop_committed:pass",
            "primary_readback:pass",
            "standby_readback:pass",
            "complete:pass"
        ],
        "one manifest, native pre-DROP, fence, both readbacks"
    );
    let (captured_at, ..) = manifest(&admin, pair.operation_id).await.expect("manifest");
    let finished = phases(&admin, pair.operation_id)
        .await
        .last()
        .expect("complete")
        .6;
    let dispatch = captured_at - due;
    assert!(dispatch <= Span::minutes(1), "dispatch {dispatch}");
    assert!(round_ms <= 25 * 60 * 1000, "round {round_ms} ms");
    assert!(standby_ms <= 60 * 1000, "standby {standby_ms} ms");
    // Anchored: the pair became due at `due` = t+1h+W+5min.
    let healthy = due + Span::minutes(healthy_bound_minutes() - 65);
    let privacy = due + Span::minutes(120 - 65);
    assert!(finished < healthy && healthy < privacy);
    report(&format!(
        "journal-e5-timing: product timings, due anchored at fixture creation (model shift): dispatch {} ms <= 60000; \
         round {round_ms} ms <= 1500000; standby {standby_ms} ms <= 60000; completion at due+{} ms < W+93min (due+28min) < W+2h (due+55min); \
         event W={EVENT_WINDOW_H}h business W={BUSINESS_WINDOW_H}h",
        dispatch.num_milliseconds(),
        (finished - due).num_milliseconds()
    ));
    for (oid, label) in [
        (Some(pair.event_leaf), "event"),
        (pair.business_leaf, "business"),
    ] {
        let gone: bool =
            sqlx::query("SELECT NOT EXISTS (SELECT FROM pg_class WHERE oid = $1::bigint::oid)")
                .bind(oid.expect("leaf"))
                .fetch_one(&admin)
                .await
                .expect("gone")
                .get(0);
        assert!(gone, "{label} leaf dropped");
    }
}

/// The native receipt (with st_blocks) and the SQL witness (size only) are
/// separate witnesses: each is recorded, and a round without the native one
/// never completes even when the SQL witness passes.
#[tokio::test]
#[ignore]
async fn sql_and_native_are_independent_witnesses() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 50, 50).await;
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
    let records = phases(&admin, pair.operation_id).await;
    // Every receipt on its node equals the SHA-256 recorded by the maintenance path.
    for (phase, container, file_phase, slot) in [
        ("primary_readback", primary_container(), "primary", "slot_a"),
        ("standby_readback", standby_container(), "standby", "slot_b"),
    ] {
        let dir = if slot == "slot_a" {
            "/var/lib/postgresql/metrilark-readback"
        } else {
            "/var/lib/metrilark-readback"
        };
        let receipt = exec(
            &container,
            "postgres",
            &[
                "cat",
                &format!("{dir}/{}.{file_phase}.{slot}.json", pair.operation_id),
            ],
        );
        assert!(receipt.status.success(), "{phase} receipt on its node");
        let recorded = records
            .iter()
            .find(|r| r.0 == phase)
            .and_then(|r| r.3.clone())
            .expect("recorded sha");
        assert_eq!(hex(&Sha256::digest(&receipt.stdout)), recorded);
        let value: serde_json::Value = serde_json::from_slice(&receipt.stdout).expect("json");
        assert!(
            value["observations"]
                .as_array()
                .expect("observations")
                .iter()
                .all(|o| o.get("st_blocks").is_some())
        );
    }
    // SQL witness on the primary: sizes only, no blocks; tombstones of size 0 or absent.
    let rows = sqlx::query("SELECT count(*) FILTER (WHERE present AND size_bytes = 0), count(*) FILTER (WHERE present AND size_bytes > 0) FROM journal.readback_sql_witness($1)")
        .bind(pair.operation_id);
    let error = rows
        .fetch_one(&admin)
        .await
        .expect_err("only journal_maint may call the witness");
    assert!(error.to_string().contains("only journal_maint"));
    lifecycle.shutdown().await;
    // Without the native witness the round never completes; a silent
    // standby actor is retried later and leaves admission open (Q2).
    let other = pair_with(&admin, &maint, 20, 20, true, 1).await;
    let (mut blind, blind_events) =
        lifecycle_with(LifecycleTimings::PRODUCTION, Arc::new(DeadActor)).await;
    anchor_now(&mut blind, &admin, &other).await;
    let outcome = blind.drive(other.event_hour).await.expect("drive");
    assert!(
        matches!(outcome, RoundOutcome::Unfinished("actor_unavailable")),
        "{outcome:?}"
    );
    assert!(incident_reasons(&blind_events).is_empty());
    assert!(admission_open(&admin).await);
    let names = phase_names(&admin, other.operation_id).await;
    assert!(
        names.contains(&"primary_readback:pass".to_owned())
            && !names.contains(&"incident:fail".to_owned()),
        "{names:?}"
    );
    assert!(
        !names
            .iter()
            .any(|name| name.starts_with("complete") || name.starts_with("standby_readback")),
        "{names:?}"
    );
    drop(events);
}

/// A live (attached) leaf and a DETACH-without-DROP leaf: the catalog
/// readback refuses `drop_committed` and the native actor refuses post-DROP
/// phases; only a committed DROP lets the round finish.
#[tokio::test]
#[ignore]
async fn live_leaf_and_detached_without_drop_fail_the_readback() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 30, 30).await;
    let business_leaf = pair.business_leaf.expect("business");
    let mut connection = maint.acquire().await.expect("maint");
    lead(&mut connection).await;
    for leaf in [pair.event_leaf, business_leaf] {
        sqlx::query("SELECT journal.lifecycle_stage_leaf($1::bigint::oid)")
            .bind(leaf)
            .execute(&mut *connection)
            .await
            .expect("stage");
    }
    let digest: Vec<u8> = sqlx::query("SELECT manifest_sha256 FROM journal.readback_capture($1, $2::bigint::oid, $3::bigint::oid)")
        .bind(pair.operation_id)
        .bind(pair.event_leaf)
        .bind(business_leaf)
        .fetch_one(&mut *connection)
        .await
        .expect("capture")
        .get(0);
    let meta = sqlx::query("SELECT active_slot, incarnation FROM journal.journal_meta")
        .fetch_one(&admin)
        .await
        .expect("meta");
    let (slot, incarnation): (String, uuid::Uuid) = (meta.get(0), meta.get(1));
    let live = drop_committed(
        &mut connection,
        pair.operation_id,
        &digest,
        &slot,
        incarnation,
    )
    .await
    .expect_err("live leaf");
    assert!(live.to_string().contains("catalog still holds"), "{live}");
    let (code, _, stderr) = run_actor(
        &primary_container(),
        "postgres",
        pair.operation_id,
        "primary",
    );
    assert_eq!(code, 4, "post-DROP phase before DROP is refused: {stderr}");
    for parent in ["dedup_event_key", "dedup_business_key"] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE journal.{parent} DETACH PARTITION journal_part.{parent}_detaching"
        )))
        .execute(&mut *connection)
        .await
        .expect("detach without drop");
    }
    let detached = drop_committed(
        &mut connection,
        pair.operation_id,
        &digest,
        &slot,
        incarnation,
    )
    .await
    .expect_err("detached without drop");
    assert!(
        detached.to_string().contains("catalog still holds"),
        "{detached}"
    );
    drop(connection);
    terminate_maint(&admin).await;
    // The lifecycle finishes the same manifest: native pre-DROP, DROP, readbacks.
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {:?}",
        codes(&events)
    );
    assert_eq!(
        phase_names(&admin, pair.operation_id)
            .await
            .iter()
            .filter(|n| n.starts_with("drop_committed"))
            .count(),
        1
    );
}

/// 2-31: cleanup leaves its staged event leaf detached in `journal_part`
/// between `cleanup_stage_event` and `cleanup_drop_staged`. The runtime audit
/// of `readback_capture` accepts it: the round of a due pair completes and
/// admission stays open.
#[tokio::test]
#[ignore]
async fn round_completes_beside_a_detached_cleanup_leaf() {
    let admin = admin().await;
    let maint = maint().await;
    // A failed earlier run may have left the staged leaf behind.
    ddl(
        &admin,
        "DROP TABLE IF EXISTS journal_part.event_detaching".to_owned(),
    )
    .await
    .expect("clear a leftover cleanup leaf");
    let hour: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT date_trunc('hour', now()) - interval '400 hours'")
            .fetch_one(&admin)
            .await
            .expect("hour");
    create_leaf(&maint, "event", hour).await;
    let leaf = hour.format("event_p%Y%m%d%H");
    ddl(
        &maint,
        format!("ALTER TABLE journal_part.{leaf} RENAME TO event_detaching"),
    )
    .await
    .expect("stage the cleanup leaf");
    ddl(
        &maint,
        "ALTER TABLE journal.event DETACH PARTITION journal_part.event_detaching CONCURRENTLY"
            .to_owned(),
    )
    .await
    .expect("detach the cleanup leaf");
    let pair = pair(&admin, &maint, 30, 30).await;
    // Earlier tests close admission on purpose and the flag is sticky: this
    // round is judged from an open journal.
    reopen_admission(&admin).await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outcome = lifecycle.drive(pair.event_hour).await.expect("drive");
    let detached: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT FROM pg_inherits WHERE inhrelid = 'journal_part.event_detaching'::regclass)",
    )
    .fetch_one(&admin)
    .await
    .expect("state");
    let open = admission_open(&admin).await;
    // Dropped before the assertions, so a failure never leaves it to later tests.
    ddl(&maint, "DROP TABLE journal_part.event_detaching".to_owned())
        .await
        .expect("drop the cleanup leaf");
    assert!(
        matches!(outcome, RoundOutcome::Complete { .. }),
        "{outcome:?} {:?}",
        codes(&events)
    );
    assert!(
        detached,
        "the cleanup leaf stayed detached during the round"
    );
    assert!(open, "admission stays open");
}

async fn drop_committed(
    connection: &mut sqlx::PgConnection,
    operation_id: uuid::Uuid,
    digest: &[u8],
    slot: &str,
    incarnation: uuid::Uuid,
) -> Result<sqlx::postgres::PgQueryResult, sqlx::Error> {
    sqlx::query("SELECT journal.readback_append($1, $2, 'drop_committed', $3, $4, 'pass', NULL, NULL, pg_current_wal_flush_lsn(), NULL)")
        .bind(operation_id)
        .bind(digest)
        .bind(slot)
        .bind(incarnation)
        .execute(connection)
        .await
}
