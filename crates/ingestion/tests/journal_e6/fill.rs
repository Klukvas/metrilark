//! D7 (6): filling the journal refuses on every byte limit at its exact
//! boundary (`used >= limit`, product limits) through real snapshot →
//! `BudgetSnapshotReader` → `evaluate`, with the side pool isolation of К-9:
//! staging of A never blocks B before the 5 % pool is full.
//!
//! Rows carry up to 64 MiB of `record_bytes` (zero payloads, lz4): ≈4.2 GB
//! logical, kilobytes per row on disk. `org_processed_bytes` (worker 3-02
//! stand-in) moves each total by exactly one byte across a boundary.
use crate::fixture::{
    Rows, await_cycle, global, ingest_pool, insert, now, organization, reset, set_processed,
    settle, verdict,
};
use crate::sampler::Sampler;
use chrono::{DateTime, Utc};
use metrilark_ingestion::budget_sampler::{Lane, limits};
use metrilark_ingestion::journal_pg::{BudgetRefusal, BudgetSnapshotReader};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

const CHUNK: i64 = 64 << 20;

fn chunks(organization: Uuid, lane: Lane, total: i64, at: DateTime<Utc>) -> Vec<Rows> {
    let (mut full, mut rest) = (total / CHUNK, total % CHUNK);
    if rest > 0 && rest < 120 {
        full -= 1;
        rest += CHUNK;
    }
    let mut rows = Vec::new();
    if full > 0 {
        let mut row = Rows::new(organization, lane, CHUNK, at);
        row.count = full;
        rows.push(row);
    }
    if rest > 0 {
        rows.push(Rows::new(organization, lane, rest, at));
    }
    rows
}

fn limit(value: u64) -> i64 {
    i64::try_from(value).expect("limit fits bigint")
}

/// Sets a processed amount, waits for the next cycle and checks the global
/// unprocessed bytes the sampler published.
async fn processed(admin: &PgPool, organization: Uuid, lane: Lane, bytes: i64, global_total: i64) {
    set_processed(admin, organization, lane, bytes).await;
    await_cycle(admin, Duration::from_secs(5)).await;
    assert_eq!(
        global(admin).await.values[0],
        global_total,
        "published global bytes"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn filling_refuses_on_every_limit_with_side_pool_isolation() {
    let admin = reset().await;
    let l = limits();
    let (org_side, pool, org_journal, journal) = (
        limit(l.organization_side_bytes),
        limit(l.side_pool_bytes),
        limit(l.organization_journal_bytes),
        limit(l.journal_bytes),
    );
    let org = organization;
    let (a, b, f) = (org(1), org(2), org(6));
    let sampler = Sampler::plain("e6-fill");
    let mut reader = BudgetSnapshotReader::new(ingest_pool().await);
    let at = now(&admin).await;
    // 1. A's staging reaches its own share of the pool: only A's side lane stops.
    let mut total = org_side + 1;
    settle(
        &admin,
        &insert(&admin, &chunks(a, Lane::Side, total, at)).await,
    )
    .await;
    processed(&admin, a, Lane::Side, 2, total - 2).await;
    assert_eq!(
        verdict(&mut reader, a, Lane::Side).await,
        Ok(()),
        "limit − 1"
    );
    processed(&admin, a, Lane::Side, 1, total - 1).await;
    let refused = Err(BudgetRefusal::OrganizationSideShare);
    assert_eq!(
        verdict(&mut reader, a, Lane::Side).await,
        refused,
        "used = limit"
    );
    assert_eq!(verdict(&mut reader, a, Lane::Main).await, Ok(()));
    assert_eq!(
        verdict(&mut reader, b, Lane::Side).await,
        Ok(()),
        "A does not block B"
    );
    // 2. B, C, D over their shares, E fills the pool to exactly 5 %.
    let mut rows = Vec::new();
    for n in 2..=4 {
        rows.extend(chunks(org(n), Lane::Side, org_side + 1, at));
    }
    let pool_so_far = org_side + 3 * (org_side + 1);
    let e_bytes = pool - pool_so_far + 1;
    rows.extend(chunks(org(5), Lane::Side, e_bytes, at));
    total += 3 * (org_side + 1) + e_bytes;
    settle(&admin, &insert(&admin, &rows).await).await;
    processed(&admin, org(5), Lane::Side, 1, total - 2).await;
    assert_eq!(global(&admin).await.values[2], pool, "side pool = limit");
    for side in [a, b, f] {
        assert_eq!(
            verdict(&mut reader, side, Lane::Side).await,
            Err(BudgetRefusal::SideStagingPool)
        );
    }
    assert_eq!(
        verdict(&mut reader, f, Lane::Main).await,
        Ok(()),
        "main lane unaffected"
    );
    processed(&admin, org(5), Lane::Side, 2, total - 3).await;
    assert_eq!(
        verdict(&mut reader, f, Lane::Side).await,
        Ok(()),
        "pool − 1"
    );
    assert_eq!(verdict(&mut reader, b, Lane::Side).await, refused);
    // 3. A's journal share (both lanes) at exactly 20 % of 4 GiB.
    let a_main = org_journal - org_side + 1;
    total += a_main;
    settle(
        &admin,
        &insert(&admin, &chunks(a, Lane::Main, a_main, at)).await,
    )
    .await;
    processed(&admin, a, Lane::Main, 1, total - 4).await;
    assert_eq!(
        verdict(&mut reader, a, Lane::Main).await,
        Err(BudgetRefusal::OrganizationJournalShare)
    );
    processed(&admin, a, Lane::Main, 2, total - 5).await;
    assert_eq!(verdict(&mut reader, a, Lane::Main).await, Ok(()));
    // 4. The journal: 4 GiB − 64 MiB of unprocessed bytes in all.
    let published = total - 5;
    let f_main = journal - published + 1;
    total += f_main;
    settle(
        &admin,
        &insert(&admin, &chunks(f, Lane::Main, f_main, at)).await,
    )
    .await;
    processed(&admin, f, Lane::Main, 1, journal).await;
    for lane in [Lane::Main, Lane::Side] {
        assert_eq!(
            verdict(&mut reader, b, lane).await,
            Err(BudgetRefusal::JournalFull)
        );
    }
    processed(&admin, f, Lane::Main, 2, journal - 1).await;
    assert_eq!(
        verdict(&mut reader, b, Lane::Main).await,
        Ok(()),
        "journal − 1"
    );
    assert_eq!(
        verdict(&mut reader, f, Lane::Main).await,
        Err(BudgetRefusal::OrganizationJournalShare)
    );
    // Keys: the 6 GiB − 64 MiB bound is pure (unit tests); real leaves stay far below.
    assert!(global(&admin).await.values[4] < limit(l.key_bytes));
    assert_eq!(total - 7, journal - 1);
    sampler.stop().await.expect("stop");
}
