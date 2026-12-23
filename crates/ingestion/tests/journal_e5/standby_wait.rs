//! 2-31: rounds that only wait for the standby. Forward leaves never depend
//! on them, they go to the end of the pass, and a frozen standby never delays
//! a newly due pair; admission stays open throughout (owner Q2).
use crate::support::*;
use metrilark_ingestion::journal_lifecycle::{
    HookPoint, Hooks, Lifecycle, LifecycleError, LifecycleEvent, RoundOutcome,
    closure::closes_admission, floor_hour,
};
use sqlx::PgPool;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const UNCONFIRMED: RoundOutcome = RoundOutcome::Unfinished("standby_unconfirmed");
/// Passes allowed to restore the dropped forward tail (FORWARD_PER_TICK each).
const RESTORE_PASSES: usize = 8;

/// Ticks until the forward horizon is complete; admission must stay open.
async fn restore_forward(lifecycle: &mut Lifecycle, admin: &PgPool, events: &Events) {
    for _ in 0..RESTORE_PASSES {
        if forward_complete(lifecycle, admin).await {
            break;
        }
        let report = lifecycle.tick().await.expect("tick");
        assert!(
            admission_open(admin).await,
            "{report:?} {:?}",
            codes(events)
        );
    }
    assert!(
        forward_complete(lifecycle, admin).await,
        "the forward margin is restored in a few passes: {:?}",
        codes(events)
    );
}

/// A hook that freezes the standby container once, before its readback.
fn freeze_before_standby_readback() -> Hooks {
    let frozen = Arc::new(AtomicBool::new(false));
    on(HookPoint::BeforeStandbyReadback, move || {
        let frozen = frozen.clone();
        Box::pin(async move {
            if !frozen.swap(true, Ordering::SeqCst) {
                assert!(docker(&["pause", &standby_container()]).status.success());
            }
        })
    })
}

/// Replay paused: the round stays `standby_unconfirmed`, yet the same pass
/// creates the missing forward leaves and the margin comes back.
#[tokio::test]
#[ignore]
async fn lagging_standby_keeps_forward_leaves() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let mut lifecycle = lifecycle.with_hooks(pause_replay_before_drop(standby_admin().await));
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    assert!(!forward_complete(&mut lifecycle, &admin).await);
    let pair = lookback_pair(&admin, &maint).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outage = StandbyOutage;
    let report = lifecycle.tick().await.expect("tick");
    assert_eq!(
        round_of(&report, pair.operation_id).map(|(_, outcome)| outcome),
        Some(&UNCONFIRMED),
        "{report:?}"
    );
    assert!(report.created > 0, "{report:?} {:?}", codes(&events));
    restore_forward(&mut lifecycle, &admin, &events).await;
    assert!(admission_open(&admin).await);
    end_outage(&admin, outage).await;
    finish(&mut lifecycle, &[pair.event_hour]).await;
}

/// Standby container paused (unreachable): the same as a lagging standby.
#[tokio::test]
#[ignore]
async fn unreachable_standby_keeps_forward_leaves() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let mut lifecycle = lifecycle.with_hooks(freeze_before_standby_readback());
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    assert!(!forward_complete(&mut lifecycle, &admin).await);
    let pair = lookback_pair(&admin, &maint).await;
    anchor_now(&mut lifecycle, &admin, &pair).await;
    let outage = StandbyOutage;
    let report = lifecycle.tick().await.expect("tick");
    assert_eq!(
        round_of(&report, pair.operation_id).map(|(_, outcome)| outcome),
        Some(&UNCONFIRMED),
        "{report:?}"
    );
    assert!(report.created > 0, "{report:?} {:?}", codes(&events));
    restore_forward(&mut lifecycle, &admin, &events).await;
    assert!(admission_open(&admin).await);
    end_outage(&admin, outage).await;
    finish(&mut lifecycle, &[pair.event_hour]).await;
}

