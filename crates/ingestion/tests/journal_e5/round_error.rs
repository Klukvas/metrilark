//! 2-33: the scheduler after a round error. A due pair the queue could not
//! take holds forward work and confirmations until the next pass takes it;
//! a round error past its DROP never stops the queue; a restart neither
//! forgets old waiting rounds (nor one whose `complete` a crash cut off)
//! nor reports a recorded incident reason again, while it reports a new
//! one; a silent primary ends the pass at the client limit.
use crate::schedule::{GRANT_APPEND, REVOKE_APPEND, RevokedAppend, SHOW_STAGED, wait_then_fail};
use crate::standby_wait::waiting_round;
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{
    CLIENT_TIMEOUT, HookPoint, Hooks, Lifecycle, LifecycleError, LifecycleEvent, LifecyclePools,
    LifecycleTimings, RoundOutcome,
};
use metrilark_ingestion::journal_runtime;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const LEAF_CREATED: &str = "journal_lifecycle_leaf_created";
const UNCONFIRMED: RoundOutcome = RoundOutcome::Unfinished("standby_unconfirmed");

/// Two new due pairs, the older one first in the queue.
async fn two_pairs(admin: &sqlx::PgPool, maint: &sqlx::PgPool) -> (Pair, Pair) {
    let one = pair(admin, maint, 20, 20).await;
    let two = pair(admin, maint, 20, 20).await;
    if one.event_hour < two.event_hour {
        (one, two)
    } else {
        (two, one)
    }
}

fn incidents_of(events: &Events, operation: uuid::Uuid) -> Vec<&'static str> {
    events
        .lock()
        .expect("events")
        .iter()
        .filter_map(|event| match event {
            LifecycleEvent::Incident {
                operation_id: Some(id),
                reason,
                ..
            } if *id == operation => Some(*reason),
            _ => None,
        })
        .collect()
}

/// The round of the older pair fails before its DROP (its staged leaf
/// vanishes before DETACH) while a newer pair is due behind it, a round waits
/// only for the standby (back in sync) and forward leaves are missing. The
/// newer pair cannot be staged beside the failed round, so the pass leaves
/// it; the guards see it: no forward leaf and no confirmation in that pass.
/// The next pass resumes the failed round, captures the newer pair inside
/// its dispatch, then confirms and creates the leaves. Scaled timings (500):
/// dispatch 30 s, standby 30 s.
#[tokio::test]
#[ignore]
async fn round_error_holds_forward_and_confirmations_for_an_untaken_pair() {
    let admin = admin().await;
    let maint = maint().await;
    let hide = Arc::new(AtomicBool::new(false));
    let (lifecycle, events) = settled(&admin, scaled(500)).await;
    let hooks = wait_then_fail(standby_admin().await, admin.clone(), hide.clone());
    let mut lifecycle = lifecycle.with_hooks(hooks);
    let outage = StandbyOutage;
    let first = pair(&admin, &maint, 20, 20).await;
    let waiting = waiting_round(&mut lifecycle, &admin, &events, first).await;
    end_outage(&admin, outage).await;
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    let (failing, untaken) = two_pairs(&admin, &maint).await;
    anchor_now(&mut lifecycle, &admin, &failing).await;
    let due = anchor_now(&mut lifecycle, &admin, &untaken).await;
    events.lock().expect("events").clear();
    hide.store(true, Ordering::SeqCst);
    let held = lifecycle.tick().await;
    let held_pass = codes(&events);
    let confirmed_while_held = standby_recorded(&admin, &waiting).await;
    let captured_while_held = manifest(&admin, untaken.operation_id).await.is_some();
    if !hide.load(Ordering::SeqCst) {
        ddl(&admin, SHOW_STAGED.to_owned())
            .await
            .expect("restore the staged leaf");
    }
    let next = lifecycle.tick().await;
    let confirmed_next = standby_recorded(&admin, &waiting).await;
    let captured = manifest(&admin, untaken.operation_id).await;
    let incidents = incident_reasons(&events);
    finish(
        &mut lifecycle,
        &[failing.event_hour, untaken.event_hour, waiting.event_hour],
    )
    .await;
    assert!(
        matches!(held, Err(LifecycleError::Sql { step: "detach", .. })),
        "{held:?} {held_pass:?}"
    );
    assert!(!captured_while_held, "{held_pass:?}");
    assert!(!held_pass.contains(&LEAF_CREATED), "{held_pass:?}");
    assert!(!confirmed_while_held, "{held_pass:?}");
    let next = next.expect("the next pass");
    for pair in [&failing, &untaken] {
        assert!(
            round_of(&next, pair.operation_id)
                .is_some_and(|(_, outcome)| matches!(outcome, RoundOutcome::Complete { .. })),
            "{next:?} {:?}",
            codes(&events)
        );
    }
    let (captured_at, ..) = captured.expect("the untaken pair is captured");
    let dispatch = chrono::Duration::from_std(lifecycle.timings().dispatch).expect("dispatch");
    assert!(
        captured_at - due <= dispatch,
        "dispatch {}",
        captured_at - due
    );
    assert!(!incidents.contains(&"dispatch_late"), "{incidents:?}");
    assert!(confirmed_next, "{next:?}");
    assert!(next.created > 0, "{next:?}");
    report(&format!(
        "journal-e5-timing: dispatch of a pair held behind a round error: {} ms <= {} ms",
        (captured_at - due).num_milliseconds(),
        dispatch.num_milliseconds()
    ));
}

