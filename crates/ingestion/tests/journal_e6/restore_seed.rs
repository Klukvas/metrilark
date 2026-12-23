//! 4-07 S15: the restore seed through the real one-shot actor
//! (`metrilark-seed-sink`) — `SEED-BOTTOM-AND-STALE-CUT` (the five 2-18
//! scenarios) and R4 receiving, with the cancel path of a held marker and
//! the operation identity of seed and journal.
use crate::fixture::{await_cycle, organization, project, sampler_cursor, settle};
use crate::quota_runtime::state;
use crate::sampler::Sampler;
use crate::seed_fixture::{ActorRoot, Fixture, setup};
use metrilark_ingestion::budget_sampler::seed::{Closed, Outcome, Position, SeedFailpoint};
use std::time::Duration;

fn position(n: u64) -> Position {
    Position {
        txid: n,
        seq: n as i64,
    }
}

async fn old_usage(fixture: &Fixture, count: i64) {
    sqlx::query("INSERT INTO journal.quota_usage (organization_id,project_id,env_kind,source_class,bill_class,hour_utc,count) VALUES ($1,$2,1,1,1,$3,$4)")
        .bind(organization(1)).bind(project(1)).bind(fixture.operation.scope.from_hour).bind(count)
        .execute(&fixture.admin).await.expect("old hourly source");
}

async fn seed_fields(fixture: &Fixture) -> (Option<String>, Option<uuid::Uuid>) {
    sqlx::query_as("SELECT seed_phase,seed_op_id FROM journal.budget_snapshot WHERE scope='global'")
        .fetch_one(&fixture.admin)
        .await
        .expect("seed fields")
}

/// Hold, activate the target with `suffix` events, stage: the staged cut.
async fn staged(fixture: &Fixture, suffix: &[u64]) -> Option<Position> {
    let mut producer = fixture.actor_producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    for n in suffix {
        fixture.event(*n, *n as i64, organization(1)).await;
    }
    let staged = producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("stage");
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    staged.marker.cut.position
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn restore_seed_bottom_stale_vectors() {
    ActorRoot::announce_same_uid();
    // 1. CP bottom, empty suffix: the paired bottom; old hourly rows go.
    let fixture = setup(None, 0).await;
    old_usage(&fixture, 9).await;
    assert_eq!(staged(&fixture, &[]).await, None);
    assert_eq!(sampler_cursor(&fixture.admin).await, Some(None));
    assert_eq!(fixture.raw_total().await, 0);
    assert_eq!(fixture.cp_fetches(), 1);
    // 2. CP bottom, first 101: no lower pruning, counted once.
    let fixture = setup(None, 0).await;
    assert_eq!(staged(&fixture, &[101]).await, Some(position(101)));
    assert_eq!(fixture.raw_total().await, 1);
    // 3. CP 100, retained MAX 80: the cut stays 100.
    let fixture = setup(Some(position(100)), 7).await;
    assert_eq!(staged(&fixture, &[80]).await, Some(position(100)));
    assert_eq!(fixture.raw_total().await, 7);
    // 4. CP 100, suffix 110: a stale receipt is refused without DML; a
    //    wrong cut or a foreign operation is refused after the stage.
    stale_and_foreign().await;
    // 5. Crash before and after COMMIT; exact retry after the sampler moved.
    crash_and_exact_retry().await;
}

async fn stale_and_foreign() {
    let fixture = setup(Some(position(100)), 7).await;
    let mut producer = fixture.actor_producer().await;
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
    assert_eq!(state(&fixture.admin).await, before, "stale receipt: no DML");
    drop(producer);
    let fixture = setup(Some(position(100)), 7).await;
    let mut producer = fixture.actor_producer().await;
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
    crate::fixture::exec_ok(&fixture.admin, "UPDATE journal.budget_snapshot SET seed_cut_txid='109'::xid8,seed_cut_seq=109 WHERE scope='global'").await;
    let wrong = state(&fixture.admin).await;
    assert_eq!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Closed(Closed::Conflict)
    );
    assert_eq!(state(&fixture.admin).await, wrong);
    crate::fixture::exec_ok(&fixture.admin, "UPDATE journal.budget_snapshot SET seed_cut_txid='110'::xid8,seed_cut_seq=110 WHERE scope='global'").await;
    let mut foreign = fixture.operation.clone();
    foreign.operation_id = uuid::Uuid::new_v4();
    let before = state(&fixture.admin).await;
    assert_eq!(
        producer.apply_verified(&foreign).await,
        Outcome::Closed(Closed::Provenance),
        "the actor is bound to one operation: a foreign one reads nothing"
    );
    assert_eq!(state(&fixture.admin).await, before);
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
    assert_eq!(fixture.raw_total().await, 8);
}

