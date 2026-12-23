//! 2-31: what a pass re-checks before its forward work. A round may end
//! normally after the leading session was lost or the journal was switched
//! off; the forward DDL of that pass must still not run.
use crate::support::*;
use chrono::{DateTime, Utc};
use metrilark_ingestion::journal_lifecycle::{HookPoint, Lifecycle, LifecycleError, RoundOutcome};
use sqlx::PgPool;
use sqlx::pool::PoolConnection;
use sqlx::postgres::Postgres;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Mutex;

const LEAF_CREATED: &str = "journal_lifecycle_leaf_created";

type Usurper = Arc<Mutex<Option<PoolConnection<Postgres>>>>;

/// Ends the leading session of the lifecycle (the holder of key 3) and lets
/// another journal_maint session take the key.
async fn usurp(admin: &PgPool, rival: &PgPool, slot: &Usurper) {
    sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND classid = 10601 AND objid = 3 AND objsubid = 2 AND granted")
        .execute(admin)
        .await
        .expect("terminate the leading session");
    let mut connection = rival.acquire().await.expect("rival session");
    lead(&mut connection).await;
    *slot.lock().await = Some(connection);
}

/// The leading session is terminated and the key taken by another worker
/// while the round waits for its standby readback; the round itself ends on
/// a reconnected session. The pass creates no forward leaf: NotLeader.
#[tokio::test]
#[ignore]
async fn lost_lead_mid_pass_creates_no_forward_leaves() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let usurper: Usurper = Arc::default();
    let armed = Arc::new(AtomicBool::new(false));
    let (hook_admin, rival, slot, trigger) =
        (admin.clone(), maint.clone(), usurper.clone(), armed.clone());
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeStandbyReadback, move || {
        let (admin, rival, slot, trigger) = (
            hook_admin.clone(),
            rival.clone(),
            slot.clone(),
            trigger.clone(),
        );
        Box::pin(async move {
            if trigger.swap(false, Ordering::SeqCst) {
                usurp(&admin, &rival, &slot).await;
            }
        })
    }));
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    let pair = lookback_pair(&admin, &maint).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    armed.store(true, Ordering::SeqCst);
    let result = lifecycle.tick().await;
    let pass = codes(&events);
    let rival_session = usurper.lock().await.take();
    if let Some(connection) = rival_session {
        end_lead(&admin, connection).await;
    }
    finish(&mut lifecycle, &[pair.event_hour]).await;
    assert!(!armed.load(Ordering::SeqCst), "the hook ran: {pass:?}");
    assert!(
        matches!(result, Err(LifecycleError::NotLeader)),
        "{result:?} {pass:?}"
    );
    assert!(!pass.contains(&LEAF_CREATED), "no forward DDL: {pass:?}");
}

/// Ends the leading session of a lifecycle (the holder of key 3) without
/// taking the key: the next lifecycle that asks for it leads.
async fn end_leading_session(admin: &PgPool) {
    sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND classid = 10601 AND objid = 3 AND objsubid = 2 AND granted")
        .execute(admin)
        .await
        .expect("terminate the leading session");
    key_released(admin).await;
}

/// Passes A gets to confirm the round of the other leader.
const REGAINED_PASSES: usize = 2;

/// B, leading, drives a new pair until the round waits only for the
/// (paused) standby; that round's leaves are gone, so no discovery lists it.
/// B stays up and keeps the key until `stop_other_leader`.
async fn other_leaders_round(admin: &PgPool, maint: &PgPool) -> (Lifecycle, Pair, DateTime<Utc>) {
    let (other, _) = lifecycle(scaled(50)).await;
    let mut other = other.with_hooks(pause_replay_before_drop(standby_admin().await));
    let pair = lookback_pair(admin, maint).await;
    let due = anchor_now(&mut other, admin, &pair).await;
    let driven = other.drive(pair.event_hour).await;
    assert_eq!(
        driven.expect("B drives"),
        RoundOutcome::Unfinished("standby_unconfirmed")
    );
    (other, pair, due)
}

async fn stop_other_leader(admin: &PgPool, other: Lifecycle) {
    other.shutdown().await;
    key_released(admin).await;
}

/// Passes of A until B's round has its standby readback; then that round is
/// driven to its end before any assertion.
async fn confirm_other_round(first: &mut Lifecycle, admin: &PgPool, events: &Events, pair: &Pair) {
    let mut regained = Vec::new();
    for _ in 0..REGAINED_PASSES {
        regained.push(first.tick().await);
        if standby_recorded(admin, pair).await {
            break;
        }
    }
    let confirmed = standby_recorded(admin, pair).await;
    let pass = codes(events);
    finish(first, &[pair.event_hour]).await;
    assert!(regained.iter().all(Result::is_ok), "{regained:?} {pass:?}");
    assert!(confirmed, "{regained:?} {pass:?}");
    assert!(
        regained
            .iter()
            .flatten()
            .any(|report| round_of(report, pair.operation_id)
                .is_some_and(|(_, outcome)| outcome.finished())),
        "{regained:?}"
    );
}

