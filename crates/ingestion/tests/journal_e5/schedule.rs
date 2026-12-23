//! Queue, old round and bounded forward work: dispatch within 1 min of due
//! includes waiting for the previous round's remainder.
use crate::standby_wait::waiting_round;
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{
    HookPoint, Hooks, LifecycleError, LifecycleEvent, LifecycleTimings, RoundOutcome, floor_hour,
};
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// An old round interrupted before its first DETACH (crash) and a new due
/// pair: the scheduler finishes the old one first and still dispatches the
/// new one within 1 min of its (anchored) due. The old pair lies inside the
/// restart lookback, where the new process finds the round by its manifest;
/// an even-pool hour can fall behind it late in the suite and would then be
/// ordered by its hour only.
#[tokio::test]
#[ignore]
async fn queue_and_old_round_dispatch_within_one_minute() {
    let admin = admin().await;
    let maint = maint().await;
    let old = lookback_pair(&admin, &maint).await;
    let (hooks, gate) = gate(HookPoint::BeforeDetach(0));
    let (lifecycle_a, _) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let mut lifecycle_a = lifecycle_a.with_hooks(hooks);
    anchor_now(&mut lifecycle_a, &admin, &old).await;
    let hour = old.event_hour;
    let crashed = tokio::spawn(async move {
        let _ = lifecycle_a.drive(hour).await;
    });
    gate.reached.notified().await;
    crashed.abort();
    let _ = crashed.await;
    terminate_maint(&admin).await;
    assert!(
        manifest(&admin, old.operation_id).await.is_some(),
        "the old round was captured"
    );
    let fresh = pair(&admin, &maint, 30, 30).await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    lifecycle.anchor_due(
        old.event_hour,
        now(&admin).await - chrono::Duration::seconds(5),
    );
    let due = anchor_now(&mut lifecycle, &admin, &fresh).await;
    let tick = lifecycle.tick().await.expect("tick");
    let order: Vec<_> = tick.rounds.iter().map(|(op, _)| *op).collect();
    let old_at = order
        .iter()
        .position(|op| *op == old.operation_id)
        .expect("old round in the queue");
    let fresh_at = order
        .iter()
        .position(|op| *op == fresh.operation_id)
        .expect("new pair in the queue");
    assert!(old_at < fresh_at, "the older deadline goes first");
    for (op, outcome) in &tick.rounds {
        if [old.operation_id, fresh.operation_id].contains(op) {
            assert!(
                matches!(outcome, RoundOutcome::Complete { .. }),
                "{op}: {outcome:?} {:?}",
                codes(&events)
            );
        }
    }
    let (captured_at, ..) = manifest(&admin, fresh.operation_id)
        .await
        .expect("manifest");
    assert!(
        captured_at - due <= chrono::Duration::minutes(1),
        "dispatch {}",
        captured_at - due
    );
    report(&format!(
        "journal-e5-timing: queued dispatch after the old round: {} ms <= 60000",
        (captured_at - due).num_milliseconds()
    ));
}

