//! 2-31: the guards of a pass weigh the nearest due from the instant its
//! queue was built. A pair that matures while the pass runs is not in that
//! queue, so forward work and the deferred standby confirmations yield to it,
//! also once its due has passed; the next pass takes the pair into its queue.
//! The maturing pair is anchored (`test-hooks` model shift): a fixture leaf
//! cannot mature at a chosen instant. Scaled timings (50): forward yield 6 s.
use crate::standby_wait::waiting_round;
use crate::support::*;
use chrono::Duration as Span;
use metrilark_ingestion::journal_lifecycle::{HookPoint, Hooks, LifecycleEvent, RoundOutcome};
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const LEAF_CREATED: &str = "journal_lifecycle_leaf_created";
/// The anchored pair matures this long after the pass starts.
const MATURES_IN_S: i64 = 2;
/// The queued round is held this long before its first DETACH, so the pass
/// reaches its guards well after the anchored pair matured.
const HOLD: Duration = Duration::from_secs(6);

/// Replay paused at the first DROP (the waiting round), and one hold before
/// the first DETACH while `hold` is armed.
fn hooks(standby: PgPool, hold: Arc<AtomicBool>) -> Hooks {
    let paused = Arc::new(AtomicBool::new(false));
    Hooks::new(Arc::new(move |point| {
        let (standby, hold, paused) = (standby.clone(), hold.clone(), paused.clone());
        Box::pin(async move {
            match point {
                HookPoint::BeforeDrop if !paused.swap(true, Ordering::SeqCst) => {
                    sqlx::query("SELECT pg_wal_replay_pause()")
                        .execute(&standby)
                        .await
                        .expect("pause replay");
                }
                HookPoint::BeforeDetach(0) if hold.swap(false, Ordering::SeqCst) => {
                    tokio::time::sleep(HOLD).await;
                }
                _ => {}
            }
        })
    }))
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

/// A round waits only for the standby (back in sync) and forward leaves are
/// missing; the pass drives a queued pair for longer than the anchored pair
/// needs to mature. That pass creates no forward leaf and leaves the waiting
/// round alone, without a yield or an incident; once the anchor is gone, the
/// next pass does both.
#[tokio::test]
#[ignore]
async fn a_pair_maturing_mid_pass_holds_forward_work_and_confirmations() {
    let admin = admin().await;
    let maint = maint().await;
    let hold = Arc::new(AtomicBool::new(false));
    let (lifecycle, events) = settled(&admin, scaled(50)).await;
    let mut lifecycle = lifecycle.with_hooks(hooks(standby_admin().await, hold.clone()));
    let outage = StandbyOutage;
    let first = pair(&admin, &maint, 20, 20).await;
    let waiting = waiting_round(&mut lifecycle, &admin, &events, first).await;
    end_outage(&admin, outage).await;
    drop_forward_tail(&mut lifecycle, &admin, 3).await;
    let queued = pair(&admin, &maint, 20, 20).await;
    anchor_now(&mut lifecycle, &admin, &queued).await;
    events.lock().expect("events").clear();
    hold.store(true, Ordering::SeqCst);
    lifecycle.anchor_next_due(Some(now(&admin).await + Span::seconds(MATURES_IN_S)));
    let held = lifecycle.tick().await;
    lifecycle.anchor_next_due(None);
    let held_pass = codes(&events);
    let held_incidents = incident_reasons(&events);
    let held_yields = yields(&events);
    let confirmed_while_held = standby_recorded(&admin, &waiting).await;
    let next = lifecycle.tick().await;
    let confirmed_next = standby_recorded(&admin, &waiting).await;
    finish(&mut lifecycle, &[waiting.event_hour, queued.event_hour]).await;
    let held = held.expect("the held pass");
    assert!(!hold.load(Ordering::SeqCst), "the queued round was held");
    assert!(
        round_of(&held, queued.operation_id)
            .is_some_and(|(_, outcome)| matches!(outcome, RoundOutcome::Complete { .. })),
        "{held:?} {held_pass:?}"
    );
    assert_eq!(held.created, 0, "{held:?} {held_pass:?}");
    assert!(!held_pass.contains(&LEAF_CREATED), "{held_pass:?}");
    assert!(
        round_of(&held, waiting.operation_id).is_none(),
        "{held:?} {held_pass:?}"
    );
    assert!(!confirmed_while_held, "{held_pass:?}");
    assert_eq!(held_yields, 0, "{held_pass:?}");
    assert!(held_incidents.is_empty(), "{held_incidents:?}");
    let next = next.expect("the next pass");
    assert!(next.created > 0, "{next:?}");
    assert!(
        round_of(&next, waiting.operation_id).is_some_and(|(_, outcome)| outcome.finished()),
        "{next:?}"
    );
    assert!(confirmed_next, "{next:?}");
}