/// After a restart the scan recognises the round that waits only for the
/// standby by its manifest: the first pass of the new process creates the
/// missing forward leaves and drives that round after a newly due pair.
#[tokio::test]
#[ignore]
async fn restart_keeps_forward_leaves_beside_a_standby_wait() {
    let admin = admin().await;
    let maint = maint().await;
    let (first, _) = settled(&admin, scaled(50)).await;
    let mut first = first.with_hooks(pause_replay_before_drop(standby_admin().await));
    let pair = lookback_pair(&admin, &maint).await;
    let due = anchor_now(&mut first, &admin, &pair).await;
    let outage = StandbyOutage;
    assert_eq!(
        first.drive(pair.event_hour).await.expect("drive"),
        UNCONFIRMED
    );
    first.shutdown().await;
    // Replay is paused, WAL still flows: superuser DDL still commits.
    let (mut restarted, events) = lifecycle(scaled(50)).await;
    restarted.anchor_due(pair.event_hour, due);
    drop_forward_tail(&mut restarted, &admin, 3).await;
    assert!(!forward_complete(&mut restarted, &admin).await);
    let fresh = lookback_pair(&admin, &maint).await;
    anchor_now(&mut restarted, &admin, &fresh).await;
    let report = restarted.tick().await.expect("tick");
    assert!(report.created > 0, "{report:?} {:?}", codes(&events));
    let (at, outcome) = round_of(&report, pair.operation_id).expect("the waiting round");
    assert_eq!(outcome, &UNCONFIRMED);
    let (fresh_at, _) = round_of(&report, fresh.operation_id).expect("the new pair");
    assert!(
        fresh_at < at,
        "the new pair goes before the standby wait: {report:?}"
    );
    let closing = events.lock().expect("events").iter().any(|event| {
        matches!(event, LifecycleEvent::Incident { operation_id, reason, .. }
            if *operation_id == Some(pair.operation_id) && closes_admission(reason))
    });
    assert!(!closing, "{:?}", codes(&events));
    // The first pass of a new process reports what earlier tests left (once).
    reopen_admission(&admin).await;
    restore_forward(&mut restarted, &admin, &events).await;
    assert!(admission_open(&admin).await);
    end_outage(&admin, outage).await;
    finish(&mut restarted, &[pair.event_hour, fresh.event_hour]).await;
}

/// A new due pair driven by one pass to `standby_unconfirmed` (replay is
/// paused); each pair gets its own pass, so its dispatch is never queued
/// behind another fresh round's standby wait.
async fn waiting_pair(
    lifecycle: &mut Lifecycle,
    admin: &PgPool,
    maint: &PgPool,
    events: &Events,
) -> Pair {
    let pair = lookback_pair(admin, maint).await;
    waiting_round(lifecycle, admin, events, pair).await
}

/// `pair` made due now and driven by one pass to `standby_unconfirmed`
/// (the lifecycle's hooks pause replay before its DROP).
pub async fn waiting_round(
    lifecycle: &mut Lifecycle,
    admin: &PgPool,
    events: &Events,
    pair: Pair,
) -> Pair {
    anchor_now(lifecycle, admin, &pair).await;
    let report = lifecycle.tick().await.expect("tick");
    assert_eq!(
        round_of(&report, pair.operation_id).map(|(_, outcome)| outcome),
        Some(&UNCONFIRMED),
        "{report:?} {:?}",
        codes(events)
    );
    pair
}