/// The round of the older pair fails after its DROP committed (the record
/// of it cannot be written): nothing of it holds the staged names, so the
/// same pass captures and completes the newer pair behind it. The next pass
/// resumes the failed round.
#[tokio::test]
#[ignore]
async fn queue_drives_on_after_a_round_error_past_its_drop() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, LifecycleTimings::PRODUCTION).await;
    let armed = Arc::new(AtomicBool::new(false));
    let revoked = Arc::new(AtomicBool::new(false));
    let (hook_admin, trigger, held) = (admin.clone(), armed.clone(), revoked.clone());
    let mut lifecycle = lifecycle.with_hooks(Hooks::new(Arc::new(move |point| {
        let (admin, trigger, held) = (hook_admin.clone(), trigger.clone(), held.clone());
        Box::pin(async move {
            match point {
                HookPoint::AfterDropCommit if trigger.swap(false, Ordering::SeqCst) => {
                    ddl(&admin, REVOKE_APPEND.to_owned())
                        .await
                        .expect("revoke readback_append");
                    held.store(true, Ordering::SeqCst);
                }
                // The next round needs `readback_append` for its own records.
                HookPoint::BeforeDetach(0) if held.swap(false, Ordering::SeqCst) => {
                    ddl(&admin, GRANT_APPEND.to_owned())
                        .await
                        .expect("grant readback_append");
                }
                _ => {}
            }
        })
    })));
    let (failing, behind) = two_pairs(&admin, &maint).await;
    anchor_now(&mut lifecycle, &admin, &failing).await;
    anchor_now(&mut lifecycle, &admin, &behind).await;
    let restore = RevokedAppend;
    armed.store(true, Ordering::SeqCst);
    let failed = lifecycle.tick().await;
    drop(restore);
    let pass = codes(&events);
    let behind_phases = phase_names(&admin, behind.operation_id).await;
    let resumed = lifecycle.tick().await.expect("next pass");
    let resumed_outcome = round_of(&resumed, failing.operation_id).map(|(_, o)| o.clone());
    finish(&mut lifecycle, &[failing.event_hour, behind.event_hour]).await;
    assert!(!armed.load(Ordering::SeqCst), "the hook ran");
    assert!(
        matches!(
            failed,
            Err(LifecycleError::Sql {
                step: "append_drop_committed",
                ..
            })
        ),
        "{failed:?} {pass:?}"
    );
    assert!(
        behind_phases.contains(&"complete:pass".to_owned()),
        "the pair behind the error completes in the same pass: {behind_phases:?} {pass:?}"
    );
    assert!(
        matches!(resumed_outcome, Some(RoundOutcome::Complete { .. })),
        "{resumed:?}"
    );
}