/// The lead moves from A to B and back. While B leads, A's pass is refused
/// (NotLeader) and B leaves a round that waits only for the standby. A,
/// leading again, rereads the manifests and confirms B's round once the
/// standby is back.
#[tokio::test]
#[ignore]
async fn regained_lead_rereads_the_rounds_of_the_other_leader() {
    let admin = admin().await;
    let maint = maint().await;
    let (mut first, events) = settled(&admin, scaled(50)).await;
    first.tick().await.expect("A leads a pass");
    end_leading_session(&admin).await;
    let outage = StandbyOutage;
    let (other, pair, due) = other_leaders_round(&admin, &maint).await;
    let lost = first.tick().await;
    stop_other_leader(&admin, other).await;
    end_outage(&admin, outage).await;
    first.anchor_due(pair.event_hour, due);
    confirm_other_round(&mut first, &admin, &events, &pair).await;
    assert!(matches!(lost, Err(LifecycleError::NotLeader)), "{lost:?}");
}

/// A's leading session ends while A is idle; B takes the key, leaves a
/// round that waits only for the standby and stops before A's next pass.
/// A never sees NotLeader: it takes the free key on a new session, which is
/// a new term, so it rereads the manifests and confirms B's round.
#[tokio::test]
#[ignore]
async fn unnoticed_change_of_leader_rereads_the_rounds() {
    let admin = admin().await;
    let maint = maint().await;
    let (mut first, events) = settled(&admin, scaled(50)).await;
    first.tick().await.expect("A leads a pass");
    end_leading_session(&admin).await;
    let outage = StandbyOutage;
    let (other, pair, due) = other_leaders_round(&admin, &maint).await;
    stop_other_leader(&admin, other).await;
    end_outage(&admin, outage).await;
    first.anchor_due(pair.event_hour, due);
    confirm_other_round(&mut first, &admin, &events, &pair).await;
}

/// Switches the journal to `pending` as superuser (with a placeholder
/// operation, as the table requires) and back to the fixture's exact state
/// on `Drop`, also when the test panics.
struct InactiveJournal;

const DEACTIVATE: &str =
    "UPDATE journal.journal_meta SET phase = 'pending', operation_id = gen_random_uuid()";
const REACTIVATE: &str = "UPDATE journal.journal_meta SET phase = 'active', operation_id = NULL";

impl InactiveJournal {
    /// The fixture starts at generation 1, active, without an operation:
    /// exactly what `REACTIVATE` restores.
    async fn expect_fixture_state(admin: &PgPool) {
        let fixture: bool = sqlx::query_scalar("SELECT phase = 'active' AND operation_id IS NULL AND generation = 1 FROM journal.journal_meta")
            .fetch_one(admin)
            .await
            .expect("journal_meta");
        assert!(fixture, "journal_meta is not in the fixture state");
    }
}

impl Drop for InactiveJournal {
    fn drop(&mut self) {
        let out = exec(
            &primary_container(),
            "postgres",
            &["psql", "-qAt", "-d", "journal_e5", "-c", REACTIVATE],
        );
        // A second panic while unwinding would abort the whole suite.
        if !out.status.success() && !std::thread::panicking() {
            panic!(
                "reactivate the journal: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

/// The journal leaves `active` while the round waits for its standby
/// readback: the pass re-reads the phase before forward work, creates no
/// leaf and returns NotActive.
#[tokio::test]
#[ignore]
async fn deactivated_journal_mid_pass_creates_no_forward_leaves() {
    let admin = admin().await;
    let maint = maint().await;
    InactiveJournal::expect_fixture_state(&admin).await;
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let switched: Arc<Mutex<Option<InactiveJournal>>> = Arc::default();
    let armed = Arc::new(AtomicBool::new(false));
    let (hook_admin, slot, trigger) = (admin.clone(), switched.clone(), armed.clone());
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeStandbyReadback, move || {
        let (admin, slot, trigger) = (hook_admin.clone(), slot.clone(), trigger.clone());
        Box::pin(async move {
            if trigger.swap(false, Ordering::SeqCst) {
                *slot.lock().await = Some(InactiveJournal);
                ddl(&admin, DEACTIVATE.to_owned())
                    .await
                    .expect("deactivate the journal");
            }
        })
    }));
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    let pair = lookback_pair(&admin, &maint).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    armed.store(true, Ordering::SeqCst);
    let result = lifecycle.tick().await;
    let pass = codes(&events);
    drop(switched.lock().await.take());
    InactiveJournal::expect_fixture_state(&admin).await;
    finish(&mut lifecycle, &[pair.event_hour]).await;
    assert!(!armed.load(Ordering::SeqCst), "the hook ran: {pass:?}");
    assert!(
        matches!(result, Err(LifecycleError::NotActive)),
        "{result:?} {pass:?}"
    );
    assert!(!pass.contains(&LEAF_CREATED), "no forward DDL: {pass:?}");
}
