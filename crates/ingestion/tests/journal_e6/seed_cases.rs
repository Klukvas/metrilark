//! The five receiving scenarios fixed by spike-journal-model and metering R4.
use crate::fixture::{await_cycle, organization, sampler_cursor, settle};
use crate::quota_runtime::state;
use crate::sampler::Sampler;
use crate::seed_fixture::{Fixture, setup};
use metrilark_ingestion::budget_sampler::seed::{
    ArtifactKind, Closed, Outcome, Position, Record, SeedFailpoint,
};
use std::sync::atomic::Ordering;
use std::time::Duration;

fn position(n: u64) -> Position {
    Position {
        txid: n,
        seq: n as i64,
    }
}

async fn old_usage(fixture: &Fixture, count: i64) {
    sqlx::query("INSERT INTO journal.quota_usage (organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count) VALUES ($1,$2,1,1,1,$3,$4)")
        .bind(organization(1)).bind(crate::fixture::project(1)).bind(fixture.operation.scope.from_hour).bind(count)
        .execute(&fixture.admin).await.expect("old hourly source");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn cp_bottom_empty_suffix_atomically_verifies_paired_bottom() {
    let fixture = setup(None, 0).await;
    old_usage(&fixture, 9).await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    assert_eq!(
        fixture.raw_total().await,
        9,
        "hold never folds old hourly rows"
    );
    fixture.activate().await;
    let staged = producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("stage");
    assert_eq!(staged.marker.cut.position, None);
    assert_eq!(fixture.raw_total().await, 9, "stage preserves old image");
    let Outcome::Verified(marker) = producer.apply_verified(&fixture.operation).await else {
        panic!("verified bottom");
    };
    assert!(marker.verified);
    assert_eq!(marker.cut.origin, fixture.operation.target);
    assert_eq!(sampler_cursor(&fixture.admin).await, Some(None));
    assert_eq!(fixture.raw_total().await, 0);
    assert_eq!(
        producer
            .read_verified(&fixture.operation)
            .await
            .expect("marker readback"),
        marker
    );
    assert_eq!(fixture.cp_fetches(), 1);
    producer
        .read_seed_window(&fixture.operation, &fixture.ledger)
        .await
        .expect("empty committed image");
    // Read the actual generation-2 metadata with its retained operation id.
    // Refresh the published timestamp only: this fixture has no sampler loop.
    sqlx::query(
        "UPDATE journal.budget_snapshot SET written_at=clock_timestamp() WHERE scope='global'",
    )
    .execute(&fixture.admin)
    .await
    .expect("fresh seed readback");
    let mut reader =
        metrilark_ingestion::journal_pg::BudgetSnapshotReader::new(fixture.admin.clone());
    reader.refresh().await.expect("verified seed snapshot");
    let metrilark_ingestion::journal_pg::Observation::Fresh { snapshot, .. } =
        reader.observe(tokio::time::Instant::now())
    else {
        panic!("fresh seed snapshot");
    };
    assert!(
        snapshot.quota_epoch_ready,
        "verified epoch opens without clearing its operation"
    );
    // Genesis has no seed field; a real seed does, and the 2-01 hourly
    // projection must then refuse the folded image as hourly evidence.
    let from = fixture.operation.scope.from_hour;
    let verdict: (String, Option<String>) = sqlx::query_as(
        "SELECT evidence_kind, unavailable_reason FROM journal.quota_usage_hourly($1, $2)",
    )
    .bind(from)
    .bind(from + chrono::Duration::hours(1))
    .fetch_one(&fixture.admin)
    .await
    .expect("hourly projection after seed");
    assert_eq!(verdict, ("unavailable".into(), Some("folded_only".into())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn cp_bottom_first_101_has_no_lower_or_time_pruning_and_counts_once() {
    let fixture = setup(None, 0).await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    fixture.event(101, 101, organization(1)).await;
    let staged = producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("stage");
    assert_eq!(staged.marker.cut.position, Some(position(101)));
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    assert_eq!(fixture.raw_total().await, 1);
    let before = state(&fixture.admin).await;
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::AlreadyVerified(_)
    ));
    assert_eq!(
        state(&fixture.admin).await,
        before,
        "exact retry performs no DML"
    );
    assert_eq!(fixture.cp_fetches(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn cp_100_retained_max_80_empty_suffix_keeps_100_and_refuses_regression() {
    let fixture = setup(Some(position(100)), 7).await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    fixture.event(80, 80, organization(1)).await;
    let staged = producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("stage");
    assert_eq!(staged.marker.cut.position, Some(position(100)));
    for bad in [Some(position(80)), None] {
        sqlx::query("UPDATE journal.budget_snapshot SET seed_cut_txid=$1::text::xid8,seed_cut_seq=$2 WHERE scope='global'")
            .bind(bad.map(|p|p.txid.to_string())).bind(bad.map(|p|p.seq)).execute(&fixture.admin).await.expect("bad staged cut");
        let before = state(&fixture.admin).await;
        assert_eq!(
            producer.apply_verified(&fixture.operation).await,
            Outcome::Closed(Closed::Conflict),
            "staged marker differs from the verified input"
        );
        assert_eq!(
            state(&fixture.admin).await,
            before,
            "regressed cut writes nothing"
        );
    }
    sqlx::query("UPDATE journal.budget_snapshot SET seed_cut_txid='100'::xid8,seed_cut_seq=100 WHERE scope='global'")
        .execute(&fixture.admin).await.expect("restore exact cut");
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    assert_eq!(
        fixture.raw_total().await,
        7,
        "retained MAX80 is already behind CP100"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn cp_100_suffix_110_refuses_stale_receipt_partial_null_foreign_origin_and_operation() {
    let fixture = setup(Some(position(100)), 7).await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    fixture.event(110, 110, organization(1)).await;
    let mut stale = fixture.ledger.clone();
    stale.counts_sha256 = [9; 32];
    let before = state(&fixture.admin).await;
    assert!(
        producer
            .final_staged(&fixture.operation, &stale)
            .await
            .is_err()
    );
    assert_eq!(
        state(&fixture.admin).await,
        before,
        "stale final receipt has no partial DB writes"
    );
    // A failed reserved immutable input cannot be changed under that operation.
    // Use a fresh fixture for the valid staged input and its SQL guards.
    drop(producer);
    let fixture = setup(Some(position(100)), 7).await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    fixture.event(110, 110, organization(1)).await;
    let staged = producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("stage");
    assert_eq!(staged.marker.cut.position, Some(position(110)));
    let before = state(&fixture.admin).await;
    let error =
        sqlx::query("UPDATE journal.budget_snapshot SET seed_cut_seq=NULL WHERE scope='global'")
            .execute(&fixture.admin)
            .await
            .expect_err("partial NULL forbidden by actual DDL");
    assert_eq!(
        error.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23514")
    );
    assert_eq!(state(&fixture.admin).await, before);
    for (sql, reason) in [
        (
            "UPDATE journal.budget_snapshot SET seed_cut_txid='109'::xid8,seed_cut_seq=109 WHERE scope='global'",
            Closed::Conflict,
        ),
        // A cut of a foreign origin makes the whole marker malformed.
        (
            "UPDATE journal.budget_snapshot SET seed_cut_activation_id=gen_random_uuid() WHERE scope='global'",
            Closed::Provenance,
        ),
        (
            "UPDATE journal.budget_snapshot SET ledger_final_receipt_id=gen_random_uuid() WHERE scope='global'",
            Closed::Conflict,
        ),
    ] {
        crate::fixture::exec_ok(&fixture.admin, sql).await;
        let malformed = state(&fixture.admin).await;
        assert_eq!(
            producer.apply_verified(&fixture.operation).await,
            Outcome::Closed(reason),
            "{sql}"
        );
        assert_eq!(state(&fixture.admin).await, malformed);
        sqlx::query("UPDATE journal.budget_snapshot SET seed_cut_txid='110'::xid8,seed_cut_seq=110,seed_cut_activation_id=$1,ledger_final_receipt_id=$2 WHERE scope='global'")
            .bind(fixture.operation.target.activation_id).bind(fixture.ledger.receipt_id).execute(&fixture.admin).await.expect("exact metadata restored");
    }
    let mut foreign = fixture.operation.clone();
    foreign.operation_id = uuid::Uuid::new_v4();
    let before = state(&fixture.admin).await;
    assert_eq!(
        producer.apply_verified(&foreign).await,
        Outcome::Closed(Closed::Partial),
        "a foreign operation has no artifacts of its own"
    );
    assert_eq!(state(&fixture.admin).await, before);
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    assert_eq!(fixture.raw_total().await, 8);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn crash_before_and_after_commit_replays_without_cp_or_dml_after_sampler_advances() {
    let fixture = setup(Some(position(100)), 7).await;
    old_usage(&fixture, 9).await;
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    fixture.event(110, 110, organization(1)).await;
    producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("stage");
    let staged = state(&fixture.admin).await;
    producer.set_failpoint(SeedFailpoint::BeforeCommit);
    assert_eq!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Closed(Closed::InjectedCrash)
    );
    assert_eq!(
        state(&fixture.admin).await,
        staged,
        "all old hourly data and staged marker survive precommit crash"
    );
    producer.set_failpoint(SeedFailpoint::AfterCommit);
    assert_eq!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Closed(Closed::InjectedCrash)
    );
    let verified = producer
        .read_verified(&fixture.operation)
        .await
        .expect("postcommit marker");
    assert!(verified.verified);
    let status = producer
        .read_seed_window(&fixture.operation, &fixture.ledger)
        .await
        .expect("compare the whole image");
    let metrilark_metering::WindowConsistency::VerifiedSeed(ref proof) = status else {
        panic!("a promotion needs an explicit proof")
    };
    assert_eq!(proof.seed_image_window_units, 8);
    let pin = proof.marker_receipt_id;
    assert_eq!(fixture.raw_total().await, 8);
    drop(producer);
    fixture.event(120, 120, organization(1)).await;
    let sampler = Sampler::plain("e6-seed-resume");
    settle(&fixture.admin, &("120".into(), 120)).await;
    await_cycle(&fixture.admin, Duration::from_secs(5)).await;
    sampler
        .stop()
        .await
        .expect("runtime resumes after verified seed");
    assert_eq!(fixture.raw_total().await, 9);
    let after_runtime = state(&fixture.admin).await;
    crate::seed_window::confirmed_only_by_marker_pin(&fixture, pin, status).await;
    let mut replay = fixture.producer().await;
    assert_eq!(
        replay.apply_verified(&fixture.operation).await,
        Outcome::AlreadyVerified(verified)
    );
    assert_eq!(
        state(&fixture.admin).await,
        after_runtime,
        "replay does no quota/cursor/marker DML after runtime advances"
    );
    assert_eq!(
        fixture.cp_fetches(),
        1,
        "no repeated CP fetch across either crash or resumed runtime"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn cp_failures_before_the_input_slot_retry_and_one_snapshot_verifies() {
    let mut fixture = setup(Some(position(100)), 7).await;
    // First attempt fails opening quota_seed, the second after its first row.
    fixture.cp.failures = std::collections::VecDeque::from([0, 1]);
    let mut producer = fixture.producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    fixture.event(110, 110, organization(1)).await;
    let staged = producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("stage after two CP retries");
    assert_eq!(staged.marker.cut.position, Some(position(110)));
    let input = fixture
        .actor
        .records(&fixture.operation.binding(ArtifactKind::SeedInput))
        .expect("complete, uncorrupted input slot");
    assert_eq!(
        input
            .iter()
            .filter(|record| matches!(record, Record::Ledger { .. }))
            .count(),
        1,
        "rows of the failed attempts never reach the slot"
    );
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    assert_eq!(fixture.raw_total().await, 8);
    assert_eq!(fixture.cp.starts.load(Ordering::SeqCst), 3);
    assert_eq!(fixture.cp_fetches(), 1, "exactly one complete CP snapshot");
}