/// 200+ missing forward leaves and a due pair: the round goes first, forward
/// work afterwards and at most FORWARD_PER_TICK DDL per pass.
#[tokio::test]
#[ignore]
async fn forward_work_is_bounded_and_runs_after_the_due_round() {
    let admin = admin().await;
    let maint = maint().await;
    let (mut lifecycle, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    let catalog = lifecycle.discover().await.expect("discover");
    let start = floor_hour(now(&admin).await);
    for leaf in catalog.leaves.iter().filter(|leaf| leaf.hour >= start) {
        ddl(
            &admin,
            format!(
                "DROP TABLE journal_part.{}_p{}",
                leaf.parent,
                leaf.hour.format("%Y%m%d%H")
            ),
        )
        .await
        .expect("drop forward");
    }
    let pair = pair(&admin, &maint, 20, 20).await;
    let due = anchor_now(&mut lifecycle, &admin, &pair).await;
    let report = lifecycle.tick().await.expect("tick");
    assert!(
        report
            .rounds
            .iter()
            .any(|(op, outcome)| *op == pair.operation_id
                && matches!(outcome, RoundOutcome::Complete { .. })),
        "{report:?} {:?}",
        codes(&events)
    );
    assert!(report.created <= metrilark_ingestion::journal_lifecycle::FORWARD_PER_TICK);
    let (captured_at, ..) = manifest(&admin, pair.operation_id).await.expect("manifest");
    let first_created = events
        .lock()
        .expect("events")
        .iter()
        .position(|event| event.code() == "journal_lifecycle_leaf_created");
    let round_done = events
        .lock()
        .expect("events")
        .iter()
        .position(|event| event.code() == "journal_lifecycle_round_complete");
    assert!(
        round_done < first_created || first_created.is_none(),
        "forward work after the round"
    );
    assert!(captured_at - due <= chrono::Duration::minutes(1));
    // Forward work catches up in bounded passes.
    for _ in 0..80 {
        if lifecycle.tick().await.expect("tick").created == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let catalog = lifecycle.discover().await.expect("discover");
    assert!(lifecycle.margin_low(now(&admin).await, &catalog).is_empty());
}

/// 2-31: a round of the pass fails with an error (its staged leaf vanishes
/// before DETACH): the pass still creates the missing forward leaves and then
/// returns that error to the caller.
#[tokio::test]
#[ignore]
async fn forward_leaves_survive_a_round_error() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let armed = Arc::new(AtomicBool::new(false));
    let renamer = admin.clone();
    let trigger = armed.clone();
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::BeforeDetach(0), move || {
        let renamer = renamer.clone();
        let trigger = trigger.clone();
        Box::pin(async move {
            if trigger.swap(false, Ordering::SeqCst) {
                ddl(&renamer, HIDE_STAGED.to_owned())
                    .await
                    .expect("hide the staged leaf");
            }
        })
    }));
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    assert!(!forward_complete(&mut lifecycle, &admin).await);
    let pair = lookback_pair(&admin, &maint).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    armed.store(true, Ordering::SeqCst);
    let failed = lifecycle.tick().await;
    let failed_pass = codes(&events);
    // The round is finished before any assertion: its staged leaf would
    // otherwise block every later capture of the suite.
    if !armed.load(Ordering::SeqCst) {
        ddl(&admin, SHOW_STAGED.to_owned())
            .await
            .expect("restore the staged leaf");
    }
    finish(&mut lifecycle, &[pair.event_hour]).await;
    assert!(
        matches!(failed, Err(LifecycleError::Sql { step: "detach", .. })),
        "{failed:?} {failed_pass:?}"
    );
    // 2-33: the returned DETACH error is reported once, by the caller.
    assert!(
        !failed_pass.contains(&"journal_lifecycle_step_failed"),
        "{failed_pass:?}"
    );
    assert!(
        failed_pass.contains(&"journal_lifecycle_leaf_created"),
        "forward leaves in the failed pass: {failed_pass:?}"
    );
    for _ in 0..8 {
        if forward_complete(&mut lifecycle, &admin).await {
            break;
        }
        lifecycle.tick().await.expect("tick");
    }
    assert!(forward_complete(&mut lifecycle, &admin).await);
}

/// Forward hours dropped for the margin test: what is left of the horizon,
/// even after one pass of forward work, is below the 48 h signal.
const LOW_MARGIN_TAIL_H: i64 = 30;
/// Passes allowed to restore that tail (FORWARD_PER_TICK leaves each).
const RESTORE_TAIL_PASSES: usize = 20;

/// Replay paused at the first DROP (the waiting round), and the staged leaf
/// hidden before the next DETACH once `hide` is armed.
pub(crate) fn wait_then_fail(standby: PgPool, admin: PgPool, hide: Arc<AtomicBool>) -> Hooks {
    let paused = Arc::new(AtomicBool::new(false));
    Hooks::new(Arc::new(move |point| {
        let (standby, admin) = (standby.clone(), admin.clone());
        let (hide, paused) = (hide.clone(), paused.clone());
        Box::pin(async move {
            match point {
                HookPoint::BeforeDrop if !paused.swap(true, Ordering::SeqCst) => {
                    sqlx::query("SELECT pg_wal_replay_pause()")
                        .execute(&standby)
                        .await
                        .expect("pause replay");
                }
                HookPoint::BeforeDetach(0) if hide.swap(false, Ordering::SeqCst) => {
                    ddl(&admin, HIDE_STAGED.to_owned())
                        .await
                        .expect("hide the staged leaf");
                }
                _ => {}
            }
        })
    }))
}

/// 2-31: a round of the pass fails (its staged leaf vanishes before DETACH)
/// while another round waits only for the standby, which is back, and the
/// forward margin is below 48 h. The pass still confirms the waiting round
/// and signals the low margin, then returns the round error.
#[tokio::test]
#[ignore]
async fn round_error_keeps_confirmations_and_the_margin_signal() {
    let admin = admin().await;
    let maint = maint().await;
    let hide = Arc::new(AtomicBool::new(false));
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let hooks = wait_then_fail(standby_admin().await, admin.clone(), hide.clone());
    let mut lifecycle = lifecycle.with_hooks(hooks);
    let outage = StandbyOutage;
    let first = pair(&admin, &maint, 20, 20).await;
    let waiting = waiting_round(&mut lifecycle, &admin, &events, first).await;
    end_outage(&admin, outage).await;
    drop_forward_tail(&mut lifecycle, &admin, LOW_MARGIN_TAIL_H).await;
    let failing = pair(&admin, &maint, 20, 20).await;
    anchor_now(&mut lifecycle, &admin, &failing).await;
    events.lock().expect("events").clear();
    hide.store(true, Ordering::SeqCst);
    let failed = lifecycle.tick().await;
    let failed_pass = codes(&events);
    let margin_signalled = events
        .lock()
        .expect("events")
        .iter()
        .any(|event| matches!(event, LifecycleEvent::PartitionMarginLow { .. }));
    let confirmed = standby_recorded(&admin, &waiting).await;
    // Both rounds are finished before any assertion: the hidden staged leaf
    // would otherwise block every later capture of the suite.
    if !hide.load(Ordering::SeqCst) {
        ddl(&admin, SHOW_STAGED.to_owned())
            .await
            .expect("restore the staged leaf");
    }
    finish(&mut lifecycle, &[failing.event_hour, waiting.event_hour]).await;
    for _ in 0..RESTORE_TAIL_PASSES {
        if forward_complete(&mut lifecycle, &admin).await {
            break;
        }
        lifecycle.tick().await.expect("tick");
    }
    assert!(forward_complete(&mut lifecycle, &admin).await);
    assert!(
        matches!(failed, Err(LifecycleError::Sql { step: "detach", .. })),
        "{failed:?} {failed_pass:?}"
    );
    assert!(confirmed, "confirmed in the failed pass: {failed_pass:?}");
    assert!(margin_signalled, "{failed_pass:?}");
}