/// A round records an admission-closing incident (its standby actor answers
/// with a conflicting receipt) and the operator reopens admission. After a restart the
/// round is driven again and fails the same way: the incident was reported
/// and sealed when it was recorded, so it is neither reported again nor
/// closes admission anew.
#[tokio::test]
#[ignore]
async fn restart_never_reports_a_recorded_incident_again() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let (mut first, first_events) =
        lifecycle_with(LifecycleTimings::PRODUCTION, Arc::new(ConflictingActor)).await;
    let due = anchor_now(&mut first, &admin, &pair).await;
    let outcome = first.drive(pair.event_hour).await.expect("drive");
    let first_incidents = incidents_of(&first_events, pair.operation_id);
    let closed = !admission_open(&admin).await;
    first.shutdown().await;
    reopen_admission(&admin).await;
    let (mut restarted, events) =
        lifecycle_with(LifecycleTimings::PRODUCTION, Arc::new(ConflictingActor)).await;
    restarted.anchor_due(pair.event_hour, due);
    let again = restarted.drive(pair.event_hour).await.expect("drive again");
    let reported_again = incidents_of(&events, pair.operation_id);
    let open = admission_open(&admin).await;
    restarted.shutdown().await;
    let (mut working, _) = lifecycle(LifecycleTimings::PRODUCTION).await;
    working.anchor_due(pair.event_hour, due);
    finish(&mut working, &[pair.event_hour]).await;
    assert_eq!(outcome, RoundOutcome::Unfinished("receipt_conflict"));
    assert_eq!(first_incidents, ["receipt_conflict"]);
    assert!(closed, "the first report closes admission");
    assert_eq!(again, RoundOutcome::Unfinished("receipt_conflict"));
    assert!(reported_again.is_empty(), "{reported_again:?}");
    assert!(open, "a restart never closes admission again for it");
}

/// A round records an admission-closing incident (`receipt_conflict`) and
/// the operator reopens admission. After a restart the same round meets a
/// reason its record does not hold: the anchor moves its due 5 min earlier,
/// so its capture now counts as late (`dispatch_late`), standing for any
/// bound missed after the restart. That reason is reported and closes
/// admission; the recorded one stays silent.
#[tokio::test]
#[ignore]
async fn restart_reports_a_new_reason_of_a_recorded_incident() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let (mut first, _) =
        lifecycle_with(LifecycleTimings::PRODUCTION, Arc::new(ConflictingActor)).await;
    let due = anchor_now(&mut first, &admin, &pair).await;
    let outcome = first.drive(pair.event_hour).await.expect("drive");
    first.shutdown().await;
    reopen_admission(&admin).await;
    let (mut restarted, events) =
        lifecycle_with(LifecycleTimings::PRODUCTION, Arc::new(ConflictingActor)).await;
    restarted.anchor_due(pair.event_hour, due - chrono::Duration::minutes(5));
    let again = restarted.drive(pair.event_hour).await.expect("drive again");
    let reported = incidents_of(&events, pair.operation_id);
    let open = admission_open(&admin).await;
    restarted.shutdown().await;
    reopen_admission(&admin).await;
    let (mut working, _) = lifecycle(LifecycleTimings::PRODUCTION).await;
    working.anchor_due(pair.event_hour, due);
    finish(&mut working, &[pair.event_hour]).await;
    assert_eq!(outcome, RoundOutcome::Unfinished("receipt_conflict"));
    assert_eq!(again, RoundOutcome::Unfinished("receipt_conflict"));
    assert_eq!(reported, ["dispatch_late"], "{:?}", codes(&events));
    assert!(!open, "a new reason closes admission after the reopen");
}

/// Refuses every `complete` record (a superuser trigger) while installed:
/// the process stops between the standby record and `complete` as if it
/// crashed there. Removed with `lift`.
struct RefusedComplete;

impl RefusedComplete {
    async fn install(admin: &sqlx::PgPool) -> Self {
        for statement in [
            "CREATE FUNCTION public.e5_refuse_complete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.phase = 'complete' THEN RAISE EXCEPTION 'e5: stopped before complete'; END IF; RETURN NEW; END $$",
            "GRANT EXECUTE ON FUNCTION public.e5_refuse_complete() TO PUBLIC",
            "CREATE TRIGGER e5_refuse_complete BEFORE INSERT ON journal.readback_phase FOR EACH ROW EXECUTE FUNCTION public.e5_refuse_complete()",
        ] {
            sqlx::query(statement)
                .execute(admin)
                .await
                .expect("refuse complete");
        }
        Self
    }

