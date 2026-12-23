//! `journal_purge` on a real journal-pg as `journal_maint` (4-06 S7, ADR-0007
//! p. 7 «Проверка»). Every test is `#[ignore]` and runs only from
//! `scripts/ci/journal_purge.py` (journal-schema), one clone per test.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod fixture;

use fixture::{Entity, PURGED, World};
use metrilark_processing::deletion::journal::{PurgeOutcome, PurgeScope, journal_purge};
use std::time::Duration;
use uuid::Uuid;

fn project_scope(entity: &Entity) -> PurgeScope {
    PurgeScope::project(
        entity.organization_id,
        entity.project_id,
        vec![entity.environment_id],
    )
}

fn waiting_verdict(outcome: &PurgeOutcome) -> &str {
    match outcome {
        PurgeOutcome::Waiting { verdict, .. } => verdict,
        other => panic!("expected Waiting, got {other:?}"),
    }
}

/// The step has no bypass: a break-glass deletion reaches it with the same
/// bound. Rows above the aged ledger position stay, and after a promote the
/// old epoch's ledger history is no bound at all (the ledger does not
/// under-count rows it has not read in the new epoch).
#[tokio::test]
#[ignore]
async fn journal_purge_respects_ledger_position() {
    let world = World::open().await;
    let org = Uuid::new_v4();
    let target = Entity::new(org);
    let sibling = Entity::new(org);
    world.insert_events(&target, 10).await;
    world.insert_events(&sibling, 3).await;
    world.insert_keys(&target, 4, 2).await;
    world.process_all().await;
    let mut maint = World::maint().await;
    let scope = project_scope(&target);

    world
        .ledger_at(world.seq_at(Some((&target, 4))).await)
        .await;
    world.ledger_of_other_epoch().await;
    let outcome = journal_purge(&mut maint, &scope).await.expect("purge");
    assert_eq!(waiting_verdict(&outcome), "missing_bound");
    assert_eq!(
        world.rows("event", &target).await,
        10,
        "no bound, no DELETE"
    );

    world
        .ledger_at(world.seq_at(Some((&target, 4))).await)
        .await;
    let outcome = journal_purge(&mut maint, &scope).await.expect("purge");
    assert_eq!(waiting_verdict(&outcome), "above_bound");
    assert_eq!(
        world.rows("event", &target).await,
        6,
        "only rows up to the ledger position"
    );
    for table in ["dedup_event_key", "dedup_business_key"] {
        assert!(
            world.rows(table, &target).await > 0,
            "{table}: keys wait for the events"
        );
    }

    world.ledger_at(world.seq_at(None).await).await;
    let outcome = journal_purge(&mut maint, &scope).await.expect("purge");
    assert!(matches!(outcome, PurgeOutcome::Purged(_)), "{outcome:?}");
    for table in PURGED {
        assert_eq!(world.rows(table, &target).await, 0, "{table}");
    }
    assert_eq!(
        world.rows("event", &sibling).await,
        3,
        "another project stays"
    );
}

/// 5000-row batches, each its own transaction well under the 5 s timeout;
/// the repeated count is 0. `journal_maint` cannot write `key_usage`; the
/// sampler's sweep reads `key_stats`, which no longer sees the purged keys.
#[tokio::test]
#[ignore]
async fn journal_purge_batches_under_5s_and_recounts_keys() {
    let world = World::open().await;
    let org = Uuid::new_v4();
    let first = Entity::new(org);
    let second = Entity::new(org);
    let other = Entity::new(Uuid::new_v4());
    world.insert_events(&first, 7_000).await;
    world.insert_events(&second, 5_001).await;
    world.insert_events(&other, 5).await;
    world.insert_keys(&first, 6_000, 50).await;
    world.insert_keys(&second, 10, 50).await;
    world.insert_keys(&other, 3, 1).await;
    world.process_all().await;
    let mut maint = World::maint().await;
    let scope = PurgeScope::organization(org, vec![first.environment_id, second.environment_id]);

    let outcome = journal_purge(&mut maint, &scope).await.expect("purge");
    let PurgeOutcome::Purged(report) = outcome else {
        panic!("expected Purged, got {outcome:?}");
    };
    assert_eq!(report.deleted, 12_001 + 6_010 + 100);
    // 12 001 events: 5000 + 5000 + 2001 + an empty closing batch; 6010 event
    // keys: 5000 + 1010 + 0; 100 business keys: 100 + 0. A batch slower than
    // 2.5 s halves the next one: more batches.
    assert!(report.batches >= 9, "{report:?}");
    assert!(report.slowest_batch < Duration::from_secs(5), "{report:?}");
    for table in PURGED {
        for entity in [&first, &second] {
            assert_eq!(world.rows(table, entity).await, 0, "{table}");
        }
        assert!(
            world.rows(table, &other).await > 0,
            "{table}: another organization stays"
        );
    }

    let mut maint_dml = World::maint().await;
    let denied = sqlx::query(
        "INSERT INTO journal.key_usage (organization_id, hour, kind, keys) VALUES ($1, $2, 1, 0)",
    )
    .bind(org)
    .bind(world.hour())
    .execute(&mut maint_dml)
    .await
    .expect_err("journal_maint does not write key_usage");
    assert!(denied.to_string().contains("permission denied"), "{denied}");
    let stats = world.key_stats().await;
    assert!(
        stats
            .iter()
            .all(|(_, organization, _)| *organization != org),
        "{stats:?}"
    );
    assert!(stats.contains(&(1, other.organization_id, 3)), "{stats:?}");
}

/// `maint_paused_at` set: nothing is deleted, the step says why, and the
/// cleanup key is released for the next run.
#[tokio::test]
#[ignore]
async fn journal_purge_idle_under_maint_pause() {
    let world = World::open().await;
    let target = Entity::new(Uuid::new_v4());
    world.insert_events(&target, 5).await;
    world.insert_keys(&target, 5, 5).await;
    world.process_all().await;
    world.pause().await;
    let mut maint = World::maint().await;

    let outcome = journal_purge(&mut maint, &project_scope(&target))
        .await
        .expect("purge");
    assert_eq!(waiting_verdict(&outcome), "paused");
    for table in PURGED {
        assert_eq!(world.rows(table, &target).await, 5, "{table}");
    }
    let mut next = World::maint().await;
    let free: bool = sqlx::query_scalar("SELECT journal.cleanup_leader_try()")
        .fetch_one(&mut next)
        .await
        .expect("cleanup key");
    assert!(free, "the step released (10601, 4)");
}