/// Two rounds wait for a frozen standby when a new pair becomes due (scaled:
/// dispatch 3 s, standby 3 s): the pass captures the new pair within its
/// dispatch, no `dispatch_late`, admission open, the waits come after it.
#[tokio::test]
#[ignore]
async fn frozen_standby_waits_never_delay_a_new_due_pair() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let mut lifecycle = lifecycle.with_hooks(pause_replay_before_drop(standby_admin().await));
    let outage = StandbyOutage;
    let mut waiting = Vec::new();
    for _ in 0..2 {
        waiting.push(waiting_pair(&mut lifecycle, &admin, &maint, &events).await);
    }
    let fresh = lookback_pair(&admin, &maint).await;
    assert!(docker(&["pause", &standby_container()]).status.success());
    let due = anchor_now(&mut lifecycle, &admin, &fresh).await;
    let report = lifecycle.tick().await.expect("tick");
    let (captured_at, ..) = manifest(&admin, fresh.operation_id)
        .await
        .expect("the new pair is captured");
    let dispatch = chrono::Duration::from_std(lifecycle.timings().dispatch).expect("dispatch");
    assert!(
        captured_at - due <= dispatch,
        "dispatch {} {report:?}",
        captured_at - due
    );
    assert!(
        !incident_reasons(&events).contains(&"dispatch_late"),
        "{:?}",
        codes(&events)
    );
    assert!(admission_open(&admin).await);
    let (fresh_at, _) = round_of(&report, fresh.operation_id).expect("the new pair");
    let waits: Vec<usize> = waiting
        .iter()
        .filter_map(|old| round_of(&report, old.operation_id).map(|(at, _)| at))
        .collect();
    assert!(!waits.is_empty(), "{report:?}");
    assert!(waits.iter().all(|at| *at > fresh_at), "{report:?}");
    end_outage(&admin, outage).await;
    let hours: Vec<_> = waiting
        .iter()
        .chain([&fresh])
        .map(|pair| pair.event_hour)
        .collect();
    finish(&mut lifecycle, &hours).await;
}

/// Replay paused while two rounds wait and a new pair is dispatched; when
/// replay resumes the first pass confirms every waiting round (each gets its
/// `standby_readback`), and admission never closed.
#[tokio::test]
#[ignore]
async fn returned_standby_confirms_the_waiting_rounds() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let mut lifecycle = lifecycle.with_hooks(pause_replay_before_drop(standby_admin().await));
    let outage = StandbyOutage;
    let mut waiting = Vec::new();
    for _ in 0..3 {
        waiting.push(waiting_pair(&mut lifecycle, &admin, &maint, &events).await);
        assert!(admission_open(&admin).await, "{:?}", codes(&events));
    }
    end_outage(&admin, outage).await;
    // The standby is back and no pair is near due: the very next pass
    // confirms every waiting round, oldest first, none left for later.
    let report = lifecycle.tick().await.expect("tick");
    assert!(admission_open(&admin).await, "{:?}", codes(&events));
    for pair in &waiting {
        assert!(
            round_of(&report, pair.operation_id).is_some_and(|(_, outcome)| outcome.finished()),
            "{}: {report:?}",
            pair.operation_id
        );
        let names = phase_names(&admin, pair.operation_id).await;
        assert!(
            names
                .iter()
                .any(|name| name.starts_with("standby_readback")),
            "{}: {names:?}",
            pair.operation_id
        );
    }
}

const RECEIPT_CONFLICT: &str = "receipt_conflict";

