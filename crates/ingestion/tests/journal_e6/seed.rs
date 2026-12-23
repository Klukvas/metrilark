//! D7 (15): fail closed by state. A seed in `budget_snapshot`, a pending
//! operation, a foreign `sampler_cursor` origin (CLOSED) and a foreign
//! `journal_cursor` epoch (CLOSED) stop every write; the snapshot ages into
//! 503. Reverting the state resumes exact counting.
use crate::fixture::{
    Rows, accepted, eventually, exec_ok, insert, lanes, now, organization, reset, sampler_cursor,
    settle, written_at,
};
use crate::sampler::Sampler;
use metrilark_ingestion::budget_sampler::{AwaitReason, Lane, SamplerEvent};
use sqlx::PgPool;
use std::time::Duration;

const SEED: &str = "UPDATE journal.budget_snapshot SET seed_op_id = gen_random_uuid(), seed_phase = 'held_old_source', seed_target_dataset_id = (SELECT dataset_id FROM journal.journal_meta), seed_target_activation_id = (SELECT activation_id FROM journal.journal_meta), seed_target_epoch = (SELECT epoch FROM journal.journal_meta), seed_old_source_sha256 = sha256('e6') WHERE scope = 'global'";
const UNSEED: &str = "UPDATE journal.budget_snapshot SET seed_op_id = NULL, seed_phase = NULL, seed_target_dataset_id = NULL, seed_target_activation_id = NULL, seed_target_epoch = NULL, seed_old_source_sha256 = NULL WHERE scope = 'global'";
const OPERATION: &str = "UPDATE journal.journal_meta SET operation_id = gen_random_uuid()";
const NO_OPERATION: &str = "UPDATE journal.journal_meta SET operation_id = NULL";
const FOREIGN_CURSOR: &str = "UPDATE journal.sampler_cursor SET activation_id = gen_random_uuid()";
const OWN_CURSOR: &str = "UPDATE journal.sampler_cursor SET activation_id = (SELECT activation_id FROM journal.journal_meta)";
const FOREIGN_JOURNAL: &str = "UPDATE journal.journal_cursor SET activation_id = gen_random_uuid()";
const OWN_JOURNAL: &str = "UPDATE journal.journal_cursor SET activation_id = (SELECT activation_id FROM journal.journal_meta)";

/// Waits for the `nth` AwaitingSeed event with `reason`.
async fn await_reason(sampler: &Sampler, reason: AwaitReason, nth: usize) {
    let wanted = SamplerEvent::AwaitingSeed { reason };
    eventually("awaiting seed", Duration::from_secs(10), || async {
        sampler.events().iter().filter(|e| **e == wanted).count() >= nth
    })
    .await;
}

/// A new row arrives and nothing is written for a while.
async fn frozen(admin: &PgPool, rows: &mut Vec<Rows>) -> crate::fixture::Position {
    let before = (
        accepted(admin).await,
        sampler_cursor(admin).await,
        written_at(admin).await,
    );
    let row = Rows::new(organization(1), Lane::Side, 410, now(admin).await);
    let position = insert(admin, &[row]).await;
    rows.push(row);
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let after = (
        accepted(admin).await,
        sampler_cursor(admin).await,
        written_at(admin).await,
    );
    assert_eq!(
        after, before,
        "fail closed: no counter, cursor or snapshot write"
    );
    position
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the two-node journal fixture of scripts/ci/journal_e6.py"]
async fn state_mismatches_fail_closed_and_write_nothing() {
    let admin = reset().await;
    let sampler = Sampler::plain("e6-seed");
    let mut rows = vec![Rows::new(
        organization(1),
        Lane::Main,
        700,
        now(&admin).await,
    )];
    settle(&admin, &insert(&admin, &rows).await).await;
    for (set, reason, unset) in [
        (SEED, AwaitReason::SeedPresent, UNSEED),
        (OPERATION, AwaitReason::OperationPending, NO_OPERATION),
    ] {
        exec_ok(&admin, set).await;
        await_reason(&sampler, reason, 1).await;
        let position = frozen(&admin, &mut rows).await;
        exec_ok(&admin, unset).await;
        settle(&admin, &position).await;
        assert_eq!(
            accepted(&admin).await,
            lanes(&rows),
            "{reason:?}: resumed exactly"
        );
    }
    exec_ok(&admin, FOREIGN_CURSOR).await;
    eventually(
        "foreign sampler cursor closed",
        Duration::from_secs(10),
        || async { sampler.events().contains(&SamplerEvent::Closed) },
    )
    .await;
    let position = frozen(&admin, &mut rows).await;
    exec_ok(&admin, OWN_CURSOR).await;
    settle(&admin, &position).await;
    assert_eq!(accepted(&admin).await, lanes(&rows));
    // Epochs of J and Sc differ: the recount refuses (CLOSED), nothing written.
    exec_ok(&admin, &format!("{FOREIGN_JOURNAL}; {OPERATION}")).await;
    await_reason(&sampler, AwaitReason::OperationPending, 2).await;
    exec_ok(&admin, NO_OPERATION).await;
    eventually(
        "foreign journal cursor closed",
        Duration::from_secs(10),
        || async {
            sampler
                .events()
                .iter()
                .filter(|event| **event == SamplerEvent::Closed)
                .count()
                >= 2
        },
    )
    .await;
    let position = frozen(&admin, &mut rows).await;
    exec_ok(&admin, OWN_JOURNAL).await;
    settle(&admin, &position).await;
    assert_eq!(accepted(&admin).await, lanes(&rows));
    sampler.stop().await.expect("stop");
}