    async fn lift(self, admin: &sqlx::PgPool) {
        for statement in [
            "DROP TRIGGER e5_refuse_complete ON journal.readback_phase",
            "DROP FUNCTION public.e5_refuse_complete()",
        ] {
            sqlx::query(statement).execute(admin).await.expect("lift");
        }
    }
}

/// Both readbacks of a round pass and the process stops before `complete`.
/// The round has a standby record, holds no leaf and waits for nothing: only
/// the journal's list of unfinished rounds brings it back, and the first
/// pass of a new process records `complete`.
#[tokio::test]
#[ignore]
async fn restart_completes_a_round_stopped_before_complete() {
    let admin = admin().await;
    let maint = maint().await;
    let (mut first, _) = settled(&admin, LifecycleTimings::PRODUCTION).await;
    let pair = pair(&admin, &maint, 20, 20).await;
    let due = anchor_now(&mut first, &admin, &pair).await;
    let refused = RefusedComplete::install(&admin).await;
    let stopped = first.drive(pair.event_hour).await;
    first.shutdown().await;
    refused.lift(&admin).await;
    let standby_passed: i64 = sqlx::query_scalar("SELECT count(*) FROM journal.readback_phase WHERE operation_id = $1 AND phase = 'standby_readback' AND result = 'pass'")
        .bind(pair.operation_id)
        .fetch_one(&admin)
        .await
        .expect("standby record");
    let (mut restarted, events) = lifecycle(LifecycleTimings::PRODUCTION).await;
    restarted.anchor_due(pair.event_hour, due);
    let report = restarted.tick().await.expect("tick");
    let outcome = round_of(&report, pair.operation_id).map(|(_, outcome)| outcome.clone());
    let completed: i64 = sqlx::query_scalar("SELECT count(*) FROM journal.readback_phase WHERE operation_id = $1 AND phase = 'complete' AND result = 'pass'")
        .bind(pair.operation_id)
        .fetch_one(&admin)
        .await
        .expect("complete record");
    reopen_admission(&admin).await;
    assert!(
        matches!(
            &stopped,
            Err(LifecycleError::Sql {
                step: "append_complete",
                ..
            })
        ),
        "{stopped:?}"
    );
    assert_eq!(standby_passed, 1);
    assert!(
        matches!(outcome, Some(RoundOutcome::Complete { .. })),
        "{outcome:?} {report:?} {:?}",
        codes(&events)
    );
    assert_eq!(completed, 1);
}

/// A round waits only for the standby; its event hour is older than the
/// 72 h a restart used to scan. The first pass of a new process still
/// finds it through the journal's list of unfinished rounds and finishes it
/// once the standby is back.
#[tokio::test]
#[ignore]
async fn restart_finds_a_standby_wait_older_than_the_lookback() {
    let admin = admin().await;
    let maint = maint().await;
    let (first, _) = settled(&admin, scaled(50)).await;
    let mut first = first.with_hooks(pause_replay_before_drop(standby_admin().await));
    let pair = old_pair(&admin, &maint).await;
    let due = anchor_now(&mut first, &admin, &pair).await;
    let outage = StandbyOutage;
    let waiting = first.drive(pair.event_hour).await.expect("drive");
    first.shutdown().await;
    end_outage(&admin, outage).await;
    let (mut restarted, events) = lifecycle(scaled(50)).await;
    restarted.anchor_due(pair.event_hour, due);
    let report = restarted.tick().await.expect("tick");
    let outcome = round_of(&report, pair.operation_id).map(|(_, outcome)| outcome.clone());
    finish(&mut restarted, &[pair.event_hour]).await;
    // The first pass of a new process reports what earlier tests left.
    reopen_admission(&admin).await;
    assert_eq!(waiting, UNCONFIRMED);
    assert!(
        outcome.as_ref().is_some_and(RoundOutcome::finished),
        "{outcome:?} {report:?} {:?}",
        codes(&events)
    );
}

