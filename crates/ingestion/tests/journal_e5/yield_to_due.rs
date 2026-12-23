//! 2-31: a deferred standby confirmation yields before a long step that no
//! longer fits before the nearest due pair. The fixture cannot make a leaf
//! mature at a chosen instant, so the nearest due is anchored (`test-hooks`
//! model shift); the readback itself runs for real. Scaled timings (20):
//! round 30 s, standby 1.2 s, dispatch 1.2 s, forward yield 2.4 s; past
//! `standby_end` one confirmation is estimated at 0.1 s probe + 5 s witness
//! + 5 s actor = 10.1 s.
//!
//! Thresholds and margins (anchored pair 20 s ahead, ~0.5 s of the pass
//! spent before admission, so about 19.5 s left there):
//! * admission needs max(2.4 s, 10.1 s) = 10.1 s: 19.5 s, about 9.4 s spare;
//! * the check before the witness needs 5 s + 5 s = 10 s: without a sleep
//!   19.5 s (9.5 s spare, the actor test); after 14 s asleep about 5.5 s,
//!   4.5 s short (the witness test);
//! * the check before the actor needs the actor budget, 5 s past
//!   `standby_end`: after 18 s asleep about 1.5 s, 3.5 s short (the actor
//!   test). Any shortfall yields; only the hook reached tells which check.
//!
//! Admission itself (a pair 6 s ahead): further than the 2.4 s forward
//! yield, 3.6 s spare, nearer than the 10.1 s confirmation, 4.1 s short.
use crate::support::*;
use chrono::Duration as Span;
use metrilark_ingestion::journal_lifecycle::{
    HookPoint, Hooks, Lifecycle, LifecycleEvent, RoundOutcome,
};
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const PERMILLE: u32 = 20;
const YIELDED: RoundOutcome = RoundOutcome::Unfinished("yields_to_due");
/// The anchored pair is this far away when the pass starts (see above).
const DUE_IN_S: i64 = 20;
/// The anchored pair of the admission test (see above).
const NOT_ADMITTED_DUE_IN_S: i64 = 6;
const STANDBY_RECEIPTS: &str = "/var/lib/metrilark-readback";

/// One-shot sleeps at the two standby hook points, whether the point before
/// the actor was reached, and replay paused at the first DROP so that the
/// first pair ends up waiting only for the standby.
#[derive(Default)]
struct Sleeps {
    before_readback_ms: AtomicU64,
    before_actor_ms: AtomicU64,
    actor_reached: AtomicBool,
}

fn hooks(standby: PgPool, sleeps: Arc<Sleeps>) -> Hooks {
    let paused = Arc::new(AtomicBool::new(false));
    Hooks::new(Arc::new(move |point| {
        let (standby, sleeps, paused) = (standby.clone(), sleeps.clone(), paused.clone());
        Box::pin(async move {
            let slot = match point {
                HookPoint::BeforeDrop => {
                    if !paused.swap(true, Ordering::SeqCst) {
                        sqlx::query("SELECT pg_wal_replay_pause()")
                            .execute(&standby)
                            .await
                            .expect("pause replay");
                    }
                    return;
                }
                HookPoint::BeforeStandbyReadback => &sleeps.before_readback_ms,
                HookPoint::BeforeStandbyActor => {
                    sleeps.actor_reached.store(true, Ordering::SeqCst);
                    &sleeps.before_actor_ms
                }
                _ => return,
            };
            let millis = slot.swap(0, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(millis)).await;
        })
    }))
}

/// A round that waits only for the standby, past its `standby_end`, with
/// the standby back in sync.
async fn late_waiting_round(
    lifecycle: &mut Lifecycle,
    admin: &PgPool,
    maint: &PgPool,
    events: &Events,
) -> Pair {
    let outage = StandbyOutage;
    let pair = lookback_pair(admin, maint).await;
    anchor_now(lifecycle, admin, &pair).await;
    let report = lifecycle.tick().await.expect("tick");
    assert_eq!(
        round_of(&report, pair.operation_id).map(|(_, outcome)| outcome),
        Some(&RoundOutcome::Unfinished("standby_unconfirmed")),
        "{report:?} {:?}",
        codes(events)
    );
    end_outage(admin, outage).await;
    let (captured_at, ..) = manifest(admin, pair.operation_id).await.expect("manifest");
    let standby_end = captured_at
        + Span::from_std(lifecycle.timings().round + lifecycle.timings().standby).expect("span");
    while now(admin).await <= standby_end + Span::milliseconds(500) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    pair
}