pub(crate) const HIDE_STAGED: &str =
    "ALTER TABLE journal_part.dedup_event_key_detaching RENAME TO dedup_event_key_e5hidden";
pub(crate) const SHOW_STAGED: &str =
    "ALTER TABLE journal_part.dedup_event_key_e5hidden RENAME TO dedup_event_key_detaching";

/// 2-31: a newly due pair whose drive fails after its DROP committed (here:
/// `drop_committed` cannot be written) is not lost. Its leaves are gone, so
/// discovery no longer lists it; the next pass of the same lifecycle still
/// resumes the round from its manifest and finishes it.
#[tokio::test]
#[ignore]
async fn round_failing_after_drop_resumes_in_the_next_pass() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let revoked: Arc<tokio::sync::Mutex<Option<RevokedAppend>>> = Arc::default();
    let armed = Arc::new(AtomicBool::new(false));
    let (hook_admin, slot, trigger) = (admin.clone(), revoked.clone(), armed.clone());
    let mut lifecycle = lifecycle.with_hooks(on(HookPoint::AfterDropCommit, move || {
        let (admin, slot, trigger) = (hook_admin.clone(), slot.clone(), trigger.clone());
        Box::pin(async move {
            if trigger.swap(false, Ordering::SeqCst) {
                *slot.lock().await = Some(RevokedAppend);
                ddl(&admin, REVOKE_APPEND.to_owned())
                    .await
                    .expect("revoke readback_append");
            }
        })
    }));
    let pair = lookback_pair(&admin, &maint).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    armed.store(true, Ordering::SeqCst);
    let failed = lifecycle.tick().await;
    drop(revoked.lock().await.take());
    let after_failure = phase_names(&admin, pair.operation_id).await;
    let resumed = lifecycle.tick().await.expect("next pass");
    let outcome = round_of(&resumed, pair.operation_id).map(|(_, outcome)| outcome.clone());
    finish(&mut lifecycle, &[pair.event_hour]).await;
    assert!(!armed.load(Ordering::SeqCst), "the hook ran");
    assert!(
        matches!(
            failed,
            Err(LifecycleError::Sql {
                step: "append_drop_committed",
                ..
            })
        ),
        "{failed:?} {:?}",
        codes(&events)
    );
    assert!(
        !after_failure
            .iter()
            .any(|name| name.starts_with("drop_committed")),
        "{after_failure:?}"
    );
    // Standby in sync, every budget still ahead: nothing but `complete`.
    assert!(
        matches!(outcome, Some(RoundOutcome::Complete { .. })),
        "the next pass resumes and completes the round: {resumed:?}"
    );
}

pub(crate) const REVOKE_APPEND: &str = "REVOKE EXECUTE ON FUNCTION journal.readback_append(uuid, bytea, text, text, uuid, text, uuid, bytea, pg_lsn, pg_lsn) FROM journal_maint";
/// The fixture ACL is `journal_maint=X/journal_owner`; a superuser grant is
/// recorded with the owner as grantor, so this restores it exactly.
pub(crate) const GRANT_APPEND: &str = "GRANT EXECUTE ON FUNCTION journal.readback_append(uuid, bytea, text, text, uuid, text, uuid, bytea, pg_lsn, pg_lsn) TO journal_maint";

/// Gives `journal_maint` back `readback_append` on `Drop`, also on panic.
pub(crate) struct RevokedAppend;

impl Drop for RevokedAppend {
    fn drop(&mut self) {
        let out = exec(
            &primary_container(),
            "postgres",
            &["psql", "-qAt", "-d", "journal_e5", "-c", GRANT_APPEND],
        );
        // A second panic while unwinding would abort the whole suite.
        if !out.status.success() && !std::thread::panicking() {
            panic!(
                "grant readback_append back: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