/// Three rounds wait for the standby; when it returns, the standby actor
/// fails the oldest of them with an error of that operation alone. The walk
/// goes on: the others are confirmed in the same pass, and the next pass
/// tries only the oldest again.
#[tokio::test]
#[ignore]
async fn one_failing_confirmation_never_holds_the_others() {
    let admin = admin().await;
    let maint = maint().await;
    let failing: Arc<Mutex<Option<Uuid>>> = Arc::default();
    let actor = Arc::new(FailingFor {
        inner: DockerActor { user: "postgres" },
        operation_id: failing.clone(),
        code: RECEIPT_CONFLICT,
    });
    let (lifecycle, events) = settled_with(&admin, scaled(50), actor).await;
    let mut lifecycle = lifecycle.with_hooks(pause_replay_before_drop(standby_admin().await));
    let outage = StandbyOutage;
    let mut waiting = Vec::new();
    for _ in 0..3 {
        let fresh = pair(&admin, &maint, 20, 20).await;
        waiting.push(waiting_round(&mut lifecycle, &admin, &events, fresh).await);
    }
    let oldest = waiting
        .iter()
        .min_by_key(|pair| pair.event_hour)
        .expect("waiting rounds")
        .clone();
    *failing.lock().expect("failing") = Some(oldest.operation_id);
    end_outage(&admin, outage).await;
    let first = lifecycle.tick().await;
    let mut confirmed_first = Vec::new();
    for pair in &waiting {
        confirmed_first.push(standby_recorded(&admin, pair).await);
    }
    let second = lifecycle.tick().await;
    let oldest_confirmed = standby_recorded(&admin, &oldest).await;
    let pass = codes(&events);
    // The real actor finishes every round before any assertion; the
    // operation error closed admission on purpose.
    *failing.lock().expect("failing") = None;
    let hours: Vec<_> = waiting.iter().map(|pair| pair.event_hour).collect();
    finish(&mut lifecycle, &hours).await;
    reopen_admission(&admin).await;
    let first = first.expect("first pass");
    let second = second.expect("second pass");
    let failed = RoundOutcome::Unfinished(RECEIPT_CONFLICT);
    assert_eq!(
        round_of(&first, oldest.operation_id).map(|(_, outcome)| outcome),
        Some(&failed),
        "{first:?} {pass:?}"
    );
    for (pair, confirmed) in waiting.iter().zip(&confirmed_first) {
        if pair.operation_id == oldest.operation_id {
            continue;
        }
        assert!(
            round_of(&first, pair.operation_id).is_some_and(|(_, outcome)| outcome.finished()),
            "{}: {first:?} {pass:?}",
            pair.operation_id
        );
        assert!(confirmed, "{}: {pass:?}", pair.operation_id);
        assert!(round_of(&second, pair.operation_id).is_none(), "{second:?}");
    }
    assert_eq!(
        round_of(&second, oldest.operation_id).map(|(_, outcome)| outcome),
        Some(&failed),
        "{second:?}"
    );
    assert!(!oldest_confirmed, "{pass:?}");
}

/// A forward leaf that cannot be created (a stray table holds its name) is
/// a forward error of every pass until removed; it never takes the standby
/// confirmations of that pass with it.
#[tokio::test]
#[ignore]
async fn forward_error_keeps_standby_confirmations() {
    let admin = admin().await;
    let maint = maint().await;
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let mut lifecycle = lifecycle.with_hooks(pause_replay_before_drop(standby_admin().await));
    let outage = StandbyOutage;
    let pair = waiting_pair(&mut lifecycle, &admin, &maint, &events).await;
    end_outage(&admin, outage).await;
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    let stray = StrayLeafName::plant(&admin).await;
    let failed = lifecycle.tick().await;
    let names = phase_names(&admin, pair.operation_id).await;
    drop(stray);
    finish(&mut lifecycle, &[pair.event_hour]).await;
    assert!(
        matches!(
            failed,
            Err(LifecycleError::Sql {
                step: "create_leaf",
                ..
            })
        ),
        "{failed:?} {:?}",
        codes(&events)
    );
    assert!(
        names
            .iter()
            .any(|name| name.starts_with("standby_readback")),
        "confirmed in the pass whose forward work failed: {names:?}"
    );
    restore_forward(&mut lifecycle, &admin, &events).await;
}

/// An unattached table under the name of the nearest missing forward leaf:
/// `journal.lifecycle_create_leaf` refuses it (MR004). Dropped on `Drop`,
/// also when the test panics, so the horizon can be restored.
struct StrayLeafName(String);

impl StrayLeafName {
    async fn plant(admin: &PgPool) -> Self {
        let hour = floor_hour(now(admin).await) + chrono::Duration::hours(69);
        let name = format!("event_p{}", hour.format("%Y%m%d%H"));
        ddl(
            admin,
            format!("CREATE TABLE journal_part.{name} (stray int)"),
        )
        .await
        .expect("plant a stray table");
        Self(name)
    }
}

impl Drop for StrayLeafName {
    fn drop(&mut self) {
        let sql = format!("DROP TABLE IF EXISTS journal_part.{}", self.0);
        let out = exec(
            &primary_container(),
            "postgres",
            &["psql", "-qAt", "-d", "journal_e5", "-c", &sql],
        );
        // A second panic while unwinding would abort the whole suite.
        if !out.status.success() && !std::thread::panicking() {
            panic!(
                "drop the stray table: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