/// The standby actor's create-once receipt of the operation exists.
fn standby_receipt(pair: &Pair) -> bool {
    let path = format!(
        "{STANDBY_RECEIPTS}/{}.standby.slot_b.json",
        pair.operation_id
    );
    exec(&standby_container(), "postgres", &["test", "-e", &path])
        .status
        .success()
}

async fn incident_records(admin: &PgPool, pair: &Pair) -> usize {
    phase_names(admin, pair.operation_id)
        .await
        .iter()
        .filter(|name| name.starts_with("incident"))
        .count()
}

fn yields(events: &Events) -> usize {
    events
        .lock()
        .expect("events")
        .iter()
        .filter(|event| {
            matches!(event, LifecycleEvent::RoundStep { step, .. } if *step == "yields_to_due")
        })
        .count()
}

/// The yield pass: the anchored pair is admitted, the hook sleeps, and the
/// round yields; nothing is recorded and admission stays open.
async fn yield_pass(lifecycle: &mut Lifecycle, admin: &PgPool, pair: &Pair, events: &Events) {
    let incidents = incident_records(admin, pair).await;
    lifecycle.anchor_next_due(Some(now(admin).await + Span::seconds(DUE_IN_S)));
    let report = lifecycle
        .tick()
        .await
        .expect("the pass yields, it does not fail");
    lifecycle.anchor_next_due(None);
    assert_eq!(
        round_of(&report, pair.operation_id).map(|(_, outcome)| outcome),
        Some(&YIELDED),
        "{report:?} {:?}",
        codes(events)
    );
    let names = phase_names(admin, pair.operation_id).await;
    assert!(
        !names
            .iter()
            .any(|name| name.starts_with("standby_readback")),
        "{names:?}"
    );
    assert_eq!(incident_records(admin, pair).await, incidents, "{names:?}");
    assert!(!standby_receipt(pair), "the standby actor never ran");
    assert!(admission_open(admin).await, "{:?}", codes(events));
    assert_eq!(yields(events), 1, "{:?}", codes(events));
}

/// The next pass, no anchor and no sleep: a fresh pair is dispatched and
/// confirmed as usual (the yield limit did not leak into it), then the
/// yielded round is taken from the deferred walk and confirmed.
async fn confirming_pass(
    lifecycle: &mut Lifecycle,
    admin: &PgPool,
    maint: &PgPool,
    pair: &Pair,
    events: &Events,
) {
    let fresh = lookback_pair(admin, maint).await;
    anchor_now(lifecycle, admin, &fresh).await;
    let report = lifecycle.tick().await.expect("tick");
    let (fresh_at, fresh_outcome) = round_of(&report, fresh.operation_id).expect("the new pair");
    assert!(
        matches!(fresh_outcome, RoundOutcome::Complete { .. }),
        "{report:?} {:?}",
        codes(events)
    );
    let (at, outcome) = round_of(&report, pair.operation_id).expect("the yielded round");
    assert!(at > fresh_at, "taken from the deferred walk: {report:?}");
    assert!(outcome.finished(), "{report:?}");
    let names = phase_names(admin, pair.operation_id).await;
    assert!(
        names
            .iter()
            .any(|name| name.starts_with("standby_readback")),
        "{names:?}"
    );
    assert!(admission_open(admin).await, "{:?}", codes(events));
}

/// The pass slept before the SQL witness until witness + actor no longer
/// fit before the anchored pair: the round yields there.
#[tokio::test]
#[ignore]
async fn witness_step_yields_to_a_near_due_pair() {
    let admin = admin().await;
    let maint = maint().await;
    let sleeps = Arc::new(Sleeps::default());
    let (lifecycle, events) = settled(&admin, scaled(PERMILLE)).await;
    let mut lifecycle = lifecycle.with_hooks(hooks(standby_admin().await, sleeps.clone()));
    let pair = late_waiting_round(&mut lifecycle, &admin, &maint, &events).await;
    events.lock().expect("events").clear();
    sleeps.actor_reached.store(false, Ordering::SeqCst);
    sleeps.before_readback_ms.store(14_000, Ordering::SeqCst);
    let started = Instant::now();
    yield_pass(&mut lifecycle, &admin, &pair, &events).await;
    report(&format!(
        "journal-e5-timing: yield before the witness after {} ms",
        started.elapsed().as_millis()
    ));
    assert!(
        !sleeps.actor_reached.load(Ordering::SeqCst),
        "the yield came before the witness: the point before the actor was not reached"
    );
    confirming_pass(&mut lifecycle, &admin, &maint, &pair, &events).await;
}