/// Unpauses the primary container on `Drop`, also on panic.
struct PrimaryPause;

impl PrimaryPause {
    fn start() -> Self {
        assert!(docker(&["pause", &primary_container()]).status.success());
        Self
    }
}

impl Drop for PrimaryPause {
    fn drop(&mut self) {
        let _ = docker(&["unpause", &primary_container()]);
    }
}

/// The product pools of `journal_maint` (one session each, a release check
/// that closes a session which does not answer).
fn product_pools() -> LifecyclePools {
    let pool = |var: &str| {
        let options = PgConnectOptions::from_str(&env(var))
            .expect("url")
            .ssl_mode(PgSslMode::Disable);
        journal_runtime::dedicated_pool(options, Duration::from_secs(10))
    };
    LifecyclePools {
        primary: pool("METRILARK_E5_MAINT_URL"),
        detach: pool("METRILARK_E5_MAINT_URL"),
        standby: pool("METRILARK_E5_STANDBY_MAINT_URL"),
    }
}

/// The primary goes silent (container paused: no reply, no reset) inside
/// the DROP transaction, between DROP and COMMIT, on a session already in
/// use, where no server timeout and no pool timeout applies. The pass ends
/// with errors of unknown outcome, each statement at its client limit,
/// instead of waiting for the primary; once it is back, the round resumes
/// from the catalog and finishes.
#[tokio::test]
#[ignore]
async fn silent_primary_ends_the_pass_at_the_client_limit() {
    let admin = admin().await;
    let maint = maint().await;
    let pair = pair(&admin, &maint, 20, 20).await;
    // Only the first DROP COMMIT goes silent: the passes after it resume the
    // same round and reach this hook again.
    let silent: Arc<std::sync::Mutex<Option<PrimaryPause>>> = Arc::default();
    let paused_once = Arc::new(AtomicBool::new(false));
    let slot = silent.clone();
    let hooks = on(HookPoint::BeforeDropCommit, move || {
        let slot = slot.clone();
        let paused_once = paused_once.clone();
        Box::pin(async move {
            if !paused_once.swap(true, Ordering::SeqCst) {
                *slot.lock().expect("pause") = Some(PrimaryPause::start());
            }
        })
    });
    let sink_events: Events = Arc::default();
    let sink = sink_events.clone();
    let mut lifecycle = Lifecycle::new(
        product_pools(),
        LifecycleTimings::PRODUCTION,
        Arc::new(DockerActor { user: "postgres" }),
        Arc::new(DockerActor { user: "postgres" }),
        Box::new(move |event| sink.lock().expect("events").push(event)),
    )
    .with_hooks(hooks);
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let started = tokio::time::Instant::now();
    let pass = tokio::time::timeout(CLIENT_TIMEOUT * 10, lifecycle.tick()).await;
    let elapsed = started.elapsed();
    let paused = silent.lock().expect("pause").take();
    drop(paused);
    let mut recovered = None;
    let mut failures = Vec::new();
    for _ in 0..60 {
        match lifecycle.tick().await {
            Ok(report) => {
                recovered = Some(report);
                break;
            }
            Err(error) => {
                failures.push(format!("{error:?}"));
                tokio::time::sleep(Duration::from_secs(1)).await
            }
        }
    }
    finish(&mut lifecycle, &[pair.event_hour]).await;
    assert!(
        matches!(pass, Ok(Err(LifecycleError::Sql { sqlstate: None, .. }))),
        "{pass:?} after {elapsed:?} {:?}",
        codes(&sink_events)
    );
    // The COMMIT at its client limit, then a handful of steps that each end
    // at the pool's acquire limit while the primary stays silent.
    assert!(elapsed < CLIENT_TIMEOUT * 6, "{elapsed:?}");
    assert!(
        recovered.is_some(),
        "passes succeed once the primary is back: {failures:?}"
    );
    report(&format!(
        "journal-e5-timing: pass with a primary silent before COMMIT ended after {} ms (client limit {} ms)",
        elapsed.as_millis(),
        CLIENT_TIMEOUT.as_millis()
    ));
}