async fn crash_and_exact_retry() {
    let fixture = setup(Some(position(100)), 7).await;
    old_usage(&fixture, 9).await;
    let mut producer = fixture.actor_producer().await;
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
    assert_eq!(state(&fixture.admin).await, staged);
    producer.set_failpoint(SeedFailpoint::AfterCommit);
    assert_eq!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Closed(Closed::InjectedCrash)
    );
    let verified = producer
        .read_verified(&fixture.operation)
        .await
        .expect("postcommit marker");
    let status = producer
        .read_seed_window(&fixture.operation, &fixture.ledger)
        .await
        .expect("seed readback");
    let metrilark_metering::WindowConsistency::VerifiedSeed(ref proof) = status else {
        panic!("promotion")
    };
    let pin = proof.marker_receipt_id;
    drop(producer);
    fixture.event(120, 120, organization(1)).await;
    let sampler = Sampler::plain("e6-restore-seed-resume");
    settle(&fixture.admin, &("120".into(), 120)).await;
    await_cycle(&fixture.admin, Duration::from_secs(5)).await;
    // Keep the real sampler running. No leadership acquisition, CP
    // fetch or write transaction is allowed on the stored-receipt path.
    let mut worker = metrilark_ingestion::budget_sampler::seed::WorkerSeed::new(
        fixture.operation.clone(),
        metrilark_ingestion::journal_readback::NodeSlot::A,
        crate::sampler::options(),
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy_with(crate::sampler::options().username("no_such_cp_reader")),
        |_| panic!("unexpected seed event"),
    )
    .expect("worker")
    .with_test_launcher(fixture.store.launcher());
    let (prior, proof) = worker
        .replay(&fixture.operation, &fixture.ledger, pin)
        .await
        .expect("read-only replay");
    assert_eq!(prior.marker, verified);
    assert_eq!(proof, status);
    worker.close().await.expect("close");
    sampler
        .stop()
        .await
        .expect("sampler resumes after the seed");
    let after_runtime = state(&fixture.admin).await;
    // A new actor invocation over the same store: the slots are durable.
    let mut replay = fixture.actor_producer().await;
    assert_eq!(
        replay.apply_verified(&fixture.operation).await,
        Outcome::AlreadyVerified(verified)
    );
    assert_eq!(
        state(&fixture.admin).await,
        after_runtime,
        "no DML on retry"
    );
    assert_eq!(fixture.cp_fetches(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn restore_seed_receiving_vectors() {
    ActorRoot::announce_same_uid();
    // CP hours the journal no longer has (CP 40 at the bottom) are seeded
    // once, plus the retained suffix.
    let fixture = setup(None, 40).await;
    assert_eq!(staged(&fixture, &[101]).await, Some(position(101)));
    assert_eq!(fixture.raw_total().await, 41);
    held_marker_is_released_only_before_the_reserve().await;
    seed_operation_is_the_journal_operation().await;
}

async fn held_marker_is_released_only_before_the_reserve() {
    let fixture = setup(None, 0).await;
    old_usage(&fixture, 9).await;
    let mut producer = fixture.actor_producer().await;
    let held = producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    drop(producer);
    let mut next = fixture.operation.clone();
    next.operation_id = uuid::Uuid::new_v4();
    let mut other = fixture.actor_producer_with(&fixture.store, &next).await;
    let held_fields = seed_fields(&fixture).await;
    assert!(
        other.hold_old_source(&next).await.is_err(),
        "a held marker blocks every other operation"
    );
    assert_eq!(seed_fields(&fixture).await, held_fields);
    drop(other);
    let mut producer = fixture.actor_producer().await;
    producer
        .release_held(&fixture.operation, &held)
        .await
        .expect("release");
    assert_eq!(seed_fields(&fixture).await, (None, None));
    assert_eq!(fixture.raw_total().await, 9, "old hourly rows untouched");
    producer
        .release_held(&fixture.operation, &held)
        .await
        .expect("exact retry of the release");
    drop(producer);
    let mut other = fixture.actor_producer_with(&fixture.store, &next).await;
    let next_held = other
        .hold_old_source(&next)
        .await
        .expect("hold after release");
    fixture_activate(&fixture, &next).await;
    assert_eq!(
        other.release_held(&next, &next_held).await,
        Err(Closed::Provenance),
        "after the reserve the target exists: no release"
    );
    assert_eq!(
        seed_fields(&fixture).await,
        (Some("held_old_source".into()), Some(next.operation_id))
    );
}

async fn fixture_activate(
    fixture: &Fixture,
    operation: &metrilark_ingestion::budget_sampler::seed::Operation,
) {
    sqlx::query("UPDATE journal.journal_meta SET activation_id=$1,epoch=$2,generation=$2,phase='active',operation_id=$3")
        .bind(operation.target.activation_id).bind(operation.target.epoch).bind(operation.operation_id)
        .execute(&fixture.admin).await.expect("target activation");
}

async fn seed_operation_is_the_journal_operation() {
    let fixture = setup(Some(position(100)), 7).await;
    let mut producer = fixture.actor_producer().await;
    producer
        .hold_old_source(&fixture.operation)
        .await
        .expect("hold");
    fixture.activate().await;
    crate::fixture::exec_ok(
        &fixture.admin,
        "UPDATE journal.journal_meta SET operation_id=gen_random_uuid()",
    )
    .await;
    let before = state(&fixture.admin).await;
    assert_eq!(
        producer
            .final_staged(&fixture.operation, &fixture.ledger)
            .await
            .err(),
        Some(Closed::Provenance),
        "journal_meta.operation_id of another operation"
    );
    assert_eq!(state(&fixture.admin).await, before);
    sqlx::query("UPDATE journal.journal_meta SET operation_id=$1")
        .bind(fixture.operation.operation_id)
        .execute(&fixture.admin)
        .await
        .expect("the restore's own operation");
    producer
        .final_staged(&fixture.operation, &fixture.ledger)
        .await
        .expect("stage under the journal operation");
    assert!(matches!(
        producer.apply_verified(&fixture.operation).await,
        Outcome::Verified(_)
    ));
}