/// The pass slept before the standby actor until the actor's 5 s budget no
/// longer fit before the anchored pair: the actor is not started.
#[tokio::test]
#[ignore]
async fn actor_step_yields_to_a_near_due_pair() {
    let admin = admin().await;
    let maint = maint().await;
    let sleeps = Arc::new(Sleeps::default());
    let (lifecycle, events) = settled(&admin, scaled(PERMILLE)).await;
    let mut lifecycle = lifecycle.with_hooks(hooks(standby_admin().await, sleeps.clone()));
    let pair = late_waiting_round(&mut lifecycle, &admin, &maint, &events).await;
    events.lock().expect("events").clear();
    sleeps.actor_reached.store(false, Ordering::SeqCst);
    sleeps.before_actor_ms.store(18_000, Ordering::SeqCst);
    yield_pass(&mut lifecycle, &admin, &pair, &events).await;
    assert!(
        sleeps.actor_reached.load(Ordering::SeqCst),
        "the check before the witness passed and the witness ran"
    );
    confirming_pass(&mut lifecycle, &admin, &maint, &pair, &events).await;
}

/// The anchored pair is further than the forward yield but nearer than one
/// confirmation: the pass still creates the missing forward leaves, but it
/// does not admit the waiting round at all (it is not in the report, no
/// yield, no incident); without the anchor the next pass confirms it.
#[tokio::test]
#[ignore]
async fn confirmation_is_not_admitted_before_a_near_due_pair() {
    let admin = admin().await;
    let maint = maint().await;
    let sleeps = Arc::new(Sleeps::default());
    let (lifecycle, events) = settled(&admin, scaled(PERMILLE)).await;
    let mut lifecycle = lifecycle.with_hooks(hooks(standby_admin().await, sleeps));
    let pair = late_waiting_round(&mut lifecycle, &admin, &maint, &events).await;
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    events.lock().expect("events").clear();
    let incidents = incident_records(&admin, &pair).await;
    let anchor = now(&admin).await + Span::seconds(NOT_ADMITTED_DUE_IN_S);
    lifecycle.anchor_next_due(Some(anchor));
    let refused = lifecycle.tick().await;
    let refused_end = now(&admin).await;
    lifecycle.anchor_next_due(None);
    let refused_pass = codes(&events);
    let refused_incidents = incident_reasons(&events);
    let refused_yields = yields(&events);
    let confirmed_while_near = standby_recorded(&admin, &pair).await;
    let records_while_near = incident_records(&admin, &pair).await;
    let receipt_while_near = standby_receipt(&pair);
    let next = lifecycle.tick().await;
    let confirmed = standby_recorded(&admin, &pair).await;
    finish(&mut lifecycle, &[pair.event_hour]).await;
    let refused = refused.expect("the pass refuses, it does not fail");
    // Only a pass that ended while the forward yield still fitted before the
    // anchor proves the confirmation's own admission: later, the guard that
    // also holds forward work would refuse it anyway.
    let forward_yield = Span::from_std(lifecycle.timings().forward_yield).expect("yield");
    assert!(
        refused_end + forward_yield <= anchor,
        "the pass ended {} before the anchored pair, within the forward yield \
         {forward_yield}: inconclusive, the admission of the confirmation was not \
         what refused it",
        anchor - refused_end
    );
    assert!(
        refused.created > 0,
        "forward work ran in the same pass: {refused:?} {refused_pass:?}"
    );
    assert!(
        round_of(&refused, pair.operation_id).is_none(),
        "{refused:?} {refused_pass:?}"
    );
    assert_eq!(refused_yields, 0, "{refused_pass:?}");
    assert!(refused_incidents.is_empty(), "{refused_incidents:?}");
    assert_eq!(records_while_near, incidents, "{refused_pass:?}");
    assert!(!confirmed_while_near, "{refused_pass:?}");
    assert!(!receipt_while_near, "the standby actor never ran then");
    let next = next.expect("the next pass");
    assert!(
        round_of(&next, pair.operation_id).is_some_and(|(_, outcome)| outcome.finished()),
        "{next:?}"
    );
    assert!(confirmed, "{next:?}");
}
